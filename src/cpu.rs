pub use crate::process_values::ProcessCpuSample;
pub(crate) use crate::runtime::observations::{
    process_cpu_demand_percent, process_cpu_time_percent,
};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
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
    metric_values::CpuUsageSnapshot,
    runtime::observations::cpu_samples::{
        CpuFrequencySample, CpuTimeCounters, PerProcessorHistory, SystemCpuHistory,
    },
    win_util::{filetime_to_u64, wide_null},
};

#[derive(Debug, Default)]
pub struct CpuUsageMonitor {
    group_count: u16,
    history: SystemCpuHistory,
    grouped_usage_counter: Option<CpuUsageCounter>,
    frequency_counter: Option<CpuFrequencyCounter>,
    frequency_counter_unavailable: bool,
}

#[derive(Debug, Default)]
pub struct PerProcessorUsageMonitor {
    history: PerProcessorHistory,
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
            // A group change invalidates both the system baseline and the PDH query.
            self.history = SystemCpuHistory::default();
            self.grouped_usage_counter = None;
        }

        match group_count {
            0 => None,
            1 => self.history.sample_counters(read_system_cpu_times()),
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
        let performance_percent = self.performance.and_then(read_pdh_counter_double);
        CpuFrequencySample::from_counters(base_frequency_mhz, performance_percent)
    }
}

impl PerProcessorUsageMonitor {
    pub fn sample(&mut self) -> Option<Vec<f32>> {
        self.history.sample_counters(read_processor_cpu_times())
    }

    #[cfg(test)]
    pub(crate) fn sample_busy_processor_for_test(&mut self, user: u64) -> Option<Vec<f32>> {
        self.history.sample_counters(Some(vec![CpuTimeCounters {
            idle: 0,
            kernel: 0,
            user,
        }]))
    }
}

pub(crate) fn logical_processor_count() -> usize {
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
    let records = read_processor_power_records(logical_processor_count())?;
    CpuFrequencySample::average(
        records
            .iter()
            .map(|record| (record.CurrentMhz, record.MaxMhz)),
    )
}

pub(crate) fn processor_reported_clocks(topology: &CpuTopology) -> Option<[u32; 64]> {
    let [group] = topology.groups() else {
        return None;
    };
    // ProcessorInformation supplies system processor numbers without a group mapping.
    if group.number != 0 || active_processor_group_count() != 1 {
        return None;
    }
    let records = read_processor_power_records(topology.processors().len())?;
    processor_reported_clocks_for_mask(&records, group.active_mask)
}

fn processor_reported_clocks_for_mask(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combines_filetime_parts() {
        let value = FILETIME {
            dwLowDateTime: 0x89ab_cdef,
            dwHighDateTime: 0x0123_4567,
        };

        assert_eq!(filetime_to_u64(value), 0x0123_4567_89ab_cdef);
    }

    #[test]
    fn reported_clocks_match_validated_numbers_and_require_complete_coverage() {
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
        let clocks = processor_reported_clocks_for_mask(&records, mask).unwrap();
        assert_eq!(clocks[3], 4200);
        assert_eq!(clocks[1], 0);
        assert_eq!(
            processor_reported_clocks_for_mask(&[records[0]], mask),
            None
        );
        assert_eq!(
            processor_reported_clocks_for_mask(&[records[0], records[0]], mask),
            None
        );
        assert_eq!(processor_reported_clocks_for_mask(&records, 0b0110), None);
    }
}
