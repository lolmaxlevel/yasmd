use std::time::{Duration, Instant};

const MIN: usize = 8;
const MAX: usize = super::MAX_CHUNK_CONCURRENCY as usize;
const STEP: usize = 8;
const INTERVAL: Duration = Duration::from_secs(4);
const RETEST: Duration = Duration::from_secs(24);

#[derive(Default)]
struct Sample {
    bytes: u64,
    chunks: u64,
    single_files: u64,
}

impl Sample {
    fn comparable(&self, other: &Self) -> bool {
        let average = |sample: &Self| sample.bytes as f64 / sample.chunks as f64;
        let singles = |sample: &Self| sample.single_files as f64 / sample.chunks as f64;
        let ratio = average(self) / average(other);
        (0.67..=1.5).contains(&ratio) && (singles(self) - singles(other)).abs() <= 0.25
    }
}

pub(super) struct Auto {
    since: Instant,
    sample: Sample,
    retries: usize,
    baseline: Option<(Sample, f64)>,
    next_probe: Instant,
}

impl Auto {
    pub fn new(now: Instant, retries: usize) -> Self {
        Self {
            since: now,
            sample: Sample::default(),
            retries,
            baseline: None,
            next_probe: now,
        }
    }

    pub fn record(&mut self, bytes: u64, single_file: bool) {
        self.sample.bytes += bytes;
        self.sample.chunks += 1;
        self.sample.single_files += u64::from(single_file);
    }

    pub fn update(&mut self, now: Instant, current: usize, retries: usize) -> usize {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < INTERVAL {
            return current;
        }
        let sample = std::mem::take(&mut self.sample);
        let failures = retries.saturating_sub(self.retries);
        self.since = now;
        self.retries = retries;
        if failures >= 3 && failures as u64 * 10 >= sample.chunks {
            self.baseline = None;
            self.next_probe = now + RETEST;
            return current.saturating_sub(STEP).max(MIN);
        }
        if sample.chunks < 8 || sample.bytes == 0 {
            self.baseline = None;
            return current;
        }
        let rate = sample.bytes as f64 / elapsed.as_secs_f64();
        if let Some((previous, previous_rate)) = self.baseline.take() {
            if !sample.comparable(&previous) {
                // A new workload needs a fresh measurement at the current limit.
                return current;
            }
            if rate < previous_rate * 1.05 {
                self.next_probe = now + RETEST;
                return current.saturating_sub(STEP).max(MIN);
            }
        }
        if now >= self.next_probe && current < MAX {
            self.baseline = Some((sample, rate));
            return (current + STEP).min(MAX);
        }
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_raise_limit_plateau_reverts_and_retries_reduce_it() {
        let start = Instant::now();
        let mut auto = Auto::new(start, 0);
        let mut next = |secs, limit, chunks, retries| {
            for _ in 0..chunks {
                auto.record(1 << 20, false);
            }
            auto.update(start + Duration::from_secs(secs), limit, retries)
        };
        assert_eq!(next(4, 16, 100, 0), 24);
        assert_eq!(next(8, 24, 130, 0), 32);
        assert_eq!(next(12, 32, 131, 0), 24);
        assert_eq!(next(16, 24, 130, 0), 24);
        assert_eq!(next(20, 24, 14, 4), 16);
        assert_eq!(next(24, 16, 15, 7), 8);
        assert_eq!(next(28, 8, 20, 10), 8);
        assert_eq!(next(52, 8, 110, 10), 16);
    }

    #[test]
    fn changes_in_file_mix_or_compressed_size_restart_the_comparison() {
        let start = Instant::now();
        for (size, single) in [(1 << 20, true), (32 << 10, false), (32 << 10, true)] {
            let mut auto = Auto::new(start, 0);
            let mut next = |secs, limit, count, bytes, single| {
                for _ in 0..count {
                    auto.record(bytes, single);
                }
                auto.update(start + Duration::from_secs(secs), limit, 0)
            };
            assert_eq!(next(4, 16, 100, 1 << 20, false), 24);
            assert_eq!(next(8, 24, 75, size, single), 24);
            assert_eq!(next(12, 24, 75, size, single), 32);
            assert_eq!(next(16, 32, 100, size, single), 40);
            assert_eq!(next(20, 40, 100, 1 << 20, false), 40);
        }
    }
}
