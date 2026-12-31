use crate::{Game, PANEL, Result};
use eframe::egui::{self, Color32, RichText, Vec2};
use std::{
    fs,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::Path,
    process::Command,
    sync::mpsc,
};

pub struct Page {
    pub complete: bool,
    artwork: Option<egui::TextureHandle>,
    loading: Option<mpsc::Receiver<Option<egui::ColorImage>>>,
    details: Option<mpsc::Receiver<(String, Option<std::path::PathBuf>)>>,
    time_file: Option<std::path::PathBuf>,
    next_tick: std::time::Instant,
    size: String,
    playtime: String,
    pub deleting: bool,
    remove_entry: bool,
}

fn artwork(id: u32) -> Option<egui::ColorImage> {
    let path = Path::new("engine/artwork").join(format!("{id}.jpg"));
    let urls = ["library_hero.jpg", "header.jpg"].map(|name| {
        format!("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/{name}")
    });
    load_image(&path, &urls)
}

fn steam_image_url(url: &str) -> bool {
    [
        "shared.akamai.steamstatic.com",
        "shared.fastly.steamstatic.com",
        "cdn.akamai.steamstatic.com",
        "cdn.cloudflare.steamstatic.com",
    ]
    .iter()
    .any(|host| url.starts_with(&format!("https://{host}/")))
}

fn store_header(id: u32) -> Option<String> {
    let output = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args(["-q", "-fsS", "--max-time", "8", "--max-filesize", "1048576"])
        .arg(format!(
            "https://store.steampowered.com/api/appdetails/?appids={id}&filters=basic"
        ))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let url = body[id.to_string()]["data"]["header_image"].as_str()?;
    steam_image_url(url).then(|| url.to_owned())
}

pub fn banner(id: u32, url: &str) -> Option<egui::ColorImage> {
    let path = Path::new("engine/artwork").join(format!("{id}-banner.jpg"));
    let mut urls = Vec::new();
    if steam_image_url(url) {
        urls.push(url.to_owned());
    }
    urls.push(format!(
        "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg"
    ));
    load_image(&path, &urls).or_else(|| {
        let header = store_header(id)?;
        load_image(&path, &[header])
    })
}

pub fn library_cover(id: u32) -> Option<egui::ColorImage> {
    banner(id, "").or_else(|| {
        let path = Path::new("engine/artwork").join(format!("{id}.jpg"));
        load_image(&path, &[])
    })
}

fn load_image(path: &Path, urls: &[String]) -> Option<egui::ColorImage> {
    let decode = |bytes: &[u8]| {
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(2048);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let rgb = reader.decode().ok()?.into_rgb8();
        Some(egui::ColorImage::from_rgb(
            [rgb.width() as usize, rgb.height() as usize],
            rgb.as_raw(),
        ))
    };
    if let Ok(bytes) = fs::read(&path)
        && let Some(image) = decode(&bytes)
    {
        return Some(image);
    }
    for url in urls {
        let output = Command::new("curl.exe")
            .creation_flags(0x08000000)
            .args([
                "-q",
                "-fsSL",
                "--max-time",
                "12",
                "--max-filesize",
                "8388608",
            ])
            .arg(url)
            .output()
            .ok()?;
        if !output.status.success() {
            continue;
        }
        let Some(image) = decode(&output.stdout) else {
            continue;
        };
        if fs::create_dir_all(path.parent()?).is_ok() {
            let _ = fs::write(path, output.stdout);
        }
        return Some(image);
    }
    None
}

fn time_label(seconds: u64) -> String {
    match seconds {
        0..=59 => tr_format!("{seconds} s", "{seconds} с"),
        60..=3599 => tr_format!("{} min", "{} мин", seconds / 60),
        _ => tr_format!(
            "{} h {} min",
            "{} ч {} мин",
            seconds / 3600,
            seconds / 60 % 60
        ),
    }
}

fn playtime_file(id: u32, root: &Path) -> Option<std::path::PathBuf> {
    let mut saves = std::env::var_os("APPDATA").map(|dir| {
        std::path::PathBuf::from(dir)
            .join("GSE Saves")
            .join(id.to_string())
    });
    if let Some(target) = smd_core::services::emulator::scan_game_dir(root)
        .into_iter()
        .find(|file| file.is_patched)
    {
        let paths =
            smd_core::services::emu_extras::save_folders(Path::new(&target.path), &id.to_string());
        if let Some(path) = paths.first() {
            saves = Some(path.path.clone().into());
        }
    }
    saves.map(|path| path.join("playtime.txt"))
}

fn playtime(path: &Path) -> String {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .map(time_label)
        .unwrap_or_else(|| "—".into())
}

fn install_size(root: &Path) -> String {
    let bytes = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|file| file.len())
        .sum::<u64>();
    if bytes == 0 {
        "—".into()
    } else if bytes < 1 << 30 {
        tr_format!("{:.1} MiB", "{:.1} МиБ", bytes as f64 / 1048576.)
    } else {
        tr_format!("{:.2} GiB", "{:.2} ГиБ", bytes as f64 / 1073741824.)
    }
}

impl Page {
    pub fn new(ctx: &egui::Context, game: &Game) -> Self {
        let id = game.id;
        let root = game.folder();
        let (sender, receiver) = mpsc::channel();
        let artwork_ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(artwork(id));
            artwork_ctx.request_repaint();
        });
        let (sender, details) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send((install_size(&root), playtime_file(id, &root)));
            ctx.request_repaint();
        });
        Self {
            complete: game.depots_complete(),
            artwork: None,
            loading: Some(receiver),
            details: Some(details),
            time_file: None,
            next_tick: std::time::Instant::now(),
            size: "—".into(),
            playtime: "—".into(),
            deleting: false,
            remove_entry: false,
        }
    }

    pub fn hero(&mut self, ui: &mut egui::Ui, name: &str) {
        if let Some(result) = self.loading.as_ref().and_then(|task| task.try_recv().ok()) {
            self.loading = None;
            self.artwork = result.map(|image| {
                ui.ctx()
                    .load_texture("library hero", image, Default::default())
            });
        }
        if let Some((size, time_file)) = self.details.as_ref().and_then(|task| task.try_recv().ok())
        {
            self.size = size;
            self.time_file = time_file;
            self.details = None;
        }
        if let Some(path) = &self.time_file {
            let now = std::time::Instant::now();
            if now >= self.next_tick {
                self.playtime = playtime(path);
                self.next_tick = now + std::time::Duration::from_secs(5);
            }
            ui.ctx()
                .request_repaint_after(self.next_tick.saturating_duration_since(now));
        }
        let width = ui.available_width();
        let height = (width * 0.323)
            .clamp(170., 360.)
            .min(ui.available_height() * 0.5);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), egui::Sense::hover());
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0., PANEL);
        if let Some(texture) = &self.artwork {
            let scale = (width / texture.size_vec2().x).max(height / texture.size_vec2().y);
            let visible = rect.size() / (texture.size_vec2() * scale);
            let uv = egui::Rect::from_center_size(egui::pos2(0.5, 0.5), visible);
            painter.image(texture.id(), rect, uv, Color32::WHITE);
        }
        let mut shade = egui::Mesh::default();
        let top = if self.artwork.is_some() {
            Color32::TRANSPARENT
        } else {
            Color32::from_rgb(39, 78, 111)
        };
        let bottom = Color32::from_rgba_unmultiplied(9, 15, 23, 244);
        shade.colored_vertex(rect.left_top(), top);
        shade.colored_vertex(rect.right_top(), top);
        shade.colored_vertex(rect.right_bottom(), bottom);
        shade.colored_vertex(rect.left_bottom(), bottom);
        shade.add_triangle(0, 1, 2);
        shade.add_triangle(0, 2, 3);
        painter.add(egui::Shape::mesh(shade));
        let title = painter.layout(
            name.to_owned(),
            egui::FontId::proportional((width / 22.).clamp(24., 42.)),
            Color32::WHITE,
            width - 48.,
        );
        let position = egui::pos2(rect.left() + 24., rect.bottom() - title.size().y - 22.);
        painter.galley(position, title, Color32::WHITE);
    }

    pub fn stats(
        &self,
        ui: &mut egui::Ui,
        installed: bool,
        incomplete: bool,
        update: bool,
        starting: bool,
        running: bool,
    ) {
        for (label, value) in [
            (tr!("Playtime", "Время в игре"), self.playtime.as_str()),
            (tr!("On disk", "На диске"), self.size.as_str()),
            (
                tr!("Status", "Состояние"),
                if starting {
                    tr!("Launching…", "Запускается…")
                } else if running {
                    tr!("Running", "Запущено")
                } else if update {
                    tr!("Update available", "Есть обновление")
                } else if installed {
                    tr!("Installed", "Установлена")
                } else if incomplete {
                    tr!("Download incomplete", "Загрузка не завершена")
                } else {
                    tr!("Not installed", "Не установлена")
                },
            ),
        ] {
            if value == "—" && !installed {
                continue;
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(label)
                        .size(12.)
                        .color(Color32::from_rgb(157, 176, 195)),
                );
                ui.label(RichText::new(value).size(16.).strong());
            });
        }
    }

    pub fn confirm(&mut self, ctx: &egui::Context, game: &Game) -> Option<bool> {
        if !self.deleting {
            return None;
        }
        let installed = game.folder().exists();
        let response = egui::Modal::new(egui::Id::new("remove_game")).show(ctx, |ui| {
            ui.set_width(380.);
            ui.heading(tr_format!("Delete “{}”?", "Удалить «{}»?", game.name));
            ui.add_space(8.);
            if installed {
                ui.label(tr_format!("The folder {} and its patches and local saves will move to the Windows Recycle Bin.", "Папка {} будет отправлена в корзину Windows вместе с патчами и локальными сохранениями внутри неё.", game.folder().display()));
                ui.checkbox(&mut self.remove_entry, tr!("Also remove the game from the library", "Также убрать игру из библиотеки"));
            } else {
                ui.label(tr!("The game entry will be removed from the library.", "Запись игры будет удалена из библиотеки."));
            }
            ui.add_space(12.);
            ui.horizontal(|ui| {
                let cancel = ui.button(tr!("Cancel", "Отмена")).clicked();
                let delete = ui.add(egui::Button::new(tr!("Delete", "Удалить")).fill(Color32::from_rgb(153, 49, 56))).clicked();
                (cancel, delete)
            }).inner
        });
        if response.inner.0 || response.should_close() || response.inner.1 {
            self.deleting = false;
        }
        let remove = response.inner.1.then_some(!installed || self.remove_entry);
        if !self.deleting {
            self.remove_entry = false;
        }
        remove
    }
}

fn recycle(path: &Path) -> Result<()> {
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, SHFILEOPSTRUCTW, SHFileOperationW,
    };
    let mut name: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    name.extend([0, 0]);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: name.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: FOF_ALLOWUNDO as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // The UTF-16 path remains valid until the synchronous shell call returns.
    let result = unsafe { SHFileOperationW(&mut operation) };
    if operation.fAnyOperationsAborted != 0 {
        return Err(tr!("Deletion cancelled", "Удаление отменено").into());
    }
    if result != 0 || path.try_exists()? {
        return Err(tr_format!(
            "Could not delete {} (code {result})",
            "Не удалось удалить {} (код {result})",
            path.display()
        )
        .into());
    }
    Ok(())
}

pub fn remove(game: &mut Game, remove_entry: bool) -> Result<()> {
    let dir = game.checked_folder()?;
    if dir.try_exists()? {
        if !dir.is_dir() {
            return Err(tr!("Check the game folder path", "Проверьте путь к папке игры").into());
        }
        recycle(&dir)?;
    }
    if remove_entry {
        let file = Path::new("library").join(format!("{}.json", game.id));
        recycle(&file)?;
    } else {
        game.exe.clear();
        crate::save(game)?;
    }
    Ok(())
}
