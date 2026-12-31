use crate::{Game, Result, theme};
use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    },
    System::WindowsProgramming::DRIVE_FIXED,
};

const CONFIG: &str = "engine/libraries.json";

pub fn validate_root(root: &Path) -> Result<()> {
    if !root.is_absolute()
        || root
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(tr!(
            "Enter an absolute path to the games folder",
            "Укажите абсолютный путь к папке игр"
        )
        .into());
    }
    Ok(())
}

pub fn folder(root: Option<&Path>, id: u32) -> PathBuf {
    root.unwrap_or(Path::new("games")).join(id.to_string())
}

pub fn checked_folder(root: Option<&Path>, id: u32) -> Result<PathBuf> {
    if let Some(root) = root {
        validate_root(root)?;
    }
    let folder = folder(root, id);
    for path in folder
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty())
    {
        match fs::symlink_metadata(path) {
            Ok(meta)
                if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 =>
            {
                return Err(tr_format!(
                    "Check the installation folder {}",
                    "Проверьте папку установки {}",
                    path.display()
                )
                .into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(folder)
}

#[derive(Default, Serialize, Deserialize)]
struct Libraries {
    folders: Vec<PathBuf>,
    preferred: Option<PathBuf>,
}

impl Libraries {
    fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(data) => {
                let libraries: Self = serde_json::from_slice(&data)?;
                for path in libraries.folders.iter().chain(&libraries.preferred) {
                    validate_root(path)?;
                }
                Ok(libraries)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn remember(&mut self, path: &Path, root: Option<PathBuf>, preferred: bool) -> Result<()> {
        if let Some(path) = &root
            && !self.folders.contains(path)
        {
            self.folders.push(path.clone());
        }
        if preferred {
            self.preferred = root;
        }
        let parent = path.parent().ok_or(tr!(
            "Settings folder not found",
            "Не найдена папка настроек"
        ))?;
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist(path)?;
        Ok(())
    }
}

pub struct Choice {
    root: Option<PathBuf>,
    preferred: bool,
}

impl Choice {
    fn destination(&self, game: &Game) -> Result<PathBuf> {
        if game.checked_folder()?.try_exists()? {
            return Err(tr!(
                "The game folder already exists. Reopen the game page.",
                "Папка игры уже существует. Откройте страницу игры заново."
            )
            .into());
        }
        let folder = checked_folder(self.root.as_deref(), game.id)?;
        if folder.try_exists()? {
            return Err(tr_format!(
                "Folder {} is already in use. Choose another library.",
                "Папка {} уже занята. Выберите другую библиотеку.",
                folder.display()
            )
            .into());
        }
        Ok(folder)
    }

    pub fn prepare(self, game: &mut Game) -> Result<()> {
        let folder = self.destination(game)?;
        let parent = folder.parent().ok_or(tr!(
            "Library folder not found",
            "Не найдена папка библиотеки"
        ))?;
        fs::create_dir_all(parent)?;
        self.destination(game)?;
        let config = Path::new(CONFIG);
        Libraries::load(config)?.remember(config, self.root.clone(), self.preferred)?;
        game.library_root = self.root;
        game.exe.clear();
        crate::save(game)?;
        Ok(())
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn free_space(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|ancestor| ancestor.is_dir())?;
    let name = wide(existing);
    let mut free = 0;
    // The UTF-16 path and output buffer live through the synchronous call.
    let ok =
        unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, ptr::null_mut(), ptr::null_mut()) };
    (ok != 0).then_some(free)
}

fn drives() -> Vec<PathBuf> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|index| mask & (1 << index) != 0)
        .filter_map(|index| {
            let volume = PathBuf::from(format!("{}:\\", (b'A' + index as u8) as char));
            let name = wide(&volume);
            let kind = unsafe { GetDriveTypeW(name.as_ptr()) };
            (kind == DRIVE_FIXED).then(|| volume.join("YASMD").join("games"))
        })
        .collect()
}

struct Location {
    root: Option<PathBuf>,
    path: PathBuf,
    free: Option<u64>,
}

pub struct Picker {
    locations: Vec<Location>,
    selected: usize,
    preferred: bool,
    error: String,
    reveal: bool,
}

impl Picker {
    pub fn open(game: &Game) -> Result<Self> {
        let libraries = Libraries::load(Path::new(CONFIG))?;
        let mut picker = Self {
            locations: Vec::new(),
            selected: 0,
            preferred: false,
            error: String::new(),
            reveal: true,
        };
        picker.add(None)?;
        for root in libraries.folders.into_iter().chain(drives()) {
            picker.add(Some(root))?;
        }
        picker.selected = picker.add(game.library_root.clone().or(libraries.preferred))?;
        if picker.locations[picker.selected].free.is_none() {
            picker.selected = picker
                .locations
                .iter()
                .position(|item| item.free.is_some())
                .unwrap_or(0);
        }
        Ok(picker)
    }

    fn add(&mut self, root: Option<PathBuf>) -> Result<usize> {
        let path = match &root {
            Some(path) => {
                validate_root(path)?;
                path.clone()
            }
            None => std::path::absolute("games")?,
        };
        if let Some(index) = self
            .locations
            .iter()
            .position(|location| location.path == path)
        {
            return Ok(index);
        }
        let free = free_space(&path);
        self.locations.push(Location { root, path, free });
        Ok(self.locations.len() - 1)
    }

    pub fn show(&mut self, ctx: &egui::Context, game: &Game) -> (bool, Option<Choice>) {
        let response = egui::Modal::new(egui::Id::new("install_location")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.).min(560.));
            ui.heading(tr!("Installation location", "Место установки"));
            ui.horizontal(|ui| {
                if let Some(bytes) = game.install_bytes {
                    ui.label(
                        RichText::new(tr_format!(
                            "≈ {:.2} GiB",
                            "≈ {:.2} ГиБ",
                            bytes as f64 / 1073741824.
                        ))
                        .color(theme::MUTED),
                    );
                }
                ui.add(egui::Label::new(&game.name).truncate());
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - 350.).max(100.))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    for (index, location) in self.locations.iter().enumerate() {
                        let free = location
                            .free
                            .map(|bytes| {
                                tr_format!(
                                    "{:.1} GiB free",
                                    "Свободно {:.1} ГиБ",
                                    bytes as f64 / 1073741824.
                                )
                            })
                            .unwrap_or_else(|| tr!("Drive unavailable", "Диск недоступен").into());
                        let label = format!("{}\n{}", location.path.display(), free);
                        let button = ui.add_enabled(
                            location.free.is_some(),
                            egui::Button::selectable(index == self.selected, label)
                                .wrap()
                                .min_size(egui::vec2(ui.available_width(), 54.)),
                        );
                        if self.reveal && index == self.selected {
                            button.scroll_to_me(Some(egui::Align::Center));
                            self.reveal = false;
                        }
                        if button.clicked() {
                            self.selected = index;
                            self.error.clear();
                        }
                    }
                });
            if ui
                .button(tr!("Choose another folder…", "Выбрать другую папку…"))
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_title(tr!("YASMD library folder", "Папка библиотеки YASMD"))
                    .pick_folder()
            {
                match self.add(Some(path)) {
                    Ok(index) => {
                        self.selected = index;
                        self.reveal = true;
                        self.error.clear();
                    }
                    Err(error) => self.error = error.to_string(),
                }
            }
            let location = &self.locations[self.selected];
            let space_short = location
                .free
                .zip(game.install_bytes)
                .is_some_and(|(free, needed)| free < needed);
            let target = location.path.join(game.id.to_string());
            ui.add(
                egui::Label::new(
                    RichText::new(tr_format!(
                        "Game folder  {}",
                        "Папка игры  {}",
                        target.display()
                    ))
                    .color(theme::MUTED),
                )
                .truncate(),
            )
            .on_hover_text(target.display().to_string());
            ui.checkbox(
                &mut self.preferred,
                tr!(
                    "Use this folder by default",
                    "Использовать эту папку по умолчанию"
                ),
            );
            if space_short {
                ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    tr!(
                        "Not enough space to install",
                        "Недостаточно места для установки"
                    ),
                );
            } else if !self.error.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(&self.error).color(egui::Color32::LIGHT_RED))
                        .truncate(),
                )
                .on_hover_text(&self.error);
            }
            ui.separator();
            ui.horizontal(|ui| {
                let install = ui
                    .add_enabled(
                        location.free.is_some() && !space_short,
                        theme::primary(tr!("Install", "Установить")),
                    )
                    .clicked();
                let cancel = ui.button(tr!("Cancel", "Отмена")).clicked();
                let mut choice = install.then(|| Choice {
                    root: location.root.clone(),
                    preferred: self.preferred,
                });
                if let Some(selected) = &choice
                    && let Err(error) = selected.destination(game)
                {
                    self.error = error.to_string();
                    choice = None;
                }
                (cancel || choice.is_some(), choice)
            })
            .inner
        });
        (
            response.inner.0 || response.should_close(),
            response.inner.1,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> Game {
        serde_json::from_value(serde_json::json!({
            "id": 4294967294_u32, "name": "Test", "source": "", "build": "",
            "exe": "", "depots": [], "imported": []
        }))
        .unwrap()
    }

    #[test]
    fn legacy_and_custom_locations_survive_reload() {
        let temp = tempfile::tempdir().unwrap();
        let mut game = game();
        assert_eq!(game.folder(), Path::new("games").join(game.id.to_string()));
        game.library_root = Some(temp.path().join("Мои игры"));
        let game: Game = serde_json::from_slice(&serde_json::to_vec(&game).unwrap()).unwrap();
        let folder = game.checked_folder().unwrap();
        assert_eq!(
            folder,
            temp.path().join("Мои игры").join(game.id.to_string())
        );
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("game.exe"), b"test").unwrap();
        let mut game = game;
        game.depots = vec![(1, "123".into())];
        smd_core::services::install_state::save(
            &folder,
            &smd_core::services::install_state::DepotInstall {
                depot_id: "1".into(),
                manifest_id: "123".into(),
                files: vec!["game.exe".into()],
            },
        )
        .unwrap();
        assert!(crate::launch::bind(&mut game));
        assert_eq!(game.exe, "game.exe");
        let choice = Choice {
            root: Some(temp.path().join("other")),
            preferred: false,
        };
        assert!(choice.destination(&game).is_err());
    }

    #[test]
    fn occupied_and_invalid_destinations_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let game = game();
        let choice = Choice {
            root: Some(temp.path().to_owned()),
            preferred: false,
        };
        let folder = choice.destination(&game).unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("existing.txt"), b"keep").unwrap();
        assert!(choice.destination(&game).is_err());
        assert_eq!(fs::read(folder.join("existing.txt")).unwrap(), b"keep");
        assert!(validate_root(Path::new("relative")).is_err());
        assert!(validate_root(&temp.path().join("..")).is_err());
    }

    #[test]
    fn preferred_library_and_other_folders_are_remembered() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("engine/libraries.json");
        let mut libraries = Libraries::load(&file).unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        libraries
            .remember(&file, Some(first.clone()), true)
            .unwrap();
        libraries
            .remember(&file, Some(second.clone()), false)
            .unwrap();
        let mut libraries = Libraries::load(&file).unwrap();
        assert_eq!(libraries.preferred, Some(first.clone()));
        assert_eq!(libraries.folders, [first, second]);
        libraries.remember(&file, None, true).unwrap();
        assert!(Libraries::load(&file).unwrap().preferred.is_none());
    }

    #[test]
    fn installation_dialog_fits_small_window() {
        let ctx = egui::Context::default();
        crate::setup(&ctx);
        let mut picker = Picker {
            locations: Vec::new(),
            selected: 0,
            preferred: false,
            error: String::new(),
            reveal: true,
        };
        let mut game = game();
        game.install_bytes = Some(1024);
        for letter in 'C'..='H' {
            picker.locations.push(Location {
                root: None,
                path: PathBuf::from(format!("{}:\\YASMD\\games", letter)),
                free: Some(1 << 30),
            });
        }
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 520.));
        for frame in 0..3 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    picker.show(ctx, &game);
                },
            );
            if frame == 0 {
                continue;
            }
            let button = output
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(text) = &shape.shape
                        && text.galley.text() == "Install"
                    {
                        return Some(text.galley.rect.translate(text.pos.to_vec2()));
                    }
                    None
                })
                .unwrap();
            assert!(screen.contains_rect(button), "{button:?}");
        }
    }
}
