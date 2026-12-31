use crate::{Game, Result, download, refresh, settings};
use eframe::egui;
use smd_core::services::{emulator, install_state};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant, SystemTime},
};

fn current(game: &Game, root: &Path) -> bool {
    let records = install_state::installed(root);
    matches_install(game, &records)
}

fn matches_install(game: &Game, records: &[install_state::DepotInstall]) -> bool {
    !game.depots.is_empty()
        && game.depots.iter().all(|(id, gid)| {
            records
                .iter()
                .any(|record| record.depot_id == id.to_string() && record.manifest_id == *gid)
        })
}

fn missing_keys(game: &Game) -> Result<Vec<u32>> {
    let mut missing = Vec::new();
    for (id, _) in &game.depots {
        let saved = settings::read(&format!("depot/{}/{id}", game.id))?;
        if saved.len() != 64 || !saved.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            missing.push(*id);
        }
    }
    Ok(missing)
}

const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

pub struct Available {
    pub build: String,
    pub missing: Vec<u32>,
}

#[derive(Default)]
pub struct Watcher {
    available: BTreeMap<u32, Available>,
    manual: Option<(
        u32,
        mpsc::Receiver<std::result::Result<Option<Available>, String>>,
    )>,
    next_check: Option<Instant>,
    pending: Option<mpsc::Receiver<(u32, Option<Available>)>>,
}

impl Watcher {
    pub fn available(&self, id: u32) -> Option<&Available> {
        self.available.get(&id)
    }

    pub fn refresh(&mut self, id: u32) {
        self.available.remove(&id);
        if self.checking(id) {
            self.manual = None;
        }
        self.next_check = None;
        self.pending = None;
    }

    pub fn checking(&self, id: u32) -> bool {
        self.manual
            .as_ref()
            .is_some_and(|(active, _)| *active == id)
    }

    pub fn check_now(&mut self, ctx: &egui::Context, game: &Game) {
        let (sender, receiver) = mpsc::channel();
        self.manual = Some((game.id, receiver));
        self.pending = None;
        let mut game = game.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(check(&mut game).map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
    }

    pub fn poll(
        &mut self,
        ctx: &egui::Context,
        games: &[Game],
        selected: u32,
        message: &mut String,
    ) {
        if let Some((id, receiver)) = &self.manual {
            let id = *id;
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(tr!("Check interrupted", "Проверка прервана").into())
                }
            };
            self.manual = None;
            let status = match result {
                Ok(Some(update)) => {
                    let text = tr_format!(
                        "Update available · Build {}",
                        "Доступно обновление · Сборка {}",
                        update.build
                    );
                    self.available.insert(id, update);
                    text
                }
                Ok(None) => {
                    self.available.remove(&id);
                    tr!("Latest version installed", "Установлена последняя версия").into()
                }
                Err(error) => error,
            };
            if selected == id {
                *message = status;
            }
        }
        if let Some(receiver) = &self.pending {
            while let Ok((id, update)) = receiver.try_recv() {
                if let Some(update) = update {
                    self.available.insert(id, update);
                } else {
                    self.available.remove(&id);
                }
            }
        }
        let now = Instant::now();
        if let Some(next) = self.next_check
            && next > now
        {
            ctx.request_repaint_after(next - now);
            return;
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        ctx.request_repaint_after(CHECK_INTERVAL);
        let mut installed = games
            .iter()
            .filter(|game| !game.exe.is_empty() && game.folder().is_dir())
            .cloned()
            .collect::<Vec<_>>();
        if installed.is_empty() {
            return;
        }
        installed.sort_by_key(|game| game.id != selected);
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for mut game in installed {
                if !game.depots_complete() {
                    continue;
                }
                if let Ok(update) = check(&mut game) {
                    if sender.send((game.id, update)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
        });
    }
}

fn check(game: &mut Game) -> Result<Option<Available>> {
    let root = game.folder();
    let installed = install_state::installed(&root);
    let previous = game.depots.clone();
    refresh(game)?;
    if (installed.is_empty() && previous == game.depots) || matches_install(game, &installed) {
        return Ok(None);
    }
    Ok(Some(Available {
        build: game.build.clone(),
        missing: missing_keys(game)?,
    }))
}

type FileState = BTreeMap<PathBuf, (u64, SystemTime)>;

fn snapshot(root: &Path, stage: Option<&Path>, progress: &download::Shared) -> Result<FileState> {
    let mut files = FileState::new();
    for entry in walkdir::WalkDir::new(root).follow_links(false).min_depth(1) {
        if progress.lock().unwrap().cancelled() {
            return Err(tr!("Update cancelled", "Обновление отменено").into());
        }
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?;
        if entry.file_type().is_dir() {
            continue;
        } else if entry.file_type().is_file() {
            let metadata = entry.metadata()?;
            files.insert(relative.to_owned(), (metadata.len(), metadata.modified()?));
            if let Some(stage) = stage
                && relative.parent() == Some(Path::new(""))
                && entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".smd-depot-")
            {
                fs::copy(path, stage.join(relative))?;
            }
        } else {
            return Err(tr_format!(
                "Link detected in the game folder · {}",
                "Обнаружена ссылка в папке игры · {}",
                path.display()
            )
            .into());
        }
    }
    Ok(files)
}

fn preserve_patches(root: &Path, stage: &Path) -> Result<()> {
    for file in emulator::scan_game_dir(root) {
        if !file.is_patched || file.loader.is_some() {
            continue;
        }
        let path = Path::new(&file.path);
        let relative = path.strip_prefix(root)?;
        let updated = stage.join(relative);
        if !updated.try_exists()? {
            continue;
        }
        let mut backup = path.as_os_str().to_owned();
        backup.push(".steam.bak");
        if fs::read(&updated)? != fs::read(path)? {
            if fs::read(&updated)? != fs::read(&backup)? {
                return Err(tr_format!(
                    "Library {} has changed. Revert the patch before updating.",
                    "Изменилась библиотека {}. Откатите патч перед обновлением.",
                    relative.display()
                )
                .into());
            }
            fs::remove_file(updated)?;
        }
    }
    Ok(())
}

fn commit(
    root: &Path,
    stage: &Path,
    removed: &[PathBuf],
    finish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let previous = stage.with_extension("previous");
    fs::create_dir(&previous)?;
    let mut changes = Vec::new();
    let result = (|| -> Result<()> {
        let mut files = Vec::new();
        for entry in walkdir::WalkDir::new(stage).follow_links(false) {
            let entry = entry?;
            if entry.file_type().is_file() {
                files.push(entry.path().strip_prefix(stage)?.to_owned());
            }
        }
        let mut seen = HashSet::new();
        for relative in removed.iter().chain(&files) {
            if !seen.insert(install_state::normalize(&relative.to_string_lossy()).to_lowercase()) {
                continue;
            }
            let destination = root.join(relative);
            let backup = previous.join(relative);
            let incoming = stage.join(relative);
            let exists = destination.try_exists()?;
            if exists {
                if !destination.is_file() || destination.is_symlink() {
                    return Err(tr_format!(
                        "Invalid path · {}",
                        "Недопустимый путь · {}",
                        destination.display()
                    )
                    .into());
                }
                fs::create_dir_all(
                    backup
                        .parent()
                        .ok_or(tr!("Backup folder missing", "Нет папки резервной копии"))?,
                )?;
                fs::rename(&destination, &backup)?;
            }
            changes.push((relative.clone(), exists));
            if incoming.is_file() {
                fs::create_dir_all(
                    destination
                        .parent()
                        .ok_or(tr!("Game folder missing", "Нет папки игры"))?,
                )?;
                fs::rename(incoming, destination)?;
            }
        }
        finish()
    })();
    if let Err(error) = result {
        for (relative, exists) in changes.into_iter().rev() {
            let path = root.join(&relative);
            let rollback = (|| -> Result<()> {
                if path.try_exists()? {
                    fs::remove_file(&path)?;
                }
                if exists {
                    fs::rename(previous.join(relative), path)?;
                }
                Ok(())
            })();
            if let Err(rollback) = rollback {
                return Err(tr_format!(
                    "{error} · Rollback failed: {rollback} · Backup: {}",
                    "{error} · Ошибка отката: {rollback} · Копия: {}",
                    previous.display()
                )
                .into());
            }
        }
        let _ = fs::remove_dir_all(&previous);
        return Err(error);
    }
    if fs::remove_dir_all(&previous).is_err() {
        return Err(tr_format!(
            "Update installed. Backup retained at {}",
            "Обновление установлено. Осталась резервная копия {}",
            previous.display()
        )
        .into());
    }
    Ok(())
}

pub fn run(
    game: &mut Game,
    progress: download::Shared,
    use_account: bool,
    ctx: egui::Context,
) -> Result<String> {
    refresh(game)?;
    let root = game.checked_folder()?;
    if current(game, &root)
        && !game.exe.is_empty()
        && root
            .canonicalize()
            .ok()
            .and_then(|path| crate::launch::resolve(&path, Path::new(&game.exe)))
            .is_some()
    {
        return Ok(tr_format!(
            "Latest version installed · Build {}",
            "Установлена последняя версия · Сборка {}",
            game.build
        ));
    }
    if !root.try_exists()? {
        fs::create_dir_all(&root)?;
        let message = download::run(game, root.canonicalize()?, None, progress, use_account, ctx)?;
        crate::launch::bind(game);
        crate::save(game)?;
        return Ok(message);
    }
    let root = root.canonicalize()?;
    let mut changed = game.clone();
    let records = install_state::installed(&root);
    if !game.exe.is_empty() && crate::launch::resolve(&root, Path::new(&game.exe)).is_some() {
        changed.depots.retain(|(id, gid)| {
            !records
                .iter()
                .any(|record| record.depot_id == id.to_string() && record.manifest_id == *gid)
        });
    }
    staged(game, &root, progress, ctx, |_, stage, progress, ctx| {
        let message = download::run(
            &changed,
            stage.to_owned(),
            Some(&root),
            progress,
            use_account,
            ctx,
        )?;
        Ok((message, Vec::new()))
    })
}

fn staged(
    game: &mut Game,
    root: &Path,
    progress: download::Shared,
    ctx: egui::Context,
    transfer: impl FnOnce(
        &mut Game,
        &Path,
        download::Shared,
        egui::Context,
    ) -> Result<(String, Vec<PathBuf>)>,
) -> Result<String> {
    let stage = tempfile::Builder::new()
        .prefix(".yasmd-update-")
        .tempdir_in(
            root.parent()
                .ok_or(tr!("Games folder missing", "Нет папки игр"))?,
        )?;
    progress.lock().unwrap().message = tr!(
        "Checking installed files…",
        "Проверка установленных файлов…"
    )
    .into();
    ctx.request_repaint();
    let original = snapshot(root, Some(stage.path()), &progress)?;
    let (message, removed) = transfer(game, stage.path(), progress.clone(), ctx.clone())?;
    progress.lock().unwrap().message = tr!(
        "Verifying and applying changes on disk…",
        "Проверка и применение изменений на диске…"
    )
    .into();
    ctx.request_repaint();
    preserve_patches(root, stage.path())?;
    if snapshot(root, None, &progress)? != original {
        return Err(tr!(
            "Game files changed during the update. Close the game and retry.",
            "Файлы игры изменились во время обновления. Закройте игру и повторите."
        )
        .into());
    }
    if progress.lock().unwrap().cancelled() {
        return Err(tr!("Update cancelled", "Обновление отменено").into());
    }
    commit(root, stage.path(), &removed, || {
        crate::launch::bind(game);
        crate::save(game)?;
        Ok(())
    })?;
    Ok(message)
}

fn remove_depots(stage: &Path, removed: &[u32]) -> Result<Vec<PathBuf>> {
    let mut delete = Vec::new();
    let records = install_state::installed(stage);
    for id in removed {
        let id = id.to_string();
        let record = records
            .iter()
            .find(|record| record.depot_id == id)
            .ok_or(tr!("Missing DLC file list", "Нет списка файлов дополнения"))?;
        let shared = install_state::files_of_other_depots(stage, &id);
        let files = install_state::keep_shared(record.files.clone(), &shared);
        for file in files {
            let path = Path::new(&file);
            if !path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
            {
                return Err(tr!(
                    "Invalid path in DLC file list",
                    "Недопустимый путь в списке файлов DLC"
                )
                .into());
            }
            delete.push(path.to_owned());
        }
        let metadata = install_state::record_path(stage, &id);
        fs::remove_file(&metadata)?;
        delete.push(metadata.strip_prefix(stage)?.to_owned());
    }
    Ok(delete)
}

fn verify_shared_files(root: &Path, stage: &Path, added: &[(u32, String)]) -> Result<()> {
    let records = install_state::installed(stage);
    let retained = records
        .iter()
        .filter(|record| {
            !added
                .iter()
                .any(|(id, _)| record.depot_id == id.to_string())
        })
        .flat_map(|record| record.files.iter().cloned())
        .collect::<Vec<_>>();
    let shared = install_state::lower_set(&retained);
    for (id, _) in added {
        let record = install_state::load(stage, &id.to_string()).ok_or(tr!(
            "Missing DLC installation record",
            "Нет записи об установке DLC"
        ))?;
        for file in record.files {
            if !shared.contains(&install_state::normalize(&file).to_lowercase()) {
                continue;
            }
            let relative = Path::new(&file);
            if !relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
            {
                return Err(tr!(
                    "Invalid path in DLC file list",
                    "Недопустимый путь в списке файлов DLC"
                )
                .into());
            }
            if !stage.join(relative).try_exists()? {
                continue;
            }
            let mut original = fs::File::open(root.join(relative))?;
            let mut updated = fs::File::open(stage.join(relative))?;
            if !same_content(&mut original, &mut updated)? {
                return Err(tr_format!(
                    "Shared file {} differs. Update the game first.",
                    "Общий файл {} отличается. Сначала обновите игру.",
                    relative.display()
                )
                .into());
            }
        }
    }
    Ok(())
}

fn same_content(left: &mut fs::File, right: &mut fs::File) -> Result<bool> {
    use std::io::Read;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let mut a = [0; 65536];
    let mut b = [0; 65536];
    loop {
        let len = left.read(&mut a)?;
        if len == 0 {
            return Ok(true);
        }
        right.read_exact(&mut b[..len])?;
        if a[..len] != b[..len] {
            return Ok(false);
        }
    }
}

pub fn base_installed(
    game: &Game,
    app: &serde_json::Value,
    records: &[install_state::DepotInstall],
) -> bool {
    let mut base = game
        .depots
        .iter()
        .filter(|(id, _)| {
            let info = &app["depots"][id.to_string()];
            crate::add::dlc_id(info).is_none() || crate::add::windows_manifest(info).is_none()
        })
        .peekable();
    base.peek().is_some()
        && base.all(|(id, _)| {
            records
                .iter()
                .any(|record| record.depot_id == id.to_string())
        })
}

pub fn change_dlc(
    game: &mut Game,
    chosen: Vec<u32>,
    progress: download::Shared,
    use_account: bool,
    ctx: egui::Context,
) -> Result<String> {
    let dir = game.checked_folder()?;
    let root = dir.canonicalize()?;
    let records = install_state::installed(&root);
    let app = crate::app_info(game.id)?;
    let depots = app["depots"]
        .as_object()
        .ok_or(tr!("No depot data", "Нет данных depot"))?;
    let mut owners = BTreeMap::new();
    let mut available = HashSet::new();
    for (key, info) in depots {
        let Ok(id) = key.parse::<u32>() else { continue };
        let Some(gid) = crate::add::windows_manifest(info) else {
            continue;
        };
        if let Some(dlc) = crate::add::dlc_id(info) {
            owners.insert(id, (dlc, gid.to_string()));
            available.insert(dlc);
        }
    }
    let listed = crate::add::listed_only(&app);
    if chosen
        .iter()
        .any(|id| !available.contains(id) && !listed.contains(id))
    {
        return Err(tr!(
            "The DLC list has changed. Open it again.",
            "Список дополнений изменился. Откройте его заново."
        )
        .into());
    }
    let (selected, chosen): (Vec<_>, Vec<_>) =
        chosen.into_iter().partition(|id| listed.contains(id));
    let installed = records
        .iter()
        .filter_map(|record| record.depot_id.parse::<u32>().ok())
        .collect::<HashSet<_>>();
    if !base_installed(game, &app, &records) {
        return Err(tr!(
            "Missing installation records for the base game",
            "Не найдены записи об установке основной игры"
        )
        .into());
    }
    let removed = owners
        .iter()
        .filter(|(id, (dlc, _))| installed.contains(id) && !chosen.contains(dlc))
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    let added = owners
        .iter()
        .filter(|(id, (dlc, _))| !installed.contains(id) && chosen.contains(dlc))
        .map(|(id, (_, gid))| (*id, gid.clone()))
        .collect::<Vec<_>>();
    if removed.is_empty() && added.is_empty() {
        if game.listed_dlc != selected {
            game.listed_dlc = selected;
            crate::save(game)?;
            return Ok(tr!("DLC list saved", "Список дополнений сохранён").into());
        }
        return Ok(tr!("DLC selection unchanged", "Состав дополнений не изменился").into());
    }
    game.listed_dlc = selected;
    let mut transfer = game.clone();
    transfer.depots = added.clone();
    transfer.selected_dlc = chosen.clone();
    game.excluded_dlc.retain(|id| !available.contains(id));
    game.excluded_dlc
        .extend(available.iter().filter(|id| !chosen.contains(id)));
    game.excluded_dlc.sort_unstable();
    game.selected_dlc = chosen;
    game.related_apps.retain(|id| !available.contains(id));
    game.related_apps.extend(&game.selected_dlc);
    game.related_apps.sort_unstable();
    game.related_apps.dedup();
    game.depots.retain(|(id, _)| !owners.contains_key(id));
    for (id, (dlc, gid)) in &owners {
        if game.selected_dlc.contains(dlc) {
            let manifest = records
                .iter()
                .find(|record| record.depot_id == id.to_string())
                .map(|record| record.manifest_id.clone())
                .unwrap_or_else(|| gid.clone());
            game.depots.push((*id, manifest));
        }
    }
    game.depots.sort_by_key(|(id, _)| *id);
    staged(game, &root, progress, ctx, |game, stage, progress, ctx| {
        let mut delete = remove_depots(stage, &removed)?;
        if !added.is_empty() {
            download::run(
                &transfer,
                stage.to_owned(),
                Some(&root),
                progress,
                use_account,
                ctx,
            )?;
            verify_shared_files(&root, stage, &added)?;
        } else {
            let dlcs = game
                .selected_dlc
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>();
            install_state::save_dlc_choice(stage, &dlcs)?;
        }
        let kept = install_state::installed(stage)
            .into_iter()
            .flat_map(|record| record.files)
            .collect::<Vec<_>>();
        let kept = install_state::lower_set(&kept);
        delete.retain(|path| {
            !kept.contains(&install_state::normalize(&path.to_string_lossy()).to_lowercase())
        });
        if delete
            .iter()
            .any(|path| path.to_string_lossy().eq_ignore_ascii_case(&game.exe))
        {
            return Err(tr!(
                "DLC contains the game executable",
                "Дополнение содержит файл запуска игры"
            )
            .into());
        }
        Ok((
            tr_format!(
                "DLC updated · Depots added: {} · Removed: {}",
                "Дополнения обновлены · Добавлено депо: {} · Удалено: {}",
                added.len(),
                removed.len()
            ),
            delete,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replaces_only_staged_files_and_rolls_back_on_error() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        fs::write(root.path().join("unchanged"), b"keep").unwrap();
        fs::write(root.path().join("modified"), b"old").unwrap();
        fs::write(root.path().join("removed"), b"old dlc").unwrap();
        fs::write(stage.path().join("modified"), b"new").unwrap();
        fs::write(stage.path().join("added"), b"new dlc").unwrap();
        let deleted = [PathBuf::from("removed")];
        let result = commit(root.path(), stage.path(), &deleted, || {
            Err("metadata failure".into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(root.path().join("modified")).unwrap(), b"old");
        assert_eq!(fs::read(root.path().join("removed")).unwrap(), b"old dlc");
        assert!(!root.path().join("added").exists());
        fs::write(stage.path().join("modified"), b"new").unwrap();
        commit(root.path(), stage.path(), &deleted, || Ok(())).unwrap();
        assert_eq!(fs::read(root.path().join("unchanged")).unwrap(), b"keep");
        assert_eq!(fs::read(root.path().join("modified")).unwrap(), b"new");
        assert!(!root.path().join("removed").exists());
    }

    #[test]
    fn rejects_changed_shared_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let name = "shared.bin";
        fs::write(root.path().join(name), b"base").unwrap();
        fs::write(stage.path().join(name), b"base").unwrap();
        for id in ["1", "2"] {
            install_state::save(
                stage.path(),
                &install_state::DepotInstall {
                    depot_id: id.into(),
                    manifest_id: "1".into(),
                    files: vec![name.into()],
                },
            )
            .unwrap();
        }
        let added = [(2, "1".into())];
        verify_shared_files(root.path(), stage.path(), &added).unwrap();
        fs::write(stage.path().join(name), b"diff").unwrap();
        assert!(verify_shared_files(root.path(), stage.path(), &added).is_err());
    }

    #[test]
    fn removes_only_exclusive_dlc_files() {
        let stage = tempfile::tempdir().unwrap();
        let dir = stage.path();
        for path in ["base.bin", "shared.bin", "dlc.bin", "save.dat"] {
            fs::write(dir.join(path), b"data").unwrap();
        }
        for (id, files) in [
            (1, vec!["base.bin", "shared.bin"]),
            (2, vec!["SHARED.BIN", "dlc.bin"]),
        ] {
            install_state::save(
                dir,
                &install_state::DepotInstall {
                    depot_id: id.to_string(),
                    manifest_id: "1".into(),
                    files: files.into_iter().map(str::to_owned).collect(),
                },
            )
            .unwrap();
        }
        let delete = remove_depots(dir, &[2]).unwrap();
        assert!(delete.contains(&PathBuf::from("dlc.bin")));
        assert!(!delete.contains(&PathBuf::from("SHARED.BIN")));
        assert!(dir.join("dlc.bin").exists());
        assert!(dir.join("shared.bin").exists());
        assert!(dir.join("base.bin").exists());
        assert!(dir.join("save.dat").exists());
        assert!(install_state::load(dir, "2").is_none());
        assert!(install_state::load(dir, "1").is_some());
    }

    #[test]
    fn detects_changed_manifest_and_new_depot() {
        let mut game: Game = serde_json::from_value(serde_json::json!({
            "id": 1, "name": "Test", "source": "", "build": "1", "exe": "test.exe",
            "depots": [[2, "10"]], "imported": []
        }))
        .unwrap();
        let records = [install_state::DepotInstall {
            depot_id: "2".into(),
            manifest_id: "10".into(),
            files: Vec::new(),
        }];
        assert!(matches_install(&game, &records));
        game.depots[0].1 = "11".into();
        assert!(!matches_install(&game, &records));
        game.depots[0].1 = "10".into();
        game.depots.push((3, "12".into()));
        assert!(!matches_install(&game, &records));
    }

    #[test]
    fn cancelled_update_keeps_original_files() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let path = root.path().join("save.dat");
        fs::write(&path, b"save").unwrap();
        let progress = download::Shared::default();
        let before = snapshot(root.path(), Some(stage.path()), &progress).unwrap();
        assert!(!stage.path().join("save.dat").exists());
        fs::write(stage.path().join("save.dat"), b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"save");
        fs::write(&path, b"new save").unwrap();
        assert_ne!(before, snapshot(root.path(), None, &progress).unwrap());
        progress.lock().unwrap().cancel();
        assert!(snapshot(root.path(), None, &progress).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new save");
    }

    #[test]
    fn patched_library_survives_unchanged_original() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let name = "steam_api64.dll";
        fs::write(root.path().join(name), b"patched").unwrap();
        fs::write(root.path().join("steam_api64.dll.steam.bak"), b"original").unwrap();
        fs::write(stage.path().join(name), b"original").unwrap();
        preserve_patches(root.path(), stage.path()).unwrap();
        assert!(!stage.path().join(name).exists());
        fs::write(stage.path().join(name), b"new").unwrap();
        assert!(preserve_patches(root.path(), stage.path()).is_err());
        assert_eq!(fs::read(root.path().join(name)).unwrap(), b"patched");
    }
}
