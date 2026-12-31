use crate::{Game, Result, settings};
mod diagnostics;
mod panel;
mod servers;
use eframe::egui;
pub use panel::Panel;
pub use servers::{Options, Servers};
use smd_core::services::{
    net,
    steam_account::{Account, Storage},
    steam_auth::{self, QrPoll},
    steam_branches,
    steam_downloader::{self, ResumeOptions},
    steam_session::SteamSession,
    transfer_stats::TransferStats,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub struct Progress {
    pub failed: bool,
    pub message: String,
    pub percent: Option<f32>,
    transfer: TransferStats,
    parallel: u32,
    pub qr: Option<egui::TextureHandle>,
    fallback: Option<Fallback>,
    cancelled: Arc<AtomicBool>,
}
pub type Shared = Arc<Mutex<Progress>>;

struct Fallback {
    reason: String,
    source: &'static str,
    answer: tokio::sync::oneshot::Sender<bool>,
}

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.fallback = None;
        self.qr = None;
        self.message = tr!("Cancelling download…", "Отмена загрузки…").into();
    }
}

fn qr_image(url: &str) -> Result<egui::ColorImage> {
    let code = qrcode::QrCode::new(url).map_err(|e| e.to_string())?;
    let size = (code.width() + 8) * 5;
    let mut image = egui::ColorImage::filled([size, size], egui::Color32::WHITE);
    for y in 0..code.width() {
        for x in 0..code.width() {
            if code[(x, y)] == qrcode::Color::Dark {
                for row in 0..5 {
                    let start = ((y + 4) * 5 + row) * size + (x + 4) * 5;
                    image.pixels[start..start + 5].fill(egui::Color32::BLACK);
                }
            }
        }
    }
    Ok(image)
}

async fn login(progress: &Shared, ctx: &egui::Context) -> Result<SteamSession> {
    let mut challenge = steam_auth::begin_qr().await.map_err(|e| e.to_string())?;
    let mut refresh = true;
    loop {
        if refresh {
            let image = qr_image(&challenge.challenge_url)?;
            let mut status = progress.lock().unwrap();
            status.qr = Some(ctx.load_texture("steam-login", image, egui::TextureOptions::NEAREST));
            status.message = tr!(
                "Scan the QR code in the Steam app and confirm sign-in",
                "Отсканируйте QR-код в приложении Steam и подтвердите вход"
            )
            .into();
            ctx.request_repaint();
        }
        tokio::time::sleep(Duration::from_secs_f32(challenge.interval_secs)).await;
        match steam_auth::poll_qr(&mut challenge)
            .await
            .map_err(|e| e.to_string())?
        {
            QrPoll::Waiting { new_url, .. } => refresh = new_url,
            QrPoll::Approved {
                account_name,
                refresh_token,
            } => {
                progress.lock().unwrap().qr = None;
                let info = steam_auth::token_info(&refresh_token)
                    .ok_or(tr!("Steam sign-in failed", "Ошибка входа в Steam"))?;
                let account = Account {
                    account_name,
                    refresh_token,
                    steam_id: info.steam_id,
                    expires_at: info.expires_at,
                    storage: Storage::Session,
                };
                return Ok(SteamSession::for_account(account, None));
            }
        }
    }
}

pub fn run(
    game: &Game,
    dir: PathBuf,
    reuse_from: Option<&Path>,
    progress: Shared,
    use_account: bool,
    ctx: egui::Context,
) -> Result<String> {
    let cancel = progress.lock().unwrap().cancelled.clone();
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(async {
        let transfer = download(game, dir, reuse_from, &progress, use_account, &ctx, &cancel);
        tokio::pin!(transfer);
        loop {
            tokio::select! {
                result = &mut transfer => return result,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(tr!("Download cancelled", "Загрузка отменена").into());
                    }
                }
            }
        }
    });
    drop(runtime);
    result
}

fn key_error(error: &str) -> bool {
    error.contains("AES-256-CBC decrypt failed") || error.contains("filename not valid UTF-8")
}

pub fn show_fallback(ctx: &egui::Context, progress: &Shared) {
    let (reason, source) = {
        let state = progress.lock().unwrap();
        let Some(prompt) = &state.fallback else {
            return;
        };
        (prompt.reason.clone(), prompt.source)
    };
    let response = egui::Modal::new(egui::Id::new("fallback_hub")).show(ctx, |ui| {
        ui.set_width(380.);
        ui.heading(tr_format!(
            "Request a key from {source}?",
            "Запросить ключ у {source}?"
        ));
        ui.label(reason);
        ui.add_space(6.);
        ui.label(tr_format!(
            "Fetching the manifest may use one request from your {source} quota.",
            "Получение манифеста может уменьшить остаток запросов в {source} на один."
        ));
        ui.horizontal(|ui| {
            let decline = ui
                .button(tr!("Cancel download", "Отменить загрузку"))
                .clicked();
            let accept = ui
                .button(tr_format!("Request from {source}", "Запросить у {source}"))
                .clicked();
            (decline, accept)
        })
        .inner
    });
    let accepted = response.inner.1;
    if accepted || response.inner.0 || response.should_close() {
        let mut state = progress.lock().unwrap();
        if let Some(prompt) = state.fallback.take() {
            let _ = prompt.answer.send(accepted);
        }
    }
}

async fn confirm_fallback(
    progress: &Shared,
    ctx: &egui::Context,
    source: &'static str,
    reason: String,
) -> Result<()> {
    let (answer, receiver) = tokio::sync::oneshot::channel();
    {
        let mut state = progress.lock().unwrap();
        if state.cancelled() {
            return Err(tr!("Download cancelled", "Загрузка отменена").into());
        }
        state.fallback = Some(Fallback {
            reason,
            source,
            answer,
        });
        state.message = tr!(
            "Waiting for confirmation…",
            "Ожидание подтверждения запроса к хабу…"
        )
        .into();
    }
    ctx.request_repaint();
    if receiver.await.unwrap_or(false) && !progress.lock().unwrap().cancelled() {
        Ok(())
    } else {
        Err(tr!(
            "Download cancelled. The second provider was skipped.",
            "Загрузка отменена. Запрос ко второму хабу не отправлен."
        )
        .into())
    }
}

#[derive(Default)]
struct HubKeys {
    primary: Option<crate::Manifest>,
    secondary: Option<crate::Manifest>,
}

fn read_key(manifest: &crate::Manifest, depot: u32) -> Option<[u8; 32]> {
    let mut key = [0; 32];
    hex::decode_to_slice(manifest.keys.get(&depot)?, &mut key).ok()?;
    Some(key)
}

fn fetch_keys(
    game: &Game,
    depot: u32,
    source: &str,
    progress: &Shared,
    ctx: &egui::Context,
) -> Result<crate::Manifest> {
    {
        let mut state = progress.lock().unwrap();
        if state.cancelled() {
            return Err(tr!("Download cancelled", "Загрузка отменена").into());
        }
        state.message = tr_format!(
            "{source} · Requesting keys for depot {depot}…",
            "{source} · Запрос ключей для depot {depot}…"
        );
    }
    ctx.request_repaint();
    let (manifest, _) = crate::hub::fetch(game.id, source)?;
    crate::validate_archive(&manifest.ids, game, true)?;
    Ok(manifest)
}

impl HubKeys {
    async fn key(
        &mut self,
        game: &Game,
        depot: u32,
        previous: Option<[u8; 32]>,
        progress: &Shared,
        ctx: &egui::Context,
    ) -> Result<[u8; 32]> {
        if self.primary.is_none() {
            self.primary = Some(fetch_keys(game, depot, &game.source, progress, ctx)?);
        }
        let first = self
            .primary
            .as_ref()
            .and_then(|manifest| read_key(manifest, depot));
        if let Some(key) = first
            && Some(key) != previous
        {
            return Ok(key);
        }
        let reason = if first.is_some() {
            tr_format!(
                "{} returned the same key for depot {depot}.",
                "{} вернул тот же ключ для depot {depot}.",
                game.source
            )
        } else {
            tr_format!(
                "{} returned no matching key for depot {depot}.",
                "{} не вернул подходящий ключ для depot {depot}.",
                game.source
            )
        };
        let (source, setting) = match game.source.as_str() {
            "Hubcap" => ("Ryuu", "YASMD_RYUU"),
            "Ryuu" => ("Hubcap", "YASMD_HUBCAP"),
            _ => return Err(reason.into()),
        };
        if self.secondary.is_none() {
            if settings::read(setting)?.is_empty() {
                return Err(tr_format!(
                    "{reason} Enter your {source} API key in Settings.",
                    "{reason} Укажите API-ключ {source} в настройках."
                )
                .into());
            }
            confirm_fallback(progress, ctx, source, reason).await?;
            self.secondary = Some(fetch_keys(game, depot, source, progress, ctx)?);
        }
        let key = self
            .secondary
            .as_ref()
            .and_then(|manifest| read_key(manifest, depot))
            .ok_or_else(|| {
                tr_format!(
                    "{source} returned no matching key for depot {depot}",
                    "{source} не вернул подходящий ключ для depot {depot}"
                )
            })?;
        if Some(key) == previous {
            return Err(tr_format!(
                "{source} also returned the same key for depot {depot}",
                "{source} тоже вернул прежний ключ для depot {depot}"
            )
            .into());
        }
        Ok(key)
    }
}

async fn download(
    game: &Game,
    dir: PathBuf,
    reuse_from: Option<&Path>,
    progress: &Shared,
    use_account: bool,
    ctx: &egui::Context,
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let mut depots = Vec::new();
    let mut missing = Vec::new();
    for (id, gid) in &game.depots {
        let saved = settings::read(&format!("depot/{}/{id}", game.id))?;
        let mut bytes = [0; 32];
        let key = if hex::decode_to_slice(&saved, &mut bytes).is_ok() {
            Some(bytes)
        } else {
            missing.push(*id);
            None
        };
        depots.push((*id, gid.parse::<std::num::NonZeroU64>()?.get(), key));
    }
    let from_hub = matches!(game.source.as_str(), "Hubcap" | "Ryuu");
    let mut fetched = HubKeys::default();
    if from_hub && !missing.is_empty() {
        for (id, _, key) in &mut depots {
            if key.is_none() {
                *key = Some(fetched.key(game, *id, None, progress, ctx).await?);
            }
        }
    }
    let session = Arc::new(if from_hub || missing.is_empty() {
        SteamSession::new()
    } else if use_account {
        login(progress, ctx).await.map_err(|e| e.to_string())?
    } else {
        return Err(tr_format!("Missing keys for depots {missing:?}. Reimport the manifest or enable Steam sign-in in Settings.", "Нет ключей depot {missing:?}. Импортируйте манифест заново или включите вход через Steam в настройках.").into());
    });
    for (id, _, key) in &mut depots {
        if key.is_none() {
            *key = Some(
                steam_branches::depot_key(session.clone(), game.id, *id)
                    .await
                    .map_err(|e| tr_format!("Depot key {id}: {e}", "Ключ depot {id}: {e}"))?,
            );
        }
    }
    let total = depots.len();
    let mut files = 0;
    let (stats, parallel) = {
        let status = progress.lock().unwrap();
        (status.transfer.clone(), status.parallel)
    };
    for (index, (id, gid, key)) in depots.into_iter().enumerate() {
        let label = format!("Depot {id} ({}/{total})", index + 1);
        {
            let mut status = progress.lock().unwrap();
            status.message = tr_format!(
                "{label} · Fetching manifest…",
                "{label} · Получение манифеста…"
            );
        }
        ctx.request_repaint();
        let shared = progress.clone();
        let repaint = ctx.clone();
        let mut active = key.ok_or(tr!("Missing depot key", "Нет ключа depot"))?;
        let mut save_key = from_hub && missing.contains(&id);
        let outcome = loop {
            let shared = shared.clone();
            let repaint = repaint.clone();
            let label = label.clone();
            let result = steam_downloader::download_depot_native(
                net::client().clone(),
                session.clone(),
                game.id,
                id,
                gid,
                active,
                dir.clone(),
                cancel.clone(),
                Arc::default(),
                move |update| {
                    let mut status = shared.lock().unwrap();
                    if !status.cancelled.load(Ordering::SeqCst) {
                        status.percent =
                            Some((index as f32 + update.percent as f32 / 100.) / total as f32);
                        status.message = tr_format!(
                            "{label} · Processed {:.1} / {:.1} MiB",
                            "{label} · Обработано {:.1} / {:.1} МиБ",
                            update.completed_bytes as f64 / 1048576.,
                            update.total_bytes as f64 / 1048576.,
                        );
                        repaint.request_repaint();
                    }
                },
                parallel,
                ResumeOptions {
                    transfer: stats.clone(),
                    reuse_from: reuse_from.map(Path::to_owned),
                    ..Default::default()
                },
            )
            .await;
            match result {
                Ok(outcome) => break outcome,
                Err(error)
                    if from_hub
                        && !save_key
                        && key_error(&error)
                        && !cancel.load(Ordering::SeqCst) =>
                {
                    active = fetched.key(game, id, Some(active), progress, ctx).await?;
                    save_key = true;
                }
                Err(error) => return Err(format!("Depot {id}: {error}").into()),
            }
        };
        if save_key {
            settings::save(&format!("depot/{}/{id}", game.id), &hex::encode(active))?;
        }
        smd_core::services::install_state::save(
            &dir,
            &smd_core::services::install_state::DepotInstall {
                depot_id: id.to_string(),
                manifest_id: gid.to_string(),
                files: outcome.manifest_files,
            },
        )?;
        files += outcome.files_written;
    }
    let dlcs = game
        .selected_dlc
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>();
    smd_core::services::install_state::save_dlc_choice(&dir, &dlcs)?;
    Ok(tr_format!(
        "Download complete · Depots: {total} · Files: {files} · Downloaded {:.1} MiB",
        "Загрузка завершена · Depot: {total} · Файлов: {files} · Из сети {:.1} МиБ",
        stats.snapshot().0 as f64 / 1048576.
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_one_hub_response_for_multiple_depots() {
        let game: Game = serde_json::from_value(serde_json::json!({
            "id":1, "name":"Test", "source":"Hubcap", "build":"","exe":"","imported":[],"depots":[]
        }))
        .unwrap();
        let mut manifest = crate::Manifest::default();
        manifest.keys.insert(10, "11".repeat(32));
        manifest.keys.insert(11, "22".repeat(32));
        let mut second = crate::Manifest::default();
        second.keys.insert(10, "33".repeat(32));
        second.keys.insert(12, "44".repeat(32));
        second.keys.insert(11, "22".repeat(32));
        let mut cached = HubKeys {
            primary: Some(manifest),
            secondary: Some(second),
        };
        let ctx = egui::Context::default();
        let progress = Shared::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            assert_eq!(
                cached.key(&game, 10, None, &progress, &ctx).await.unwrap(),
                [0x11; 32]
            );
            assert_eq!(
                cached.key(&game, 11, None, &progress, &ctx).await.unwrap(),
                [0x22; 32]
            );
            assert_eq!(
                cached
                    .key(&game, 10, Some([0x11; 32]), &progress, &ctx)
                    .await
                    .unwrap(),
                [0x33; 32]
            );
            assert_eq!(
                cached.key(&game, 12, None, &progress, &ctx).await.unwrap(),
                [0x44; 32]
            );
            assert!(cached.key(&game, 13, None, &progress, &ctx).await.is_err());
            assert!(
                cached
                    .key(&game, 11, Some([0x22; 32]), &progress, &ctx)
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    fn fallback_requires_explicit_confirmation() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            for decision in [Some(true), Some(false), None] {
                let progress = Shared::default();
                let ctx = egui::Context::default();
                let request = confirm_fallback(&progress, &ctx, "Ryuu", "Missing key".into());
                tokio::pin!(request);
                tokio::select! {
                    biased;
                    result = &mut request => panic!("unexpected response: {result:?}"),
                    _ = tokio::task::yield_now() => {}
                }
                let mut state = progress.lock().unwrap();
                let prompt = state.fallback.take().unwrap();
                if let Some(value) = decision {
                    prompt.answer.send(value).unwrap();
                } else {
                    state.cancel();
                    drop(prompt);
                }
                drop(state);
                assert_eq!(request.await.is_ok(), decision == Some(true));
            }
        });
    }

    #[test]
    fn only_decryption_errors_trigger_key_refresh() {
        assert!(key_error(
            "server failed: AES-256-CBC decrypt failed: invalid padding"
        ));
        assert!(key_error("filename not valid UTF-8: invalid byte"));
        assert!(!key_error("manifest CDN returned HTTP error: 403"));
        assert!(!key_error("chunk SHA mismatch"));
        assert!(!key_error("cancelled"));
    }
}
