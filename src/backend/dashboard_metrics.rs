use std::{
    collections::{btree_map::Entry, BTreeMap},
    ptr::NonNull,
    time::{Instant, SystemTime},
};

use crate::{
    backend::power_source,
    cpu::CpuUsageMonitor,
    foreground::list_process_ids,
    metric_values::{IoUsageSnapshot, MemoryUsageSnapshot, Sample, SampleTimestamp},
    runtime::observations::dashboard_samples::{
        charging_status, io_usage_from_rates, memory_usage_from_pages, CounterDeltas,
        DashboardHistory, IoHistory, NetworkCounterSample, ProcessIoBaseline,
    },
    win_util::WinHandle,
};
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_ROW2, MIB_IF_TABLE2,
        },
        Ndis::{IfOperStatusUp, MediaConnectStateConnected},
    },
    System::{
        Performance::{
            PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
            PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE,
            PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
        },
        ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION},
        Threading::{
            GetProcessIoCounters, OpenProcess, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

#[derive(Default)]
pub(crate) struct DashboardMetrics {
    cpu: CpuUsageMonitor,
    disk: DiskUsageMonitor,
    history: DashboardHistory,
}

impl DashboardMetrics {
    pub(crate) fn sample(&mut self) -> Sample {
        let now = Instant::now();
        if self.history.resumed_after_gap(now) {
            self.cpu = CpuUsageMonitor::default();
            self.disk = DiskUsageMonitor::default();
        }
        Sample {
            captured_at: Some(SampleTimestamp {
                instant: now,
                wall: SystemTime::now(),
            }),
            charging_status: {
                let status = power_source::read();
                charging_status(status.plugged_in, status.charging)
            },
            cpu: self.cpu.sample(),
            memory: sample_memory_usage(),
            io: self.disk.sample(),
            network: self.history.network(read_system_network_counters()),
        }
    }
}

#[derive(Default)]
pub struct IoUsageMonitor {
    history: IoHistory,
    processes: BTreeMap<u32, IoProcess>,
    process_ids: Vec<u32>,
}

#[derive(Default)]
struct IoProcess {
    handle: Option<WinHandle>,
    baseline: ProcessIoBaseline,
    sampled: bool,
}

pub fn sample_memory_usage() -> MemoryUsageSnapshot {
    let size = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut status = PERFORMANCE_INFORMATION {
        cb: size,
        ..Default::default()
    };
    // SAFETY: status is writable for the supplied size and lives throughout the call.
    if unsafe { K32GetPerformanceInfo(&mut status, size) } == 0 {
        return MemoryUsageSnapshot::default();
    }
    memory_usage_from_performance(status)
}

fn memory_usage_from_performance(status: PERFORMANCE_INFORMATION) -> MemoryUsageSnapshot {
    memory_usage_from_pages(
        status.PageSize,
        (status.PhysicalTotal, status.PhysicalAvailable),
        (status.CommitTotal, status.CommitLimit),
    )
}

impl IoUsageMonitor {
    pub fn sample(&mut self) -> IoUsageSnapshot {
        if list_process_ids(&mut self.process_ids).is_err() {
            self.processes.clear();
            self.history = IoHistory::default();
            return IoUsageSnapshot::default();
        }
        self.update(IoProcess::read, Instant::now)
    }

    pub(crate) fn release_handles(&mut self) {
        // Waiting for a power source releases handles but preserves the last rate baseline.
        for process in self.processes.values_mut() {
            process.handle = None;
        }
    }

    fn update(
        &mut self,
        mut read: impl FnMut(&mut IoProcess, u32) -> Option<(u64, u64)>,
        now: impl FnOnce() -> Instant,
    ) -> IoUsageSnapshot {
        let mut totals: CounterDeltas = Default::default();
        for &pid in &self.process_ids {
            // Unreadable PIDs can recur on every pass. Insert only after a successful read.
            let mut entry = self.processes.entry(pid);
            let mut fresh = IoProcess::default();
            let process = match &mut entry {
                Entry::Occupied(entry) => entry.get_mut(),
                Entry::Vacant(_) => &mut fresh,
            };
            if process.sampled {
                continue;
            }
            let Some(counters) = read(process, pid) else {
                continue;
            };
            totals.record_process(&mut process.baseline, counters);
            process.sampled = true;
            if let Entry::Vacant(entry) = entry {
                entry.insert(fresh);
            }
        }
        // Missing or unreadable processes lose both their handle and baseline.
        self.processes
            .retain(|_, process| std::mem::take(&mut process.sampled));
        let current = (!self.processes.is_empty()).then(now);
        self.history.finish(current, totals)
    }
}

#[derive(Debug, Default)]
pub struct DiskUsageMonitor {
    counters: Option<DiskCounters>,
}

#[derive(Debug)]
struct DiskCounters {
    query: PDH_HQUERY,
    read: PDH_HCOUNTER,
    write: PDH_HCOUNTER,
}

impl DiskUsageMonitor {
    pub fn sample(&mut self) -> IoUsageSnapshot {
        if self.counters.is_none() {
            self.counters = DiskCounters::open();
            return IoUsageSnapshot::default();
        }
        let Some(counters) = self.counters.as_ref() else {
            return IoUsageSnapshot::default();
        };
        // SAFETY: The query is owned by counters and remains live throughout collection.
        if unsafe { PdhCollectQueryData(counters.query) } != 0 {
            self.counters = None;
            return IoUsageSnapshot::default();
        }
        let read = disk_counter_value(counters.read);
        let write = disk_counter_value(counters.write);
        io_usage_from_rates(read, write)
    }
}

impl DiskCounters {
    fn open() -> Option<Self> {
        let mut query = std::ptr::null_mut();
        // SAFETY: query is writable and a null source selects live local counters.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 || query.is_null() {
            return None;
        }
        let mut counters = Self {
            query,
            read: std::ptr::null_mut(),
            write: std::ptr::null_mut(),
        };
        for (path, counter) in [
            (
                r"\PhysicalDisk(_Total)\Disk Read Bytes/sec",
                &mut counters.read,
            ),
            (
                r"\PhysicalDisk(_Total)\Disk Write Bytes/sec",
                &mut counters.write,
            ),
        ] {
            let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            // SAFETY: query is live, path is terminated UTF-16, and counter is writable.
            if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, counter) } != 0
                || counter.is_null()
            {
                return None;
            }
        }
        // SAFETY: query is live; this first collection establishes the rate baseline.
        if unsafe { PdhCollectQueryData(query) } != 0 {
            return None;
        }
        Some(counters)
    }
}

impl Drop for DiskCounters {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns query and closes it exactly once, including partial setup.
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

fn disk_counter_value(counter: PDH_HCOUNTER) -> Option<f64> {
    let mut value = PDH_FMT_COUNTERVALUE::default();
    // SAFETY: counter belongs to a live query and value is writable; the type output is optional.
    let status = unsafe {
        PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut value)
    };
    if status != 0 || !matches!(value.CStatus, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA) {
        return None;
    }
    // SAFETY: PDH_FMT_DOUBLE initializes the doubleValue member on a successful valid result.
    let rate = unsafe { value.Anonymous.doubleValue };
    (rate.is_finite() && rate >= 0.0).then_some(rate)
}

impl IoProcess {
    fn read(&mut self, pid: u32) -> Option<(u64, u64)> {
        if pid == 0 {
            return None;
        }
        if self.handle.is_none() {
            // SAFETY: pid came from the system snapshot and the handle is not inheritable.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return None;
            }
            let handle = WinHandle::new(handle);
            self.baseline
                .set_generation(handle.process_creation_time()?);
            self.handle = Some(handle);
        }
        let handle = self.handle.as_ref()?;
        let mut counters = IO_COUNTERS::default();
        // SAFETY: the owned handle is still open and counters is writable for the call.
        let ok = unsafe { GetProcessIoCounters(handle.raw(), &mut counters) };
        (ok != 0).then_some((counters.ReadTransferCount, counters.WriteTransferCount))
    }
}

fn read_system_network_counters() -> Option<NetworkCounterSample> {
    let mut table = std::ptr::null_mut::<MIB_IF_TABLE2>();
    // SAFETY: table is a writable out-pointer that is either left null or populated with a
    // Windows allocation released with FreeMibTable.
    let result = unsafe { GetIfTable2(&mut table) };
    if result != 0 {
        return None;
    }
    let table = InterfaceTable(NonNull::new(table)?);
    let mut interfaces = BTreeMap::new();

    for row in table.rows() {
        if row.Type == IF_TYPE_SOFTWARE_LOOPBACK
            || row.OperStatus != IfOperStatusUp
            || row.MediaConnectState != MediaConnectStateConnected
        {
            continue;
        }

        // SAFETY: GetIfTable2 initializes InterfaceLuid; Value reads its complete 64-bit identity.
        let identity = unsafe { row.InterfaceLuid.Value };
        interfaces.insert(identity, (row.InOctets, row.OutOctets));
    }

    (!interfaces.is_empty()).then_some(NetworkCounterSample {
        interfaces,
        sampled_at: Instant::now(),
    })
}

struct InterfaceTable(NonNull<MIB_IF_TABLE2>);

impl InterfaceTable {
    fn rows(&self) -> &[MIB_IF_ROW2] {
        let table = self.0.as_ptr();
        // SAFETY: GetIfTable2 returned this live allocation with an initialized header.
        let count = unsafe { (*table).NumEntries } as usize;
        if count == 0 || count > isize::MAX as usize / std::mem::size_of::<MIB_IF_ROW2>() {
            return &[];
        }
        // SAFETY: Windows initialized count aligned rows. Project the flexible array
        // directly from the allocation, without borrowing its fixed-size binding.
        unsafe { std::slice::from_raw_parts((&raw const (*table).Table).cast(), count) }
    }
}

impl Drop for InterfaceTable {
    fn drop(&mut self) {
        // SAFETY: this allocation came from GetIfTable2 and the owner frees it once.
        unsafe { FreeMibTable(self.0.as_ptr().cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric_values::SystemCommit;
    use std::time::Duration;

    #[test]
    fn memory_pages_keep_physical_and_commit_totals_distinct() {
        let mut status = PERFORMANCE_INFORMATION {
            PhysicalTotal: 1_000,
            PhysicalAvailable: 450,
            CommitTotal: 1_600,
            CommitLimit: 2_000,
            PageSize: 4_096,
            ..Default::default()
        };
        let sample = memory_usage_from_performance(status);
        assert_eq!(sample.percent, Some(55.0));
        assert_eq!(sample.used_physical_bytes, Some(2_252_800));
        assert_eq!(sample.total_physical_bytes, Some(4_096_000));
        assert_eq!(
            sample.system_commit,
            Some(SystemCommit {
                committed_bytes: 6_553_600,
                limit_bytes: 8_192_000,
            })
        );

        status.PhysicalAvailable = 1_001;
        let sample = memory_usage_from_performance(status);
        assert_eq!(sample.percent, None);
        assert!(sample.system_commit.is_some());

        status.PhysicalAvailable = 1_000;
        status.CommitLimit = 0;
        let sample = memory_usage_from_performance(status);
        assert_eq!(sample.percent, Some(0.0));
        assert_eq!(sample.system_commit, None);

        status.PageSize = 0;
        assert_eq!(
            memory_usage_from_performance(status),
            MemoryUsageSnapshot::default()
        );
    }

    #[test]
    #[ignore = "requires Windows PhysicalDisk performance counters"]
    fn disk_monitor_collects_live_rates() {
        let mut monitor = DiskUsageMonitor::default();
        assert_eq!(monitor.sample(), IoUsageSnapshot::default());
        assert!(monitor.counters.is_some());
        std::thread::sleep(std::time::Duration::from_secs(1));
        let sample = monitor.sample();
        let read = sample.read_bytes_per_second.expect("valid disk read rate");
        let write = sample
            .write_bytes_per_second
            .expect("valid disk write rate");
        assert!(read.is_finite() && read >= 0.0);
        assert!(write.is_finite() && write >= 0.0);
        assert_eq!(sample.bytes_per_second, Some(read + write));
    }

    #[test]
    fn io_sampler_keeps_only_handles_for_current_processes() {
        let pid = std::process::id();
        let mut monitor = IoUsageMonitor::default();
        monitor.process_ids.push(pid);
        let now = Instant::now();
        assert_eq!(
            monitor.update(IoProcess::read, || now),
            IoUsageSnapshot::default()
        );
        let tracked = &monitor.processes[&pid];
        let creation_time = tracked.baseline.creation_time();
        let handle = tracked.handle.as_ref().unwrap().raw();

        monitor.process_ids.push(pid);
        let mut reads = 0;
        let second = monitor.update(
            |process, id| {
                reads += 1;
                process.read(id)
            },
            || now + Duration::from_secs(1),
        );
        assert!(second.bytes_per_second.is_some());
        assert_eq!(reads, 1);
        assert_eq!(monitor.processes.len(), 1);
        assert_eq!(
            monitor.processes[&pid].baseline.creation_time(),
            creation_time
        );
        assert_eq!(
            monitor.processes[&pid].handle.as_ref().unwrap().raw(),
            handle
        );

        monitor.release_handles();
        assert!(monitor.processes[&pid].handle.is_none());
        let resumed = monitor.update(IoProcess::read, || now + Duration::from_secs(2));
        assert!(resumed.bytes_per_second.is_some());
        assert_eq!(
            monitor.processes[&pid].baseline.creation_time(),
            creation_time
        );

        monitor.process_ids = vec![0];
        assert_eq!(
            monitor.update(IoProcess::read, Instant::now),
            IoUsageSnapshot::default()
        );
        assert!(monitor.processes.is_empty());
        assert_eq!(monitor.history, IoHistory::default());
    }

    #[test]
    fn io_rates_ignore_process_churn_and_reset_after_sampling_failure() {
        let now = Instant::now();
        type ProcessCounters = ((u32, u64), (u64, u64));
        let mut monitor = IoUsageMonitor::default();
        let mut sample = |seconds, processes: &[ProcessCounters]| {
            monitor.process_ids = processes.iter().map(|&((pid, _), _)| pid).collect();
            let mut readings = processes.iter().copied();
            monitor.update(
                |process, pid| {
                    let ((id, creation), counters) = readings.next().unwrap();
                    assert_eq!(id, pid);
                    process.baseline.set_generation(creation);
                    Some(counters)
                },
                || now + Duration::from_secs(seconds),
            )
        };
        assert_eq!(
            sample(0, &[((1, 10), (100, 200)), ((2, 20), (9000, 9000))]),
            IoUsageSnapshot::default()
        );
        // Process 2 exited; its reused PID and a newly accessible process must establish baselines.
        let rates = sample(
            2,
            &[
                ((1, 10), (300, 600)),
                ((2, 30), (50000, 50000)),
                ((3, 40), (80000, 80000)),
            ],
        );
        assert_eq!(rates.read_bytes_per_second, Some(100.0));
        assert_eq!(rates.write_bytes_per_second, Some(200.0));
        assert_eq!(rates.bytes_per_second, Some(300.0));
        assert_eq!(sample(3, &[]), IoUsageSnapshot::default());
        assert_eq!(
            sample(4, &[((1, 10), (900, 900))]),
            IoUsageSnapshot::default()
        );
        assert_eq!(sample(5, &[((1, 10), (1, 1))]), IoUsageSnapshot::default());
        assert_eq!(sample(6, &[((1, 10), (1, 1))]).bytes_per_second, Some(0.0));
        assert_eq!(sample(6, &[((1, 10), (2, 2))]), IoUsageSnapshot::default());
        assert_eq!(
            sample(7, &[((1, 10), (100, 1))]),
            IoUsageSnapshot::default()
        );
        assert_eq!(
            sample(8, &[((1, 10), (101, 2))]).bytes_per_second,
            Some(2.0)
        );
        // An unreadable process must re-prime even if it returns with the same creation time.
        assert_eq!(
            monitor.update(|_, _| None, Instant::now),
            IoUsageSnapshot::default()
        );
        assert!(monitor.processes.is_empty());
        assert_eq!(
            monitor.update(|_, _| Some((200, 200)), Instant::now),
            IoUsageSnapshot::default()
        );
    }
}
