use crate::{Game, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn steam_paths(app: &Value) -> Vec<String> {
    let Some(entries) = app["config"]["launch"].as_object() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for (number, entry) in entries {
        let os = entry["config"]["oslist"].as_str().unwrap_or_default();
        if !os.is_empty() && !os.split(',').any(|name| name.trim() == "windows") {
            continue;
        }
        if let Some(exe) = entry["executable"].as_str() {
            if is_exe(Path::new(exe)) {
                paths.push((number.parse::<u32>().unwrap_or(u32::MAX), exe.to_owned()));
            }
        }
    }
    paths.sort_by_key(|(index, _)| *index);
    paths.into_iter().map(|(_, path)| path).collect()
}

fn is_exe(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

pub fn resolve(root: &Path, path: &Path) -> Option<PathBuf> {
    let full = root.join(path).canonicalize().ok()?;
    if !full.is_file() || !is_exe(&full) {
        return None;
    }
    Some(full.strip_prefix(root).ok()?.to_owned())
}

fn helper(name: &str) -> bool {
    [
        "unitycrashhandler",
        "crashreport",
        "crashhandler",
        "unins",
        "vcredist",
        "dxsetup",
        "setup.exe",
        "install",
        "redist",
        "easyanticheat",
        "ue4prereq",
        "unitycrash",
        "steamwebhelper",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

pub fn candidates(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for item in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if !item.file_type().is_file() || !is_exe(item.path()) {
            continue;
        }
        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
        if helper(&name) {
            continue;
        }
        if let Some(path) = resolve(root, item.path()) {
            found.push(path);
        }
    }
    found.sort();
    found
}

fn detect(root: &Path, game: &Game) -> Option<PathBuf> {
    for path in std::iter::once(&game.exe).chain(&game.launch) {
        if let Some(exe) = resolve(root, Path::new(path)) {
            return Some(exe);
        }
    }
    let exes = candidates(root);
    if exes.len() == 1 {
        return exes.into_iter().next();
    }
    let mut unity = exes.iter().filter(|exe| {
        let Some(stem) = exe.file_stem() else {
            return false;
        };
        let mut data = stem.to_os_string();
        data.push("_Data");
        root.join(exe).with_file_name(data).is_dir()
    });
    let candidate = unity.next()?;
    if unity.next().is_none() {
        Some(candidate.clone())
    } else {
        None
    }
}

pub fn bind(game: &mut Game) -> bool {
    if !game.depots_complete() {
        return false;
    }
    let Ok(root) = game
        .checked_folder()
        .and_then(|path| Ok(path.canonicalize()?))
    else {
        return false;
    };
    let Some(exe) = detect(&root, game) else {
        return false;
    };
    let relative = exe.to_string_lossy();
    if relative == game.exe {
        return false;
    }
    game.exe = relative.into_owned();
    true
}

pub fn shortcuts(game: &Game) -> String {
    if !game.depots_complete() {
        return tr!(
            " · Finish downloading the game first",
            " · Сначала завершите загрузку игры"
        )
        .into();
    }
    let path = game
        .checked_folder()
        .ok()
        .and_then(|folder| folder.canonicalize().ok())
        .and_then(|root| resolve(&root, Path::new(&game.exe)).map(|relative| root.join(relative)));
    let Some(path) = path else {
        return tr!(
            " · Select an EXE in Launch settings to create shortcuts",
            " · Выберите EXE в настройках запуска для создания ярлыков"
        )
        .into();
    };
    let name = game.name.trim().chars().take(100).collect::<String>();
    let result = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| {
            runtime.block_on(smd_core::ops::shortcuts::create_shortcuts(
                path.to_string_lossy().into_owned(),
                name,
                None,
                true,
                true,
            ))
        });
    match result {
        Ok(status) if status.desktop && status.start_menu => tr!(
            " · Shortcuts created on the desktop and in the Start menu",
            " · Ярлыки созданы на рабочем столе и в меню «Пуск»"
        )
        .into(),
        Ok(status) => tr_format!(
            " · Shortcut creation failed · {}",
            " · Ошибка создания ярлыков · {}",
            status.errors.join(", ")
        ),
        Err(error) => tr_format!(
            " · Shortcut creation failed · {error}",
            " · Ошибка создания ярлыков · {error}"
        ),
    }
}

pub fn play(game: &mut Game, selected: &str) -> Result<()> {
    if !game.depots_complete() {
        return Err(tr!(
            "Finish downloading the game first",
            "Сначала завершите загрузку игры"
        )
        .into());
    }
    let root = game
        .checked_folder()?
        .canonicalize()
        .map_err(|_| tr!("Download the game first", "Сначала скачайте игру"))?;
    let relative = if selected.is_empty() {
        detect(&root, game)
    } else {
        resolve(&root, Path::new(selected))
    }
    .ok_or(tr!(
        "Select the game executable in Launch settings",
        "Выберите исполняемый файл игры в настройках запуска"
    ))?;
    game.exe = relative.to_string_lossy().into_owned();
    crate::save(game)?;
    smd_core::ops::launch::launch(&root.join(relative).to_string_lossy())?;
    Ok(())
}

fn game_process(root: &Path, image: &Path) -> bool {
    let Some(name) = image.file_name() else {
        return false;
    };
    if helper(&name.to_string_lossy().to_ascii_lowercase()) {
        return false;
    }
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    };
    Path::new(&normalize(image)).starts_with(Path::new(&normalize(root)))
}

fn running_games(roots: &[(u32, PathBuf)]) -> Option<std::collections::HashSet<u32>> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    };
    let mut running = std::collections::HashSet::new();
    if roots.is_empty() {
        return Some(running);
    }
    // Both Windows handles are owned by this scan and closed by OwnedHandle.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let snapshot = OwnedHandle::from_raw_handle(handle);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snapshot.as_raw_handle(), &mut entry) == 0 {
            return None;
        }
        let mut buffer = vec![0u16; 32768];
        loop {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
            if !process.is_null() {
                let process = OwnedHandle::from_raw_handle(process);
                let mut len = buffer.len() as u32;
                if QueryFullProcessImageNameW(
                    process.as_raw_handle(),
                    0,
                    buffer.as_mut_ptr(),
                    &mut len,
                ) != 0
                {
                    let image = PathBuf::from(String::from_utf16_lossy(&buffer[..len as usize]));
                    for (id, root) in roots {
                        if game_process(root, &image) {
                            running.insert(*id);
                        }
                    }
                }
            }
            if Process32NextW(snapshot.as_raw_handle(), &mut entry) == 0 {
                break;
            }
        }
    }
    Some(running)
}

#[derive(Default)]
pub struct Activity {
    running: std::collections::HashSet<u32>,
    starting: Option<(u32, std::time::Instant)>,
    pending: Option<std::sync::mpsc::Receiver<Option<std::collections::HashSet<u32>>>>,
    next: Option<std::time::Instant>,
}

impl Activity {
    pub fn starting(&self, id: u32) -> bool {
        self.starting.is_some_and(|(active, _)| active == id)
    }

    pub fn running(&self, id: u32) -> bool {
        self.running.contains(&id)
    }

    pub fn begin(&mut self, id: u32) {
        self.starting = Some((id, std::time::Instant::now()));
        self.next = None;
    }

    pub fn failed(&mut self) {
        self.starting = None;
    }

    pub fn poll(&mut self, ctx: &eframe::egui::Context, games: &[Game]) {
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.pending = None;
                    if let Some(running) = result {
                        self.running = running;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        let now = Instant::now();
        if let Some((id, start)) = self.starting {
            let elapsed = now.duration_since(start);
            if (self.running(id) && elapsed >= Duration::from_millis(350))
                || elapsed >= Duration::from_secs(5)
            {
                self.starting = None;
            }
        }
        let interval = if self.starting.is_some() {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(1)
        };
        ctx.request_repaint_after(interval);
        if self.pending.is_some() || self.next.is_some_and(|next| next > now) {
            return;
        }
        self.next = Some(now + interval);
        let roots = games
            .iter()
            .filter(|game| !game.exe.is_empty())
            .filter_map(|game| Some((game.id, game.folder().canonicalize().ok()?)))
            .collect::<Vec<_>>();
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(running_games(&roots));
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_current_process_in_windows_snapshot() {
        let exe = std::env::current_exe().unwrap();
        let folder = exe.parent().unwrap().to_owned();
        let active = running_games(&[(42, folder)]).unwrap();
        assert!(active.contains(&42));
    }

    #[test]
    fn identifies_game_processes_by_install_directory() {
        let root = Path::new(r"\\?\D:\Games\123");
        assert!(game_process(root, Path::new(r"d:\games\123\bin\Game.exe")));
        assert!(!game_process(root, Path::new(r"D:\games\1234\Game.exe")));
        assert!(!game_process(
            root,
            Path::new(r"D:\games\123\UnityCrashHandler64.exe")
        ));
        assert!(!game_process(root, Path::new(r"C:\other\Game.exe")));
    }

    #[test]
    fn selects_game_and_respects_manual_choice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for file in ["RACCOIN.exe", "UnityCrashHandler64.exe"] {
            std::fs::write(root.join(file), []).unwrap();
        }
        let mut game: Game = serde_json::from_value(serde_json::json!({"id":1,"name":"","source":"","build":"","exe":"","depots":[],"imported":[]})).unwrap();
        assert_eq!(detect(&root, &game).unwrap(), Path::new("RACCOIN.exe"));
        std::fs::write(root.join("other.exe"), []).unwrap();
        assert!(detect(&root, &game).is_none());
        game.launch = steam_paths(
            &serde_json::json!({"config":{"launch":{"0":{"executable":"other.exe","config":{"oslist":"linux"}},"1":{"executable":"RACCOIN.exe"}}}}),
        );
        assert_eq!(detect(&root, &game).unwrap(), Path::new("RACCOIN.exe"));
        game.exe = "other.exe".into();
        assert_eq!(detect(&root, &game).unwrap(), Path::new("other.exe"));
    }
}
