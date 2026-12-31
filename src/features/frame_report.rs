//! Each series owns one contiguous run. The display metric has a separate
//! duration, but its continuity still depends on the present clock.
use crate::metric_values::frame_report::{Series, Span, BUDGET_FPS, TIMELINE_BARS};

const MAX_SPANS: usize = 256;

#[derive(Default)]
pub(crate) struct Cadence {
    result: Series,
    previous: Option<f64>,
    start_ms: f64,
    intervals: Vec<f64>,
}

#[derive(Debug)]
pub(crate) struct SpanLimit;

impl Cadence {
    pub(crate) fn observe(
        &mut self,
        stamp: Option<f64>,
        present_ms: Option<f64>,
        interval_ms: Option<f64>,
        display: bool,
    ) -> Result<(), SpanLimit> {
        let Some(now) = stamp else {
            self.result.invalid += 1;
            return self.gap();
        };
        // A dropped row can anchor the next present, never the next display.
        let anchor = (!display || interval_ms.is_some()).then_some(now);
        if let Some(last) = self.previous {
            if now <= last {
                self.result.resets += 1;
                self.gap()?;
            } else if let Some(ms) = interval_ms.filter(|_| {
                // The three CSV values are independently rounded to 4 decimals.
                present_ms.is_some_and(|delta| (now - last - delta).abs() <= 0.00011)
            }) {
                if self.intervals.is_empty() {
                    self.start_ms = last;
                }
                self.intervals.push(ms);
            } else {
                self.result.invalid += 1;
                self.gap()?;
            }
        }
        self.previous = anchor;
        Ok(())
    }

    pub(crate) fn gap(&mut self) -> Result<(), SpanLimit> {
        let Some(end_ms) = self.previous.take() else {
            return Ok(());
        };
        if self.intervals.is_empty() {
            return Ok(());
        }
        if self.result.spans.len() == MAX_SPANS {
            return Err(SpanLimit);
        }
        self.result
            .spans
            .push(summarize(self.start_ms, end_ms, &mut self.intervals));
        self.intervals.clear();
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<Series, SpanLimit> {
        self.gap()?;
        Ok(self.result)
    }
}

fn summarize(start_ms: f64, end_ms: f64, ms: &mut [f64]) -> Span {
    // Preserve isolated hitches before the percentile sort discards time order.
    let peaks_ms = ms
        .chunks(ms.len().div_ceil(TIMELINE_BARS))
        .map(|group| group.iter().copied().fold(0.0, f64::max))
        .collect();
    ms.sort_unstable_by(f64::total_cmp);
    let count = ms.len();
    let elapsed_ms = ms.iter().sum::<f64>();
    let rank = |p: usize| ms[(count * p).div_ceil(100) - 1];
    let low = |divisor| {
        (count >= divisor).then(|| {
            let n = count.div_ceil(divisor);
            1000.0 * n as f64 / ms[count - n..].iter().sum::<f64>()
        })
    };
    Span {
        peaks_ms,
        start_ms,
        end_ms,
        count,
        elapsed_ms,
        fps: 1000.0 * count as f64 / elapsed_ms,
        p50_ms: rank(50),
        p95_ms: rank(95),
        p99_ms: rank(99),
        low_1: low(100),
        low_01: low(1000),
        over_budget: BUDGET_FPS
            .map(|fps| count - ms.partition_point(|&v| v <= 1000.0 / f64::from(fps))),
    }
}
