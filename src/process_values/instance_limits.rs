//! Handle-free Instance Limits evidence. An incomplete pass can prove only a lower bound.
use crate::config::SettingsRevision;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) const MAX_SAMPLE_AGE: Duration = Duration::from_secs(3);
pub(crate) const DEFAULT_PREVIEW_SECONDS: u64 = 10;
pub(crate) const MAX_PREVIEW_SECONDS: u64 = 3600;
pub(crate) const MAX_PREVIEW_MEMBERS: usize = 128;

/// Read-only projection of an accepted batch. Never a source of process authority.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstanceLimitsStatus {
    pub(crate) monitoring: bool,
    pub(crate) watcher_active: bool,
    pub(crate) sampled_at: Option<Instant>,
    pub(crate) rows: Vec<Installation>,
    pub(crate) omitted: usize,
    pub(crate) revisions: Option<(SettingsRevision, SettingsRevision)>,
    pub(crate) preview: Option<Arc<Preview>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installation {
    pub(crate) rule: String,
    pub(crate) path: Option<String>,
    pub(crate) maximum: u32,
    pub(crate) preview_grace_seconds: u64,
    pub(crate) count: SampleCount,
    pub(crate) incident: Incident,
    pub(crate) notification: Notification,
}

/// Select one installation of one saved rule for this open Status dialog only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewRequest {
    Start { row: usize, grace_seconds: u64 },
    Stop,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreviewTarget {
    pub(crate) rule: String,
    pub(crate) path: String,
    pub(crate) maximum: u32,
    pub(crate) grace_seconds: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Preview {
    pub(crate) target: Arc<PreviewTarget>,
    pub(crate) outcome: PreviewOutcome,
    pub(crate) history: Option<PreviewHistory>,
}

/// Only exact sample identities, never a process handle or a mutation ticket.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PreviewHistory {
    pub(crate) since: Instant,
    pub(crate) last: Instant,
    pub(crate) members: Vec<(u32, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewOutcome {
    Waiting,
    Within,
    Incomplete,
    Ambiguous,
    OverCapacity { count: u32 },
    Owner,
    ForegroundUnavailable,
    Foreground,
    Grace { elapsed_seconds: u64 },
    Consider { pid: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SampleCount {
    Exact(u32),
    AtLeast(u32),
    Unavailable,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Incident {
    Within,
    Unknown,
    Qualifying,
    Excess,
    Unresolved,
    Recovering,
    Recovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Notification {
    Off,
    None,
    Qualifying,
    Attempted,
    Accepted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CountObservation {
    Complete(u32),
    /// Other spellings could be this installation. Only this lower bound is proven.
    UnresolvedAliases(u32),
    Incomplete {
        known_lower_bound: u32,
        reason: String,
    },
    Unavailable {
        reason: String,
    },
    Conflict,
}

impl CountObservation {
    pub(crate) fn lower_bound(&self) -> u32 {
        match *self {
            Self::Complete(count) | Self::UnresolvedAliases(count) => count,
            Self::Incomplete {
                known_lower_bound, ..
            } => known_lower_bound,
            Self::Unavailable { .. } | Self::Conflict => 0,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PathCounts {
    pub(crate) present: Vec<(String, CountObservation)>,
    pub(crate) absent: CountObservation,
}

impl PathCounts {
    pub(crate) fn no_sample(reason: &str) -> Self {
        Self {
            present: Vec::new(),
            absent: CountObservation::Unavailable {
                reason: reason.into(),
            },
        }
    }
}
