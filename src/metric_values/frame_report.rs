//! PresentMon console 2.6.1 default v3 measurements. Times are milliseconds.

pub(crate) const BUDGET_FPS: [u16; 6] = [30, 60, 90, 120, 144, 240];
pub(crate) const TIMELINE_BARS: usize = 120;

#[derive(Debug)]
pub(crate) struct FrameReport {
    pub(crate) streams: Vec<Stream>,
    pub(crate) unidentified: usize,
    pub(crate) labeled: bool,
    pub(crate) display_tracked: bool,
}

#[derive(Debug)]
pub(crate) struct Stream {
    pub(crate) application: String,
    pub(crate) pid: u32,
    pub(crate) chain: u64,
    pub(crate) runtime: String,
    pub(crate) generated: usize,
    pub(crate) unknown: usize,
    pub(crate) missing_display: usize,
    pub(crate) present: Series,
    pub(crate) display: Series,
}

#[derive(Debug, Default)]
pub(crate) struct Series {
    pub(crate) spans: Vec<Span>,
    pub(crate) invalid: usize,
    pub(crate) resets: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct Span {
    /// Chronological maxima over consecutive groups of intervals.
    pub(crate) peaks_ms: Box<[f64]>,
    pub(crate) start_ms: f64,
    pub(crate) end_ms: f64,
    pub(crate) count: usize,
    pub(crate) elapsed_ms: f64,
    pub(crate) fps: f64,
    pub(crate) p50_ms: f64,
    pub(crate) p95_ms: f64,
    pub(crate) p99_ms: f64,
    pub(crate) low_1: Option<f64>,
    pub(crate) low_01: Option<f64>,
    pub(crate) over_budget: [usize; BUDGET_FPS.len()],
}
