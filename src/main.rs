#![windows_subsystem = "windows"]
#[macro_use]
mod language;
mod add;
mod download;
mod exe_check;
mod hub;
mod launch;
mod news;
mod page;
mod patches;
mod settings;
mod storage;
mod theme;
mod update;
use eframe::egui::{self, Color32, RichText};
use serde::Serialize;
use serde_json::{Value, json};
use std::os::windows::process::CommandExt;
use std::sync::mpsc::{self, Receiver};
use std::{
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::Command,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Serialize, serde::Deserialize)]
struct Game {
    id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install_bytes: Option<u64>,
    name: String,
    source: String,
    build: String,
    exe: String,
    #[serde(default)]
    launch: Vec<String>,
    #[serde(default)]
    related_apps: Vec<u32>,
    #[serde(default)]
    excluded_dlc: Vec<u32>,
    #[serde(default)]
    selected_dlc: Vec<u32>,
    #[serde(default)]
    listed_dlc: Vec<u32>,
    depots: Vec<(u32, String)>,
    imported: Vec<(u32, String)>,
}
impl Game {
    fn depots_complete(&self) -> bool {
        let root = self.folder();
        !self.depots.is_empty()
            && self.depots.iter().all(|(id, _)| {
                let id = id.to_string();
                smd_core::services::install_state::load(&root, &id)
                    .is_some_and(|record| record.depot_id == id && !record.manifest_id.is_empty())
            })
    }

    fn folder(&self) -> PathBuf {
        storage::folder(self.library_root.as_deref(), self.id)
    }

    fn checked_folder(&self) -> Result<PathBuf> {
        storage::checked_folder(self.library_root.as_deref(), self.id)
    }
}
fn library() -> Result<Vec<Game>> {
    fs::create_dir_all("library")?;
    let mut games = Vec::new();
    for file in fs::read_dir("library")? {
        let path = file?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let game = serde_json::from_slice::<Game>(&fs::read(path)?)?;
            if let Some(root) = &game.library_root {
                storage::validate_root(root)?;
            }
            games.push(game);
        }
    }
    games.sort_by_key(|game| game.name.to_lowercase());
    Ok(games)
}
fn save(game: &Game) -> Result<Value> {
    let file = Path::new("library").join(format!("{}.json", game.id));
    let temp = file.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec_pretty(game)?)?;
    fs::rename(temp, file)?;
    Ok(json!(game))
}
fn app_info(id: u32) -> Result<Value> {
    let output = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args(["-q", "-fsS", "--max-time", "15"])
        .arg(format!("https://api.steamcmd.net/v1/info/{id}"))
        .output()?;
    if !output.status.success() {
        return Err(tr!(
            "Could not fetch build data",
            "Не удалось получить данные сборки"
        )
        .into());
    }
    let mut body: Value = serde_json::from_slice(&output.stdout)?;
    let app = body["data"][id.to_string()].take();
    if !app.is_object() {
        return Err(tr!(
            "Game not found in the Steam catalog",
            "Игра не найдена в каталоге Steam"
        )
        .into());
    }
    Ok(app)
}

fn refresh(game: &mut Game) -> Result<()> {
    let app = app_info(game.id)?;
    apply_catalog(game, &app)
}

fn apply_catalog(game: &mut Game, app: &Value) -> Result<()> {
    let depots = &app["depots"];
    let mut selected = Vec::new();
    let mut selected_dlc = Vec::new();
    for (key, info) in depots
        .as_object()
        .ok_or(tr!("No depot data", "Нет данных depot"))?
    {
        let Ok(id) = key.parse::<u32>() else { continue };
        let Some(gid) = add::windows_manifest(info) else {
            continue;
        };
        if let Some(dlc) = add::dlc_id(info) {
            if game.excluded_dlc.contains(&dlc) {
                continue;
            }
            selected_dlc.push(dlc);
        }
        gid.parse::<std::num::NonZeroU64>()?;
        selected.push((id, gid.to_owned()));
    }
    if selected.is_empty() {
        return Err(tr!(
            "No public Windows depots",
            "Нет публичных depot для Windows"
        )
        .into());
    }
    game.name = app["common"]["name"]
        .as_str()
        .unwrap_or(&game.name)
        .to_owned();
    game.build = depots["branches"]["public"]["buildid"]
        .as_str()
        .unwrap_or_default()
        .into();
    game.launch = launch::steam_paths(app);
    selected_dlc.sort_unstable();
    selected_dlc.dedup();
    game.selected_dlc = selected_dlc;
    let listed = add::listed_only(app);
    game.listed_dlc.retain(|id| listed.contains(id));
    game.install_bytes = selected.iter().try_fold(0_u64, |total, (id, _)| {
        let size = &depots[id.to_string()]["manifests"]["public"]["size"];
        total.checked_add(size.as_u64().or_else(|| size.as_str()?.parse().ok())?)
    });
    game.depots = selected;
    Ok(())
}

fn plan_dlc(game: &Game, catalog: &Value, excluded: Vec<u32>, listed: Vec<u32>) -> Result<Game> {
    let mut updated = game.clone();
    updated.excluded_dlc = excluded;
    updated.listed_dlc = listed;
    apply_catalog(&mut updated, catalog)?;
    updated
        .related_apps
        .retain(|id| !updated.excluded_dlc.contains(id));
    updated.related_apps.extend(&updated.selected_dlc);
    updated.related_apps.sort_unstable();
    updated.related_apps.dedup();
    Ok(updated)
}
#[derive(Default)]
struct Manifest {
    keys: std::collections::BTreeMap<u32, String>,
    ids: Vec<u32>,
    depots: std::collections::BTreeMap<u32, String>,
}
fn validate_archive(ids: &[u32], game: &Game, refreshed: bool) -> Result<()> {
    if ids.contains(&game.id) {
        return Ok(());
    }
    if !refreshed {
        return Err(tr!(
            "Could not verify the archive against the Steam catalog",
            "Не удалось сверить архив с каталогом Steam"
        )
        .into());
    }
    if !game
        .depots
        .iter()
        .any(|(depot, _)| game.imported.iter().any(|(d, _)| d == depot))
    {
        return Err(tr_format!(
            "The archive lacks AppID {} and its associated depots",
            "В архиве нет AppID {} или связанных с ним depot",
            game.id
        )
        .into());
    }
    Ok(())
}

fn parse(name: &str, data: &[u8]) -> Result<Manifest> {
    let mut keys = std::collections::BTreeMap::new();
    let mut ids = Vec::new();
    let mut depots = Vec::new();
    let mut add = |d: &str, m: &str| {
        if let (Ok(d), Ok(m)) = (d.parse::<u32>(), m.parse::<u64>()) {
            if d != 0 && m != 0 {
                depots.push((d, m.to_string()))
            }
        }
    };
    if let Some(file) = name.strip_suffix(".manifest") {
        let (d, m) = file.rsplit_once('_').ok_or(tr!(
            "Expected a filename in the form depotID_manifestID.manifest",
            "Нужно имя depotID_manifestID.manifest"
        ))?;
        add(d, m);
    } else {
        let parsed = smd_core::services::lua_parser::parse_lua_file(std::str::from_utf8(data)?)?;
        ids.extend(
            parsed
                .all_app_ids
                .into_iter()
                .filter_map(|id| u32::try_from(id).ok())
                .filter(|id| *id != 0),
        );
        for depot in parsed.depots {
            let id = u32::try_from(depot.depot_id)?;
            if let Some(key) = depot.depot_key {
                if key.len() == 64 {
                    keys.insert(id, key);
                }
            }
            if let Some(gid) = depot.manifest_id {
                add(&id.to_string(), &gid);
            }
        }
    }
    if ids.is_empty() && depots.is_empty() && keys.is_empty() {
        return Err(tr!(
            "Missing AppID or manifest entries",
            "Нет AppID или записей манифеста"
        )
        .into());
    }
    Ok(Manifest {
        keys,
        ids,
        depots: depots.into_iter().collect(),
    })
}
fn archive(data: Vec<u8>) -> Result<Manifest> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data))?;
    let mut manifest = Manifest::default();
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        let name = file.name().to_owned();
        if name.ends_with(".manifest") || name.ends_with(".lua") || name.ends_with(".st") {
            let mut content = Vec::new();
            if !name.ends_with(".manifest") {
                file.take(1024 * 1024).read_to_end(&mut content)?;
            }
            if let Ok(info) = parse(&name, &content) {
                manifest.keys.extend(info.keys);
                manifest.ids.extend(info.ids);
                manifest.depots.extend(info.depots);
            }
        }
    }
    if manifest.ids.is_empty() && manifest.depots.is_empty() {
        return Err(tr!(
            "The archive contains no manifests",
            "Архив не содержит манифестов"
        )
        .into());
    }
    Ok(manifest)
}
fn local_manifest(path: &Path) -> Result<(&str, Manifest)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(tr!("Invalid filename", "Недопустимое имя файла"))?;
    if !name.ends_with(".lua") && !name.ends_with(".st") {
        return Err(tr!("Choose a .lua or .st file", "Выберите .lua или .st").into());
    }
    Ok((name, parse(name, &fs::read(path)?)?))
}

fn action(url: &str, input: Value) -> Result<Value> {
    let games = library()?;
    let value = |k: &str| input[k].as_str().unwrap_or_default();
    if matches!(url, "/import" | "/hub") {
        let (id, manifest, source, quota) = if url == "/hub" {
            let id = value("id").parse::<u32>()?;
            let source = value("source");
            let (manifest, quota) = hub::fetch(id, source)?;
            (id, manifest, source, quota)
        } else {
            let (name, parsed) = local_manifest(Path::new(value("file")))?;
            let id = value("id").parse::<u32>()?;
            if parsed.ids.first() != Some(&id) {
                return Err(tr!(
                    "The manifest has changed. Open it again.",
                    "Содержимое манифеста изменилось. Откройте его заново."
                )
                .into());
            }
            (id, parsed, name, None)
        };
        if id == 0 {
            return Err(tr!("No AppID in the manifest", "В манифесте нет AppID").into());
        }
        let imported: Vec<_> = manifest.depots.into_iter().collect();
        let previous = games.iter().find(|g| g.id == id);
        let mut game = Game {
            id,
            library_root: previous.and_then(|g| g.library_root.clone()),
            install_bytes: previous.and_then(|g| g.install_bytes),
            name: format!("App {id}"),
            source: source.into(),
            build: String::new(),
            launch: Vec::new(),
            related_apps: Vec::new(),
            excluded_dlc: serde_json::from_value(input["excluded_dlc"].clone())?,
            listed_dlc: serde_json::from_value(input["listed_dlc"].clone())?,
            selected_dlc: Vec::new(),
            exe: previous.map(|g| g.exe.clone()).unwrap_or_default(),
            depots: imported.clone(),
            imported,
        };
        let refreshed = refresh(&mut game);
        if refreshed.is_err() && !game.excluded_dlc.is_empty() {
            return Err(tr!(
                "Could not verify DLC depots. Try adding the game again.",
                "Не удалось проверить депо DLC. Повторите добавление."
            )
            .into());
        }
        validate_archive(&manifest.ids, &game, refreshed.is_ok())?;
        game.related_apps = manifest.ids.into_iter().filter(|app| *app != id).collect();
        game.related_apps
            .retain(|id| !game.excluded_dlc.contains(id));
        game.related_apps.extend(&game.selected_dlc);
        game.related_apps.sort_unstable();
        game.related_apps.dedup();
        launch::bind(&mut game);
        for (depot, key) in manifest.keys {
            settings::save(&format!("depot/{id}/{depot}"), &key)?;
        }
        let mut message = refreshed.err().map(|e| e.to_string()).unwrap_or_else(|| {
            tr!("Game added to the library", "Игра добавлена в библиотеку").into()
        });
        if let Some(quota) = quota {
            message.push_str(&format!(" · {source} · {quota}"));
        }
        save(&game)?;
        return Ok(json!({"id":id,"errorMessage":message}));
    }
    let id = value("id").parse::<u32>()?;
    let mut game = games
        .into_iter()
        .find(|g| g.id == id)
        .ok_or(tr!("Game not found in YASMD", "Игра отсутствует в YASMD"))?;
    let dir = game.checked_folder()?;
    match url {
        "/remove" => {
            let remove_entry = input["remove_entry"].as_bool().unwrap_or(false);
            page::remove(&mut game, remove_entry)?;
            if remove_entry {
                Ok(
                    json!({"id":0,"errorMessage":tr!("Game removed from the library", "Игра удалена из библиотеки")}),
                )
            } else {
                Ok(json!(tr!("Game files deleted", "Файлы игры удалены")))
            }
        }
        "/folder" => {
            Command::new("explorer.exe")
                .arg(dir.canonicalize()?)
                .spawn()?;
            Ok(json!(tr!("Folder opened", "Папка открыта")))
        }
        "/set_exe" => {
            if !game.depots_complete() {
                return Err(tr!(
                    "Finish downloading the game first",
                    "Сначала завершите загрузку игры"
                )
                .into());
            }
            let root = dir.canonicalize()?;
            let relative = launch::resolve(&root, Path::new(value("path")))
                .ok_or(tr!("Invalid executable path", "Недопустимый путь запуска"))?;
            game.exe = relative.to_string_lossy().into_owned();
            save(&game)?;
            Ok(json!(tr_format!(
                "Launch file saved{}",
                "Файл запуска сохранён{}",
                launch::shortcuts(&game)
            )))
        }
        "/shortcuts" => Ok(json!(launch::shortcuts(&game).trim_start_matches(" · "))),
        "/play" => {
            launch::play(&mut game, value("path"))?;
            Ok(json!(tr!("Game launched", "Игра запущена")))
        }
        _ => Err(tr!("Unknown command", "Неизвестная команда").into()),
    }
}

fn download_game(
    id: u32,
    progress: download::Shared,
    use_account: bool,
    ctx: egui::Context,
    dlc: Option<Vec<u32>>,
    choice: Option<storage::Choice>,
) -> Result<String> {
    let mut game = library()?
        .into_iter()
        .find(|g| g.id == id)
        .ok_or(tr!("Game not found in YASMD", "Игра отсутствует в YASMD"))?;
    if let Some(chosen) = dlc {
        update::change_dlc(&mut game, chosen, progress, use_account, ctx)
    } else {
        if let Some(choice) = choice {
            choice.prepare(&mut game)?;
        }
        let first_install = !game.depots_complete()
            || game.exe.is_empty()
            || !game.folder().join(&game.exe).is_file();
        let mut message = update::run(&mut game, progress, use_account, ctx)?;
        if first_install {
            message.push_str(&launch::shortcuts(&game));
        }
        Ok(message)
    }
}
const BLUE: Color32 = Color32::from_rgb(77, 190, 248);
const PANEL: Color32 = Color32::from_rgb(27, 38, 53);
type Outcome = std::result::Result<(Vec<Game>, u32, String), String>;

#[derive(serde::Deserialize)]
struct SearchItem {
    #[serde(default)]
    tiny_image: String,
    id: u32,
    name: String,
}

#[derive(serde::Deserialize)]
struct SearchResponse {
    items: Vec<SearchItem>,
}

fn search_games(query: &str) -> Result<Vec<SearchItem>> {
    let output = Command::new("curl.exe")
        .creation_flags(0x08000000)
        .args([
            "-q",
            "-fsS",
            "--max-time",
            "12",
            "--get",
            "--data-urlencode",
        ])
        .arg(format!("term={query}"))
        .arg(format!(
            "https://store.steampowered.com/api/storesearch/?l={}&cc=US",
            language::steam()
        ))
        .output()?;
    if !output.status.success() {
        return Err(tr!(
            "Steam Store search failed",
            "Не удалось выполнить поиск в Steam Store"
        )
        .into());
    }
    let response: SearchResponse = serde_json::from_slice(&output.stdout)?;
    Ok(response.items)
}

#[derive(Default)]
struct App {
    brand: Option<egui::TextureHandle>,
    install: Option<storage::Picker>,
    page: Option<page::Page>,
    covers: theme::Covers,
    news: Option<news::Feed>,
    updates: update::Watcher,
    activity: launch::Activity,
    download: Option<download::Shared>,
    downloads: download::Panel,
    patches: Option<patches::Window>,
    launch_options: Option<Vec<PathBuf>>,
    dlc: Option<add::Manager>,
    exe_check: Option<exe_check::Scan>,
    settings: Option<settings::Settings>,
    settings_open: bool,
    games: Vec<Game>,
    selected: u32,
    filter: String,
    add: add::Panel,
    adding: bool,
    message: String,
    task: Option<Receiver<Outcome>>,
}
impl App {
    fn start_download(
        &mut self,
        ctx: &egui::Context,
        dlc: Option<Vec<u32>>,
        choice: Option<storage::Choice>,
    ) {
        let use_account = match settings::read("YASMD_USE_ACCOUNT") {
            Ok(value) => value == "1",
            Err(error) => {
                self.message = error.to_string();
                return;
            }
        };
        let Some(game) = self.games.iter().find(|game| game.id == self.selected) else {
            return;
        };
        let progress = match self.downloads.start(game.name.clone()) {
            Ok(progress) => progress,
            Err(error) => {
                self.message = error.to_string();
                return;
            }
        };
        self.download = Some(progress.clone());
        let id = self.selected;
        let (sender, receiver) = mpsc::channel();
        self.task = Some(receiver);
        self.message.clear();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = download_game(id, progress.clone(), use_account, ctx.clone(), dlc, choice);
            progress.lock().unwrap().failed = result.is_err();
            let message = result.unwrap_or_else(|e| e.to_string());
            let _ = sender.send(
                library()
                    .map(|games| (games, id, message))
                    .map_err(|e| e.to_string()),
            );
            ctx.request_repaint();
        });
    }
    fn start(&mut self, ctx: &egui::Context, operation: &'static str, data: Value) {
        if self.task.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.task = Some(receiver);
        if operation == "/play" {
            self.activity.begin(self.selected);
            ctx.request_repaint();
        }
        self.message = if operation == "/play" {
            tr!("Launching…", "Запускается…").into()
        } else if operation == "/hub" {
            tr_format!(
                "Fetching manifest · {}",
                "Получение манифеста · {}",
                data["source"].as_str().unwrap_or_default()
            )
        } else {
            tr!("Working…", "Выполняется…").into()
        };
        let ctx = ctx.clone();
        let selected = self.selected;
        std::thread::spawn(move || {
            let result = (|| -> Result<_> {
                let result = action(operation, data)?;
                let games = library()?;
                let id = result["id"].as_u64().map(|n| n as u32).unwrap_or(selected);
                let id = if id == 0 {
                    games.first().map_or(0, |game| game.id)
                } else {
                    id
                };
                let message = result
                    .as_str()
                    .or_else(|| result["errorMessage"].as_str())
                    .unwrap_or(tr!("Manifest refreshed", "Манифест обновлён"));
                Ok((games, id, message.to_string()))
            })();
            let _ = sender.send(result.map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
    }
    fn import(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.settings_open = false;
        self.adding = true;
        self.message.clear();
        self.add.file(ctx, path);
    }

    fn detail(&mut self, ui: &mut egui::Ui, index: usize) {
        let game = &self.games[index];
        let id = game.id.to_string();
        let mut operation = None;
        let page = self
            .page
            .get_or_insert_with(|| page::Page::new(ui.ctx(), game));
        let installed = page.complete
            && !game.exe.is_empty()
            && game
                .folder()
                .canonicalize()
                .ok()
                .and_then(|root| launch::resolve(&root, Path::new(&game.exe)))
                .is_some();
        let has_files = game.folder().is_dir();
        let incomplete = has_files && !page.complete;
        ui.spacing_mut().item_spacing.y = 0.;
        page.hero(ui, &game.name);
        egui::Frame::new()
            .fill(PANEL)
            .inner_margin(egui::Margin::symmetric(22, 14))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing = egui::vec2(22., 6.);
                ui.horizontal_wrapped(|ui| {
                    let available = self.updates.available(game.id).filter(|_| installed);
                    let starting = self.activity.starting(game.id);
                    let running = self.activity.running(game.id);
                    let (title, color, action, play) = if starting {
                        (tr!("Launching…", "Запускается…"), BLUE, "/play", false)
                    } else if running {
                        (tr!("Running", "Запущено"), theme::GREEN, "/play", false)
                    } else if available.is_some() {
                        (tr!("↓  Update", "↓  Обновить"), BLUE, "/download", false)
                    } else if installed {
                        (tr!("     Play", "     Играть"), theme::GREEN, "/play", true)
                    } else if incomplete {
                        (tr!("↓  Resume", "↓  Продолжить"), BLUE, "/download", false)
                    } else {
                        (tr!("↓  Download", "↓  Скачать"), BLUE, "/download", false)
                    };
                    let button = egui::Button::new(
                        RichText::new(title)
                            .size(18.)
                            .strong()
                            .color(Color32::from_rgb(12, 27, 21)),
                    )
                    .fill(color)
                    .corner_radius(4);
                    let response = ui
                        .add_enabled_ui(!running && !starting, |ui| {
                            ui.add_sized([164., 44.], button)
                        })
                        .inner;
                    if play {
                        let center = response.rect.center() - egui::vec2(37., 0.);
                        ui.painter().add(egui::Shape::convex_polygon(
                            vec![
                                center - egui::vec2(5., 7.),
                                center + egui::vec2(7., 0.),
                                center + egui::vec2(-5., 7.),
                            ],
                            theme::RAIL,
                            egui::Stroke::NONE,
                        ));
                    }
                    if response.clicked() {
                        operation = Some((action, json!({"id":id})));
                    }
                    page.stats(
                        ui,
                        installed,
                        incomplete,
                        available.is_some(),
                        starting,
                        running,
                    );
                    if let Some(update) = available {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(tr_format!(
                                    "New build · {}",
                                    "Новая сборка · {}",
                                    update.build
                                ))
                                .color(BLUE),
                            );
                            if !update.missing.is_empty() {
                                if matches!(game.source.as_str(), "Hubcap" | "Ryuu") {
                                    ui.label(tr_format!(
                                        "Request keys during update · {}",
                                        "Запрос ключей при обновлении · {}",
                                        game.source
                                    ));
                                } else {
                                    ui.label(tr_format!(
                                        "Missing keys for depots {:?}",
                                        "Нет ключей для depot {:?}",
                                        update.missing
                                    ));
                                }
                            }
                        });
                    }
                });
            });
        ui.spacing_mut().item_spacing = egui::vec2(8., 10.);
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(22, 12))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    if has_files && ui.button(tr!("Open folder", "Открыть папку")).clicked()
                    {
                        operation = Some(("/folder", json!({"id":id})));
                    }
                    if has_files && page.complete && ui.button(tr!("Patches", "Патчи")).clicked()
                    {
                        match patches::Window::open(game, ui.ctx()) {
                            Ok(window) => self.patches = Some(window),
                            Err(error) => self.message = error.to_string(),
                        }
                    }
                    if ui.button(tr!("DLC", "Дополнения")).clicked() {
                        self.dlc = Some(add::Manager::open(ui.ctx(), game));
                    }
                    if installed
                        && !self.activity.running(game.id)
                        && !self.activity.starting(game.id)
                        && self.updates.available(game.id).is_some()
                        && ui
                            .button(tr!("Launch current version", "Запустить текущую версию"))
                            .clicked()
                    {
                        operation = Some(("/play", json!({"id":id})));
                    }
                    let menu = ui.menu_button(tr!("Manage", "Управление     "), |ui| {
                        ui.set_min_width(215.);
                        if ui
                            .add_enabled(
                                has_files && page.complete,
                                egui::Button::new(tr!("Launch settings", "Настройки запуска")),
                            )
                            .clicked()
                        {
                            ui.close();
                            self.launch_options = Some(launch::candidates(&game.folder()));
                        }
                        if ui
                            .add_enabled(
                                has_files,
                                egui::Button::new(tr!("Check EXE", "Проверить EXE")),
                            )
                            .clicked()
                        {
                            ui.close();
                            let mut scan = exe_check::Scan::default();
                            scan.start(ui.ctx(), game.folder());
                            self.exe_check = Some(scan);
                        }
                        if installed
                            && ui
                                .button(tr!("Create shortcuts", "Создать ярлыки"))
                                .clicked()
                        {
                            ui.close();
                            operation = Some(("/shortcuts", json!({"id":id})));
                        }
                        if installed
                            && ui
                                .add_enabled(
                                    !self.updates.checking(game.id),
                                    egui::Button::new(tr!(
                                        "Check for updates",
                                        "Проверить обновления"
                                    )),
                                )
                                .clicked()
                        {
                            ui.close();
                            self.updates.check_now(ui.ctx(), game);
                            self.message =
                                tr!("Checking for updates…", "Проверка обновлений…").into();
                        }
                        ui.separator();
                        if ui
                            .button(
                                RichText::new(tr!("Delete", "Удалить"))
                                    .color(Color32::from_rgb(255, 143, 143)),
                            )
                            .clicked()
                        {
                            ui.close();
                            page.deleting = true;
                        }
                    });
                    let pos = menu.response.rect.right_center() - egui::vec2(15., 0.);
                    let stroke = egui::Stroke::new(1.5_f32, theme::MUTED);
                    ui.painter()
                        .line_segment([pos - egui::vec2(4., 2.), pos + egui::vec2(0., 2.)], stroke);
                    ui.painter().line_segment(
                        [pos + egui::vec2(0., 2.), pos + egui::vec2(4., -2.)],
                        stroke,
                    );
                });
            });
        let feed = self
            .news
            .get_or_insert_with(|| news::Feed::new(ui.ctx(), game.id));
        if feed.id != game.id {
            *feed = news::Feed::new(ui.ctx(), game.id);
        }
        ui.spacing_mut().item_spacing = egui::vec2(18., 12.);
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(22, 16))
            .show(ui, |ui| {
                let width = ui.available_width();
                let info = |ui: &mut egui::Ui| {
                    if width >= 725. {
                        ui.label(
                            RichText::new(tr!("Game details", "Сведения об игре"))
                                .size(18.)
                                .strong(),
                        );
                    }
                    for (label, value) in [
                        ("AppID", id.as_str()),
                        (tr!("Build", "Сборка"), game.build.as_str()),
                        (tr!("Source", "Источник"), game.source.as_str()),
                        (tr!("Platform", "Платформа"), "Windows"),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(label).color(theme::MUTED).size(14.));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add(egui::Label::new(value).truncate())
                                        .on_hover_text(value);
                                },
                            );
                        });
                    }
                    if has_files {
                        let location =
                            std::path::absolute(game.folder()).unwrap_or_else(|_| game.folder());
                        ui.label(
                            RichText::new(tr!("Game folder", "Папка игры"))
                                .color(theme::MUTED)
                                .size(14.),
                        );
                        ui.add(egui::Label::new(location.display().to_string()).truncate())
                            .on_hover_text(location.display().to_string());
                    }
                    if installed {
                        ui.label(
                            RichText::new(tr!("Launch", "Запуск"))
                                .color(theme::MUTED)
                                .size(14.),
                        );
                        ui.add(egui::Label::new(&game.exe).truncate())
                            .on_hover_text(&game.exe);
                    }
                    ui.separator();
                    egui::CollapsingHeader::new(tr_format!(
                        "Download contents  ·  {}",
                        "Состав загрузки  ·  {}",
                        game.depots.len()
                    ))
                    .id_salt("depot_list")
                    .show(ui, |ui| {
                        egui::ScrollArea::both().max_height(200.).show(ui, |ui| {
                            egui::Grid::new("depots")
                                .striped(true)
                                .spacing([14., 8.])
                                .show(ui, |ui| {
                                    for label in [
                                        "Depot",
                                        tr!("Manifest", "Манифест"),
                                        tr!("Imported", "Из импорта"),
                                    ] {
                                        ui.label(RichText::new(label).color(BLUE));
                                    }
                                    ui.end_row();
                                    for (depot, gid) in &game.depots {
                                        ui.label(depot.to_string());
                                        ui.label(gid);
                                        ui.label(
                                            game.imported
                                                .iter()
                                                .find(|(d, _)| d == depot)
                                                .map(|(_, m)| m.as_str())
                                                .unwrap_or("—"),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                    });
                };
                if width >= 725. {
                    ui.horizontal_top(|ui| {
                        let right = (width * 0.30).clamp(222., 320.);
                        ui.vertical(|ui| {
                            ui.set_width(width - right - 18.);
                            feed.show(ui);
                        });
                        ui.vertical(|ui| {
                            ui.set_width(right);
                            info(ui);
                        });
                    });
                } else {
                    egui::CollapsingHeader::new(tr!("Game details", "Сведения об игре"))
                        .show(ui, info);
                    feed.show(ui);
                }
            });

        if let Some(remove_entry) = page.confirm(ui.ctx(), game) {
            operation = Some(("/remove", json!({"id":id,"remove_entry":remove_entry})));
        }
        if let Some(options) = &self.launch_options {
            let mut selected = None;
            let response = egui::Modal::new(egui::Id::new("launch")).show(ui.ctx(), |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 64.).min(540.));
                ui.heading(tr!("Launch settings", "Настройки запуска"));
                ui.label(RichText::new(&game.name).color(theme::MUTED));
                if options.is_empty() {
                    ui.label(tr!(
                        "No executable files in the game folder",
                        "В папке игры нет исполняемых файлов"
                    ));
                } else {
                    ui.label(tr!(
                        "Choose the game executable",
                        "Выберите файл для запуска игры"
                    ));
                }
                egui::ScrollArea::vertical()
                    .max_height(240.)
                    .show(ui, |ui| {
                        for path in options {
                            if ui
                                .add(
                                    egui::Button::selectable(
                                        path == Path::new(&game.exe),
                                        path.display().to_string(),
                                    )
                                    .wrap(),
                                )
                                .clicked()
                            {
                                selected = Some(path.clone());
                            }
                        }
                    });
                ui.button(tr!("Close", "Закрыть")).clicked()
            });
            if response.inner || response.should_close() || selected.is_some() {
                self.launch_options = None;
            }
            if let Some(path) = selected {
                operation = Some(("/set_exe", json!({"id": id, "path":path})));
            }
        }
        if let Some(scan) = &mut self.exe_check {
            let response = egui::Modal::new(egui::Id::new("exe_check")).show(ui.ctx(), |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 64.).min(560.));
                ui.heading(tr!("EXE check", "Проверка EXE"));
                ui.label(&game.name);
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height((ui.ctx().content_rect().height() - 220.).max(100.))
                    .show(ui, |ui| scan.show(ui));
                ui.separator();
                ui.button(tr!("Close", "Закрыть")).clicked()
            });
            if response.inner || response.should_close() {
                self.exe_check = None;
            }
        }
        if let Some(manager) = &mut self.dlc {
            let (close, chosen) = manager.show(ui.ctx());
            if close {
                self.dlc = None;
            }
            if let Some(change) = chosen {
                match change {
                    add::Change::Install(chosen) => {
                        self.start_download(ui.ctx(), Some(chosen), None)
                    }
                    add::Change::Save {
                        catalog,
                        excluded,
                        listed,
                    } => {
                        match plan_dlc(game, &catalog, excluded, listed).and_then(|updated| {
                            save(&updated)?;
                            Ok(updated)
                        }) {
                            Ok(updated) => {
                                self.updates.refresh(updated.id);
                                self.games[index] = updated;
                                self.message =
                                    tr!("DLC selection saved", "Выбор дополнений сохранён").into();
                            }
                            Err(error) => self.message = error.to_string(),
                        }
                    }
                }
                return;
            }
        }
        if let Some(picker) = &mut self.install {
            let (close, choice) = picker.show(ui.ctx(), game);
            if close {
                self.install = None;
            }
            if let Some(choice) = choice {
                self.start_download(ui.ctx(), None, Some(choice));
            }
            return;
        }
        if let Some((action, data)) = operation {
            if action == "/download" {
                if has_files {
                    self.start_download(ui.ctx(), None, None);
                } else {
                    match storage::Picker::open(game) {
                        Ok(picker) => self.install = Some(picker),
                        Err(error) => self.message = error.to_string(),
                    }
                }
            } else {
                self.start(ui.ctx(), action, data)
            }
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        if let Some(progress) = &self.download {
            progress.lock().unwrap().cancel();
            if let Some(task) = &self.task {
                let _ = task.recv_timeout(std::time::Duration::from_secs(2));
            }
        }
    }
}
impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let before = language::current();
        self.render(ctx);
        if before != language::current() {
            self.page = None;
            self.news = None;
            self.add = add::Panel::default();
            self.message.clear();
            ctx.request_repaint();
        }
    }
}
impl App {
    fn render(&mut self, ctx: &egui::Context) {
        self.activity.poll(ctx, &self.games);
        if self.adding && !self.settings_open && self.task.is_none() {
            self.add.poll(ctx, &self.games);
        }
        if let Some(result) = self.task.as_ref().and_then(|task| task.try_recv().ok()) {
            self.task = None;
            let finished = self.download.take();
            if let Some(progress) = &finished {
                self.updates.refresh(self.selected);
                let failed = progress.lock().unwrap().failed;
                match &result {
                    Ok((_, _, message)) => self.downloads.finish(message, failed),
                    Err(error) => self.downloads.finish(error, true),
                }
            }
            self.page = None;
            match result {
                Ok((games, id, message)) => {
                    if self.adding
                        || self.games.len() != games.len()
                        || !self.games.iter().any(|game| game.id == id)
                    {
                        self.updates.refresh(id);
                    }
                    self.games = games;
                    self.selected = id;
                    if finished.is_none() {
                        self.message = message;
                    }
                    self.adding = false;
                    self.add = add::Panel::default();
                    self.filter.clear();
                }
                Err(error) => {
                    self.activity.failed();
                    self.message = error;
                }
            }
        }
        if self.message == tr!("Game launched", "Игра запущена")
            && !self.activity.running(self.selected)
            && !self.activity.starting(self.selected)
        {
            self.message.clear();
        }
        if self.task.is_none() && self.patches.is_none() {
            self.updates
                .poll(ctx, &self.games, self.selected, &mut self.message);
        }
        if self.patches.is_none()
            && self.task.is_none()
            && !self.page.as_ref().is_some_and(|page| page.deleting)
            && self.launch_options.is_none()
            && self.dlc.is_none()
            && self.install.is_none()
            && self.exe_check.is_none()
            && let Some(path) = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .first()
                    .and_then(|file| file.path.clone())
            })
        {
            self.import(ctx, path)
        }
        self.covers.load(ctx, &self.games);
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(theme::RAIL)
                    .inner_margin(egui::Margin::symmetric(20, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(brand) = &self.brand {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(119., 44.), egui::Sense::hover());
                        let logo =
                            egui::Rect::from_center_size(rect.center(), egui::vec2(119., 35.));
                        egui::Image::new(brand).paint_at(ui, logo);
                        response.on_hover_text("Yet Another Steam Manifest Downloader");
                        ui.add_space(12.);
                    }
                    if theme::tab(
                        ui,
                        tr!("Library", "Библиотека"),
                        !self.settings_open && !self.adding,
                    ) && self.task.is_none()
                        && (self.settings_open || self.adding)
                    {
                        self.settings_open = false;
                        self.adding = false;
                        self.message.clear();
                    }
                    if theme::tab(ui, tr!("Settings", "Настройки"), self.settings_open)
                        && !self.settings_open
                        && self.task.is_none()
                    {
                        if self.settings.is_none() {
                            match settings::Settings::load() {
                                Ok(config) => self.settings = Some(config),
                                Err(error) => self.message = error.to_string(),
                            }
                        }
                        if self.settings.is_some() {
                            self.settings_open = true;
                            self.message.clear();
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_sized(
                                [158., 38.],
                                theme::primary(tr!("+  Add game", "+  Добавить игру")),
                            )
                            .clicked()
                            && self.task.is_none()
                        {
                            self.settings_open = false;
                            self.adding = true;
                            self.add.focus_search();
                            self.message.clear()
                        }
                    });
                });
            });
        {
            egui::TopBottomPanel::bottom("status")
                .frame(
                    egui::Frame::new()
                        .fill(theme::RAIL)
                        .inner_margin(egui::Margin::symmetric(20, 10)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space((ui.available_width() - 112.).max(0.) / 2.);
                        self.downloads.button(ui);
                    });
                    if self.download.is_some() || self.message.is_empty() {
                        return;
                    }
                    ui.horizontal(|ui| {
                        if self.task.is_some() {
                            ui.spinner();
                        }
                        if self.task.is_none() {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button(tr!("Close", "Закрыть")).clicked() {
                                        self.message.clear();
                                    }
                                    ui.add(
                                        egui::Label::new(RichText::new(&self.message).color(BLUE))
                                            .wrap(),
                                    );
                                },
                            );
                        } else {
                            ui.label(RichText::new(&self.message).color(BLUE));
                        }
                    });
                });
        }
        egui::SidePanel::left("library")
            .resizable(true)
            .width_range(210.0..=360.0)
            .default_width(264.)
            .frame(
                egui::Frame::new()
                    .fill(theme::RAIL)
                    .inner_margin(egui::Margin::symmetric(12, 16)),
            )
            .show(ctx, |ui| {
                let filter = self.filter.to_lowercase();
                let games = self
                    .games
                    .iter()
                    .filter(|game| {
                        game.name.to_lowercase().contains(&filter)
                            || game.id.to_string().contains(&filter)
                    })
                    .collect::<Vec<_>>();
                ui.horizontal(|ui| {
                    ui.add_space(6.);
                    ui.label(
                        RichText::new(tr!("My games", "Мои игры"))
                            .size(19.)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(games.len().to_string())
                            .size(14.)
                            .color(theme::MUTED),
                    );
                });
                let search = theme::search_field(
                    ui,
                    &mut self.filter,
                    tr!("Search library", "Поиск по библиотеке"),
                    ui.available_width(),
                    39.,
                )
                .on_hover_text(tr!(
                    "Search library (Ctrl+F)",
                    "Поиск по библиотеке (Ctrl+F)"
                ));
                if self.task.is_none()
                    && self.patches.is_none()
                    && !self.settings_open
                    && !self.adding
                    && ui.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::F))
                {
                    search.request_focus();
                }
                ui.add_space(4.);
                if self.games.is_empty() {
                    ui.label(
                        RichText::new(tr!(
                            "Search for a game or import a file to get started.",
                            "Добавьте первую игру через поиск или импорт файла."
                        ))
                        .color(theme::MUTED),
                    );
                } else if games.is_empty() {
                    ui.label(
                        RichText::new(tr!("No games found", "Игры не найдены")).color(theme::MUTED),
                    );
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.;
                    for game in games {
                        let status = if self.activity.running(game.id) {
                            Some((tr!("Running", "Запущено"), theme::GREEN))
                        } else if self.activity.starting(game.id) {
                            Some((tr!("Launching…", "Запускается…"), BLUE))
                        } else if self.download.is_some() && self.selected == game.id {
                            Some((tr!("Downloading…", "Загрузка…"), BLUE))
                        } else if self.updates.available(game.id).is_some() {
                            Some((tr!("Update available", "Есть обновление"), BLUE))
                        } else {
                            None
                        };
                        if self.covers.row(
                            ui,
                            game,
                            !self.settings_open && !self.adding && game.id == self.selected,
                            status,
                        ) && self.task.is_none()
                        {
                            self.adding = false;
                            self.settings_open = false;
                            if self.selected != game.id {
                                self.page = None;
                            }
                            self.selected = game.id;
                            self.message.clear()
                        }
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG))
            .show(ctx, |ui| {
                ui.add_enabled_ui(self.task.is_none(), |ui| {
                    if self.settings_open
                        && let Some(settings) = &mut self.settings
                    {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(22, 16))
                            .show(ui, |ui| settings.show(ui));
                    } else if let Some(index) = self
                        .games
                        .iter()
                        .position(|g| g.id == self.selected)
                        .filter(|_| !self.adding)
                    {
                        egui::ScrollArea::vertical()
                            .id_salt(("game_page", self.selected))
                            .show(ui, |ui| self.detail(ui, index));
                    } else {
                        self.adding = true;
                        if let Some((action, data)) = self.add.show(ui) {
                            self.start(ctx, action, data);
                        }
                    }
                });
            });
        self.downloads.show(ctx);
        if let Some(progress) = &self.download {
            download::show_fallback(ctx, progress);
        }
        if let Some(window) = &mut self.patches {
            if window.show(ctx) {
                self.patches = None;
                self.page = None;
            }
        }
    }
}
fn main() -> eframe::Result {
    let exe = std::env::current_exe().expect("YASMD executable");
    let mut root = exe.parent().expect("YASMD directory");
    if root.ends_with("target/debug") || root.ends_with("target/release") {
        root = root.parent().and_then(Path::parent).unwrap_or(root);
    }
    std::env::set_current_dir(root).expect("YASMD directory");
    language::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
                    .expect("YASMD window icon"),
            )
            .with_inner_size([1120., 720.])
            .with_min_inner_size([800., 520.]),
        ..Default::default()
    };
    eframe::run_native(
        "YASMD",
        options,
        Box::new(|cc| {
            setup(&cc.egui_ctx);
            let logo = image::load_from_memory(include_bytes!("../assets/brand.png"))
                .expect("YASMD logo")
                .into_rgba8();
            let mut app = App::default();
            app.brand = Some(cc.egui_ctx.load_texture(
                "YASMD",
                egui::ColorImage::from_rgba_unmultiplied(
                    [logo.width() as usize, logo.height() as usize],
                    logo.as_raw(),
                ),
                egui::TextureOptions::LINEAR,
            ));
            match library() {
                Ok(mut games) => {
                    for game in &mut games {
                        if launch::bind(game)
                            && let Err(error) = save(game)
                        {
                            app.message = error.to_string();
                        }
                    }
                    app.selected = games.first().map(|g| g.id).unwrap_or_default();
                    app.games = games;
                }
                Err(error) => app.message = error.to_string(),
            }
            Ok(Box::new(app))
        }),
    )
}
fn setup(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts
            .font_data
            .insert("Segoe".into(), egui::FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "Segoe".into());
        ctx.set_fonts(fonts);
    }
    theme::apply(ctx);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_accepts_dlc_but_rejects_unrelated_games() {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (file, content) in [
            (
                "dlc.lua",
                "addappid(200)\naddappid(201, 1, \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\")\nsetManifestid(201, \"9876543210123456789\")",
            ),
            (
                "game.lua",
                "addappid(101)\naddappid(100)\nsetManifestid(101, 42)",
            ),
        ] {
            zip.start_file(file, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        let manifest = archive(zip.finish().unwrap().into_inner()).unwrap();
        assert_eq!(manifest.keys[&201], "0123456789abcdef".repeat(4));
        assert_eq!(manifest.depots[&201], "9876543210123456789");
        let mut game = Game {
            id: 100,
            library_root: None,
            install_bytes: None,
            source: String::new(),
            name: String::new(),
            build: String::new(),
            exe: String::new(),
            launch: Vec::new(),
            related_apps: Vec::new(),
            excluded_dlc: Vec::new(),
            listed_dlc: Vec::new(),
            selected_dlc: Vec::new(),
            depots: vec![],
            imported: manifest.depots.into_iter().collect(),
        };
        assert!(validate_archive(&manifest.ids, &game, false).is_ok());
        game.id = 300;
        assert!(validate_archive(&manifest.ids, &game, true).is_err());
        game.depots.push((101, "43".into()));
        assert!(validate_archive(&manifest.ids, &game, true).is_ok());
        assert!(validate_archive(&manifest.ids, &game, false).is_err());
    }
    #[test]
    fn dlc_selection_survives_refresh_and_reload() {
        let app = json!({"depots": {
            "10":{"manifests":{"public":{"gid":"101"}}},
            "20":{"dlcappid":"200","manifests":{"public":{"gid":"201"}}},
            "21":{"dlcappid":"200","manifests":{"public":{"gid":"202"}}},
            "22":{"dlcappid":"300","config":{"oslist":"macos"},"manifests":{"public":{"gid":"203"}}},
            "23":{"dlcappid":400,"manifests":{"public":{"gid":"204"}}}
        }});
        let mut game: Game = serde_json::from_value(json!({
            "id":1,"name":"Test","source":"","build":"","exe":"","imported":[],"depots":[]
        }))
        .unwrap();
        apply_catalog(&mut game, &app).unwrap();
        assert_eq!(game.selected_dlc, [200, 400]);
        assert_eq!(game.depots.len(), 4);
        game.excluded_dlc = vec![200];
        let mut saved: Game = serde_json::from_value(json!(game)).unwrap();
        apply_catalog(&mut saved, &app).unwrap();
        assert_eq!(saved.selected_dlc, [400]);
        assert_eq!(saved.depots, [(10, "101".into()), (23, "204".into())]);
    }

    #[test]
    fn cancelled_install_with_preallocated_exe_cannot_launch() {
        let temp = tempfile::tempdir().unwrap();
        let mut game: Game = serde_json::from_value(json!({
            "id": 1868140, "name": "Test", "source": "", "build": "",
            "launch": ["game.exe"], "exe": "game.exe", "imported": [],
            "depots": [[1,"10"], [2,"20"]], "library_root": temp.path()
        }))
        .unwrap();
        let root = game.folder();
        fs::create_dir(&root).unwrap();
        fs::File::create(root.join("game.exe"))
            .unwrap()
            .set_len(1024)
            .unwrap();
        assert!(!game.depots_complete());
        assert!(launch::play(&mut game, "").is_err());
        game.exe.clear();
        assert!(!launch::bind(&mut game));
        for id in ["1", "2"] {
            smd_core::services::install_state::save(
                &root,
                &smd_core::services::install_state::DepotInstall {
                    depot_id: id.into(),
                    manifest_id: format!("{id}0"),
                    files: vec!["game.exe".into()],
                },
            )
            .unwrap();
            assert_eq!(game.depots_complete(), id == "2");
        }
        assert!(launch::bind(&mut game));
        assert_eq!(game.exe, "game.exe");
        game.depots[0].1 = "11".into();
        assert!(game.depots_complete());
    }

    #[test]
    fn search_results_keep_names_and_app_ids() {
        let response: SearchResponse =
            serde_json::from_str(r#"{"items":[{"name":"Portal 2","id":620,"type":"app"}]}"#)
                .unwrap();
        assert_eq!(response.items[0].name, "Portal 2");
        assert_eq!(response.items[0].id, 620);
    }
}
