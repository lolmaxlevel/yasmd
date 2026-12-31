use super::{Options, Progress, Shared};
use crate::{BLUE, Result, theme};
use eframe::egui::{self, RichText, Stroke, pos2, vec2};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HISTORY: usize = 60;
const MIB: f64 = 1048576.;

#[derive(Default)]
pub struct Panel {
    diagnostics: super::diagnostics::Diagnostics,
    open: bool,
    name: String,
    progress: Option<Shared>,
    meter: Meter,
    finished: bool,
    failed: bool,
    login_visible: bool,
}

struct Meter {
    since: Instant,
    last: [u64; 2],
    samples: VecDeque<[f64; 2]>,
}

impl Default for Meter {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            last: [0; 2],
            samples: VecDeque::new(),
        }
    }
}

impl Meter {
    fn sample(&mut self, now: Instant, counters: [u64; 2], finished: bool) {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed.is_zero() || (!finished && elapsed < Duration::from_secs(1)) {
            return;
        }
        let rates = std::array::from_fn(|i| {
            counters[i].saturating_sub(self.last[i]) as f64 / elapsed.as_secs_f64() / MIB
        });
        if self.samples.len() == HISTORY {
            self.samples.pop_front();
        }
        self.samples.push_back(rates);
        self.last = counters;
        self.since = now;
    }

    fn graph(&self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(
            vec2(
                ui.available_width(),
                (ui.ctx().content_rect().height() * 0.20).clamp(90., 180.),
            ),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6., theme::RAIL);
        let peak = self.samples.iter().flatten().copied().fold(1., f64::max);
        let limit = (peak * 1.1).ceil();
        let plot = rect.shrink2(vec2(12., 12.));
        for row in 0..=4 {
            let y = plot.top() + plot.height() * row as f32 / 4.;
            painter.hline(plot.x_range(), y, Stroke::new(1.0_f32, crate::PANEL));
        }
        let dx = plot.width() / HISTORY as f32;
        let mut disk = Vec::new();
        for (index, sample) in self.samples.iter().enumerate() {
            let x = plot.right() - (self.samples.len() - index) as f32 * dx;
            let y = |rate: f64| plot.bottom() - plot.height() * (rate / limit) as f32;
            painter.rect_filled(
                egui::Rect::from_min_max(pos2(x, y(sample[0])), pos2(x + dx * 0.75, plot.bottom())),
                1.,
                BLUE,
            );
            disk.push(pos2(x + dx * 0.4, y(sample[1])));
        }
        if disk.len() == 1 {
            painter.circle_filled(disk[0], 2., theme::GREEN);
        } else if disk.len() > 1 {
            painter.add(egui::Shape::line(disk, Stroke::new(2.0_f32, theme::GREEN)));
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr!("Last 60 seconds", "Последние 60 секунд"))
                    .size(13.)
                    .color(theme::MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(tr_format!(
                        "Scale up to {limit:.0} MiB/s",
                        "Шкала до {limit:.0} МиБ/с"
                    ))
                    .size(13.)
                    .color(theme::MUTED),
                );
            });
        });
    }
}

impl Panel {
    pub fn start(&mut self, name: String) -> Result<Shared> {
        let options = Options::load()?;
        smd_core::services::cdn_servers::set_choice(options.choice());
        let progress = Shared::new(std::sync::Mutex::new(Progress {
            message: tr!("Refreshing manifest…", "Обновление манифеста…").into(),
            parallel: options.parallel,
            ..Default::default()
        }));
        *self = Self {
            name,
            progress: Some(progress.clone()),
            ..Default::default()
        };
        Ok(progress)
    }

    pub fn finish(&mut self, message: &str, failed: bool) {
        if let Some(progress) = &self.progress {
            let mut status = progress.lock().unwrap();
            let (network, disk, _, _) = status.transfer.snapshot();
            if self.meter.last != [network, disk] {
                self.meter.sample(Instant::now(), [network, disk], true);
            }
            self.finished = true;
            self.failed = failed;
            self.open |= failed && !status.cancelled();
            status.qr = None;
            status.message = message.into();
            if !failed {
                status.percent = Some(1.);
            }
        }
    }

    pub fn button(&mut self, ui: &mut egui::Ui) {
        let active = self.progress.is_some() && !self.finished;
        let color = if active {
            BLUE
        } else if self.failed {
            egui::Color32::LIGHT_RED
        } else {
            egui::Color32::WHITE
        };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(tr!("↓  Downloads", "↓  Загрузки"))
                        .size(16.)
                        .color(color),
                )
                .frame(false),
            )
            .clicked()
        {
            self.open = true;
        }
        if active {
            let status = self.progress.as_ref().unwrap().lock().unwrap();
            let (network, disk, _, _) = status.transfer.snapshot();
            let now = Instant::now();
            self.meter.sample(now, [network, disk], false);
            self.diagnostics.sample(now, status.transfer.diagnostics());
            if status.qr.is_some() && !self.login_visible {
                self.open = true;
            }
            self.login_visible = status.qr.is_some();
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let response = egui::Modal::new(egui::Id::new("downloads")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 64.).min(740.));
            ui.horizontal(|ui| {
                crate::theme::heading(ui, tr!("Downloads", "Загрузки"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(tr!("Close", "Закрыть")).clicked() {
                        self.open = false;
                    }
                });
            });
            ui.separator();
            let Some(progress) = &self.progress else {
                ui.label(
                    RichText::new(tr!("No active downloads", "Нет активных загрузок"))
                        .color(theme::MUTED),
                );
                return;
            };
            let mut status = progress.lock().unwrap();
            let (network, disk, retries, host) = status.transfer.snapshot();
            ui.add(egui::Label::new(RichText::new(&self.name).size(19.).strong()).truncate());
            if let Some(qr) = &status.qr {
                ui.label(&status.message);
                ui.image(qr);
            } else {
                let rates = if self.finished {
                    [0.; 2]
                } else {
                    self.meter.samples.back().copied().unwrap_or_default()
                };
                let peak = self
                    .meter
                    .samples
                    .iter()
                    .map(|rate| rate[0])
                    .fold(0., f64::max);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(tr_format!(
                            "Network  {:.1} MiB/s",
                            "Сеть  {:.1} МиБ/с",
                            rates[0]
                        ))
                        .color(BLUE)
                        .strong(),
                    );
                    ui.label(
                        RichText::new(tr_format!(
                            "Disk  {:.1} MiB/s",
                            "Диск  {:.1} МиБ/с",
                            rates[1]
                        ))
                        .color(theme::GREEN)
                        .strong(),
                    );
                    ui.label(
                        RichText::new(tr_format!(
                            "Peak network  {peak:.1} MiB/s",
                            "Пик сети  {peak:.1} МиБ/с"
                        ))
                        .color(theme::MUTED),
                    );
                });
                self.meter.graph(ui);
                self.diagnostics
                    .show(ui, status.transfer.diagnostics(), self.finished);
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr_format!(
                        "Received {:.1} MiB",
                        "Получено {:.1} МиБ",
                        network as f64 / MIB
                    ));
                    ui.label(tr_format!(
                        "Written {:.1} MiB",
                        "Записано {:.1} МиБ",
                        disk as f64 / MIB
                    ));
                    ui.label(tr_format!("Retries {retries}", "Повторов {retries}"));
                    let limit = status.transfer.concurrency();
                    if limit != 0 {
                        let mode = if status.parallel == 0 {
                            tr!("Auto", "Авто")
                        } else {
                            tr!("Manual", "Вручную")
                        };
                        ui.label(tr_format!(
                            "Request limit  {limit} ({mode})",
                            "Лимит запросов  {limit} ({mode})"
                        ));
                    }
                });
                if !host.is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr_format!(
                                "Last server  {host}",
                                "Последний сервер  {host}"
                            ))
                            .color(theme::MUTED),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&host);
                }
                if let Some(value) = status.percent {
                    ui.add(
                        egui::ProgressBar::new(value)
                            .fill(BLUE)
                            .show_percentage()
                            .desired_height(16.),
                    );
                }
                let color = if self.failed {
                    egui::Color32::LIGHT_RED
                } else {
                    theme::MUTED
                };
                ui.add(egui::Label::new(RichText::new(&status.message).color(color)).truncate())
                    .on_hover_text(&status.message);
            }
            if !self.finished
                && ui
                    .add_enabled(
                        !status.cancelled(),
                        egui::Button::new(tr!("Cancel download", "Отменить загрузку")),
                    )
                    .clicked()
            {
                status.cancel();
            }
        });
        if response.should_close() {
            self.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rates_use_distinct_counters_and_keep_one_minute() {
        let mut meter = Meter::default();
        let start = meter.since;
        meter.sample(start + Duration::from_secs(2), [4 << 20, 6 << 20], false);
        assert_eq!(meter.samples[0], [2., 3.]);
        meter.sample(start + Duration::from_secs(3), [4 << 20, 6 << 20], false);
        assert_eq!(meter.samples[1], [0., 0.]);
        for second in 4..70 {
            meter.sample(
                start + Duration::from_secs(second),
                [4 << 20, 6 << 20],
                false,
            );
        }
        assert_eq!(meter.samples.len(), HISTORY);
    }

    #[test]
    fn active_download_controls_fit_minimum_window() {
        let ctx = egui::Context::default();
        crate::setup(&ctx);
        let mut panel = Panel {
            open: true,
            name: "Test".into(),
            progress: Some(Shared::default()),
            ..Default::default()
        };
        panel.meter.samples.push_back([40., 55.]);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(800., 520.));
        for frame in 0..3 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                        ui.horizontal(|ui| panel.button(ui));
                    });
                    panel.show(ctx);
                },
            );
            if frame == 0 {
                continue;
            }
            let mut found = false;
            for shape in output.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(
                        screen.contains_rect(rect),
                        "{} {rect:?}",
                        text.galley.text()
                    );
                    found |= text.galley.text() == "Cancel download";
                }
            }
            assert!(found);
        }
    }
}
