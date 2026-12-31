use crate::{BLUE, PANEL, page};
use eframe::egui::{self, Color32, RichText, Stroke, vec2};
use std::{collections::BTreeMap, sync::mpsc};

pub const BG: Color32 = Color32::from_rgb(18, 26, 37);
pub const RAIL: Color32 = Color32::from_rgb(14, 21, 31);
pub const MUTED: Color32 = Color32::from_rgb(152, 174, 195);
pub const GREEN: Color32 = Color32::from_rgb(151, 221, 100);
const HOVER: Color32 = Color32::from_rgb(42, 59, 78);
const SELECTED: Color32 = Color32::from_rgb(33, 65, 87);

pub fn apply(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        style.spacing.button_padding = vec2(12., 8.);
        style.spacing.item_spacing = vec2(9., 10.);
        style.spacing.interact_size = vec2(36., 30.);
        style.spacing.scroll = egui::style::ScrollStyle::thin();
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(15.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(14.));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, egui::FontId::proportional(23.));
        let visuals = &mut style.visuals;
        visuals.panel_fill = BG;
        visuals.window_fill = PANEL;
        visuals.window_stroke = Stroke::new(1.0_f32, HOVER);
        visuals.window_corner_radius = 8.into();
        visuals.extreme_bg_color = RAIL;
        visuals.faint_bg_color = Color32::from_rgb(24, 35, 49);
        visuals.hyperlink_color = BLUE;
        visuals.selection.bg_fill = SELECTED;
        visuals.selection.stroke = Stroke::new(1.0_f32, BLUE);
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.fg_stroke.color = Color32::from_rgb(215, 227, 238);
        widgets.noninteractive.bg_stroke.color = HOVER;
        widgets.inactive.fg_stroke.color = Color32::from_rgb(207, 220, 232);
        for (widget, fill) in [
            (&mut widgets.inactive, Color32::from_rgb(43, 59, 77)),
            (&mut widgets.hovered, Color32::from_rgb(55, 80, 104)),
            (&mut widgets.active, SELECTED),
            (&mut widgets.open, SELECTED),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = Stroke::NONE;
            widget.corner_radius = 5.into();
            widget.expansion = 0.;
        }
        widgets.active.bg_stroke = Stroke::new(1.0_f32, BLUE);
    });
}

pub fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(RAIL)).fill(BLUE)
}

pub fn heading(ui: &mut egui::Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(28.)
            .strong()
            .color(Color32::WHITE),
    );
}

pub fn search_field(
    ui: &mut egui::Ui,
    query: &mut String,
    hint: &str,
    width: f32,
    height: f32,
) -> egui::Response {
    let has_query = !query.is_empty();
    let response = ui.add_sized(
        [width, height],
        egui::TextEdit::singleline(query)
            .font(egui::FontId::proportional(15.))
            .hint_text(hint)
            .background_color(PANEL)
            .margin(egui::Margin {
                left: 38,
                right: if has_query { 34 } else { 10 },
                top: 8,
                bottom: 8,
            })
            .vertical_align(egui::Align::Center),
    );
    let center = response.rect.left_center() + vec2(17., -2.);
    let stroke = Stroke::new(1.7_f32, if response.has_focus() { BLUE } else { MUTED });
    ui.painter().circle_stroke(center, 6., stroke);
    ui.painter()
        .line_segment([center + vec2(4., 4.), center + vec2(9., 9.)], stroke);
    if has_query {
        let center = response.rect.right_center() - vec2(17., 0.);
        let clear = ui.interact(
            egui::Rect::from_center_size(center, vec2(26., 26.)),
            response.id.with("clear"),
            egui::Sense::click(),
        );
        let color = if clear.hovered() {
            Color32::WHITE
        } else {
            MUTED
        };
        ui.painter().text(
            center,
            egui::Align2::CENTER_CENTER,
            "×",
            egui::FontId::proportional(20.),
            color,
        );
        if clear.on_hover_text(tr!("Clear", "Очистить")).clicked()
            || response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape))
        {
            query.clear();
            response.request_focus();
            let mut response = response;
            response.mark_changed();
            return response;
        }
    }
    response
}

pub fn tab(ui: &mut egui::Ui, title: &str, active: bool) -> bool {
    let text = RichText::new(title)
        .size(16.)
        .color(if active { BLUE } else { MUTED });
    let response = ui.add(egui::Button::new(text).frame(false).min_size(vec2(0., 40.)));
    if active || response.hovered() {
        let rect = response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.left_bottom() - vec2(0., 2.), vec2(rect.width(), 2.)),
            0.,
            if active { BLUE } else { HOVER },
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub fn navigation(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    let fill = if selected {
        SELECTED
    } else {
        Color32::TRANSPARENT
    };
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 36.), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        5.,
        if response.hovered() || response.has_focus() {
            HOVER
        } else {
            fill
        },
    );
    if selected {
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min, vec2(3., rect.height())),
            1.,
            BLUE,
        );
    }
    painter.text(
        rect.left_center() + vec2(12., 0.),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(15.),
        if selected { BLUE } else { Color32::WHITE },
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[derive(Default)]
pub struct Covers {
    textures: BTreeMap<u32, egui::TextureHandle>,
    requested: std::collections::BTreeSet<u32>,
    pending: Option<mpsc::Receiver<(u32, egui::ColorImage)>>,
}

impl Covers {
    pub fn load(&mut self, ctx: &egui::Context, games: &[crate::Game]) {
        if let Some(rx) = &self.pending {
            loop {
                match rx.try_recv() {
                    Ok((id, image)) => {
                        self.textures.insert(
                            id,
                            ctx.load_texture(format!("library-{id}"), image, Default::default()),
                        );
                    }
                    Err(mpsc::TryRecvError::Empty) => return,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
            self.pending = None;
        }
        let ids = games
            .iter()
            .map(|game| game.id)
            .filter(|id| self.requested.insert(*id))
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.pending = Some(receiver);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            for id in ids {
                if let Some(image) = page::library_cover(id) {
                    let mut thumbnail = egui::ColorImage::filled([168, 84], Color32::TRANSPARENT);
                    let width = image.width().min(image.height() * 2);
                    let height = image.height().min(image.width().div_ceil(2));
                    let left = (image.width() - width) / 2;
                    let top = (image.height() - height) / 2;
                    for y in 0..thumbnail.height() {
                        for x in 0..thumbnail.width() {
                            thumbnail[(x, y)] = image[(
                                left + x * width / thumbnail.width(),
                                top + y * height / thumbnail.height(),
                            )];
                        }
                    }
                    if sender.send((id, thumbnail)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
            drop(sender);
            ctx.request_repaint();
        });
    }

    pub fn row(
        &self,
        ui: &mut egui::Ui,
        game: &crate::Game,
        selected: bool,
        status: Option<(&str, Color32)>,
    ) -> bool {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 58.), egui::Sense::click());
        let painter = ui.painter().with_clip_rect(rect);
        if selected || response.hovered() || response.has_focus() {
            painter.rect_filled(rect, 5., if selected { SELECTED } else { HOVER });
        }
        if selected {
            painter.rect_filled(
                egui::Rect::from_min_size(rect.min, vec2(3., rect.height())),
                1.,
                BLUE,
            );
        }
        let cover =
            egui::Rect::from_center_size(rect.left_center() + vec2(44., 0.), vec2(72., 36.));
        if let Some(image) = self.textures.get(&game.id) {
            crate::add::Panel::cover(ui, Some(image), cover);
        } else {
            painter.rect_filled(cover, 3., PANEL);
            painter.text(
                cover.center(),
                egui::Align2::CENTER_CENTER,
                game.name.chars().next().unwrap_or('?'),
                egui::FontId::proportional(16.),
                MUTED,
            );
        }
        let mut job = egui::text::LayoutJob::simple(
            game.name.clone(),
            egui::FontId::proportional(15.),
            if selected {
                Color32::WHITE
            } else {
                Color32::from_rgb(204, 218, 233)
            },
            rect.width() - 98.,
        );
        job.wrap.max_rows = if status.is_some() { 1 } else { 2 };
        let title = painter.layout_job(job);
        let x = cover.right() + 10.;
        let y = if status.is_some() {
            rect.top() + 9.
        } else {
            rect.center().y - title.size().y / 2.
        };
        painter.galley(egui::pos2(x, y), title, Color32::WHITE);
        if let Some((text, color)) = status {
            painter.text(
                egui::pos2(x, rect.bottom() - 9.),
                egui::Align2::LEFT_BOTTOM,
                text,
                egui::FontId::proportional(13.),
                color,
            );
        }
        response
            .on_hover_text(&game.name)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}
