//! Each sampler owns its history. Windows supplies raw counters and keeps native query state.

#[derive(Debug, Clone, Copy)]
pub(crate) struct CpuTimeCounters {
    pub(crate) idle: u64,
    pub(crate) kernel: u64,
    pub(crate) user: u64,
}

#[derive(Debug, Default)]
pub(crate) struct SystemCpuHistory {
    previous_times: Option<CpuTimeCounters>,
}

impl SystemCpuHistory {
    pub(crate) fn sample_counters(&mut self, current: Option<CpuTimeCounters>) -> Option<f32> {
        // Cumulative system totals can span a failed read within the same processor group.
        let current = current?;
        cpu_usage_percent(self.previous_times.replace(current)?, current)
    }
}

#[derive(Debug, Default)]
pub(crate) struct PerProcessorHistory {
    previous_times: Option<Vec<CpuTimeCounters>>,
}

impl PerProcessorHistory {
    pub(crate) fn sample_counters(
        &mut self,
        current: Option<Vec<CpuTimeCounters>>,
    ) -> Option<Vec<f32>> {
        let Some(current) = current.filter(|times| !times.is_empty()) else {
            self.previous_times = None;
            return None;
        };
        let usage = self.previous_times.as_ref().and_then(|previous| {
            if previous.len() != current.len() {
                return None;
            }
            // Keep processor indices intact. A missing interval for any processor makes
            // the complete placement observation unavailable, not a partially idle CPU.
            previous
                .iter()
                .zip(current.iter())
                .map(|(previous, current)| cpu_usage_percent(*previous, *current))
                .collect::<Option<Vec<_>>>()
        });

        // Re-prime after an observed processor-count change or invalid delta.
        self.previous_times = Some(current);
        usage
    }
}

fn cpu_usage_percent(previous: CpuTimeCounters, current: CpuTimeCounters) -> Option<f32> {
    let idle_delta = current.idle.checked_sub(previous.idle)?;
    let kernel_delta = current.kernel.checked_sub(previous.kernel)?;
    let user_delta = current.user.checked_sub(previous.user)?;
    let total_delta = kernel_delta.checked_add(user_delta)?;

    if total_delta == 0 {
        None
    } else {
        let used = total_delta.checked_sub(idle_delta)?;
        Some(((used as f32 / total_delta as f32) * 100.0).clamp(0.0, 100.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CpuFrequencySample {
    pub(crate) frequency_mhz: u32,
    pub(crate) base_frequency_mhz: Option<u32>,
}

impl CpuFrequencySample {
    pub(crate) fn from_counters(
        base_frequency_mhz: Option<f64>,
        performance_percent: Option<f64>,
    ) -> Option<Self> {
        let base_frequency_mhz_u32 = base_frequency_mhz.and_then(frequency_mhz_to_u32);
        let frequency_mhz = performance_percent
            .zip(base_frequency_mhz)
            .and_then(|(performance_percent, base_frequency_mhz)| {
                effective_frequency_mhz(base_frequency_mhz, performance_percent)
            })
            .or(base_frequency_mhz_u32)?;

        Some(Self {
            frequency_mhz,
            base_frequency_mhz: base_frequency_mhz_u32,
        })
    }

    pub(crate) fn average(readings: impl IntoIterator<Item = (u32, u32)>) -> Option<Self> {
        let mut total = 0u64;
        let mut count = 0u64;
        let mut max_frequency_total_mhz = 0u64;
        let mut max_frequency_count = 0u64;

        for (current_mhz, max_mhz) in readings {
            if current_mhz != 0 {
                total = total.saturating_add(u64::from(current_mhz));
                count += 1;
            }
            if max_mhz != 0 {
                max_frequency_total_mhz =
                    max_frequency_total_mhz.saturating_add(u64::from(max_mhz));
                max_frequency_count += 1;
            }
        }

        Some(Self {
            frequency_mhz: total.checked_div(count)? as u32,
            base_frequency_mhz: max_frequency_total_mhz
                .checked_div(max_frequency_count)
                .map(|frequency| frequency as u32),
        })
    }
}

fn effective_frequency_mhz(base_frequency_mhz: f64, performance_percent: f64) -> Option<u32> {
    if !base_frequency_mhz.is_finite()
        || !performance_percent.is_finite()
        || base_frequency_mhz <= 0.0
        || performance_percent <= 0.0
    {
        return None;
    }

    frequency_mhz_to_u32(base_frequency_mhz * (performance_percent / 100.0))
}

fn frequency_mhz_to_u32(frequency_mhz: f64) -> Option<u32> {
    if !frequency_mhz.is_finite() || frequency_mhz <= 0.0 || frequency_mhz > u32::MAX as f64 {
        return None;
    }

    Some(frequency_mhz.round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(idle: u64, kernel: u64, user: u64) -> CpuTimeCounters {
        CpuTimeCounters { idle, kernel, user }
    }

    #[test]
    fn processor_usage_distinguishes_unavailable_idle_and_busy_intervals() {
        let previous = counters(100, 140, 60);
        assert_eq!(cpu_usage_percent(previous, previous), None);
        assert_eq!(
            cpu_usage_percent(previous, counters(110, 150, 60)),
            Some(0.0)
        );
        assert_eq!(
            cpu_usage_percent(previous, counters(100, 140, 70)),
            Some(100.0)
        );
    }

    #[test]
    fn cpu_usage_rejects_regression_inconsistent_idle_and_overflow() {
        let previous = counters(100, 140, 60);
        for current in [
            counters(99, 150, 70),
            counters(110, 139, 70),
            counters(110, 150, 59),
            counters(130, 150, 70),
        ] {
            assert_eq!(cpu_usage_percent(previous, current), None);
        }
        assert_eq!(
            cpu_usage_percent(counters(0, 0, 0), counters(0, u64::MAX, 1)),
            None
        );
    }

    #[test]
    fn processor_monitor_requires_complete_intervals_without_shifting_indices() {
        let mut monitor = PerProcessorHistory::default();
        let initial = counters(0, 0, 0);
        assert_eq!(monitor.sample_counters(Some(vec![initial, initial])), None);
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(0, 0, 100), initial])),
            None
        );
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(100, 100, 100), counters(0, 0, 100)])),
            Some(vec![0.0, 100.0])
        );
    }

    #[test]
    fn processor_monitor_restarts_after_capture_failure_or_empty_capture() {
        for unavailable in [None, Some(Vec::new())] {
            let mut monitor = PerProcessorHistory::default();
            assert_eq!(monitor.sample_counters(Some(vec![counters(0, 0, 0)])), None);
            assert_eq!(
                monitor.sample_counters(Some(vec![counters(0, 0, 100)])),
                Some(vec![100.0])
            );
            assert_eq!(monitor.sample_counters(unavailable), None);
            assert!(monitor.previous_times.is_none());
            assert_eq!(
                monitor.sample_counters(Some(vec![counters(0, 0, 200)])),
                None
            );
            assert_eq!(
                monitor.sample_counters(Some(vec![counters(0, 0, 300)])),
                Some(vec![100.0])
            );
        }
    }

    #[test]
    fn processor_monitor_reprimes_after_domain_size_change() {
        let mut monitor = PerProcessorHistory::default();
        let initial = counters(0, 0, 0);
        assert_eq!(monitor.sample_counters(Some(vec![initial])), None);
        assert_eq!(monitor.sample_counters(Some(vec![initial, initial])), None);
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(0, 0, 100), counters(100, 100, 0)])),
            Some(vec![100.0, 0.0])
        );
    }

    #[test]
    fn processor_monitor_reprimes_after_counter_regression() {
        let mut monitor = PerProcessorHistory::default();
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(0, 0, 100)])),
            None
        );
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(0, 0, 10)])),
            None
        );
        assert_eq!(
            monitor.sample_counters(Some(vec![counters(0, 0, 20)])),
            Some(vec![100.0])
        );
    }

    #[test]
    fn processor_usage_scales_from_idle_kernel_user_deltas() {
        let mut history = PerProcessorHistory::default();
        assert_eq!(
            history.sample_counters(Some(vec![counters(10, 20, 10)])),
            None
        );
        assert_eq!(
            history.sample_counters(Some(vec![counters(20, 50, 30)])),
            Some(vec![80.0])
        );
    }

    #[test]
    fn system_cpu_usage_scales_from_idle_kernel_user_deltas() {
        let mut history = SystemCpuHistory::default();
        let current = counters(20, 50, 30);
        assert_eq!(history.sample_counters(Some(counters(10, 20, 10))), None);
        assert_eq!(history.sample_counters(Some(current)), Some(80.0));
        assert_eq!(history.sample_counters(Some(current)), None);
    }

    #[test]
    fn system_totals_span_missing_reads_and_reprime_after_regression() {
        let mut history = SystemCpuHistory::default();
        assert_eq!(history.sample_counters(Some(counters(10, 20, 10))), None);
        assert_eq!(history.sample_counters(None), None);
        assert_eq!(
            history.sample_counters(Some(counters(20, 50, 30))),
            Some(80.0)
        );
        assert_eq!(history.sample_counters(Some(counters(0, 0, 0))), None);
        assert_eq!(
            history.sample_counters(Some(counters(10, 10, 0))),
            Some(0.0)
        );
    }

    #[test]
    fn processor_frequency_handles_missing_readings_without_losing_valid_samples() {
        assert_eq!(CpuFrequencySample::average([]), None);
        for max_mhz in [0, 4000] {
            assert_eq!(CpuFrequencySample::average([(0, max_mhz)]), None);
        }
        assert_eq!(
            CpuFrequencySample::average([(0, 0), (2400, 0)]),
            Some(CpuFrequencySample {
                frequency_mhz: 2400,
                base_frequency_mhz: None,
            })
        );
    }

    #[test]
    fn averages_non_zero_processor_frequency_samples() {
        assert_eq!(
            CpuFrequencySample::average([(3200, 5000), (0, 0), (3400, 5200)]),
            Some(CpuFrequencySample {
                frequency_mhz: 3300,
                base_frequency_mhz: Some(5100),
            })
        );
        assert_eq!(
            CpuFrequencySample::average([(3200, 0), (0, 5100)]),
            Some(CpuFrequencySample {
                frequency_mhz: 3200,
                base_frequency_mhz: Some(5100),
            })
        );
    }

    #[test]
    fn missing_or_invalid_performance_uses_the_reported_frequency() {
        for percent in [None, Some(0.0), Some(f64::NAN)] {
            assert_eq!(
                CpuFrequencySample::from_counters(Some(3199.6), percent),
                Some(CpuFrequencySample {
                    frequency_mhz: 3200,
                    base_frequency_mhz: Some(3200)
                })
            );
        }
        assert_eq!(CpuFrequencySample::from_counters(None, Some(100.0)), None);
    }

    #[test]
    fn rejects_invalid_live_frequency_samples() {
        assert_eq!(frequency_mhz_to_u32(3199.6), Some(3200));
        assert_eq!(frequency_mhz_to_u32(0.0), None);
        assert_eq!(frequency_mhz_to_u32(f64::NAN), None);
    }

    #[test]
    fn computes_effective_frequency_from_processor_performance() {
        assert_eq!(effective_frequency_mhz(2200.0, 215.31), Some(4737));
        assert_eq!(effective_frequency_mhz(2200.0, 0.0), None);
        assert_eq!(effective_frequency_mhz(0.0, 215.31), None);
    }
}
