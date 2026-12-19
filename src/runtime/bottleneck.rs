//! The automation worker owns this sampling history and PDH query until reset.
use crate::{
    bottleneck_classifier::BottleneckClassifier, cpu::PerProcessorUsageMonitor,
    metric_values::BottleneckSnapshot, platform::windows::gpu_usage::GpuUsageQuery,
};

#[derive(Default)]
pub(super) struct BottleneckSampler {
    processors: PerProcessorUsageMonitor,
    gpu: Option<GpuUsageQuery>,
    classifier: BottleneckClassifier,
}

impl BottleneckSampler {
    pub(super) fn reset(&mut self) -> BottleneckSnapshot {
        *self = Self::default();
        BottleneckSnapshot::default()
    }

    pub(super) fn sample(&mut self, total_cpu: Option<f32>) -> BottleneckSnapshot {
        let busiest_cpu = self
            .processors
            .sample()
            .and_then(|usage| usage.into_iter().reduce(f32::max));
        let gpu = self.gpu_sample();
        self.classifier.observe(total_cpu, busiest_cpu, gpu)
    }

    fn gpu_sample(&mut self) -> Result<Option<f32>, String> {
        if self.gpu.is_none() {
            self.gpu = Some(GpuUsageQuery::open().map_err(|error| error.to_string())?);
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return Err("GPU query was not initialized.".to_owned());
        };
        let result = gpu.sample().map_err(|error| error.to_string());
        if result.is_err() {
            self.gpu = None;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric_values::BottleneckState;

    #[test]
    fn reset_discards_the_per_processor_baseline() {
        let mut sampler = BottleneckSampler::default();
        sampler.processors.sample_busy_processor_for_test(10);
        assert_eq!(
            sampler.processors.sample_busy_processor_for_test(20),
            Some(vec![100.0])
        );

        for _ in 0..2 {
            sampler.classifier.observe(Some(90.0), None, Ok(Some(20.0)));
        }
        assert_eq!(sampler.reset(), BottleneckSnapshot::default());
        assert_eq!(
            sampler
                .classifier
                .observe(Some(90.0), None, Ok(Some(20.0)))
                .state,
            BottleneckState::Unknown
        );
        assert_eq!(sampler.processors.sample_busy_processor_for_test(30), None);
    }
}
