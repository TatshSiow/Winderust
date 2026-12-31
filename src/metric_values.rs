//! Shared measurement values consumed by Dashboard, preview and automation.
use std::time::{Duration, Instant, SystemTime};

pub(crate) mod frame_report;
pub(crate) mod timer_resolution;

// Allow dispatch and worker jitter around the Dashboard's one-second sampling interval.
pub(crate) const MAX_SAMPLE_GAP: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ChargingStatus {
    #[default]
    Collecting,
    Unavailable,
    Charging,
    PluggedIn,
    OnBattery,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sample {
    pub(crate) captured_at: Option<SampleTimestamp>,
    pub(crate) charging_status: ChargingStatus,
    pub(crate) cpu: CpuUsageSnapshot,
    pub(crate) memory: MemoryUsageSnapshot,
    pub(crate) io: IoUsageSnapshot,
    pub(crate) network: NetworkUsageSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SampleTimestamp {
    pub(crate) instant: Instant,
    pub(crate) wall: SystemTime,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BottleneckState {
    #[default]
    Unknown,
    Headroom,
    CpuBound,
    GpuBound,
    Mixed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BottleneckSnapshot {
    pub enabled: bool,
    pub state: BottleneckState,
    pub total_cpu_tenths: Option<u16>,
    pub busiest_cpu_tenths: Option<u16>,
    pub busiest_gpu_tenths: Option<u16>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuUsageSnapshot {
    pub percent: Option<f32>,
    pub frequency_mhz: Option<u32>,
    pub base_frequency_mhz: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemoryUsageSnapshot {
    pub percent: Option<f32>,
    pub used_physical_bytes: Option<u64>,
    pub total_physical_bytes: Option<u64>,
    pub system_commit: Option<SystemCommit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemCommit {
    pub committed_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IoUsageSnapshot {
    pub bytes_per_second: Option<f64>,
    pub read_bytes_per_second: Option<f64>,
    pub write_bytes_per_second: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetworkUsageSnapshot {
    pub bytes_per_second: Option<f64>,
    pub download_bytes_per_second: Option<f64>,
    pub upload_bytes_per_second: Option<f64>,
}

pub(crate) mod interrupt_timing;
