use crate::theme;
use eframe::egui::{self, RichText};
use smd_core::services::transfer_stats::{Phase, Snapshot};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Diagnostics {
    samples: VecDeque<(Instant, Snapshot)>,
    last: Option<Reading>,
}

#[derive(Clone, Copy)]
struct Reading {
    seconds: f64,
    processing: f64,
    writing: f64,
    queue: f64,
    requests: usize,
    idle: Duration,
    retries: usize,
    timeouts: usize,
    drop: Option<f64>,
}

impl Diagnostics {
    pub fn sample(&mut self, now: Instant, current: Snapshot) {
        if current.phase != Phase::Transferring {
            self.samples.clear();
            return;
        }
        if self
            .samples
            .back()
            .is_some_and(|(last, _)| now.duration_since(*last) < Duration::from_secs(1))
        {
            return;
        }
        self.samples.push_back((now, current));
        while self
            .samples
            .front()
            .is_some_and(|(start, _)| now.duration_since(*start) > Duration::from_secs(20))
        {
            self.samples.pop_front();
        }
        self.last = self.reading();
    }

    fn reading(&self) -> Option<Reading> {
        let (previous_start, previous) = self.samples.front()?;
        let (end, last) = self.samples.back()?;
        let (start, first) = self
            .samples
            .iter()
            .find(|(time, _)| end.duration_since(*time) <= Duration::from_secs(5))?;
        let seconds = end.duration_since(*start).as_secs_f64();
        if seconds < 2. || last.workers == 0 {
            return None;
        }
        let busy = |a: Duration, b: Duration| b.saturating_sub(a).as_secs_f64() / seconds;
        let previous_seconds = start.duration_since(*previous_start).as_secs_f64();
        let drop = if previous_seconds >= 5. && first.received > previous.received {
            let reference = (first.received - previous.received) as f64 / previous_seconds;
            let current = last.received.saturating_sub(first.received) as f64 / seconds;
            Some(1. - current / reference)
        } else {
            None
        };
        Some(Reading {
            seconds,
            processing: busy(first.processing_time, last.processing_time) / last.workers as f64,
            writing: busy(first.writing_time, last.writing_time) / last.workers as f64,
            queue: busy(first.queue_time, last.queue_time),
            requests: last.requests,
            idle: last.idle,
            retries: last.retries.saturating_sub(first.retries),
            timeouts: last.timeouts.saturating_sub(first.timeouts),
            drop,
        })
    }

    pub fn show(&self, ui: &mut egui::Ui, status: Snapshot, finished: bool) {
        let reading = if finished { self.last } else { self.reading() };
        let title = if finished {
            tr!("Latest reading", "Последний замер")
        } else {
            match status.phase {
                Phase::Preparing => tr!("Preparing files on disk", "Подготовка файлов на диске"),
                Phase::Verifying => tr!(
                    "Verifying downloaded chunks",
                    "Проверка уже скачанных блоков"
                ),
                Phase::Idle => return,
                Phase::Transferring => reading.as_ref().map_or(
                    tr!("Measuring transfer speed…", "Собираем данные о скорости…"),
                    Reading::reason,
                ),
            }
        };
        if finished && reading.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).strong().color(egui::Color32::WHITE));
            if let Some(drop) = reading
                .and_then(|data| data.drop)
                .filter(|drop| *drop >= 0.25)
            {
                ui.label(
                    RichText::new(tr_format!("Network −{:.0}%", "Сеть −{:.0}%", drop * 100.))
                        .color(theme::MUTED),
                )
                .on_hover_text(tr!(
                    "Speed compared with the previous interval for this depot",
                    "Скорость относительно предыдущего участка передачи в этом депо"
                ));
            }
        });
        if let Some(data) = reading {
            let metrics = tr_format!(
                "Over {:.0} s   ·   Processing {:.0}%   ·   Writing {:.0}%   ·   Queued {:.1}   ·   Retries {}   ·   Timeouts {}",
                "За {:.0} с   ·   Обработка {:.0}%   ·   Запись {:.0}%   ·   В очереди {:.1}   ·   Повторы {}   ·   Тайм-ауты {}",
                data.seconds,
                data.processing * 100.,
                data.writing * 100.,
                data.queue,
                data.retries,
                data.timeouts,
            );
            ui.add(egui::Label::new(RichText::new(metrics).size(13.).color(theme::MUTED)).truncate())
                .on_hover_text(tr!("Processing and writing show the share of downloader worker time spent on each task. Queued shows the average number of chunks waiting for processing. These figures cover the downloader only.", "Обработка и запись — доли времени рабочих потоков загрузчика. В очереди — среднее число блоков, ожидающих обработки. Показатели не отражают общую загрузку процессора и диска Windows."));
        }
    }
}

impl Reading {
    fn reason(&self) -> &'static str {
        if self.queue >= 0.5 && self.processing + self.writing >= 0.75 {
            if self.writing > self.processing * 1.5 {
                tr!(
                    "Likely cause — disk writes",
                    "Вероятная причина — запись на диск"
                )
            } else if self.processing > self.writing * 1.5 {
                tr!(
                    "Likely cause — decompression and verification",
                    "Вероятная причина — распаковка и проверка блоков"
                )
            } else {
                tr!(
                    "Chunks are waiting for decompression and writing",
                    "Блоки ждут распаковки и записи"
                )
            }
        } else if self.timeouts > 0 || self.retries >= 2 {
            tr!(
                "CDN retries are slowing the download",
                "Повторные запросы к CDN замедляют загрузку"
            )
        } else if self.requests > 0 && self.idle >= Duration::from_secs(2) {
            tr!(
                "Requests are active but the CDN has yet to send data",
                "Есть активные запросы, но данные от CDN пока не поступают"
            )
        } else if self.drop.is_some_and(|drop| drop >= 0.25)
            && self.requests > 0
            && self.processing + self.writing < 0.5
            && self.queue < 0.5
        {
            tr!(
                "Most time is spent waiting for CDN data",
                "Загрузчик в основном ждёт данные от CDN"
            )
        } else {
            tr!(
                "No obvious bottleneck",
                "Явного ограничения сейчас не видно"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_only_the_current_transfer_and_ignores_normal_network_activity() {
        let start = Instant::now();
        let mut diagnostics = Diagnostics::default();
        let mut status = Snapshot {
            phase: Phase::Transferring,
            workers: 4,
            requests: 16,
            ..Default::default()
        };
        for second in 0..=15 {
            status.received += if second <= 10 { 40 << 20 } else { 10 << 20 };
            diagnostics.sample(start + Duration::from_secs(second), status);
            if second == 10 {
                assert!(
                    diagnostics
                        .reading()
                        .unwrap()
                        .reason()
                        .contains("No obvious")
                );
            }
        }
        let reading = diagnostics.reading().unwrap();
        assert_eq!(reading.drop, Some(0.75));
        assert!(reading.reason().contains("CDN"));
        status.phase = Phase::Verifying;
        diagnostics.sample(start + Duration::from_secs(16), status);
        assert!(diagnostics.reading().is_none());
    }

    #[test]
    fn distinguishes_processing_write_and_network_pressure() {
        let mut data = Reading {
            seconds: 5.,
            processing: 0.1,
            writing: 0.8,
            queue: 2.,
            requests: 8,
            idle: Duration::ZERO,
            retries: 0,
            timeouts: 0,
            drop: None,
        };
        assert!(data.reason().contains("disk"));
        data.processing = 0.8;
        data.writing = 0.1;
        assert!(data.reason().contains("decompression"));
        data.queue = 0.;
        data.processing = 0.1;
        data.idle = Duration::from_secs(3);
        assert!(data.reason().contains("CDN"));
        data.idle = Duration::ZERO;
        data.requests = 0;
        assert!(data.reason().contains("No obvious"));
        data.timeouts = 1;
        assert!(data.reason().contains("CDN retries"));
    }
}
