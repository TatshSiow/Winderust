use std::{
    ffi::c_void,
    ptr::{null, null_mut},
    time::Instant,
};

use windows_sys::{
    Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessorPerformanceInformation,
    },
    Win32::{
        Foundation::FILETIME,
        System::{
            Performance::{
                PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
                PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_CSTATUS_NEW_DATA,
                PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER,
                PDH_HQUERY,
            },
            Power::{CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION},
            Threading::{GetActiveProcessorGroupCount, GetSystemTimes},
            WindowsProgramming::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
        },
    },
};

use crate::{
    cpu_topology::CpuTopology,
    win_util::{filetime_to_u64, wide_null},
};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuUsageSnapshot {
    pub percent: Option<f32>,
    pub frequency_mhz: Option<u32>,
    pub base_frequency_mhz: Option<u32>,
}

#[derive(Debug, Default)]
pub struct CpuUsageMonitor {
    group_count: u16,
    previous_times: Option<CpuTimeCounters>,
    grouped_usage_counter: Option<CpuUsageCounter>,
    frequency_counter: Option<CpuFrequencyCounter>,
    frequency_counter_unavailable: bool,
}

#[derive(Debug, Default)]
pub struct PerProcessorUsageMonitor {
    previous_times: Option<Vec<CpuTimeCounters>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCpuSample {
    pub cpu_time_100ns: u64,
    pub sampled_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct CpuTimeCounters {
    idle: u64,
    kernel: u64,
    user: u64,
}

#[derive(Debug)]
struct ProcessorCounterQuery(PDH_HQUERY);

#[derive(Debug)]
struct CpuUsageCounter {
    query: ProcessorCounterQuery,
    usage: PDH_HCOUNTER,
    primed: bool,
}

#[derive(Debug)]
struct CpuFrequencyCounter {
    query: ProcessorCounterQuery,
    frequency: PDH_HCOUNTER,
    performance: Option<PDH_HCOUNTER>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CpuFrequencySample {
    frequency_mhz: u32,
    base_frequency_mhz: Option<u32>,
}

impl CpuUsageMonitor {
    pub fn sample(&mut self) -> CpuUsageSnapshot {
        self.sample_with_frequency(true)
    }

    pub fn sample_usage(&mut self) -> CpuUsageSnapshot {
        self.sample_with_frequency(false)
    }

    fn sample_with_frequency(&mut self, include_frequency: bool) -> CpuUsageSnapshot {
        let (frequency_mhz, base_frequency_mhz) = if include_frequency {
            self.sample_frequency()
        } else {
            (None, None)
        };

        CpuUsageSnapshot {
            percent: self.sample_total_usage(),
            frequency_mhz,
            base_frequency_mhz,
        }
    }

    fn sample_total_usage(&mut self) -> Option<f32> {
        let group_count = active_processor_group_count();
        if self.group_count != group_count {
            self.group_count = group_count;
            self.previous_times = None;
            self.grouped_usage_counter = None;
        }

        match group_count {
            0 => None,
            1 => {
                let current = read_system_cpu_times()?;
                cpu_usage_percent(self.previous_times.replace(current)?, current)
            }
            _ => {
                if self.grouped_usage_counter.is_none() {
                    self.grouped_usage_counter = CpuUsageCounter::open();
                }
                self.grouped_usage_counter.as_mut()?.sample()
            }
        }
    }

    fn sample_frequency(&mut self) -> (Option<u32>, Option<u32>) {
        let pdh_sample = self.sample_live_cpu_frequency();
        let frequency_mhz = pdh_sample.map(|sample| sample.frequency_mhz);
        let base_frequency_mhz = pdh_sample.and_then(|sample| sample.base_frequency_mhz);
        if frequency_mhz.is_some() && base_frequency_mhz.is_some() {
            return (frequency_mhz, base_frequency_mhz);
        }

        let power_sample = read_processor_power_frequency();
        let frequency_mhz =
            frequency_mhz.or_else(|| power_sample.map(|sample| sample.frequency_mhz));
        let base_frequency_mhz = base_frequency_mhz
            .or_else(|| power_sample.and_then(|sample| sample.base_frequency_mhz));

        (frequency_mhz, base_frequency_mhz)
    }

    fn sample_live_cpu_frequency(&mut self) -> Option<CpuFrequencySample> {
        if self.frequency_counter.is_none() && !self.frequency_counter_unavailable {
            self.frequency_counter = CpuFrequencyCounter::open();
            self.frequency_counter_unavailable = self.frequency_counter.is_none();
        }

        self.frequency_counter
            .as_ref()
            .and_then(CpuFrequencyCounter::sample)
    }
}

impl ProcessorCounterQuery {
    fn open() -> Option<Self> {
        let mut query = null_mut();
        // SAFETY: No data source is specified and query is a writable out-pointer.
        let status = unsafe { PdhOpenQueryW(null(), 0, &mut query) };
        if status != 0 || query.is_null() {
            return None;
        }
        Some(Self(query))
    }

    fn add_english_counter(&self, path: &str) -> Option<PDH_HCOUNTER> {
        let path = wide_null(path);
        let mut counter = null_mut();
        // SAFETY: The query is live, path is terminated UTF-16, and counter is writable.
        let status = unsafe { PdhAddEnglishCounterW(self.0, path.as_ptr(), 0, &mut counter) };
        (status == 0 && !counter.is_null()).then_some(counter)
    }

    fn collect(&self) -> bool {
        // SAFETY: This wrapper owns the live query for the duration of the call.
        unsafe { PdhCollectQueryData(self.0) == 0 }
    }
}

impl Drop for ProcessorCounterQuery {
    fn drop(&mut self) {
        // SAFETY: The wrapper owns this live query and closes it exactly once.
        unsafe { PdhCloseQuery(self.0) };
    }
}

impl CpuUsageCounter {
    fn open() -> Option<Self> {
        let query = ProcessorCounterQuery::open()?;
        let usage =
            query.add_english_counter(r"\Processor Information(_Total)\% Processor Time")?;
        Some(Self {
            query,
            usage,
            primed: false,
        })
    }

    fn sample(&mut self) -> Option<f32> {
        if !self.query.collect() {
            self.primed = false;
            return None;
        }

        if !self.primed {
            self.primed = true;
            return None;
        }

        let percent =
            read_pdh_counter_double(self.usage).filter(|percent| (0.0..=100.0).contains(percent));
        self.primed = percent.is_some();
        percent.map(|percent| percent as f32)
    }
}

impl CpuFrequencyCounter {
    fn open() -> Option<Self> {
        let query = ProcessorCounterQuery::open()?;
        let frequency =
            query.add_english_counter(r"\Processor Information(_Total)\Processor Frequency")?;
        let performance =
            query.add_english_counter(r"\Processor Information(_Total)\% Processor Performance");
        query.collect();

        Some(Self {
            query,
            frequency,
            performance,
        })
    }

    fn sample(&self) -> Option<CpuFrequencySample> {
        if !self.query.collect() {
            return None;
        }

        let base_frequency_mhz = read_pdh_counter_double(self.frequency);
        let base_frequency_mhz_u32 = base_frequency_mhz.and_then(frequency_mhz_to_u32);
        let performance_percent = self.performance.and_then(read_pdh_counter_double);

        let frequency_mhz = performance_percent
            .zip(base_frequency_mhz)
            .and_then(|(performance_percent, base_frequency_mhz)| {
                effective_frequency_mhz(base_frequency_mhz, performance_percent)
            })
            .or(base_frequency_mhz_u32)?;

        Some(CpuFrequencySample {
            frequency_mhz,
            base_frequency_mhz: base_frequency_mhz_u32,
        })
    }
}

impl PerProcessorUsageMonitor {
    pub fn sample(&mut self) -> Option<Vec<f32>> {
        self.sample_counters(read_processor_cpu_times())
    }

    #[cfg(test)]
    pub(crate) fn sample_busy_processor_for_test(&mut self, user: u64) -> Option<Vec<f32>> {
        self.sample_counters(Some(vec![CpuTimeCounters {
            idle: 0,
            kernel: 0,
            user,
        }]))
    }

    fn sample_counters(&mut self, current: Option<Vec<CpuTimeCounters>>) -> Option<Vec<f32>> {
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
                .map(|(previous, current)| processor_usage_percent(*previous, *current))
                .collect::<Option<Vec<_>>>()
        });

        // Re-prime after an observed processor-count change or invalid delta.
        self.previous_times = Some(current);
        usage
    }
}

fn logical_processor_count() -> usize {
    std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
}

pub(crate) fn active_processor_group_count() -> u16 {
    // SAFETY: GetActiveProcessorGroupCount takes no arguments and has no caller requirements.
    unsafe { GetActiveProcessorGroupCount() }
}

pub fn process_cpu_usage_percent(
    previous: ProcessCpuSample,
    current: ProcessCpuSample,
) -> Option<f32> {
    process_cpu_time_percent(previous, current, logical_processor_count())
}

pub(crate) fn process_cpu_usage_batch(
) -> impl FnMut(ProcessCpuSample, ProcessCpuSample) -> Option<f32> {
    let mut processor_count = None;
    move |previous, current| {
        process_cpu_time_percent(
            previous,
            current,
            *processor_count.get_or_insert_with(logical_processor_count),
        )
    }
}

pub fn process_cpu_demand_percent(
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

fn read_system_cpu_times() -> Option<CpuTimeCounters> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();

    // SAFETY: All three FILETIME outputs are writable for the duration of the call.
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }

    Some(CpuTimeCounters {
        idle: filetime_to_u64(idle),
        kernel: filetime_to_u64(kernel),
        user: filetime_to_u64(user),
    })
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

fn read_processor_cpu_times() -> Option<Vec<CpuTimeCounters>> {
    let processor_count = logical_processor_count();
    let mut records = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); processor_count];
    let byte_len = records
        .len()
        .checked_mul(size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>())?;
    let byte_len = u32::try_from(byte_len).ok()?;
    // SAFETY: records provides byte_len writable bytes of the requested record type and no return
    // length is required.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            records.as_mut_ptr().cast::<c_void>(),
            byte_len,
            null_mut(),
        )
    };
    if status < 0 {
        return None;
    }

    Some(
        records
            .into_iter()
            .map(|record| CpuTimeCounters {
                idle: record.IdleTime.max(0) as u64,
                kernel: record.KernelTime.max(0) as u64,
                user: record.UserTime.max(0) as u64,
            })
            .collect(),
    )
}

fn read_processor_power_frequency() -> Option<CpuFrequencySample> {
    average_processor_power_frequency(&read_processor_power_records(logical_processor_count())?)
}

pub(crate) fn processor_max_frequencies(topology: &CpuTopology) -> Option<[u32; 64]> {
    let [group] = topology.groups() else {
        return None;
    };
    // ProcessorInformation supplies system processor numbers without a group mapping.
    if group.number != 0 || active_processor_group_count() != 1 {
        return None;
    }
    let records = read_processor_power_records(topology.processors().len())?;
    processor_max_frequencies_for_mask(&records, group.active_mask)
}

fn processor_max_frequencies_for_mask(
    records: &[PROCESSOR_POWER_INFORMATION],
    active_mask: u64,
) -> Option<[u32; 64]> {
    let mut frequencies = [0; 64];
    let mut observed = 0;
    for record in records {
        let bit = 1_u64.checked_shl(record.Number)?;
        if active_mask & bit == 0 || observed & bit != 0 {
            return None;
        }
        observed |= bit;
        frequencies[record.Number as usize] = record.MaxMhz;
    }
    (observed == active_mask).then_some(frequencies)
}

fn read_processor_power_records(
    processor_count: usize,
) -> Option<Vec<PROCESSOR_POWER_INFORMATION>> {
    let byte_len = processor_count.checked_mul(size_of::<PROCESSOR_POWER_INFORMATION>())?;
    let byte_len = u32::try_from(byte_len).ok()?;
    let unknown = PROCESSOR_POWER_INFORMATION {
        Number: u32::MAX,
        ..Default::default()
    };
    let mut records = vec![unknown; processor_count];
    // SAFETY: records provides byte_len writable bytes for processor power records; the input
    // buffer is intentionally null and empty.
    let status = unsafe {
        CallNtPowerInformation(
            ProcessorInformation,
            null::<c_void>(),
            0,
            records.as_mut_ptr().cast::<c_void>(),
            byte_len,
        )
    };
    (status == 0).then_some(records)
}

fn read_pdh_counter_double(counter: PDH_HCOUNTER) -> Option<f64> {
    let mut _counter_type = 0;
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: counter is a live PDH counter and both output values are writable for the call.
    let status = unsafe {
        PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, &mut _counter_type, &mut value)
    };
    if status != 0 || !matches!(value.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
        return None;
    }

    // SAFETY: PDH_FMT_DOUBLE requests and initializes the doubleValue union member.
    Some(unsafe { value.Anonymous.doubleValue })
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

fn average_processor_power_frequency(
    records: &[PROCESSOR_POWER_INFORMATION],
) -> Option<CpuFrequencySample> {
    let mut total = 0u64;
    let mut count = 0u64;
    let mut max_frequency_total_mhz = 0u64;
    let mut max_frequency_count = 0u64;

    for record in records {
        if record.CurrentMhz != 0 {
            total = total.saturating_add(u64::from(record.CurrentMhz));
            count += 1;
        }
        if record.MaxMhz != 0 {
            max_frequency_total_mhz =
                max_frequency_total_mhz.saturating_add(u64::from(record.MaxMhz));
            max_frequency_count += 1;
        }
    }

    Some(CpuFrequencySample {
        frequency_mhz: total.checked_div(count)? as u32,
        base_frequency_mhz: max_frequency_total_mhz
            .checked_div(max_frequency_count)
            .map(|frequency| frequency as u32),
    })
}

fn processor_usage_percent(previous: CpuTimeCounters, current: CpuTimeCounters) -> Option<f32> {
    cpu_usage_percent(previous, current)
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
        assert_eq!(processor_usage_percent(previous, previous), None);
        assert_eq!(
            processor_usage_percent(previous, counters(110, 150, 60)),
            Some(0.0)
        );
        assert_eq!(
            processor_usage_percent(previous, counters(100, 140, 70)),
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
        let mut monitor = PerProcessorUsageMonitor::default();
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
            let mut monitor = PerProcessorUsageMonitor::default();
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
        let mut monitor = PerProcessorUsageMonitor::default();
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
        let mut monitor = PerProcessorUsageMonitor::default();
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
    fn process_counter_regression_is_unavailable() {
        let now = Instant::now();
        let previous = ProcessCpuSample {
            cpu_time_100ns: 20,
            sampled_at: now,
        };
        let current = ProcessCpuSample {
            cpu_time_100ns: 10,
            sampled_at: now + std::time::Duration::from_secs(1),
        };
        assert_eq!(process_cpu_time_percent(previous, current, 1), None);
    }

    #[test]
    fn combines_filetime_parts() {
        let value = FILETIME {
            dwLowDateTime: 0x89ab_cdef,
            dwHighDateTime: 0x0123_4567,
        };

        assert_eq!(filetime_to_u64(value), 0x0123_4567_89ab_cdef);
    }

    #[test]
    fn processor_usage_scales_from_idle_kernel_user_deltas() {
        let previous = CpuTimeCounters {
            idle: 10,
            kernel: 20,
            user: 10,
        };
        let current = CpuTimeCounters {
            idle: 20,
            kernel: 50,
            user: 30,
        };

        assert_eq!(processor_usage_percent(previous, current), Some(80.0));
    }

    #[test]
    fn system_cpu_usage_scales_from_idle_kernel_user_deltas() {
        let previous = CpuTimeCounters {
            idle: 10,
            kernel: 20,
            user: 10,
        };
        let current = CpuTimeCounters {
            idle: 20,
            kernel: 50,
            user: 30,
        };

        assert_eq!(cpu_usage_percent(previous, current), Some(80.0));
        assert_eq!(cpu_usage_percent(current, current), None);
    }

    #[test]
    fn processor_frequency_handles_missing_readings_without_losing_valid_samples() {
        assert_eq!(average_processor_power_frequency(&[]), None);
        for max_mhz in [0, 4000] {
            let record = PROCESSOR_POWER_INFORMATION {
                MaxMhz: max_mhz,
                ..Default::default()
            };
            assert_eq!(average_processor_power_frequency(&[record]), None);
        }
        let records = [
            PROCESSOR_POWER_INFORMATION::default(),
            PROCESSOR_POWER_INFORMATION {
                CurrentMhz: 2400,
                ..Default::default()
            },
        ];
        assert_eq!(
            average_processor_power_frequency(&records),
            Some(CpuFrequencySample {
                frequency_mhz: 2400,
                base_frequency_mhz: None,
            })
        );
    }

    #[test]
    fn averages_non_zero_processor_frequency_samples() {
        let records = [
            PROCESSOR_POWER_INFORMATION {
                CurrentMhz: 3200,
                MaxMhz: 5000,
                ..Default::default()
            },
            PROCESSOR_POWER_INFORMATION {
                CurrentMhz: 0,
                MaxMhz: 0,
                ..Default::default()
            },
            PROCESSOR_POWER_INFORMATION {
                CurrentMhz: 3400,
                MaxMhz: 5200,
                ..Default::default()
            },
        ];

        assert_eq!(
            average_processor_power_frequency(&records),
            Some(CpuFrequencySample {
                frequency_mhz: 3300,
                base_frequency_mhz: Some(5100),
            })
        );
    }

    #[test]
    fn processor_maxima_match_validated_numbers_and_require_complete_coverage() {
        let records = [
            PROCESSOR_POWER_INFORMATION {
                Number: 3,
                MaxMhz: 4200,
                CurrentMhz: 1800,
                ..Default::default()
            },
            PROCESSOR_POWER_INFORMATION {
                Number: 1,
                ..Default::default()
            },
        ];
        let mask = 0b1010;
        let maxima = processor_max_frequencies_for_mask(&records, mask).unwrap();
        assert_eq!(maxima[3], 4200);
        assert_eq!(maxima[1], 0);
        assert_eq!(
            processor_max_frequencies_for_mask(&[records[0]], mask),
            None
        );
        assert_eq!(
            processor_max_frequencies_for_mask(&[records[0], records[0]], mask),
            None
        );
        assert_eq!(processor_max_frequencies_for_mask(&records, 0b0110), None);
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
