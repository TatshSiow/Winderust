//! CPU deltas require two valid samples of the same process generations.
use std::{collections::BTreeMap, time::Instant};

use super::AdaptiveWorkload;
use crate::process_values::ProcessCpuSample;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ForegroundCpuHistory(Option<(AdaptiveWorkload, ProcessCpuSample)>);

impl ForegroundCpuHistory {
    pub(crate) fn update(
        &mut self,
        workload: AdaptiveWorkload,
        sample: Option<ProcessCpuSample>,
        processor_count: impl FnOnce() -> usize,
    ) -> Option<f32> {
        let previous = std::mem::replace(&mut self.0, sample.map(|sample| (workload, sample)));
        let (previous_workload, previous) = previous?;
        let (workload, current) = self.0.as_ref()?;
        (&previous_workload == workload)
            .then(|| process_cpu_time_percent(previous, *current, processor_count()))
            .flatten()
    }
}

pub(super) fn sample_workload(
    workload: &BTreeMap<u32, u64>,
    mut times: impl FnMut(u32) -> Option<(u64, u64)>,
) -> Option<ProcessCpuSample> {
    if workload.is_empty() {
        return None;
    }
    let sampled_at = Instant::now();
    let mut cpu_time_100ns = 0u64;
    for (&id, &expected_creation) in workload {
        let (creation, ticks) = times(id)?;
        if creation != expected_creation {
            return None;
        }
        cpu_time_100ns = cpu_time_100ns.checked_add(ticks)?;
    }
    Some(ProcessCpuSample {
        cpu_time_100ns,
        sampled_at,
    })
}

pub(crate) fn process_cpu_demand_percent(
    previous: ProcessCpuSample,
    current: ProcessCpuSample,
) -> Option<f32> {
    process_cpu_time_percent(previous, current, 1)
}

pub(crate) fn process_cpu_time_percent(
    previous: ProcessCpuSample,
    current: ProcessCpuSample,
    processor_count: usize,
) -> Option<f32> {
    let elapsed = current.sampled_at.duration_since(previous.sampled_at);
    let elapsed_100ns = elapsed.as_nanos() / 100;
    if elapsed_100ns == 0 {
        return None;
    }

    let cpu_delta = current
        .cpu_time_100ns
        .checked_sub(previous.cpu_time_100ns)? as f64;
    Some(
        ((cpu_delta / (elapsed_100ns as f64 * processor_count.max(1) as f64)) * 100.0)
            .clamp(0.0, 100.0) as f32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn process_counter_regression_is_unavailable() {
        let now = Instant::now();
        let previous = ProcessCpuSample {
            cpu_time_100ns: 20,
            sampled_at: now,
        };
        let current = ProcessCpuSample {
            cpu_time_100ns: 10,
            sampled_at: now + Duration::from_secs(1),
        };
        assert_eq!(process_cpu_time_percent(previous, current, 1), None);
    }

    #[test]
    fn normalization_requires_consecutive_samples_from_the_same_generation() {
        let start = Instant::now();
        let mut history = ForegroundCpuHistory::default();
        let mut reads = 0;
        let mut observe = |generation, second: Option<u64>| {
            let workload = AdaptiveWorkload::new(BTreeMap::from([(7, generation)]));
            let sample = second.map(|seconds| ProcessCpuSample {
                sampled_at: start + Duration::from_secs(seconds),
                cpu_time_100ns: seconds * 10_000_000,
            });
            history.update(workload, sample, || {
                reads += 1;
                4
            })
        };

        assert_eq!(observe(12, Some(0)), None);
        assert_eq!(observe(12, Some(1)), Some(25.0));
        assert_eq!(observe(13, Some(2)), None);
        assert_eq!(observe(13, None), None);
        assert_eq!(observe(13, Some(4)), None);
        assert_eq!(observe(13, Some(5)), Some(25.0));
        assert_eq!(reads, 2);
    }
}
