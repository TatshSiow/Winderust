//! Eligibility for bulk Memory Trim. No process handles, Windows calls or command dispatch.
use crate::{
    config::{MemoryTrimSettings, ProcessGuardSettings},
    memory_trim_values::{MemoryTrimProcessSample, SavedExclusionMatch},
    process_values::{ProcessCpuSample, ProcessInfo},
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

const MB: u64 = 1_000_000;
const CPU_IDLE_THRESHOLD_PERCENT: f32 = 1.0;
pub(crate) const AUTOMATIC_TRIM_ATTEMPT_LIMIT: usize = 4;
pub(crate) const AUTOMATIC_TRIM_ATTEMPT_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryTrimMode {
    Automatic,
    Manual,
}

/// Pressure gaps break idle continuity in both modes. Manual requests can still run.
pub(crate) fn unmet_load_threshold(settings: &MemoryTrimSettings, load: u8) -> Option<u8> {
    let threshold = settings.system_memory_load_threshold_percent.min(100);
    (load < threshold).then_some(threshold)
}

pub(crate) struct TrimPass {
    mode: MemoryTrimMode,
    minimum_bytes: u64,
    remaining: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SampleDecision {
    BelowMinimum,
    Manual,
    MissingCpu,
    CheckIdle(ProcessCpuSample),
}

impl TrimPass {
    pub(crate) fn new(mode: MemoryTrimMode, settings: &MemoryTrimSettings) -> Self {
        Self {
            mode,
            minimum_bytes: settings.process_working_set_threshold_mb.saturating_mul(MB),
            remaining: AUTOMATIC_TRIM_ATTEMPT_LIMIT,
        }
    }

    pub(crate) fn needs_cpu(&self) -> bool {
        self.mode == MemoryTrimMode::Automatic
    }

    pub(crate) fn minimum_bytes(&self) -> u64 {
        self.minimum_bytes
    }

    pub(crate) fn assess(&self, sample: MemoryTrimProcessSample) -> SampleDecision {
        if sample.working_set_bytes < self.minimum_bytes {
            return SampleDecision::BelowMinimum;
        }
        match self.mode {
            MemoryTrimMode::Manual => SampleDecision::Manual,
            MemoryTrimMode::Automatic => sample
                .cpu
                .map_or(SampleDecision::MissingCpu, SampleDecision::CheckIdle),
        }
    }

    pub(crate) fn reserve(&mut self, idle: &mut IdleQualification, sampled_at: Instant) -> Attempt {
        idle.reserve_attempt(sampled_at, &mut self.remaining)
    }
}

/// Reject ineligible rows before asking Windows for their executable paths.
pub(crate) fn eligible_generation(
    process: &ProcessInfo,
    current_process_id: u32,
    guard: &ProcessGuardSettings,
    service_process_ids: &BTreeSet<u32>,
) -> Option<u64> {
    if process.id == 0
        || process.is_critical != Some(false)
        || process.id == current_process_id
        || guard.excludes(&process.name)
        || !process.is_interactive_non_service(service_process_ids)
    {
        return None;
    }
    process.creation_time
}

/// Only a confirmed saved exclusion retires a running app's failure history.
pub(crate) fn retain_failure_history(evidence: SavedExclusionMatch) -> bool {
    evidence != SavedExclusionMatch::Matched
}

/// A path that cannot be compared with a saved selector still requires exact
/// native identity verification. Never substitute a lossy display name.
pub(crate) fn eligible_executable(evidence: SavedExclusionMatch) -> bool {
    match evidence {
        SavedExclusionMatch::Matched | SavedExclusionMatch::Unavailable => false,
        SavedExclusionMatch::Unmatched | SavedExclusionMatch::Unrepresentable => true,
    }
}

/// The same switches govern which facts are required and which matches block a trim.
pub(crate) struct WindowExclusions {
    pub(crate) focused: bool,
    pub(crate) visible: bool,
}

impl WindowExclusions {
    pub(crate) fn from_settings(settings: &MemoryTrimSettings) -> Self {
        Self {
            focused: settings.exclude_foreground,
            visible: settings.exclude_visible_windows,
        }
    }

    pub(crate) fn allows(&self, focused: bool, visible: bool) -> bool {
        !(self.focused && focused || self.visible && visible)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    CoolingDown,
    Deferred,
    Trim,
}

#[derive(Clone, Default)]
pub(crate) struct IdleQualification {
    idle_since: Option<Instant>,
    trimmed_while_idle: bool,
    last_automatic_attempt: Option<Instant>,
}

impl IdleQualification {
    pub(crate) fn record_trim(&mut self) {
        self.trimmed_while_idle = true;
    }

    #[cfg(test)]
    pub(crate) fn is_trimmed(&self) -> bool {
        self.trimmed_while_idle
    }

    #[cfg(test)]
    pub(crate) fn is_qualifying(&self) -> bool {
        self.idle_since.is_some()
    }

    #[cfg(test)]
    pub(crate) fn last_attempt(&self) -> Option<Instant> {
        self.last_automatic_attempt
    }

    pub(crate) fn interrupt(&mut self) {
        self.idle_since = None;
    }

    pub(crate) fn below_minimum(&mut self, usage: Option<f32>) {
        self.interrupt();
        if usage.is_some_and(|percent| percent > CPU_IDLE_THRESHOLD_PERCENT) {
            self.trimmed_while_idle = false;
        }
    }

    pub(crate) fn ready_to_trim(
        &mut self,
        cpu_usage_percent: f32,
        idle_duration: Duration,
        now: Instant,
    ) -> bool {
        if cpu_usage_percent > CPU_IDLE_THRESHOLD_PERCENT {
            self.interrupt();
            self.trimmed_while_idle = false;
            return false;
        }
        if self.trimmed_while_idle {
            return false;
        }
        let idle_since = *self.idle_since.get_or_insert(now);
        now.duration_since(idle_since) >= idle_duration
    }

    /// Reserve before opening the target. Failed attempts still consume budget and cooldown.
    fn reserve_attempt(&mut self, sampled_at: Instant, remaining: &mut usize) -> Attempt {
        if self.last_automatic_attempt.is_some_and(|last| {
            sampled_at.saturating_duration_since(last) < AUTOMATIC_TRIM_ATTEMPT_COOLDOWN
        }) {
            return Attempt::CoolingDown;
        }
        if *remaining == 0 {
            return Attempt::Deferred;
        }
        *remaining -= 1;
        self.last_automatic_attempt = Some(sampled_at);
        Attempt::Trim
    }
}

#[cfg(test)]
mod tests;
