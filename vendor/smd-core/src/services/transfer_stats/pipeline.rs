use super::TransferStats;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Preparing,
    Verifying,
    Transferring,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub received: u64,
    pub phase: Phase,
    pub workers: usize,
    pub requests: usize,
    pub idle: Duration,
    pub retries: usize,
    pub timeouts: usize,
    pub queued: usize,
    pub processing: usize,
    pub writing: usize,
    pub queue_time: Duration,
    pub processing_time: Duration,
    pub writing_time: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Gauge {
    active: usize,
    elapsed: Duration,
    since: Option<Instant>,
}

impl Gauge {
    fn total(&self, now: Instant) -> Duration {
        self.elapsed
            + self.since.map_or(Duration::ZERO, |start| {
                now.saturating_duration_since(start) * self.active as u32
            })
    }

    fn change(&mut self, now: Instant, enter: bool) {
        self.elapsed = self.total(now);
        if enter {
            self.active += 1;
        } else {
            self.active -= 1;
        }
        self.since = (self.active != 0).then_some(now);
    }
}

#[derive(Debug, Default)]
pub(super) struct Pipeline {
    pub phase: Phase,
    pub workers: usize,
    queue: Gauge,
    processing: Gauge,
    writing: Gauge,
}

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    Queue,
    Processing,
    Writing,
}

impl Pipeline {
    fn gauge(&mut self, stage: Stage) -> &mut Gauge {
        match stage {
            Stage::Queue => &mut self.queue,
            Stage::Processing => &mut self.processing,
            Stage::Writing => &mut self.writing,
        }
    }
}

pub(crate) struct Work {
    stats: TransferStats,
    stage: Stage,
}

impl Work {
    pub(crate) fn advance(&mut self, next: Stage) {
        let mut stats = self.stats.lock();
        let now = Instant::now();
        stats.pipeline.gauge(self.stage).change(now, false);
        stats.pipeline.gauge(next).change(now, true);
        self.stage = next;
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.stats
            .lock()
            .pipeline
            .gauge(self.stage)
            .change(Instant::now(), false);
    }
}

impl TransferStats {
    pub(crate) fn phase(&self, phase: Phase, workers: usize) {
        let mut stats = self.lock();
        stats.pipeline.phase = phase;
        stats.pipeline.workers = workers;
    }

    pub(crate) fn queue_work(&self) -> Work {
        self.lock().pipeline.queue.change(Instant::now(), true);
        Work {
            stats: self.clone(),
            stage: Stage::Queue,
        }
    }

    pub fn diagnostics(&self) -> Snapshot {
        let stats = self.lock();
        let now = Instant::now();
        let pipeline = &stats.pipeline;
        Snapshot {
            received: stats.bytes,
            phase: pipeline.phase,
            workers: pipeline.workers,
            requests: stats.requests,
            idle: stats
                .last_data
                .map_or(Duration::ZERO, |last| now.saturating_duration_since(last)),
            retries: stats.retries,
            timeouts: stats.timeouts,
            queued: pipeline.queue.active,
            processing: pipeline.processing.active,
            writing: pipeline.writing.active,
            queue_time: pipeline.queue.total(now),
            processing_time: pipeline.processing.total(now),
            writing_time: pipeline.writing.total(now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_stage_time_includes_unfinished_work() {
        let mut gauge = Gauge::default();
        let start = Instant::now();
        gauge.change(start, true);
        gauge.change(start + Duration::from_secs(1), true);
        assert_eq!(
            gauge.total(start + Duration::from_secs(2)),
            Duration::from_secs(3)
        );
        gauge.change(start + Duration::from_secs(3), false);
        gauge.change(start + Duration::from_secs(4), false);
        assert_eq!(
            gauge.total(start + Duration::from_secs(5)),
            Duration::from_secs(6)
        );
    }

    #[test]
    fn dropping_a_worker_clears_its_stage() {
        let stats = TransferStats::default();
        let mut work = stats.queue_work();
        assert_eq!(stats.diagnostics().queued, 1);
        work.advance(Stage::Processing);
        assert_eq!(stats.diagnostics().processing, 1);
        work.advance(Stage::Writing);
        assert_eq!(stats.diagnostics().writing, 1);
        drop(work);
        let snapshot = stats.diagnostics();
        assert_eq!(
            (snapshot.queued, snapshot.processing, snapshot.writing),
            (0, 0, 0)
        );
    }
}
