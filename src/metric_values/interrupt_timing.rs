//! Shared capture result and wire format. No trace, worker or output handles.
use serde::{Deserialize, Serialize};

use std::time::Duration;

pub(crate) const CANCEL_LIMIT: Duration = Duration::from_secs(4);
pub(crate) const CLEANUP_GRACE: Duration = Duration::from_secs(1);

pub(crate) fn worker_error(error: impl std::fmt::Display) -> InterruptTimingError {
    InterruptTimingError::Worker(format!("Interrupt timing worker: {error}"))
}

pub(crate) const CAPTURE_SECONDS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) enum InterruptKind {
    #[serde(rename = "DPC")]
    Dpc,
    #[serde(rename = "ISR")]
    Isr,
    #[serde(rename = "Threaded DPC")]
    ThreadedDpc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterruptTimingRow {
    pub(crate) kind: InterruptKind,
    pub(crate) module: Option<String>,
    pub(crate) count: usize,
    pub(crate) total_inclusive_ms: f64,
    pub(crate) max_inclusive_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterruptTimingCpuRow {
    pub(crate) cpu: u16,
    pub(crate) dpc_count: usize,
    pub(crate) isr_count: usize,
    pub(crate) dpc_ms: f64,
    pub(crate) isr_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterruptTimingSecond {
    pub(crate) dpc_ms: f64,
    pub(crate) isr_ms: f64,
    pub(crate) threaded_dpc_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterruptTimingCaptureStart {
    pub(crate) utc_sample: String,
    pub(crate) qpc_sample_span_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct InterruptTimingReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) capture_start: Option<Box<InterruptTimingCaptureStart>>,
    pub(crate) events_lost: u32,
    pub(crate) buffers_lost: u32,
    pub(crate) invalid_intervals: usize,
    pub(crate) incomplete_intervals: usize,
    pub(crate) invalid_image_records: usize,
    pub(crate) unresolved_attribution: usize,
    pub(crate) modules: Vec<InterruptTimingRow>,
    pub(crate) per_cpu: Option<Vec<InterruptTimingCpuRow>>,
    pub(crate) timeline: [InterruptTimingSecond; CAPTURE_SECONDS],
}

impl InterruptTimingReport {
    pub(crate) fn incomplete(&self) -> bool {
        self.events_lost != 0 || self.buffers_lost != 0 || self.invalid_intervals != 0
    }
}

pub(crate) struct TimingComparison {
    pub(crate) previous: [f64; 3],
    pub(crate) latest: [f64; 3],
    pub(crate) change: Option<[f64; 3]>,
    pub(crate) excluded_boundaries: bool,
    pub(crate) missing_attribution: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub(crate) enum InterruptTimingError {
    #[error("Windows denied access to the interrupt timing session.")]
    AccessDenied,
    #[error("An interrupt timing capture is already running.")]
    InUse,
    #[error("Interrupt timing capture was cancelled.")]
    Cancelled,
    #[error("Interrupt timing helper timed out: {0}")]
    TimedOut(String),
    #[error("{0}")]
    Cleanup(String),
    #[error("{0}")]
    Worker(String),
    #[error("{0}")]
    Capture(String),
}

pub(crate) type Outcome = Result<InterruptTimingReport, InterruptTimingError>;

pub(crate) enum CaptureUpdate {
    CleanupPending(InterruptTimingError),
    Finished(Outcome),
}
