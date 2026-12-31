use crate::{Result, theme};
use eframe::egui::{self, RichText};
use smd_core::services::{
    cdn_servers::{self, ServerChoice},
    steam_session::{SteamSession, discover_cdn_servers},
};
use std::sync::{Arc, mpsc};

#[derive(Clone, PartialEq)]
pub struct Options {
    region: u32,
    host: String,
    pub parallel: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            region: 0,
            host: String::new(),
            parallel: 0,
        }
    }
}

impl Options {
    pub fn load() -> Result<Self> {
        let region = crate::settings::read("YASMD_DOWNLOAD_REGION")?
            .parse()
            .unwrap_or(0);
        let host = crate::settings::read("YASMD_DOWNLOAD_HOST")?;
        let parallel = crate::settings::read("YASMD_DOWNLOAD_PARALLEL")?
            .parse()
            .ok()
            .filter(|n| matches!(n, 0 | 8 | 16 | 32 | 48 | 64))
            .unwrap_or(0);
        Ok(Self {
            region,
            host,
            parallel,
        })
    }

    pub fn choice(&self) -> ServerChoice {
        if self.host.is_empty() {
            ServerChoice::from_settings(self.region, "")
        } else {
            ServerChoice::SteamHost {
                region: self.region,
                host: self.host.clone(),
            }
        }
    }

    pub fn values(&self) -> [(&'static str, String); 3] {
        [
            ("YASMD_DOWNLOAD_REGION", self.region.to_string()),
            ("YASMD_DOWNLOAD_HOST", self.host.clone()),
            ("YASMD_DOWNLOAD_PARALLEL", self.parallel.to_string()),
        ]
    }
}

#[derive(Default)]
pub struct Servers {
    pending: Option<mpsc::Receiver<std::result::Result<Vec<String>, String>>>,
    hosts: Vec<String>,
    error: String,
}

impl Servers {
    fn refresh(&mut self, ctx: &egui::Context, region: u32) {
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        self.error.clear();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = tokio::runtime::Runtime::new()
                .map_err(|error| error.to_string())
                .and_then(|runtime| {
                    runtime.block_on(discover_cdn_servers(
                        Arc::new(SteamSession::new()),
                        (region != 0).then_some(region),
                        30,
                    ))
                })
                .map(|mut servers| {
                    servers.sort_by(|a, b| a.weighted_load.total_cmp(&b.weighted_load));
                    let mut hosts = Vec::new();
                    for server in servers {
                        if !hosts.contains(&server.host) {
                            hosts.push(server.host);
                        }
                    }
                    hosts
                });
            let _ = sender.send(result);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, options: &mut Options) {
        if let Some(pending) = &self.pending
            && let Ok(result) = pending.try_recv()
        {
            self.pending = None;
            match result {
                Ok(hosts) if !hosts.is_empty() => self.hosts = hosts,
                Ok(_) => {
                    self.error = tr!(
                        "Steam returned no servers for this region",
                        "Steam не вернул серверы для этого региона"
                    )
                    .into()
                }
                Err(error) => {
                    self.error = tr_format!(
                        "Could not fetch Steam servers. {error}",
                        "Не удалось получить список серверов Steam. {error}"
                    )
                }
            }
        }
        ui.label(
            RichText::new(tr!("Steam servers", "Серверы Steam"))
                .size(19.)
                .strong(),
        );
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Region", "Регион"));
            let previous = options.region;
            egui::ComboBox::from_id_salt("region")
                .selected_text(
                    cdn_servers::region_name(options.region)
                        .unwrap_or(tr!("Automatic", "Автоматически")),
                )
                .width(230.)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut options.region, 0, tr!("Automatic", "Автоматически"));
                    for &(id, label) in cdn_servers::REGIONS {
                        ui.selectable_value(&mut options.region, id, label);
                    }
                });
            if options.region != previous {
                options.host.clear();
                *self = Self::default();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Server", "Сервер"));
            let current = if options.host.is_empty() {
                tr!("Automatic", "Автоматически")
            } else {
                &options.host
            };
            egui::ComboBox::from_id_salt("host")
                .selected_text(current)
                .width(230.)
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut options.host,
                        String::new(),
                        tr!("Automatic", "Автоматически"),
                    );
                    for host in &self.hosts {
                        ui.selectable_value(&mut options.host, host.clone(), host);
                    }
                });
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new(tr!("Find servers", "Найти серверы")),
                )
                .clicked()
            {
                self.refresh(ui.ctx(), options.region);
            }
            if self.pending.is_some() {
                ui.spinner();
            }
        });
        if !self.error.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.error);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Concurrent requests", "Параллельные запросы"));
            ui.selectable_value(&mut options.parallel, 0, tr!("Auto", "Авто"))
                .on_hover_text(tr!("Starts with 16 requests. Compares speeds for similar chunks and adjusts the limit between 8 and 64.", "Начинает с 16 запросов. Сравнивает скорость на похожих блоках и подбирает лимит от 8 до 64."));
            for count in [8, 16, 32, 48, 64] {
                ui.selectable_value(&mut options.parallel, count, count.to_string());
            }
        });
        ui.label(RichText::new(tr!("Applies to new downloads. YASMD will try other Steam servers if the selected server is unavailable.", "Для новых загрузок. Если выбранный сервер недоступен, YASMD попробует другие серверы Steam.")).size(14.).color(theme::MUTED));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steam_host_is_preferred_only_when_advertised_for_the_game() {
        use smd_core::services::steam_session::CdnServer;
        let mut selected = Options::default();
        assert_eq!(selected.choice(), ServerChoice::Auto);
        selected.region = 5;
        assert_eq!(selected.choice(), ServerChoice::Region(5));
        selected.host = "second".into();
        let mut first = CdnServer::default();
        first.host = "first".into();
        let mut second = CdnServer::default();
        second.host = "second".into();
        second.allowed_app_ids = vec![1];
        let servers = vec![first, second];
        let (ordered, spread) = cdn_servers::order(servers.clone(), 1, &selected.choice());
        assert_eq!(ordered[0].host, "second");
        assert_eq!(spread, 1);
        let (ordered, _) = cdn_servers::order(servers, 2, &selected.choice());
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].host, "first");
    }
}
