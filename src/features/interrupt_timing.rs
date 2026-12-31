use crate::metric_values::interrupt_timing::{InterruptTimingReport, TimingComparison};

pub(crate) struct CaptureTotals {
    ms: [f64; 3],
    incomplete: bool,
    excluded_boundaries: bool,
    missing_attribution: bool,
}

impl CaptureTotals {
    pub(crate) fn from_report(report: &InterruptTimingReport) -> Self {
        // The module table is truncated. The five buckets include every retained interval.
        let mut ms = [0.0; 3];
        for second in &report.timeline {
            ms[0] += second.dpc_ms;
            ms[1] += second.isr_ms;
            ms[2] += second.threaded_dpc_ms;
        }
        Self {
            ms,
            incomplete: report.incomplete(),
            excluded_boundaries: report.incomplete_intervals != 0,
            missing_attribution: report.invalid_image_records != 0
                || report.unresolved_attribution != 0,
        }
    }

    pub(crate) fn compare(&self, latest: &Self) -> TimingComparison {
        TimingComparison {
            previous: self.ms,
            latest: latest.ms,
            change: (!self.incomplete && !latest.incomplete)
                .then(|| std::array::from_fn(|i| latest.ms[i] - self.ms[i])),
            excluded_boundaries: self.excluded_boundaries || latest.excluded_boundaries,
            missing_attribution: self.missing_attribution || latest.missing_attribution,
        }
    }
}
