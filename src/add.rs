use crate::{BLUE, PANEL, Result, SearchItem, app_info, page, search_games};
use eframe::egui::{self, Color32, RichText};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap, os::windows::process::CommandExt, path::PathBuf, process::Command,
    sync::mpsc,
};

pub fn windows_manifest(info: &Value) -> Option<&str> {
    let os = info["config"]["oslist"].as_str().unwrap_or_default();
    if !os.is_empty() && !os.split(',').any(|os| os.trim() == "windows") {
        return None;
    }
    info["manifests"]["public"]["gid"].as_str()
}

pub fn dlc_id(info: &Value) -> Option<u32> {
    let id = &info["dlcappid"];
    id.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| u32::try_from(id.as_u64()?).ok())
        .filter(|id| *id != 0)
}

#[derive(Default)]
struct Dlc {
    name: String,
    depots: Vec<u32>,
    bytes: u64,
    enabled: bool,
}

fn options(app: &Value) -> BTreeMap<u32, Dlc> {
    let mut list = BTreeMap::new();
    if let Some(ids) = app["extended"]["listofdlc"].as_str() {
        for id in ids.split(',').filter_map(|s| s.trim().parse::<u32>().ok()) {
            list.insert(id, Dlc::default());
        }
    }
    if let Some(depots) = app["depots"].as_object() {
        for (key, info) in depots {
            let Ok(depot) = key.parse::<u32>() else {
                continue;
            };
            let Some(id) = dlc_id(info) else { continue };
            let dlc = list.entry(id).or_default();
            if windows_manifest(info).is_some() {
                dlc.depots.push(depot);
                dlc.enabled = true;
                dlc.bytes += info["manifests"]["public"]["size"]
                    .as_str()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or_default();
            }
        }
    }
    list
}

pub fn listed_only(app: &Value) -> Vec<u32> {
    options(app)
        .into_iter()
        .filter_map(|(id, item)| item.depots.is_empty().then_some(id))
        .collect()
}

fn names(id: u32) -> Option<Vec<SearchItem>> {
    let response = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args(["-q", "-fsS", "--max-time", "8"])
        .arg(format!(
            "https://store.steampowered.com/api/dlcforapp/?appid={id}&l={}",
            crate::language::steam()
        ))
        .output()
        .ok()?;
    if !response.status.success() {
        return None;
    }
    let mut data: Value = serde_json::from_slice(&response.stdout).ok()?;
    serde_json::from_value(data["dlc"].take()).ok()
}

struct Preview {
    id: u32,
    title: String,
    dlcs: BTreeMap<u32, Dlc>,
    file: Option<PathBuf>,
    warning: Option<String>,
    base_bytes: u64,
}

impl Preview {
    fn load(id: u32, file: Option<PathBuf>) -> Result<Self> {
        let app = match app_info(id) {
            Ok(app) => app,
            Err(error) if file.is_some() => {
                return Ok(Self {
                    id,
                    title: format!("App {id}"),
                    dlcs: BTreeMap::new(),
                    file,
                    warning: Some(tr_format!(
                        "{} · Import without selecting DLC",
                        "{} · Доступен импорт без выбора DLC",
                        error
                    )),
                    base_bytes: 0,
                });
            }
            Err(error) => return Err(error),
        };
        Ok(Self::from_catalog(id, file, &app))
    }

    fn from_catalog(id: u32, file: Option<PathBuf>, app: &Value) -> Self {
        let title = app["common"]["name"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("App {id}"));
        let base_bytes = app["depots"]
            .as_object()
            .into_iter()
            .flat_map(|depots| depots.values())
            .filter(|info| windows_manifest(info).is_some() && dlc_id(info).is_none())
            .filter_map(|info| {
                info["manifests"]["public"]["size"]
                    .as_str()?
                    .parse::<u64>()
                    .ok()
            })
            .sum();
        let mut dlcs = options(app);
        if !dlcs.is_empty()
            && let Some(items) = names(id)
        {
            for item in items {
                if let Some(dlc) = dlcs.get_mut(&item.id) {
                    dlc.name = item.name;
                }
            }
        }
        Self {
            id,
            title,
            dlcs,
            file,
            warning: None,
            base_bytes,
        }
    }

    fn size(&self) -> String {
        let bytes = self.base_bytes
            + self
                .dlcs
                .values()
                .filter(|item| item.enabled)
                .map(|item| item.bytes)
                .sum::<u64>();
        if bytes >= 1 << 30 {
            tr_format!("{:.2} GiB", "{:.2} ГиБ", bytes as f64 / 1073741824.)
        } else {
            tr_format!("{:.1} MiB", "{:.1} МиБ", bytes as f64 / 1048576.)
        }
    }

    fn restore_selection(&mut self, game: &crate::Game) {
        for (id, item) in &mut self.dlcs {
            item.enabled = if item.depots.is_empty() {
                game.listed_dlc.contains(id)
            } else {
                !game.excluded_dlc.contains(id)
            };
        }
    }

    fn selection(&self) -> (Vec<u32>, Vec<u32>) {
        let excluded = self
            .dlcs
            .iter()
            .filter(|(_, item)| !item.enabled && !item.depots.is_empty())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        let listed = self
            .dlcs
            .iter()
            .filter(|(_, item)| item.enabled && item.depots.is_empty())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        (excluded, listed)
    }

    fn import(&self, source: &str) -> (&'static str, Value) {
        let (excluded, listed) = self.selection();
        let mut input = json!({
            "id": self.id.to_string(),
            "excluded_dlc": excluded,
            "listed_dlc": listed,
        });
        if let Some(file) = &self.file {
            input["file"] = json!(file);
            ("/import", input)
        } else {
            input["source"] = json!(source);
            ("/hub", input)
        }
    }

    fn choices(&mut self, ui: &mut egui::Ui, installed: Option<&[u32]>) {
        if let Some(warning) = &self.warning {
            ui.label(warning);
            return;
        }
        if self.dlcs.is_empty() {
            ui.label(tr!("No DLC found", "Дополнений не найдено"));
            return;
        }
        let count = self.dlcs.values().filter(|item| item.enabled).count();
        let total = self.dlcs.len();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(tr_format!(
                    "DLC ({count} of {total})",
                    "Дополнения ({count} из {total})"
                ))
                .size(18.)
                .strong(),
            );
            if ui.button(tr!("Select all", "Выбрать все")).clicked() {
                for item in self.dlcs.values_mut() {
                    item.enabled = true;
                }
            }
            if ui.button(tr!("Deselect all", "Снять все")).clicked() {
                for item in self.dlcs.values_mut() {
                    item.enabled = false;
                }
            }
        });
        ui.add_space(6.);
        ui.spacing_mut().item_spacing.y = 5.;
        for (id, item) in &mut self.dlcs {
            let title = if item.name.is_empty() {
                format!("DLC {id}")
            } else {
                item.name.clone()
            };
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut item.enabled, title);
                if let Some(installed) = installed
                    && !item.depots.is_empty()
                {
                    let state = match (installed.contains(id), item.enabled) {
                        (true, false) => tr!("To be removed", "Будет удалено"),
                        (false, true) => tr!("To be downloaded", "Будет скачано"),
                        (true, true) => tr!("Installed", "Установлено"),
                        (false, false) => tr!("Not installed", "Не установлено"),
                    };
                    ui.label(RichText::new(state).color(BLUE));
                }
                let info = if item.depots.is_empty() {
                    tr!(
                        "Listed only · No files to download",
                        "Только в списке · без загрузки файлов"
                    )
                    .into()
                } else if item.bytes > 0 {
                    tr_format!("{:.1} MiB", "{:.1} МиБ", item.bytes as f64 / 1048576.)
                } else {
                    format!("AppID {id}")
                };
                ui.label(
                    RichText::new(info)
                        .size(12.)
                        .color(Color32::from_rgb(157, 176, 195)),
                );
            });
        }
    }
}

pub enum Change {
    Save {
        catalog: Value,
        excluded: Vec<u32>,
        listed: Vec<u32>,
    },
    Install(Vec<u32>),
}

pub struct Manager {
    pending: mpsc::Receiver<std::result::Result<(Preview, Option<Value>), String>>,
    preview: Option<Preview>,
    catalog: Option<Value>,
    initial: Vec<u32>,
    error: Option<String>,
}

impl Manager {
    pub fn open(ctx: &egui::Context, game: &crate::Game) -> Self {
        let game = game.clone();
        let (sender, pending) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = app_info(game.id)
                .map(|catalog| {
                    let mut preview = Preview::from_catalog(game.id, None, &catalog);
                    preview.restore_selection(&game);
                    let records = smd_core::services::install_state::installed(&game.folder());
                    if !crate::update::base_installed(&game, &catalog, &records) {
                        return (preview, Some(catalog));
                    }
                    for item in preview
                        .dlcs
                        .values_mut()
                        .filter(|item| !item.depots.is_empty())
                    {
                        item.enabled = item.depots.iter().any(|depot| {
                            records
                                .iter()
                                .any(|record| record.depot_id == depot.to_string())
                        });
                    }
                    (preview, None)
                })
                .map_err(|error| error.to_string());
            let _ = sender.send(result);
            ctx.request_repaint();
        });
        Self {
            pending,
            preview: None,
            catalog: None,
            initial: Vec::new(),
            error: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> (bool, Option<Change>) {
        if let Ok(result) = self.pending.try_recv() {
            match result {
                Ok((preview, catalog)) => {
                    self.initial = preview
                        .dlcs
                        .iter()
                        .filter_map(|(id, item)| item.enabled.then_some(*id))
                        .collect();
                    self.catalog = catalog;
                    self.preview = Some(preview);
                }
                Err(error) => self.error = Some(error),
            }
        }
        let response = egui::Modal::new(egui::Id::new("manage_dlc")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.).min(580.));
            let mut selected = None;
            if let Some(preview) = &mut self.preview {
                ui.add(egui::Label::new(RichText::new(&preview.title).heading()).truncate());
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 260.).max(100.))
                    .show(ui, |ui| {
                        preview.choices(
                            ui,
                            self.catalog.is_none().then_some(self.initial.as_slice()),
                        );
                    });
                let chosen = preview
                    .dlcs
                    .iter()
                    .filter(|(_, item)| item.enabled)
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>();
                let changed = self.initial != chosen;
                let remove = self
                    .initial
                    .iter()
                    .filter(|id| !chosen.contains(id) && !preview.dlcs[id].depots.is_empty())
                    .count();
                let add = chosen
                    .iter()
                    .filter(|id| !self.initial.contains(id) && !preview.dlcs[id].depots.is_empty())
                    .count();
                if changed {
                    ui.separator();
                    if self.catalog.is_some() {
                        ui.label(tr!(
                            "Selected DLC will be included in the installation.",
                            "Выбранные дополнения будут учтены при установке."
                        ));
                    } else if remove + add > 0 {
                        ui.label(tr_format!(
                            "Download · {add}    Remove · {remove}",
                            "Скачать · {add}    Удалить · {remove}"
                        ));
                    } else {
                        ui.label(tr!(
                            "Only the DLC list will change",
                            "Изменится только список дополнений"
                        ));
                    }
                    let label = if self.catalog.is_some() {
                        tr!("Save selection", "Сохранить выбор")
                    } else {
                        tr!("Apply changes", "Применить изменения")
                    };
                    if ui.add(crate::theme::primary(label)).clicked() {
                        selected = Some(if let Some(catalog) = self.catalog.take() {
                            let (excluded, listed) = preview.selection();
                            Change::Save {
                                catalog,
                                excluded,
                                listed,
                            }
                        } else {
                            Change::Install(chosen)
                        });
                    }
                }
            } else if let Some(error) = &self.error {
                ui.label(error);
            } else {
                ui.spinner();
                ui.label(tr!("Fetching DLC list…", "Получение списка дополнений…"));
            }
            (ui.button(tr!("Cancel", "Отмена")).clicked(), selected)
        });
        (
            response.should_close() || response.inner.0 || response.inner.1.is_some(),
            response.inner.1,
        )
    }
}

fn featured() -> Result<Vec<SearchItem>> {
    let output = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args([
            "-q",
            "-fsS",
            "--max-time",
            "10",
            &format!(
                "https://store.steampowered.com/api/featured/?cc=US&l={}",
                crate::language::steam()
            ),
        ])
        .output()?;
    if !output.status.success() {
        return Err(tr!(
            "Steam featured games unavailable",
            "Подборка Steam недоступна"
        )
        .into());
    }
    let data: Value = serde_json::from_slice(&output.stdout)?;
    let mut items = Vec::new();
    if let Some(entries) = data["featured_win"].as_array() {
        for entry in entries {
            if entry["type"].as_u64() != Some(0) {
                continue;
            }
            let Ok(mut item) = serde_json::from_value::<SearchItem>(entry.clone()) else {
                continue;
            };
            if items.iter().any(|other: &SearchItem| other.id == item.id) {
                continue;
            }
            item.tiny_image = entry["large_capsule_image"]
                .as_str()
                .unwrap_or_default()
                .into();
            items.push(item);
        }
    }
    Ok(items)
}

enum Reply {
    Results(Vec<SearchItem>),
    Preview(Preview),
}

#[derive(Default)]
pub struct Panel {
    query: String,
    due: Option<std::time::Instant>,
    selected: usize,
    featured: bool,
    initial: bool,
    active: Option<u32>,
    in_library: bool,
    move_to: Option<usize>,
    keyboard: bool,
    focus: bool,
    error: Option<String>,
    banners: BTreeMap<u32, egui::TextureHandle>,
    images: Option<mpsc::Receiver<(u32, egui::ColorImage)>>,
    results: Vec<SearchItem>,
    preview: Option<Preview>,
    pending: Option<mpsc::Receiver<std::result::Result<Reply, String>>>,
    source: Option<&'static str>,
}

impl Panel {
    pub fn focus_search(&mut self) {
        self.focus = true;
    }

    fn request(
        &mut self,
        ctx: &egui::Context,
        task: impl FnOnce() -> Result<Reply> + Send + 'static,
    ) {
        self.preview = None;

        self.error = None;
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(task().map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
    }

    pub fn file(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.initial = true;
        self.active = None;
        self.results.clear();
        self.due = None;
        self.images = None;
        self.banners.clear();
        self.query.clear();
        self.request(ctx, move || {
            let (_, manifest) = crate::local_manifest(&path)?;
            let id = *manifest
                .ids
                .first()
                .ok_or(tr!("No AppID in the manifest", "В манифесте нет AppID"))?;
            Ok(Reply::Preview(Preview::load(id, Some(path))?))
        });
    }

    pub fn poll(&mut self, ctx: &egui::Context, games: &[crate::Game]) {
        let Some(reply) = self.pending.as_ref().and_then(|task| task.try_recv().ok()) else {
            return;
        };
        self.pending = None;
        match reply {
            Ok(Reply::Results(items)) => {
                self.results = items;
                self.active = None;
                self.selected = 0;
                self.keyboard = false;
                let (sender, receiver) = mpsc::channel();
                self.images = Some(receiver);
                let jobs = self
                    .results
                    .iter()
                    .map(|item| (item.id, item.tiny_image.clone()))
                    .collect::<Vec<_>>();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    for (id, url) in jobs {
                        if let Some(image) = page::banner(id, &url) {
                            if sender.send((id, image)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                });
                if self.results.is_empty() {
                    self.error = Some(tr!("No games found", "Игры не найдены").into());
                }
            }
            Ok(Reply::Preview(mut preview)) => {
                let existing = games.iter().find(|game| game.id == preview.id);
                self.in_library = existing.is_some();
                if let Some(game) = existing {
                    if matches!(game.source.as_str(), "Hubcap" | "Ryuu") {
                        self.source = if game.source == "Hubcap" {
                            Some("Hubcap")
                        } else {
                            Some("Ryuu")
                        };
                    }
                    preview.restore_selection(game);
                }
                self.active = Some(preview.id);
                if self.source.is_none()
                    && preview.file.is_none()
                    && let (Ok(hubcap), Ok(ryuu)) = (
                        crate::settings::read("YASMD_HUBCAP"),
                        crate::settings::read("YASMD_RYUU"),
                    )
                {
                    self.source = match (hubcap.is_empty(), ryuu.is_empty()) {
                        (false, true) => Some("Hubcap"),
                        (true, false) => Some("Ryuu"),
                        _ => None,
                    };
                }
                if !self.banners.contains_key(&preview.id) && self.results.is_empty() {
                    let id = preview.id;
                    let (sender, receiver) = mpsc::channel();
                    self.images = Some(receiver);
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        if let Some(image) = page::banner(id, "") {
                            let _ = sender.send((id, image));
                            ctx.request_repaint();
                        }
                    });
                }
                self.preview = Some(preview);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn browse(&mut self, ctx: &egui::Context) {
        self.featured = self.query.trim().is_empty();
        self.active = None;
        self.results.clear();
        self.banners.clear();
        self.images = None;
        self.keyboard = false;
        let query = self.query.trim().to_owned();
        self.request(ctx, move || {
            Ok(Reply::Results(if query.is_empty() {
                featured()?
            } else {
                search_games(&query)?
            }))
        });
    }

    fn select(&mut self, id: u32, ctx: &egui::Context) {
        self.source = None;
        self.active = Some(id);
        self.keyboard = false;
        self.due = None;
        self.request(ctx, move || Ok(Reply::Preview(Preview::load(id, None)?)));
    }

    fn search(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if !self.initial {
            self.initial = true;
            self.focus = true;
            self.browse(&ctx);
        }
        let columns = Self::columns(ui.available_width());
        let mut enter = false;
        let mut submit = false;
        ui.spacing_mut().item_spacing.y = 12.;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.;
            let field = crate::theme::search_field(
                ui,
                &mut self.query,
                tr!("Game title or AppID", "Название игры или AppID"),
                ui.available_width() - 246.,
                44.,
            );
            if self.focus {
                field.request_focus();
                self.focus = false;
            }
            if field.changed() {
                self.active = None;
                self.results.clear();
                self.banners.clear();
                self.images = None;
                self.preview = None;
                self.keyboard = false;
                self.pending = None;
                self.error = None;
                self.selected = 0;
                let query = self.query.trim();
                self.due = (query.parse::<u32>().is_err()
                    && (query.is_empty() || query.chars().count() > 1))
                    .then(|| std::time::Instant::now() + std::time::Duration::from_millis(350));
            }
            if field.has_focus() && !self.results.is_empty() {
                let old = self.selected;
                if ui.input(|input| input.key_pressed(egui::Key::ArrowRight)) {
                    self.selected = (self.selected + 1).min(self.results.len() - 1);
                }
                if ui.input(|input| input.key_pressed(egui::Key::ArrowLeft)) {
                    self.selected = self.selected.saturating_sub(1);
                }
                if ui.input(|input| input.key_pressed(egui::Key::ArrowDown)) {
                    self.selected = (self.selected + columns).min(self.results.len() - 1);
                }
                if ui.input(|input| input.key_pressed(egui::Key::ArrowUp)) {
                    self.selected = self.selected.saturating_sub(columns);
                }
                if old != self.selected {
                    self.move_to = Some(self.selected);
                    self.keyboard = true;
                }
            }
            enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if field.lost_focus()
                && ui.input(|input| input.key_pressed(egui::Key::Tab))
                && !self.featured
                && !self.results.is_empty()
            {
                self.query = self.results[self.selected].name.clone();
                self.browse(&ctx);
                field.request_focus();
            }
            submit = ui
                .add_sized([86., 44.], crate::theme::primary(tr!("Search", "Найти")))
                .clicked();
            if ui
                .add_sized(
                    [140., 44.],
                    egui::Button::new(tr!("Import .lua / .st", "Импорт .lua / .st")),
                )
                .clicked()
                && let Some(file) = rfd::FileDialog::new()
                    .add_filter(tr!("Manifest", "Манифест"), &["lua", "st"])
                    .pick_file()
            {
                self.file(&ctx, file);
            }
        });
        if enter || submit {
            self.due = None;
            if enter && !self.results.is_empty() && (!self.featured || self.keyboard) {
                self.select(self.results[self.selected].id, &ctx);
            } else if let Ok(id) = self.query.trim().parse::<u32>() {
                self.select(id, &ctx);
            } else {
                self.browse(&ctx);
            }
        }
        if let Some(due) = self.due {
            let time = due.saturating_duration_since(std::time::Instant::now());
            if time.is_zero() {
                self.due = None;
                self.browse(&ctx);
            } else {
                ctx.request_repaint_after(time);
            }
        }
    }

    fn columns(width: f32) -> usize {
        ((width + 16.) / 226.).floor().clamp(1., 5.) as usize
    }

    pub(crate) fn cover(ui: &egui::Ui, image: Option<&egui::TextureHandle>, rect: egui::Rect) {
        if let Some(image) = image {
            let scale =
                (rect.width() / image.size_vec2().x).max(rect.height() / image.size_vec2().y);
            let uv = egui::Rect::from_center_size(
                egui::pos2(0.5, 0.5),
                rect.size() / (image.size_vec2() * scale),
            );
            ui.painter().image(image.id(), rect, uv, Color32::WHITE);
        } else {
            ui.painter().rect_filled(rect, 4., PANEL);
        }
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        let title = if self.featured {
            tr!("Featured", "В центре внимания")
        } else {
            tr!("Search results", "Результаты поиска")
        };
        ui.label(
            RichText::new(title)
                .size(19.)
                .strong()
                .color(Color32::WHITE),
        );
        let columns = Self::columns(ui.available_width());
        let gap = 16.;
        let width = (ui.available_width() - gap * (columns - 1) as f32) / columns as f32;
        let height = width / 2.08;
        let mut clicked = None;
        let move_to = self.move_to.take();
        egui::ScrollArea::vertical()
            .id_salt(("game_grid", &self.query))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 18.;
                for (row, items) in self.results.chunks(columns).enumerate() {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (column, item) in items.iter().enumerate() {
                            let index = row * columns + column;
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(width, height + 54.),
                                egui::Sense::click(),
                            );
                            let focused =
                                move_to == Some(index) || self.selected == index && self.keyboard;
                            let highlight = response.hovered() || response.has_focus() || focused;
                            let cover =
                                egui::Rect::from_min_size(rect.min, egui::vec2(width, height));
                            let painter = ui.painter();
                            painter.rect_filled(rect, 5., PANEL);
                            Self::cover(ui, self.banners.get(&item.id), cover);
                            if !self.banners.contains_key(&item.id) {
                                painter.text(
                                    cover.center(),
                                    egui::Align2::CENTER_CENTER,
                                    item.name.chars().next().unwrap_or('?'),
                                    egui::FontId::proportional(32.),
                                    crate::theme::MUTED,
                                );
                            }
                            if highlight {
                                painter.rect_stroke(
                                    rect,
                                    5.,
                                    egui::Stroke::new(2.0_f32, BLUE),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let color = if highlight { BLUE } else { Color32::WHITE };
                            let mut job = egui::text::LayoutJob::simple(
                                item.name.clone(),
                                egui::FontId::proportional(16.),
                                color,
                                width - 24.,
                            );
                            job.wrap.max_rows = 2;
                            let title = painter.layout_job(job);
                            painter.galley(rect.min + egui::vec2(12., height + 5.), title, color);
                            if move_to == Some(index) {
                                response.scroll_to_me(None);
                            }
                            if response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!("{}\nAppID {}", item.name, item.id))
                                .clicked()
                            {
                                clicked = Some((index, item.id));
                            }
                        }
                    });
                }
            });
        if let Some((index, id)) = clicked {
            self.selected = index;
            self.select(id, ui.ctx());
        }
    }

    fn detail(&mut self, ui: &mut egui::Ui) -> Option<(&'static str, Value)> {
        let mut action = None;
        let preview = self.preview.as_mut()?;
        let height = ui.available_height();
        let width = ui.available_width();
        let footer = 72.;
        let content = (height - footer - 12.).max(40.);
        egui::ScrollArea::vertical()
            .id_salt(("preview", preview.id))
            .max_height(content)
            .show(ui, |ui| {
                ui.set_min_width(width);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 20.;
                    let cover_width = (width * 0.39).min(380.);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(cover_width, cover_width / 2.08),
                        egui::Sense::hover(),
                    );
                    Self::cover(ui, self.banners.get(&preview.id), rect);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&preview.title)
                                .size(23.)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new(format!("AppID {}", preview.id))
                                .color(Color32::from_rgb(157, 176, 195)),
                        );
                        if let Some(file) = &preview.file {
                            ui.label(file.file_name().unwrap_or_default().to_string_lossy());
                        } else {
                            ui.label(
                                RichText::new(tr!("Manifest source", "Источник манифеста"))
                                    .color(crate::theme::MUTED),
                            );
                            ui.horizontal(|ui| {
                                for source in ["Hubcap", "Ryuu"] {
                                    let selected = self.source == Some(source);
                                    let button = egui::Button::new(RichText::new(source).color(
                                        if selected {
                                            Color32::BLACK
                                        } else {
                                            Color32::WHITE
                                        },
                                    ))
                                    .fill(if selected { BLUE } else { PANEL });
                                    if ui.add_sized([94., 34.], button).clicked() {
                                        self.source = Some(source);
                                    }
                                }
                            });
                        }
                    });
                });
                ui.separator();
                preview.choices(ui, None);
            });
        ui.allocate_space(egui::vec2(0., (ui.available_height() - footer).max(0.)));
        ui.separator();
        ui.horizontal(|ui| {
            if preview.base_bytes > 0 {
                ui.label(
                    RichText::new(tr_format!("On disk  {}", "На диске  {}", preview.size()))
                        .size(15.)
                        .strong(),
                )
                .on_hover_text(tr!(
                    "Disk space with selected DLC",
                    "Размер на диске с выбранными дополнениями"
                ));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let enabled = preview.file.is_some() || self.source.is_some();
                let label = if !enabled {
                    tr!("Choose a source", "Выберите источник")
                } else if self.in_library {
                    tr!("Refresh manifest", "Обновить манифест")
                } else {
                    tr!("Add to library", "Добавить в библиотеку")
                };
                if ui
                    .add_enabled(
                        enabled,
                        crate::theme::primary(label).min_size(egui::vec2(214., 40.)),
                    )
                    .clicked()
                {
                    action = Some(preview.import(self.source.unwrap_or_default()));
                }
            });
        });
        action
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<(&'static str, Value)> {
        for (id, image) in self.images.iter().flat_map(|rx| rx.try_iter()) {
            self.banners.insert(
                id,
                ui.ctx()
                    .load_texture(format!("banner-{id}"), image, Default::default()),
            );
        }
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(22, 18))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.;
                if self.active.is_some() || self.preview.is_some() {
                    let back = if self.results.is_empty() {
                        tr!("← Back to search", "← К поиску")
                    } else {
                        tr!("← Back to results", "← К результатам")
                    };
                    if ui.button(back).clicked()
                        || ui.input(|input| input.key_pressed(egui::Key::Escape))
                    {
                        self.active = None;
                        self.preview = None;
                        self.pending = None;
                        self.error = None;
                        self.focus = true;
                        self.move_to = Some(self.selected);
                        if self.results.is_empty() && self.query.is_empty() {
                            self.browse(ui.ctx());
                        }
                        return None;
                    }
                    if self.preview.is_some() {
                        return self.detail(ui);
                    }
                } else {
                    crate::theme::heading(ui, tr!("Add game", "Добавить игру"));
                    self.search(ui);
                    ui.add_space(6.);
                }
                if let Some(error) = &self.error {
                    ui.label(RichText::new(error).color(Color32::LIGHT_RED));
                    if let Some(id) = self.active
                        && ui.button(tr!("Retry", "Повторить")).clicked()
                    {
                        self.select(id, ui.ctx());
                    }
                } else if self.pending.is_some() || self.due.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(tr!("Loading Steam data…", "Загрузка данных Steam…"))
                                .color(crate::theme::MUTED),
                        );
                    });
                } else if !self.results.is_empty() {
                    self.list(ui);
                } else if !self.query.is_empty() {
                    ui.label(
                        RichText::new(tr!("Press Search or Enter", "Нажмите «Найти» или Enter"))
                            .color(crate::theme::MUTED),
                    );
                }
                None
            })
            .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_dlc_selection_round_trips_before_installation() {
        let catalog = json!({
            "extended": {"listofdlc":"200,300,400"},
            "depots": {
                "10": {"manifests":{"public":{"gid":"101","size":"10"}}},
                "20": {"dlcappid":"200","manifests":{"public":{"gid":"201","size":"20"}}},
                "30": {"dlcappid":"300","manifests":{"public":{"gid":"301","size":"30"}}}
            }
        });
        let game: crate::Game = serde_json::from_value(json!({
            "id":1, "name":"Test", "source":"Hubcap", "build":"","exe":"",
            "depots":[[10,"101"],[30,"301"]], "imported":[], "excluded_dlc":[200],
            "related_apps":[300,999], "listed_dlc":[400]
        }))
        .unwrap();
        let mut preview = Preview {
            id: 1,
            title: game.name.clone(),
            file: None,
            warning: None,
            base_bytes: 10,
            dlcs: options(&catalog),
        };
        preview.restore_selection(&game);
        assert_eq!(preview.selection(), (vec![200], vec![400]));
        preview.dlcs.get_mut(&200).unwrap().enabled = true;
        preview.dlcs.get_mut(&300).unwrap().enabled = false;
        let (excluded, listed) = preview.selection();
        let updated = crate::plan_dlc(&game, &catalog, excluded, listed).unwrap();
        assert_eq!(updated.selected_dlc, [200]);
        assert_eq!(updated.related_apps, [200, 999]);
        assert_eq!(updated.install_bytes, Some(30));
        assert_eq!(updated.depots, [(10, "101".into()), (20, "201".into())]);
        let saved: crate::Game = serde_json::from_value(json!(updated)).unwrap();
        preview.restore_selection(&saved);
        assert_eq!(preview.selection(), (vec![300], vec![400]));
        assert!(!crate::update::base_installed(&saved, &catalog, &[]));
        let record = smd_core::services::install_state::DepotInstall {
            depot_id: "10".into(),
            manifest_id: "101".into(),
            files: Vec::new(),
        };
        assert!(crate::update::base_installed(&saved, &catalog, &[record]));
    }

    #[test]
    fn depotless_dlc_responds_to_individual_and_bulk_clicks() {
        let ctx = egui::Context::default();
        let mut preview = Preview {
            id: 2694490,
            title: "Path of Exile 2".into(),
            dlcs: options(&json!({"extended":{"listofdlc":"3349410,3349420"}})),
            file: None,
            warning: None,
            base_bytes: 4096,
        };
        let mut click = |label: &str| {
            let mut draw = |events| {
                ctx.run(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| preview.choices(ui, None));
                    },
                )
            };
            let pos = draw(vec![])
                .shapes
                .into_iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(text) = shape.shape
                        && text.galley.text() == label
                    {
                        return Some(text.pos + text.galley.size() / 2.);
                    }
                    None
                })
                .unwrap();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: egui::Modifiers::NONE,
            };
            draw(vec![
                egui::Event::PointerMoved(pos),
                button(true),
                button(false),
            ]);
            preview.import("Hubcap").1
        };
        assert_eq!(click("Select all")["listed_dlc"], json!([3349410, 3349420]));
        assert_eq!(click("Deselect all")["listed_dlc"], json!([]));
        let input = click("DLC 3349410");
        assert_eq!(input["listed_dlc"], json!([3349410]));
        assert_eq!(input["excluded_dlc"], json!([]));
    }

    #[test]
    fn returning_to_grid_preserves_selection_and_query() {
        let ctx = egui::Context::default();
        let mut panel = Panel {
            initial: true,
            active: Some(2),
            selected: 1,
            query: "Game".into(),
            results: (1..=3)
                .map(|id| SearchItem {
                    id,
                    name: format!("Game {id}"),
                    tiny_image: String::new(),
                })
                .collect(),
            ..Default::default()
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(865., 620.),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                panel.show(ui);
            });
        });
        assert_eq!(panel.active, None);
        assert_eq!(panel.move_to, Some(1));
        assert_eq!(panel.query, "Game");
        assert_eq!(panel.results.len(), 3);
    }

    #[test]
    fn add_button_fits_in_library_at_minimum_and_default_widths() {
        for width in [545., 865.] {
            let ctx = egui::Context::default();
            let mut panel = Panel {
                initial: true,
                active: Some(1),
                source: Some("Hubcap"),
                results: vec![SearchItem {
                    name: "Game".into(),
                    id: 1,
                    tiny_image: String::new(),
                }],
                preview: Some(Preview {
                    id: 1,
                    title: "Game".into(),
                    base_bytes: 4096,
                    dlcs: BTreeMap::new(),
                    warning: None,
                    file: None,
                }),
                ..Default::default()
            };
            for _ in 0..2 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 420.),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::new())
                            .show(ctx, |ui| {
                                panel.show(ui);
                            });
                    },
                );
                let button = output
                    .shapes
                    .iter()
                    .find_map(|shape| {
                        if let egui::Shape::Text(text) = &shape.shape
                            && text.galley.text() == "Add to library"
                        {
                            return Some(text.galley.rect.translate(text.pos.to_vec2()));
                        }
                        None
                    })
                    .unwrap();
                assert!(
                    button.right() <= width && button.bottom() <= 420.,
                    "width {width}, button {button:?}"
                );
            }
        }
    }
}
