//! Sleep Prevention status, deadlines and accepted request counts.
use std::time::{Duration, Instant};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SleepPreventionMode {
    #[default]
    Off,
    System,
    SystemAndDisplay,
}

/// Accepted requests owned by this controller, not proof of effective inhibition.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SleepPreventionRequests {
    pub(crate) system: bool,
    pub(crate) display: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SleepPreventionSnapshot {
    pub enabled: bool,
    pub matched_rules: usize,
    pub matched_processes: usize,
    pub system_requested: bool,
    pub display_requested: bool,
    pub observation_known: bool,
    pub failed_actions: usize,
    pub last_error: Option<String>,
    pub(crate) temporary: TemporarySleepPreventionTimers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemporarySleepPrevention {
    KeepAwake,
    KeepDisplayOn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TemporarySleepPreventionDuration(u16);

impl TemporarySleepPreventionDuration {
    pub(crate) const MAX_MINUTES: u16 = 24 * 60;

    pub(crate) fn from_minutes(minutes: u16) -> Option<Self> {
        (1..=Self::MAX_MINUTES)
            .contains(&minutes)
            .then_some(Self(minutes))
    }

    pub(crate) fn duration(self) -> Duration {
        Duration::from_secs(u64::from(self.0) * 60)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TemporarySleepPreventionTimers([Option<Instant>; 2]);

impl TemporarySleepPreventionTimers {
    pub(crate) fn until(self, kind: TemporarySleepPrevention) -> Option<Instant> {
        self.0[kind as usize]
    }

    pub(crate) fn any_active(self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    pub(crate) fn set(&mut self, kind: TemporarySleepPrevention, deadline: Option<Instant>) {
        self.0[kind as usize] = deadline;
    }
}
