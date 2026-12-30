//! Windowed, deterministic control of one publisher's nominal video rate.
use crate::OutputError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateAdjustReason {
    Congestion,
    Recovery,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitrateAction {
    Keep,
    Adjust {
        new_bitrate_kbps: u32,
        reason: BitrateAdjustReason,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitratePolicy {
    pub window_ms: u64,
    pub min_attempts: u64,
    pub congestion_bps: u32,
    pub down_cooldown_ms: u64,
    pub recovery_holdoff_ms: u64,
    pub clean_windows_for_recovery: u32,
    pub down_percent: u32,
    pub up_percent: u32,
}
impl Default for BitratePolicy {
    fn default() -> Self {
        Self {
            window_ms: 5000,
            min_attempts: 30,
            congestion_bps: 500,
            down_cooldown_ms: 10000,
            recovery_holdoff_ms: 60000,
            clean_windows_for_recovery: 3,
            down_percent: 25,
            up_percent: 20,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    time: u64,
    written: u64,
    dropped: u64,
}

#[derive(Debug)]
pub struct BitrateAdapter {
    target: u32,
    min: u32,
    current: u32,
    policy: BitratePolicy,
    baseline: Sample,
    last: Option<Sample>,
    last_down: Option<u64>,
    clean: u32,
    startup_backlog: bool,
}
impl BitrateAdapter {
    pub fn new(target: u32, min: u32, policy: BitratePolicy) -> Result<Self, OutputError> {
        if min < 100
            || target > 200000
            || min > target
            || policy.window_ms == 0
            || policy.min_attempts == 0
            || !(1..=10000).contains(&policy.congestion_bps)
            || policy.clean_windows_for_recovery == 0
            || !(1..=99).contains(&policy.down_percent)
            || !(1..=100).contains(&policy.up_percent)
        {
            return Err(OutputError::InvalidConfig(
                "Invalid dynamic bitrate policy or bounds".into(),
            ));
        }
        Ok(Self {
            target,
            min,
            current: target,
            policy,
            baseline: Sample::default(),
            last: None,
            last_down: None,
            clean: 0,
            startup_backlog: false,
        })
    }
    pub fn target_kbps(&self) -> u32 {
        self.target
    }
    pub fn current_kbps(&self) -> u32 {
        self.current
    }
    pub fn min_kbps(&self) -> u32 {
        self.min
    }
    pub fn rebase(&mut self, time: u64, written: u64, dropped: u64, committed: u32) {
        if self.last.is_some_and(|s| time < s.time) {
            self.last_down = None
        }
        self.current = committed.clamp(self.min, self.target);
        self.clean = 0;
        self.startup_backlog = false;
        self.baseline = Sample {
            time,
            written,
            dropped,
        };
        self.last = Some(self.baseline);
    }
    /// Count any startup backlog in the first window. A publisher already
    /// losing frames at installation can react once the sample floor is met.
    pub fn begin(&mut self, time: u64, initial_drops: u64) {
        self.rebase(time, 0, 0, self.current);
        self.startup_backlog = initial_drops > 0;
    }
    pub fn observe(&mut self, time: u64, written: u64, dropped: u64) -> BitrateAction {
        use BitrateAction::*;
        if self
            .last
            .is_none_or(|s| time < s.time || written < s.written || dropped < s.dropped)
        {
            self.rebase(time, written, dropped, self.current);
            return Keep;
        }
        let sample = Sample {
            time,
            written,
            dropped,
        };
        self.last = Some(sample);
        let p = &self.policy;
        if time - self.baseline.time < p.window_ms
            && !(self.startup_backlog && written.saturating_add(dropped) >= p.min_attempts)
        {
            return Keep;
        }
        self.startup_backlog = false;
        let base = std::mem::replace(&mut self.baseline, sample);
        let losses = u128::from(dropped - base.dropped);
        let attempts = u128::from(written - base.written) + losses;
        if attempts < u128::from(p.min_attempts) {
            self.clean = 0;
            return Keep;
        }
        let since_down = self.last_down.map_or(u64::MAX, |t| time - t);
        let rate = u64::from(self.current);
        let (next, reason) = if losses > 0 {
            self.clean = 0;
            if losses * 10000 < attempts * u128::from(p.congestion_bps)
                || since_down < p.down_cooldown_ms
                || self.current == self.min
            {
                return Keep;
            }
            self.last_down = Some(time);
            (
                self.min
                    .max((rate * u64::from(100 - p.down_percent) / 100) as u32),
                BitrateAdjustReason::Congestion,
            )
        } else {
            if self.current == self.target {
                return Keep;
            }
            self.clean = self.clean.saturating_add(1);
            if self.clean < p.clean_windows_for_recovery || since_down < p.recovery_holdoff_ms {
                return Keep;
            }
            (
                self.target
                    .min(self.current + (rate * u64::from(p.up_percent)).div_ceil(100) as u32),
                BitrateAdjustReason::Recovery,
            )
        };
        self.current = next;
        self.clean = 0;
        Adjust {
            new_bitrate_kbps: next,
            reason,
        }
    }
}
