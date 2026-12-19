use crate::metric_values::{BottleneckSnapshot, BottleneckState};

const CPU_BUSY_PERCENT: f32 = 85.0;
const BUSIEST_CPU_BUSY_PERCENT: f32 = 90.0;
const GPU_BUSY_PERCENT: f32 = 75.0;
const STABLE_SAMPLE_COUNT: u8 = 3;

#[derive(Default)]
pub(crate) struct BottleneckClassifier {
    candidate: BottleneckState,
    candidate_samples: u8,
    stable: BottleneckState,
}

impl BottleneckClassifier {
    pub(crate) fn observe(
        &mut self,
        total_cpu: Option<f32>,
        busiest_cpu: Option<f32>,
        gpu: Result<Option<f32>, String>,
    ) -> BottleneckSnapshot {
        let (busiest_gpu, last_error) = match gpu {
            Ok(value) => (value, None),
            Err(error) => (None, Some(error)),
        };
        let raw = total_cpu
            .map(|total_cpu| classify(total_cpu, busiest_cpu, busiest_gpu))
            .unwrap_or(BottleneckState::Unknown);
        self.stabilize(raw);

        BottleneckSnapshot {
            enabled: true,
            state: self.stable,
            total_cpu_tenths: total_cpu.and_then(tenths),
            busiest_cpu_tenths: busiest_cpu.and_then(tenths),
            busiest_gpu_tenths: busiest_gpu.and_then(tenths),
            last_error,
        }
    }

    fn stabilize(&mut self, raw: BottleneckState) {
        if raw == self.candidate {
            self.candidate_samples = self.candidate_samples.saturating_add(1);
        } else {
            self.candidate = raw;
            self.candidate_samples = 1;
        }
        if raw == BottleneckState::Unknown || self.candidate_samples >= STABLE_SAMPLE_COUNT {
            self.stable = raw;
        }
    }
}

fn tenths(value: f32) -> Option<u16> {
    value
        .is_finite()
        .then(|| (value.clamp(0.0, 100.0) * 10.0).round() as u16)
}

fn classify(total_cpu: f32, busiest_cpu: Option<f32>, gpu: Option<f32>) -> BottleneckState {
    let Some(gpu) = gpu else {
        return BottleneckState::Unknown;
    };
    if total_cpu >= CPU_BUSY_PERCENT && gpu >= GPU_BUSY_PERCENT {
        BottleneckState::Mixed
    } else if gpu >= GPU_BUSY_PERCENT {
        BottleneckState::GpuBound
    } else if total_cpu >= CPU_BUSY_PERCENT
        || busiest_cpu.is_some_and(|usage| usage >= BUSIEST_CPU_BUSY_PERCENT)
    {
        BottleneckState::CpuBound
    } else if busiest_cpu.is_none() {
        BottleneckState::Unknown
    } else {
        BottleneckState::Headroom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_covers_validated_boundaries() {
        assert_eq!(
            classify(20.0, Some(30.0), Some(10.0)),
            BottleneckState::Headroom
        );
        assert_eq!(
            classify(86.0, Some(90.0), Some(40.0)),
            BottleneckState::CpuBound
        );
        assert_eq!(
            classify(30.0, Some(40.0), Some(80.0)),
            BottleneckState::GpuBound
        );
        assert_eq!(
            classify(90.0, Some(95.0), Some(80.0)),
            BottleneckState::Mixed
        );
        assert_eq!(classify(85.0, None, Some(75.0)), BottleneckState::Mixed);
        assert_eq!(
            classify(10.0, Some(90.0), Some(20.0)),
            BottleneckState::CpuBound
        );
        assert_eq!(classify(90.0, Some(95.0), None), BottleneckState::Unknown);
        assert_eq!(classify(20.0, None, Some(10.0)), BottleneckState::Unknown);
        assert_eq!(classify(90.0, None, Some(10.0)), BottleneckState::CpuBound);
    }

    #[test]
    fn missing_data_clears_the_state_before_three_sample_recovery() {
        use BottleneckState::{CpuBound, GpuBound, Unknown};
        let mut classifier = BottleneckClassifier::default();
        for expected in [Unknown, Unknown, GpuBound] {
            assert_eq!(
                classifier
                    .observe(Some(10.0), Some(20.0), Ok(Some(75.0)))
                    .state,
                expected
            );
        }
        assert_eq!(
            classifier.observe(Some(86.0), None, Ok(Some(40.0))).state,
            GpuBound
        );

        let failure = classifier.observe(Some(86.0), Some(92.5), Err("GPU read failed".into()));
        assert_eq!(
            failure,
            BottleneckSnapshot {
                enabled: true,
                state: Unknown,
                total_cpu_tenths: Some(860),
                busiest_cpu_tenths: Some(925),
                busiest_gpu_tenths: None,
                last_error: Some("GPU read failed".into()),
            }
        );
        for expected in [Unknown, Unknown, CpuBound] {
            let sample = classifier.observe(Some(86.0), None, Ok(Some(40.0)));
            assert_eq!(sample.state, expected);
            assert_eq!(sample.last_error, None);
        }
        let priming = classifier.observe(Some(86.0), Some(95.0), Ok(None));
        assert_eq!(priming.state, Unknown);
        assert_eq!(priming.last_error, None);
        let missing_cpu = classifier.observe(None, Some(95.0), Ok(Some(89.0)));
        assert_eq!(missing_cpu.state, Unknown);
        assert_eq!(missing_cpu.total_cpu_tenths, None);
        assert_eq!(missing_cpu.busiest_gpu_tenths, Some(890));
    }
}
