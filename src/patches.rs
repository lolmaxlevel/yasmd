pub(crate) mod options;

use crate::{BLUE, Game, Result};
use eframe::egui;
use smd_core::{
    ops::emulator as ops,
    services::{
        AppState,
        emulator::{self, EmuSettings, Platform, ReleaseInfo, ReplaceResult, ScannedFile, Variant},
        events::{EMU_DOWNLOAD_PROGRESS, EventSink},
        steamless,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Files,
    Settings,
    Data,
    Controller,
    Dlc,
    Network,
    Tools,
    Restore,
}

enum Command {
    Check,
    Apply {
        variant: Variant,
        local: bool,
        config: EmuSettings,
        preserve_existing: bool,
    },
    Save(EmuSettings),
    Data(Option<String>),
    Controller(Option<String>),
    Revert(Vec<String>),
    ScanDlc,
    MergeDlc(ops::DlcMergePlan),
    Shortcuts(bool),
    Lobby,
    SaveAddresses(String),
    SaveNetwork(EmuSettings),
    ColdClient(String, EmuSettings),
    RestoreExe(String),
    UnpackSteamless(PathBuf),
}

enum Event {
    Progress(String),
    Release(ReleaseInfo),
    Plan(Option<ops::DlcMergePlan>),
    Finished(std::result::Result<String, String>),
}

struct Progress {
    sender: mpsc::Sender<Event>,
    ctx: egui::Context,
}

impl EventSink for Progress {
    fn emit(&self, channel: &str, data: serde_json::Value) {
        if channel == EMU_DOWNLOAD_PROGRESS {
            let size = |name| data[name].as_u64().unwrap_or_default() as f64 / 1048576.;
            let message = tr_format!(
                "Downloading gbe_fork · {:.1} / {:.1} MiB",
                "Загрузка gbe_fork · {:.1} / {:.1} МиБ",
                size("downloaded"),
                size("total")
            );
            let _ = self.sender.send(Event::Progress(message));
            self.ctx.request_repaint();
        }
    }
}

struct Job {
    root: PathBuf,
    auto_data: bool,
    auto_controller: bool,
    id: String,
    related: Vec<String>,
    targets: Vec<ScannedFile>,
    command: Command,
}

fn results(items: Vec<ReplaceResult>) -> String {
    items
        .into_iter()
        .map(|item| {
            let name = Path::new(&item.path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let status = if item.success {
                tr!("Done", "Готово")
            } else {
                item.error.as_deref().unwrap_or(tr!("Error", "Ошибка"))
            };
            let shortcut = match item.shortcut.as_deref() {
                Some("steam_running") => tr!(
                    " · Close Steam to update the shortcut",
                    " · Закройте Steam для обновления ярлыка"
                ),
                Some("failed") => tr!(" · Shortcut update failed", " · Ошибка обновления ярлыка"),
                Some("updated") => tr!(" · Shortcut updated", " · Ярлык обновлён"),
                _ => "",
            };
            format!("{name} · {status}{shortcut}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Job {
    async fn run(self, progress: Progress) -> std::result::Result<String, String> {
        let state = AppState::new();
        let data = Path::new("engine");
        let paths = self
            .targets
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        let root = self.root.to_string_lossy().into_owned();
        let cold = match &self.command {
            Command::ColdClient(path, _) => Some(path.clone()),
            _ => None,
        };
        match self.command {
            Command::Check => {
                let info = emulator::fetch_release_info(&state.http_client, data).await?;
                let _ = progress.sender.send(Event::Release(info));
                Ok(String::new())
            }
            Command::ColdClient(..) | Command::Apply { .. } => {
                let (variant, local, config, preserve_existing) = match self.command {
                    Command::Apply {
                        variant,
                        local,
                        config,
                        preserve_existing,
                    } => (variant, local, config, preserve_existing),
                    Command::ColdClient(_, config) => (Variant::Experimental, false, config, true),
                    _ => unreachable!(),
                };
                let language = config.language.clone();
                let sink: smd_core::services::events::Sink = Arc::new(progress);
                let result = ops::apply_replacement(
                    &sink,
                    &state,
                    data,
                    self.targets
                        .into_iter()
                        .filter(|file| file.loader.is_none())
                        .collect(),
                    variant,
                    self.id.clone(),
                    self.related,
                    Some(config),
                    preserve_existing,
                    true,
                    local,
                    cold,
                )
                .await?;
                let done = result
                    .iter()
                    .filter(|item| item.success)
                    .map(|item| item.path.clone())
                    .collect::<Vec<_>>();
                let mut message = results(result);
                if done.is_empty() {
                    return Ok(message);
                }
                let mut tasks = Vec::new();
                if self.auto_data {
                    tasks.push((tr!("Game data", "Данные игры"), Command::Data(language)));
                }
                if self.auto_controller {
                    tasks.push(("Steam Input", Command::Controller(None)));
                }
                for (label, command) in tasks {
                    let output =
                        run_extra(&state, data, done.clone(), self.id.clone(), command).await;
                    message.push_str(&format!(
                        "\n{label} · {}",
                        output.unwrap_or_else(|error| error)
                    ));
                }
                Ok(message)
            }
            Command::Save(config) => {
                for path in paths {
                    ops::write_emu_settings(&path, &config)?;
                }
                Ok(tr!("Settings saved", "Настройки сохранены").into())
            }
            command @ (Command::Data(_) | Command::Controller(_)) => {
                run_extra(&state, data, paths, self.id, command).await
            }
            Command::ScanDlc => {
                if self.root.join("depots").is_symlink() {
                    return Err(tr!(
                        "The depots folder is a symbolic link",
                        "Папка depots является символической ссылкой"
                    )
                    .into());
                }
                let plan = ops::scan_for_dlc_merge(&state, root, Some(self.id)).await?;
                let message = if plan.is_some() {
                    tr!("Check the depot list", "Проверьте список депо")
                } else {
                    tr!(
                        "No separate depots to merge",
                        "Нет отдельных депо для объединения"
                    )
                };
                let _ = progress.sender.send(Event::Plan(plan));
                Ok(message.into())
            }
            Command::MergeDlc(plan) => {
                for dir in std::iter::once(&plan.main_depot_dir).chain(&plan.dlc_depot_dirs) {
                    let path = Path::new(dir);
                    if !path
                        .canonicalize()
                        .is_ok_and(|resolved| resolved.starts_with(&self.root))
                        || path.is_symlink()
                    {
                        return Err(tr_format!(
                            "Invalid depot path · {dir}",
                            "Недопустимый путь депо · {dir}"
                        ));
                    }
                }
                let count = ops::merge_dlc_depots(plan.main_depot_dir, plan.dlc_depot_dirs).await?;
                Ok(tr_format!(
                    "Files moved · {count}",
                    "Перемещено файлов · {count}"
                ))
            }
            Command::Shortcuts(back) => {
                let states = ops::coldclient_shortcut(root, back, false).await;
                Ok(states
                    .iter()
                    .map(|status| match status.as_str() {
                        "updated" => tr!("Shortcut updated", "Ярлык обновлён"),
                        "steam_running" => {
                            tr!("Close Steam and try again", "Закройте Steam и повторите")
                        }
                        "failed" => tr!("Failed to write shortcut", "Ошибка записи ярлыка"),
                        _ => tr!("Shortcut not found", "Ярлык не найден"),
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            Command::SaveAddresses(text) => {
                let rejected = smd_core::services::emu_extras::set_broadcasts(&paths, &[text])?;
                if !rejected.is_empty() {
                    return Err(tr_format!(
                        "Check the addresses · {}",
                        "Проверьте адреса · {}",
                        rejected.join(", ")
                    ));
                }
                Ok(tr!("Player addresses saved", "Адреса игроков сохранены").into())
            }
            Command::SaveNetwork(config) => {
                for path in paths {
                    save_network(&path, &config)?;
                }
                Ok(tr!(
                    "Network settings saved. Restart the game.",
                    "Сетевые настройки сохранены. Перезапустите игру."
                )
                .into())
            }
            Command::Lobby => {
                let target = self
                    .targets
                    .iter()
                    .find(|file| file.loader.is_none())
                    .ok_or(tr!("Choose a Steam API file", "Выберите файл Steam API"))?;
                let sink: smd_core::services::events::Sink = Arc::new(progress);
                let path =
                    ops::lobby_connect(&sink, &state, data, target.path.clone(), true).await?;
                smd_core::services::emu_extras::launch_console(Path::new(&path))?;
                Ok(tr!("Lobby Connect started", "Lobby Connect запущен").into())
            }
            Command::Revert(backups) => {
                let mut message = results(ops::revert_replacement(paths, false).await?);
                for path in backups {
                    let status = restore_exe(&path)
                        .err()
                        .unwrap_or_else(|| tr!("Restored", "Восстановлен").into());
                    message.push_str(&format!("\n{path} · {status}"));
                }
                Ok(message)
            }
            Command::UnpackSteamless(path) => {
                let target = steamless_target(&self.root, &path)?;
                let cache = std::path::absolute(data).map_err(|e| e.to_string())?;
                let result =
                    steamless::unpack_with_steamless(&state.http_client, &cache, &target).await?;
                if !result.success {
                    return Err(format!(
                        "Steamless · {}",
                        result
                            .error
                            .as_deref()
                            .unwrap_or(tr!("Unpacking failed", "Ошибка распаковки"))
                    ));
                }
                Ok(tr_format!(
                    "Unpacked {}\nOriginal · {}\nUse the Restore tab to undo",
                    "Распакован {}\nОригинал · {}\nОткат на вкладке «Восстановление»",
                    path.display(),
                    result.backup_path.unwrap_or_default()
                ))
            }
            Command::RestoreExe(path) => {
                restore_exe(&path)?;
                Ok(tr!("Original EXE restored", "Исходный EXE восстановлен").into())
            }
        }
    }
}

fn steamless_target(root: &Path, path: &Path) -> std::result::Result<PathBuf, String> {
    let relative = crate::launch::resolve(root, path).ok_or(tr!(
        "Choose an EXE inside the game folder",
        "Выберите EXE внутри папки игры"
    ))?;
    let target = root.join(relative);
    for suffix in [".drm.bak", ".unpacked.exe"] {
        let mut name = target.as_os_str().to_owned();
        name.push(suffix);
        let existing = PathBuf::from(name);
        match existing.symlink_metadata() {
            Ok(_) => {
                return Err(tr_format!(
                    "File already exists · {}",
                    "Файл уже существует · {}",
                    existing.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    if !steamless::has_steamstub_drm(&target)? {
        return Err(tr!(
            "No SteamStub indicators found",
            "Признаков SteamStub не найдено"
        )
        .into());
    }
    Ok(target)
}

fn save_network(path: &str, config: &EmuSettings) -> std::result::Result<(), String> {
    let mut current = ops::read_emu_settings(path)?;
    current.disable_networking = config.disable_networking;
    current.disable_lan_only = config.disable_lan_only;
    current.disable_lobby_creation = config.disable_lobby_creation;
    current.listen_port = config.listen_port;
    current.share_leaderboards_over_network = config.share_leaderboards_over_network;
    ops::write_emu_settings(path, &current)
}

fn restore_exe(path: &str) -> std::result::Result<(), String> {
    if Path::new(path).is_symlink() {
        return Err(tr!(
            "The EXE is a symbolic link",
            "EXE является символической ссылкой"
        )
        .into());
    }
    ops::restore_drm(path)
}

async fn run_extra(
    state: &AppState,
    data: &Path,
    paths: Vec<String>,
    id: String,
    command: Command,
) -> std::result::Result<String, String> {
    match command {
        Command::Data(language) => {
            let result = ops::generate_game_data(state, data, paths, id, language).await?;
            Ok(tr_format!(
                "Achievements · {}    Stats · {}    Icons · {}\n{}",
                "Достижения · {}    Статистика · {}    Значки · {}\n{}",
                result.achievements,
                result.stats,
                result.icons,
                result.notes.join("\n")
            ))
        }
        Command::Controller(layout) => {
            let result = ops::write_controller(state, data, paths, id, layout).await?;
            Ok(tr_format!(
                "Action sets · {}    Icons · {}\n{}",
                "Наборы действий · {}    Значки · {}\n{}",
                result.sets,
                result.glyphs,
                result.notes.join("\n")
            ))
        }
        _ => unreachable!(),
    }
}

pub struct Window {
    defaults: crate::settings::Defaults,
    original_config: EmuSettings,
    addresses: String,
    plan: Option<ops::DlcMergePlan>,
    exes: crate::exe_check::Scan,
    auto_data: bool,
    auto_controller: bool,
    cold_exe: Option<PathBuf>,
    game_exe: Option<PathBuf>,
    steamless_exe: Option<PathBuf>,
    root: PathBuf,
    name: String,
    id: String,
    related: Vec<String>,
    targets: Vec<ScannedFile>,
    selected: Vec<bool>,
    backups: Vec<steamless::DrmBackup>,
    variant: Variant,
    config: EmuSettings,
    query: String,
    tab: Tab,
    local: bool,
    release: Option<ReleaseInfo>,
    message: String,
    worker: Option<mpsc::Receiver<Event>>,
    checking: bool,
}

fn scan(root: &Path) -> Vec<ScannedFile> {
    let mut files = emulator::scan_game_dir(root);
    files.retain(|file| {
        Path::new(&file.path)
            .canonicalize()
            .is_ok_and(|path| path.starts_with(root))
    });
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

impl Window {
    pub fn open(game: &Game, ctx: &egui::Context) -> Result<Self> {
        let root = game
            .checked_folder()?
            .canonicalize()
            .map_err(|_| tr!("Download the game first", "Сначала скачайте игру"))?;
        Ok(Self::from_root(
            game,
            ctx,
            root,
            crate::settings::Defaults::load()?,
        ))
    }

    fn from_root(
        game: &Game,
        ctx: &egui::Context,
        root: PathBuf,
        defaults: crate::settings::Defaults,
    ) -> Self {
        let targets = scan(&root);
        let game_exe = crate::launch::resolve(&root, Path::new(&game.exe));
        let mut window = Self {
            plan: None,
            exes: crate::exe_check::Scan::default(),
            auto_data: defaults.auto_data,
            auto_controller: defaults.auto_controller,
            cold_exe: game_exe.clone(),
            game_exe,
            steamless_exe: None,
            name: game.name.clone(),
            id: game.id.to_string(),
            related: game.related_apps.iter().map(u32::to_string).collect(),
            selected: vec![true; targets.len()],
            backups: steamless::drm_backups(&root),
            targets,
            root,
            variant: defaults.variant,
            config: defaults.config.clone(),
            defaults,
            original_config: EmuSettings::default(),
            query: String::new(),
            tab: Tab::Files,
            addresses: String::new(),
            local: false,
            release: None,
            message: String::new(),
            worker: None,
            checking: false,
        };
        window.read_config();
        window.exes.start(ctx, window.root.clone());
        if !window.targets.is_empty() {
            window.start(ctx, Command::Check);
        }
        window
    }

    fn read_config(&mut self) {
        self.restore_config();
        self.variant = self.defaults.variant;
        if let Some(file) = self.selected_patch() {
            self.variant = if ops::patch_info(&file.path).variant.as_deref() == Some("experimental")
            {
                Variant::Experimental
            } else {
                Variant::Regular
            };
        }
    }

    fn selected_patch(&self) -> Option<&ScannedFile> {
        self.targets
            .iter()
            .zip(&self.selected)
            .find_map(|(file, selected)| (*selected && file.is_patched).then_some(file))
    }

    fn restore_config(&mut self) {
        self.config = self
            .selected_patch()
            .and_then(|file| ops::read_emu_settings(&file.path).ok())
            .unwrap_or_else(|| self.defaults.config.clone());
        self.original_config = self.config.clone();
    }

    fn start(&mut self, ctx: &egui::Context, command: Command) {
        if self.worker.is_some() {
            return;
        }
        let targets = self
            .targets
            .iter()
            .zip(&self.selected)
            .filter(|(file, selected)| {
                **selected && (matches!(command, Command::Apply { .. }) || file.is_patched)
            })
            .map(|(file, _)| file.clone())
            .collect();
        let job = Job {
            root: self.root.clone(),
            auto_data: self.auto_data,
            auto_controller: self.auto_controller,
            id: self.id.clone(),
            related: self.related.clone(),
            targets,
            command,
        };
        let (sender, receiver) = mpsc::channel();
        self.worker = Some(receiver);
        self.checking = matches!(job.command, Command::Check);
        self.message = if self.checking {
            tr!("Checking gbe_fork version…", "Проверка версии gbe_fork…")
        } else {
            tr!("Working…", "Выполняется…")
        }
        .into();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let progress = Progress {
                sender: sender.clone(),
                ctx: ctx.clone(),
            };
            let result = tokio::runtime::Runtime::new()
                .map_err(|e| e.to_string())
                .and_then(|runtime| runtime.block_on(job.run(progress)));
            let _ = sender.send(Event::Finished(result));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.exes.poll() && self.steamless_exe.is_none() {
            self.steamless_exe = self
                .exes
                .steamstub()
                .find(|path| Some(*path) == self.game_exe.as_deref())
                .or_else(|| self.exes.steamstub().next())
                .map(Path::to_owned);
        }
        let Some(receiver) = &self.worker else { return };
        loop {
            match receiver.try_recv() {
                Ok(Event::Progress(text)) => self.message = text,
                Ok(Event::Release(info)) => self.release = Some(info),
                Ok(Event::Plan(plan)) => self.plan = plan,
                Ok(Event::Finished(result)) => {
                    self.message = result.unwrap_or_else(|error| error);
                    self.worker = None;
                    let backups = steamless::drm_backups(&self.root);
                    if backups != self.backups {
                        self.exes.start(ctx, self.root.clone());
                        self.steamless_exe = None;
                    }
                    self.backups = backups;
                    let files = scan(&self.root);
                    self.selected = files
                        .iter()
                        .map(|file| {
                            self.targets
                                .iter()
                                .position(|old| old.path == file.path)
                                .map_or(true, |index| self.selected[index])
                        })
                        .collect();
                    self.targets = files;
                    break;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.message = tr!("Operation failed", "Ошибка при выполнении операции").into();
                    self.worker = None;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
    }

    fn files(&mut self, ui: &mut egui::Ui) {
        if self.targets.is_empty() {
            ui.label(tr!(
                "No Steam API files or loaders found",
                "Файлы Steam API и загрузчики не найдены"
            ));
        }
        let mut selection_changed = false;
        for (file, selected) in self.targets.iter().zip(&mut self.selected) {
            let path = Path::new(&file.path);
            let name = path.strip_prefix(&self.root).unwrap_or(path).display();
            let version = if file.loader.is_some() {
                "ColdClient".into()
            } else if file.is_patched {
                let info = ops::patch_info(&file.path);
                format!(
                    "{} · {}",
                    info.tag
                        .as_deref()
                        .unwrap_or(tr!("Patch installed", "Патч установлен")),
                    info.variant.as_deref().unwrap_or("")
                )
            } else {
                tr!("Original", "Оригинал").into()
            };
            selection_changed |= ui
                .checkbox(selected, format!("{name} · {} · {version}", file.arch))
                .changed();
        }
        if selection_changed && self.original_config == self.config {
            self.read_config();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(tr!("Variant", "Вариант"));
            ui.selectable_value(&mut self.variant, Variant::Regular, "Regular");
            ui.selectable_value(&mut self.variant, Variant::Experimental, "Experimental");
        });
        if let Some(info) = &self.release {
            let status = if info.windows_cached {
                tr!("Cached", "В кэше").into()
            } else {
                tr_format!(
                    "Download {:.1} MiB",
                    "Скачать {:.1} МиБ",
                    info.windows_size as f64 / 1048576.
                )
            };
            ui.label(format!("gbe_fork {} · Windows · {status}", info.tag));
            if self
                .targets
                .iter()
                .any(|file| file.platform == Platform::Linux)
            {
                let status = if info.linux_cached {
                    tr!("Cached", "В кэше").into()
                } else {
                    tr_format!(
                        "Download {:.1} MiB",
                        "Скачать {:.1} МиБ",
                        info.linux_size as f64 / 1048576.
                    )
                };
                ui.label(format!("Linux · {status}"));
            }
            if let Some(local) = &info.local_tag {
                ui.checkbox(
                    &mut self.local,
                    tr_format!(
                        "Use cached version {local}",
                        "Использовать сохранённую версию {local}"
                    ),
                );
            }
        }
        ui.checkbox(
            &mut self.auto_data,
            tr!(
                "Update game data after installation",
                "Обновить данные игры после установки"
            ),
        );
        ui.checkbox(
            &mut self.auto_controller,
            tr!(
                "Download Steam Input after installation",
                "Загрузить Steam Input после установки"
            ),
        );
        if ui
            .add_enabled(
                self.worker.is_none(),
                egui::Button::new(tr!("Check for updates", "Проверить обновления")),
            )
            .clicked()
        {
            self.start(ui.ctx(), Command::Check);
        }
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let patched = self
            .targets
            .iter()
            .zip(&self.selected)
            .any(|(file, selected)| *selected && file.is_patched);
        match self.tab {
            Tab::Files => {
                self.files(ui);
                if self.original_config != self.config {
                    ui.colored_label(
                        BLUE,
                        tr!(
                            "The edited profile will apply to all selected files.",
                            "Изменённый профиль применится ко всем выбранным файлам."
                        ),
                    );
                }
            }
            Tab::Settings => {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(tr!("Load global settings", "Загрузить общие настройки"))
                        .on_hover_text(tr!("Load the saved profile. Click Save settings to apply it.", "Подставить сохранённый профиль. Нажмите «Сохранить настройки» для применения."))
                        .clicked() {
                        self.config = self.defaults.config.clone();
                        self.query.clear();
                    }
                    if ui.add_enabled(self.original_config != self.config, egui::Button::new(tr!("Discard changes", "Отменить изменения"))).clicked() {
                        self.restore_config();
                        self.query.clear();
                    }
                });
                options::search(ui, &mut self.query);
                options::edit(ui, &mut self.config, &self.query);
            }
            Tab::Data => {
                ui.label(tr!(
                    "Languages, achievements, stats, icons and Steam data",
                    "Языки, достижения, статистика, значки и данные Steam"
                ));
                if ui
                    .add_enabled(
                        patched,
                        egui::Button::new(tr!("Update game data", "Обновить данные игры")),
                    )
                    .clicked()
                {
                    self.start(ui.ctx(), Command::Data(self.config.language.clone()));
                }
            }
            Tab::Controller => {
                options::controller(ui, &mut self.config);
                if ui
                    .add_enabled(
                        patched,
                        egui::Button::new(tr!(
                            "Download Steam Input layout",
                            "Загрузить раскладку Steam Input"
                        )),
                    )
                    .clicked()
                {
                    self.start(ui.ctx(), Command::Controller(None));
                }
                if ui
                    .add_enabled(
                        patched,
                        egui::Button::new(tr!(
                            "Import VDF layout…",
                            "Импортировать раскладку VDF…"
                        )),
                    )
                    .clicked()
                    && let Some(file) = rfd::FileDialog::new()
                        .add_filter("Steam Input", &["vdf"])
                        .pick_file()
                {
                    self.start(
                        ui.ctx(),
                        Command::Controller(Some(file.to_string_lossy().into_owned())),
                    );
                }
            }
            Tab::Dlc => {
                if ui
                    .button(tr!("Find separate DLC depots", "Найти отдельные депо DLC"))
                    .clicked()
                {
                    self.plan = None;
                    self.start(ui.ctx(), Command::ScanDlc);
                }
                if let Some(plan) = &self.plan {
                    ui.label(tr_format!(
                        "Main depot · {}",
                        "Основное депо · {}",
                        plan.main_depot_id
                    ));
                    for item in &plan.to_merge {
                        ui.label(format!(
                            "{} · {}",
                            item.depot_id,
                            item.label.as_deref().unwrap_or("DLC")
                        ));
                    }
                    ui.label(tr!(
                        "Files will move to the main depot. Duplicate filenames will be skipped.",
                        "Файлы будут перемещены в основное депо. Совпадающие имена пропускаются."
                    ));
                    if ui
                        .add_enabled(
                            !plan.to_merge.is_empty(),
                            egui::Button::new(tr!("Merge depots", "Объединить депо")),
                        )
                        .clicked()
                    {
                        let plan = self.plan.take().unwrap();
                        self.start(ui.ctx(), Command::MergeDlc(plan));
                    }
                }
            }
            Tab::Tools => {
                if ui.button(tr!("Check EXE", "Проверить EXE")).clicked() {
                    self.steamless_exe = None;
                    self.exes.start(ui.ctx(), self.root.clone());
                }
                let mut selected = self.exes.show(ui);
                ui.separator();
                ui.strong("Steamless");
                if ui
                    .button(tr!("Choose EXE to unpack…", "Выбрать EXE для распаковки…"))
                    .clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_directory(&self.root)
                        .add_filter("EXE", &["exe"])
                        .pick_file()
                {
                    selected = Some(path);
                }
                if let Some(path) = selected {
                    self.steamless_exe = crate::launch::resolve(&self.root, &path);
                    if self.steamless_exe.is_none() {
                        self.message = tr!(
                            "Choose an EXE inside the game folder",
                            "Выберите EXE внутри папки игры"
                        )
                        .into();
                    }
                }
                if let Some(path) = &self.steamless_exe {
                    ui.label(path.display().to_string());
                    ui.label(tr!("Steamless will replace the EXE and save the original alongside it as .drm.bak. Use the Restore tab to recover the original.", "Steamless заменит EXE и сохранит оригинал рядом в .drm.bak. Вернуть оригинал можно во вкладке «Восстановление»."));
                    if ui
                        .button(tr!("Unpack SteamStub", "Распаковать SteamStub"))
                        .clicked()
                    {
                        self.start(ui.ctx(), Command::UnpackSteamless(path.clone()));
                    }
                }
                ui.separator();
                if ui
                    .button(tr!(
                        "Choose EXE for ColdClient…",
                        "Выбрать EXE для ColdClient…"
                    ))
                    .clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_directory(&self.root)
                        .add_filter("EXE", &["exe"])
                        .pick_file()
                {
                    self.cold_exe = crate::launch::resolve(&self.root, &path);
                    if self.cold_exe.is_none() {
                        self.message = tr!(
                            "Choose an EXE inside the game folder",
                            "Выберите EXE внутри папки игры"
                        )
                        .into();
                    }
                }
                if let Some(path) = &self.cold_exe {
                    ui.label(path.display().to_string());
                    let exe = self.root.join(path).to_string_lossy().into_owned();
                    if ui
                        .button(tr!("Install ColdClient", "Установить ColdClient"))
                        .clicked()
                    {
                        self.start(ui.ctx(), Command::ColdClient(exe, self.config.clone()));
                    }
                }
                if self.targets.iter().any(|file| file.loader.is_some()) {
                    for (back, label) in [
                        (
                            false,
                            tr!(
                                "Point Steam shortcuts to ColdClient",
                                "Направить ярлыки Steam на ColdClient"
                            ),
                        ),
                        (
                            true,
                            tr!(
                                "Point Steam shortcuts back to the game",
                                "Вернуть ярлыки Steam на игру"
                            ),
                        ),
                    ] {
                        if ui.button(label).clicked() {
                            self.start(ui.ctx(), Command::Shortcuts(back));
                        }
                    }
                }
            }
            Tab::Network => {
                options::network(ui, &mut self.config);
                let valid = self.config.listen_port != Some(0);
                if ui
                    .add_enabled(
                        patched && valid,
                        egui::Button::new(tr!("Enable LAN play", "Включить локальную игру (LAN)")),
                    )
                    .clicked()
                {
                    self.config.disable_networking = Some(false);
                    self.config.disable_lan_only = Some(false);
                    self.config.disable_lobby_creation = Some(false);
                    self.config.listen_port.get_or_insert(47584);
                    self.start(ui.ctx(), Command::SaveNetwork(self.config.clone()));
                }
                if !valid {
                    ui.label(tr!(
                        "Enter a port between 1 and 65535.",
                        "Укажите порт от 1 до 65535."
                    ));
                }
                ui.separator();
                ui.strong(tr!("Other players’ addresses", "Адреса других игроков"));
                ui.label(tr!("Players on the same LAN are discovered automatically. For VPN play, enter the other computers’ IP addresses, one per line.", "В одной локальной сети поиск автоматический. Для игры через VPN укажите IP-адреса других компьютеров, по одному на строку."));
                ui.add(
                    egui::TextEdit::multiline(&mut self.addresses)
                        .hint_text("100.64.0.2")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                if ui
                    .add_enabled(
                        patched,
                        egui::Button::new(tr!("Save addresses", "Сохранить адреса")),
                    )
                    .clicked()
                {
                    self.start(ui.ctx(), Command::SaveAddresses(self.addresses.clone()));
                }
                if !patched {
                    ui.label(tr!(
                        "Select an installed patch on the Files tab.",
                        "Выберите установленный патч на вкладке «Файлы»."
                    ));
                }
                let lobby = self
                    .targets
                    .iter()
                    .zip(&self.selected)
                    .any(|(file, selected)| *selected && file.is_patched && file.loader.is_none());
                if ui
                    .add_enabled(
                        lobby,
                        egui::Button::new(tr!("Start Lobby Connect", "Запустить Lobby Connect")),
                    )
                    .clicked()
                {
                    self.start(ui.ctx(), Command::Lobby);
                }
            }
            Tab::Restore => {
                if ui
                    .add_enabled(
                        patched,
                        egui::Button::new(tr!("Revert selected files", "Откатить выбранные файлы")),
                    )
                    .clicked()
                {
                    self.start(ui.ctx(), Command::Revert(Vec::new()));
                }
                let label = if patched {
                    tr!(
                        "Revert selected files and restore all EXEs",
                        "Откатить выбранные файлы и восстановить все EXE"
                    )
                } else {
                    tr!("Restore all EXEs", "Восстановить все EXE")
                };
                if !self.backups.is_empty() && ui.button(label).clicked() {
                    let paths = self
                        .backups
                        .iter()
                        .map(|backup| backup.path.clone())
                        .collect();
                    self.start(ui.ctx(), Command::Revert(paths));
                }
                if !patched {
                    ui.label(tr!(
                        "Select an installed patch on the Files tab",
                        "Выберите установленный патч на вкладке «Файлы»"
                    ));
                }
                let mut restore = None;
                for backup in &self.backups {
                    let path = Path::new(&backup.path);
                    if ui
                        .button(tr_format!(
                            "Restore {}",
                            "Восстановить {}",
                            path.strip_prefix(&self.root).unwrap_or(path).display()
                        ))
                        .clicked()
                    {
                        restore = Some(backup.path.clone());
                    }
                }
                if let Some(path) = restore {
                    self.start(ui.ctx(), Command::RestoreExe(path));
                }
            }
        }
        if !patched && matches!(self.tab, Tab::Data | Tab::Controller) {
            ui.label(tr!(
                "Install a patch on the Files tab first",
                "Сначала установите патч на вкладке «Файлы»"
            ));
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        self.poll(ctx);
        let busy = self.worker.is_some();
        let response = egui::Modal::new(egui::Id::new("patches")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 72.).min(800.));
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tr!("Patches", "Патчи"))
                        .size(23.)
                        .strong(),
                );
                ui.separator();
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&self.name)
                            .size(16.)
                            .color(crate::theme::MUTED),
                    )
                    .truncate(),
                );
            });
            let height = (ctx.content_rect().height() - 268.).max(110.);
            ui.separator();
            ui.add_enabled_ui(!busy || self.checking, |ui| {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(158., height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(158.);
                            ui.spacing_mut().item_spacing.y = 3.;
                            egui::ScrollArea::vertical()
                                .id_salt("patch-navigation")
                                .max_height(height)
                                .show(ui, |ui| {
                                    let previous = self.tab;
                                    for (tab, label) in [
                                        (Tab::Files, tr!("Files", "Файлы")),
                                        (Tab::Settings, tr!("Emulator", "Эмулятор")),
                                        (Tab::Data, tr!("Game data", "Данные игры")),
                                        (Tab::Controller, tr!("Controller", "Контроллер")),
                                        (Tab::Dlc, "DLC"),
                                        (Tab::Network, tr!("Network", "Сеть")),
                                        (Tab::Tools, tr!("Tools", "Инструменты")),
                                        (Tab::Restore, tr!("Restore", "Восстановление")),
                                    ] {
                                        if crate::theme::navigation(ui, label, self.tab == tab) {
                                            self.tab = tab;
                                        }
                                    }
                                    if self.tab == Tab::Network && previous != Tab::Network {
                                        self.addresses = self
                                            .targets
                                            .iter()
                                            .zip(&self.selected)
                                            .find(|(file, selected)| **selected && file.is_patched)
                                            .map(|(file, _)| {
                                                smd_core::services::emu_extras::broadcasts(
                                                    Path::new(&file.path),
                                                )
                                                .join("\n")
                                            })
                                            .unwrap_or_default();
                                    }
                                });
                        },
                    );
                    let (divider, _) =
                        ui.allocate_exact_size(egui::vec2(1., height), egui::Sense::hover());
                    ui.painter().vline(
                        divider.left(),
                        divider.y_range(),
                        ui.visuals().widgets.noninteractive.bg_stroke,
                    );
                    ui.add_space(8.);
                    let width = ui.available_width();
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(width);
                            let top = ui.cursor().min.y;
                            if let Some(path) = self.steamless_exe.clone()
                                && self.exes.steamstub().any(|entry| entry == path)
                            {
                                ui.horizontal(|ui| {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(248, 183, 86),
                                        tr!("SteamStub detected", "Обнаружен SteamStub"),
                                    );
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new(tr!("Unpack", "Распаковать")),
                                        )
                                        .on_hover_text(tr!(
                                            "Replace the EXE and save the original as .drm.bak",
                                            "Заменить EXE и сохранить оригинал в .drm.bak"
                                        ))
                                        .clicked()
                                    {
                                        self.start(ctx, Command::UnpackSteamless(path.clone()));
                                    }
                                    if self.exes.steamstub().count() > 1
                                        && ui.button(tr!("Choose EXE", "Выбрать EXE")).clicked()
                                    {
                                        self.tab = Tab::Tools;
                                    }
                                    ui.add(egui::Label::new(path.display().to_string()).truncate())
                                        .on_hover_text(path.display().to_string());
                                });
                                ui.separator();
                            }
                            egui::ScrollArea::vertical()
                                .id_salt(("patch-body", self.tab as u8))
                                .max_height(height - (ui.cursor().min.y - top))
                                .show(ui, |ui| self.content(ui));
                        },
                    );
                });
                ui.separator();
                let selected = self
                    .targets
                    .iter()
                    .zip(&self.selected)
                    .any(|(file, value)| *value && file.loader.is_none());
                let patched = self
                    .targets
                    .iter()
                    .zip(&self.selected)
                    .any(|(file, selected)| *selected && file.is_patched);
                ui.add_enabled_ui(!busy, |ui| {
                    if self.tab == Tab::Files
                        && ui
                            .add_enabled(
                                selected && self.config.listen_port != Some(0),
                                egui::Button::new(
                                    egui::RichText::new(if patched {
                                        tr!("Update patch", "Обновить патч")
                                    } else {
                                        tr!("Install patch", "Установить патч")
                                    })
                                    .color(egui::Color32::BLACK),
                                )
                                .fill(BLUE),
                            )
                            .clicked()
                    {
                        self.start(
                            ctx,
                            Command::Apply {
                                variant: self.variant,
                                local: self.local,
                                config: if self.original_config != self.config {
                                    self.config.clone()
                                } else {
                                    self.defaults.config.clone()
                                },
                                preserve_existing: self.original_config == self.config,
                            },
                        );
                    }
                    if self.tab == Tab::Network
                        && ui
                            .add_enabled(
                                patched && self.config.listen_port != Some(0),
                                egui::Button::new(tr!(
                                    "Save network settings",
                                    "Сохранить настройки сети"
                                )),
                            )
                            .clicked()
                    {
                        self.start(ctx, Command::SaveNetwork(self.config.clone()));
                    }
                    if matches!(self.tab, Tab::Settings | Tab::Controller)
                        && ui
                            .add_enabled(
                                patched && self.config.listen_port != Some(0),
                                crate::theme::primary(tr!("Save settings", "Сохранить настройки")),
                            )
                            .clicked()
                    {
                        self.start(ctx, Command::Save(self.config.clone()));
                    }
                });
            });
            if !self.message.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("patch-status")
                    .max_height(66.)
                    .show(ui, |ui| {
                        ui.colored_label(BLUE, &self.message);
                    });
            }
            if busy {
                ui.spinner();
            }
            ui.add_enabled(
                !busy || self.checking,
                egui::Button::new(tr!("Close", "Закрыть")),
            )
            .clicked()
        });
        (!busy || self.checking) && (response.inner || response.should_close())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steamstub_exe() -> [u8; 128] {
        let mut pe = [0u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[60] = 64;
        pe[64..68].copy_from_slice(b"PE\0\0");
        pe[70] = 1;
        pe[88..93].copy_from_slice(b".bind");
        pe
    }

    #[test]
    fn patch_menu_fits_screen() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let game = serde_json::from_value(serde_json::json!({
            "id": 1645820, "name": "SurrounDead", "source": "", "build": "",
            "exe": "Game.exe", "depots": [], "imported": []
        }))
        .unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["Alpha.exe", "Game.exe"] {
            std::fs::write(root.join(name), steamstub_exe()).unwrap();
        }
        let mut window = Window::from_root(&game, &ctx, root, Default::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while window.steamless_exe.is_none() && std::time::Instant::now() < deadline {
            window.poll(&ctx);
            std::thread::yield_now();
        }
        assert_eq!(window.steamless_exe.as_deref(), Some(Path::new("Game.exe")));
        for size in [[1120., 830.], [800., 520.]] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size.into());
            for tab in [
                Tab::Files,
                Tab::Settings,
                Tab::Data,
                Tab::Controller,
                Tab::Dlc,
                Tab::Network,
                Tab::Tools,
                Tab::Restore,
            ] {
                window.tab = tab;
                window.message = "Checking for updates…".repeat(18);
                for frame in 0..3 {
                    let output = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ctx| {
                            window.show(ctx);
                        },
                    );
                    let labels = output
                        .shapes
                        .iter()
                        .filter_map(|shape| {
                            let egui::Shape::Text(text) = &shape.shape else {
                                return None;
                            };
                            Some((
                                text.galley.text(),
                                text.galley.rect.translate(text.pos.to_vec2()),
                            ))
                        })
                        .collect::<Vec<_>>();
                    if frame == 0 {
                        continue;
                    }
                    for label in ["Files", "Close", "SteamStub detected", "Unpack"] {
                        let bounds = labels.iter().find(|(text, _)| *text == label).unwrap().1;
                        assert!(screen.contains_rect(bounds), "{label}: {bounds:?}");
                    }
                }
            }
        }
    }
    #[test]
    fn preserves_player_addresses_on_invalid_input() {
        use smd_core::services::emu_extras::{broadcasts, set_broadcasts};
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("steam_api64.dll");
        let paths = [target.to_string_lossy().into_owned()];
        let list = ["192.168.1.2\n192.168.1.2, player.local".into()];
        assert!(set_broadcasts(&paths, &list).unwrap().is_empty());
        assert_eq!(broadcasts(&target), ["192.168.1.2", "player.local"]);
        let bad = set_broadcasts(&paths, &["192.168.1.3:1234".into()]).unwrap();
        assert_eq!(bad, ["192.168.1.3:1234"]);
        assert_eq!(broadcasts(&target), ["192.168.1.2", "player.local"]);
        set_broadcasts(&paths, &[]).unwrap();
        assert!(broadcasts(&target).is_empty());
    }

    #[test]
    fn network_preserves_player_profile() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("steam_api64.dll");
        let path = path.to_str().unwrap();
        let profile = EmuSettings {
            account_name: Some("Player".into()),
            ..Default::default()
        };
        ops::write_emu_settings(path, &profile).unwrap();
        let network = EmuSettings {
            listen_port: Some(47585),
            disable_networking: Some(false),
            ..Default::default()
        };
        save_network(path, &network).unwrap();
        let saved = ops::read_emu_settings(path).unwrap();
        assert_eq!(saved.account_name, profile.account_name);
        assert_eq!(saved.listen_port, network.listen_port);
        assert_eq!(saved.disable_networking, network.disable_networking);
    }

    #[test]
    fn merge_preserves_conflicting_dlc_files() {
        let temp = tempfile::tempdir().unwrap();
        let depots = temp.path().canonicalize().unwrap().join("depots");
        let main = depots.join("100");
        let dlc = depots.join("200");
        for dir in [&main, &dlc] {
            std::fs::create_dir_all(dir.join("data")).unwrap();
        }
        std::fs::write(main.join("data/shared"), b"main").unwrap();
        std::fs::write(dlc.join("data/shared"), b"dlc").unwrap();
        std::fs::write(dlc.join("data/extra"), b"new").unwrap();
        let count = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(ops::merge_dlc_depots(
                main.to_string_lossy().into_owned(),
                vec![dlc.to_string_lossy().into_owned()],
            ))
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(std::fs::read(main.join("data/shared")).unwrap(), b"main");
        assert_eq!(std::fs::read(dlc.join("data/shared")).unwrap(), b"dlc");
        assert_eq!(std::fs::read(main.join("data/extra")).unwrap(), b"new");
    }

    #[test]
    fn steamless_checks_game_folder_and_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("game");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let exe = root.join("Game.exe");
        let mut pe = steamstub_exe();
        std::fs::write(&exe, pe).unwrap();
        std::fs::write(temp.path().join("Other.exe"), pe).unwrap();
        assert!(steamless_target(&root, Path::new("../Other.exe")).is_err());
        assert_eq!(steamless_target(&root, Path::new("Game.exe")).unwrap(), exe);
        for name in ["Game.exe.drm.bak", "Game.exe.unpacked.exe"] {
            let existing = root.join(name);
            std::fs::write(&existing, b"existing").unwrap();
            assert!(steamless_target(&root, &exe).is_err());
            std::fs::remove_file(existing).unwrap();
        }
        pe[88..93].copy_from_slice(b".text");
        std::fs::write(&exe, pe).unwrap();
        assert!(steamless_target(&root, &exe).is_err());
    }

    #[test]
    fn restores_all_exe_backups() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for name in ["game.exe", "launcher.exe"] {
            std::fs::write(root.join(name), b"changed").unwrap();
            std::fs::write(root.join(format!("{name}.drm.bak")), b"original").unwrap();
        }
        let backups = steamless::drm_backups(&root);
        assert_eq!(backups.len(), 2);
        for backup in backups {
            restore_exe(&backup.path).unwrap();
            assert_eq!(std::fs::read(backup.path).unwrap(), b"original");
        }
        assert!(steamless::drm_backups(&root).is_empty());
    }

    #[test]
    fn new_targets_use_defaults_and_existing_targets_use_saved_profile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let game = serde_json::from_value(serde_json::json!({
            "id": 123, "name": "Game", "source": "", "build": "",
            "exe": "", "depots": [], "imported": []
        }))
        .unwrap();
        let mut defaults = crate::settings::Defaults::default();
        defaults.config.language = Some("russian".into());
        defaults.auto_data = false;
        defaults.variant = Variant::Experimental;
        let mut window =
            Window::from_root(&game, &egui::Context::default(), root.clone(), defaults);
        assert_eq!(window.config.language.as_deref(), Some("russian"));
        assert_eq!(window.variant, Variant::Experimental);
        assert!(!window.auto_data);
        let file = root.join("steam_api64.dll");
        std::fs::write(&file, b"original").unwrap();
        window.targets = scan(&root);
        window.selected = vec![true];
        let local = EmuSettings {
            language: Some("english".into()),
            ..Default::default()
        };
        ops::write_emu_settings(&window.targets[0].path, &local).unwrap();
        window.targets[0].is_patched = true;
        window.read_config();
        assert_eq!(window.config, local);
        window.selected[0] = false;
        window.read_config();
        assert_eq!(window.config.language.as_deref(), Some("russian"));
    }

    #[test]
    fn emulator_patch_update_and_restore() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let game = root.join("game");
        let target = game.join("plugins/steam_api64.dll");
        let cache = root.join("cache");
        let dll = cache.join("release/regular/x64/steam_api64.dll");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
        std::fs::write(&target, b"original").unwrap();
        assert_eq!(scan(&game).len(), 1);
        assert!(!scan(&game)[0].is_patched);
        let config = EmuSettings {
            language: Some("russian".into()),
            ..Default::default()
        };
        for version in ["one", "two"] {
            std::fs::write(&dll, version).unwrap();
            let result = emulator::apply_replacement(
                &target,
                &cache,
                Variant::Regular,
                Platform::Windows,
                true,
                "123",
                &[],
                Some(&config),
                None,
            );
            assert!(result.success, "{:?}", result.error);
            assert_eq!(std::fs::read_to_string(&target).unwrap(), version);
            let files = scan(&game);
            assert!(files[0].is_patched);
            assert_eq!(
                ops::read_emu_settings(&files[0].path).unwrap().language,
                config.language
            );
        }
        emulator::revert_replacement(&target).unwrap();
        assert_eq!(std::fs::read_to_string(target).unwrap(), "original");
        assert!(!scan(&game)[0].is_patched);
    }
}
