use crate::{BLUE, PANEL, Result};
use eframe::egui::{self, Color32, RichText};
use serde::Deserialize;
use std::{
    fs, os::windows::process::CommandExt, path::Path, process::Command, sync::mpsc, time::Duration,
};

const CACHE_AGE: Duration = Duration::from_secs(30 * 60);
const MUTED: Color32 = Color32::from_rgb(157, 176, 195);

#[derive(Deserialize)]
struct Response {
    appnews: AppNews,
}
#[derive(Deserialize)]
struct AppNews {
    appid: u32,
    newsitems: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    gid: String,
    title: String,
    date: i64,
    #[serde(default)]
    author: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    contents: String,
    feedname: String,
}

struct Article {
    gid: u64,
    title: String,
    date: String,
    author: String,
    patch: bool,
    text: String,
    excerpt: String,
}

fn plain_text(input: &str) -> String {
    let mut result = String::new();
    let mut rest = input;
    let mut hidden = false;
    while let Some(start) = rest.find('[') {
        if !hidden {
            result.push_str(&rest[..start]);
        }
        rest = &rest[start..];
        let Some(end) = rest.find(']') else { break };
        let tag = rest[1..end]
            .split(['=', ' '])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match tag.as_str() {
            "img" | "video" | "previewyoutube" | "previewimg" => hidden = true,
            "/img" | "/video" | "/previewyoutube" | "/previewimg" => hidden = false,
            "p" | "/p" | "br" | "h1" | "/h1" | "h2" | "/h2" | "h3" | "/h3" | "list" | "/list"
            | "hr" => result.push('\n'),
            "*" => result.push_str("\n• "),
            "b" | "/b" | "i" | "/i" | "u" | "/u" | "strike" | "/strike" | "url" | "/url"
            | "quote" | "/quote" | "spoiler" | "/spoiler" | "code" | "/code" | "center"
            | "/center" | "table" | "/table" | "tr" | "/tr" | "td" | "/td" | "th" | "/th"
            | "noparse" | "/noparse" => (),
            _ if !hidden => result.push_str(&rest[..=end]),
            _ => (),
        }
        rest = &rest[end + 1..];
    }
    if !hidden {
        result.push_str(rest);
    }
    result
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("<br>", "\n")
        .replace("<br />", "\n")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse(id: u32, bytes: &[u8]) -> Result<Vec<Article>> {
    let mut data = serde_json::from_slice::<Response>(bytes)?.appnews;
    if data.appid != id {
        return Err(tr!(
            "Received news for a different game",
            "Получены новости другой игры"
        )
        .into());
    }
    data.newsitems
        .sort_by_key(|item| std::cmp::Reverse(item.date));
    let mut articles = Vec::new();
    for item in data.newsitems {
        if item.feedname != "steam_community_announcements"
            || item
                .tags
                .iter()
                .any(|tag| tag == "mod_hide_library_overview")
        {
            continue;
        }
        let Ok(gid) = item.gid.parse() else { continue };
        let title = item.title.trim().to_owned();
        let lower = title.to_lowercase();
        let patch = item
            .tags
            .iter()
            .any(|tag| matches!(tag.as_str(), "patchnotes" | "patch_notes"))
            || lower.contains("patch notes")
            || lower.contains("patchnotes")
            || lower.contains("патчноут");
        let text = plain_text(&item.contents);
        let mut words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some((end, _)) = words.char_indices().nth(180) {
            words.truncate(end);
            words.push('…');
        }
        let date = chrono::DateTime::from_timestamp(item.date, 0)
            .map(|day| day.format("%d.%m.%Y").to_string())
            .unwrap_or_default();
        articles.push(Article {
            gid,
            title,
            date,
            author: item.author,
            patch,
            text,
            excerpt: words,
        });
    }
    Ok(articles)
}

fn load(id: u32, force: bool) -> Result<(Vec<Article>, bool)> {
    let language = crate::language::steam();
    // Older versions cached Russian articles under the bare AppID.
    let path = Path::new("engine/news").join(match language {
        "russian" => format!("{id}.json"),
        _ => format!("{id}-{language}.json"),
    });
    let cached = fs::read(&path)
        .ok()
        .and_then(|bytes| parse(id, &bytes).ok());
    if !force
        && path
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age < CACHE_AGE)
        && let Some(data) = cached
    {
        return Ok((data, false));
    }
    let result = (|| -> Result<Vec<Article>> {
        let response = Command::new("curl.exe")
            .creation_flags(0x08000000)
            .args(["-q", "-fsS", "--max-time", "12", "--max-filesize", "4194304"])
            .arg(format!("https://api.steampowered.com/ISteamNews/GetNewsForApp/v2/?appid={id}&count=40&l={}&format=json", language))
            .output()?;
        if !response.status.success() {
            return Err(tr!("Steam news unavailable", "Новости Steam недоступны").into());
        }
        let articles = parse(id, &response.stdout)?;
        if fs::create_dir_all("engine/news").is_ok() {
            let _ = fs::write(&path, response.stdout);
        }
        Ok(articles)
    })();
    match result {
        Ok(items) => Ok((items, false)),
        Err(error) => cached.map(|items| (items, true)).ok_or(error),
    }
}

type Receiver = mpsc::Receiver<std::result::Result<(Vec<Article>, bool), String>>;

pub struct Feed {
    pub id: u32,
    pending: Option<Receiver>,
    items: Vec<Article>,
    patches: bool,
    shown: usize,
    opened: Option<usize>,
    status: String,
}

impl Feed {
    pub fn new(ctx: &egui::Context, id: u32) -> Self {
        let mut feed = Self {
            id,
            pending: None,
            items: Vec::new(),
            patches: false,
            shown: 4,
            opened: None,
            status: String::new(),
        };
        feed.request(ctx, false);
        feed
    }

    fn request(&mut self, ctx: &egui::Context, force: bool) {
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let ctx = ctx.clone();
        let id = self.id;
        std::thread::spawn(move || {
            let _ = sender.send(load(id, force).map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
    }

    fn reader(&mut self, ctx: &egui::Context, index: usize) {
        let article = &self.items[index];
        let response = egui::Modal::new(egui::Id::new("steam_news")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.).min(650.));
            ui.heading(&article.title);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&article.date).color(MUTED));
                if !article.author.is_empty() {
                    ui.label(&article.author);
                }
                ui.hyperlink_to(
                    tr!("Open in Steam", "Открыть в Steam"),
                    format!(
                        "https://store.steampowered.com/news/app/{}/view/{}",
                        self.id, article.gid
                    ),
                );
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(article.gid)
                .max_height((ctx.content_rect().height() - 225.).max(100.))
                .show(ui, |ui| {
                    if article.text.is_empty() {
                        ui.label(tr!(
                            "Read this post on Steam.",
                            "Публикация доступна в Steam."
                        ));
                    } else {
                        ui.label(RichText::new(&article.text).size(15.));
                    }
                });
            ui.button(tr!("Close", "Закрыть")).clicked()
        });
        if response.inner || response.should_close() {
            self.opened = None;
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(result) = self.pending.as_ref().and_then(|task| task.try_recv().ok()) {
            self.pending = None;
            self.opened = None;
            match result {
                Ok((items, stale)) => {
                    self.items = items;
                    self.status = if stale {
                        tr!(
                            "Steam offline · Showing cached news",
                            "Нет связи со Steam · Показана сохранённая лента"
                        )
                        .into()
                    } else {
                        String::new()
                    };
                }
                Err(_) => {
                    self.status = tr!(
                        "Could not load Steam news",
                        "Не удалось загрузить новости Steam"
                    )
                    .into()
                }
            }
        }
        egui::Frame::new()
            .inner_margin(egui::Margin::ZERO)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr!("Game news", "Новости игры"))
                            .size(20.)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(10.);
                    let previous = self.patches;
                    if crate::theme::tab(ui, tr!("All", "Все"), !self.patches) {
                        self.patches = false;
                    }
                    if crate::theme::tab(ui, tr!("Patch notes", "Патчноуты"), self.patches)
                    {
                        self.patches = true;
                    }
                    if previous != self.patches {
                        self.shown = 4;
                    }
                    if self.pending.is_some() {
                        ui.spinner();
                    } else if ui
                        .button("↻")
                        .on_hover_text(tr!("Refresh feed", "Обновить ленту"))
                        .clicked()
                    {
                        self.request(ui.ctx(), true);
                    }
                });
                if !self.status.is_empty() {
                    ui.label(RichText::new(&self.status).color(MUTED));
                }
                let articles = self
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| !self.patches || item.patch);
                let count = articles.clone().count();
                if count == 0 && self.pending.is_none() && self.status.is_empty() {
                    ui.label(if self.patches {
                        tr!(
                            "No patch notes in recent posts",
                            "В последних публикациях нет патчноутов"
                        )
                    } else {
                        tr!("No developer posts", "Нет публикаций разработчиков")
                    });
                }
                ui.spacing_mut().item_spacing.y = 12.;
                for (index, article) in articles.take(self.shown) {
                    let response = egui::Frame::new()
                        .fill(PANEL)
                        .inner_margin(egui::Margin::symmetric(16, 12))
                        .corner_radius(6)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 6.;
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(if article.patch {
                                        tr!("Patch notes", "Патчноут")
                                    } else {
                                        tr!("Announcement", "Объявление")
                                    })
                                    .color(BLUE)
                                    .size(12.),
                                );
                                ui.label(RichText::new(&article.date).color(MUTED).size(12.));
                            });
                            ui.label(
                                RichText::new(&article.title)
                                    .size(18.)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            if !article.excerpt.is_empty() {
                                ui.label(
                                    RichText::new(&article.excerpt)
                                        .color(Color32::from_rgb(192, 204, 216)),
                                );
                            }
                        })
                        .response;
                    if ui
                        .interact(
                            response.rect,
                            ui.id().with(article.gid),
                            egui::Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.opened = Some(index);
                    }
                }
                if self.shown < count && ui.button(tr!("Show more", "Показать ещё")).clicked()
                {
                    self.shown += 4;
                }
                ui.hyperlink_to(
                    tr!("All Steam news", "Все новости в Steam"),
                    format!("https://store.steampowered.com/news/app/{}", self.id),
                );
            });
        if let Some(index) = self.opened {
            self.reader(ui.ctx(), index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_patch_notes_and_ignores_hidden_and_external_posts() {
        let bytes = br#"{"appnews":{"appid":1,"newsitems":[
            {"gid":"12","title":"Version 2","date":100,"feedname":"steam_community_announcements","tags":["patchnotes"],"contents":"[h2]Fixes[/h2][list][*]One[/list][img]https://example.com/image.jpg[/img]"},
            {"gid":"13","title":"Hidden","date":200,"feedname":"steam_community_announcements","tags":["mod_hide_library_overview"]},
            {"gid":"14","title":"External","date":300,"feedname":"other"}
        ]}}"#;
        let items = parse(1, bytes).unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].patch);
        assert_eq!(items[0].text, "Fixes\n• One");
        assert!(parse(2, bytes).is_err());
    }
}
