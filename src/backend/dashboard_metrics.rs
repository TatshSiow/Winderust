use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime},
};

use crate::{
    backend::power_source,
    config::PowerSourceProfile,
    cpu::{CpuUsageMonitor, CpuUsageSnapshot},
    foreground::list_process_ids,
    win_util::WinHandle,
};
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{FreeMibTable, GetIfTable2, IF_TYPE_SOFTWARE_LOOPBACK, MIB_IF_TABLE2},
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

// Allow dispatch and worker jitter around the Dashboard's one-second sampling interval.
pub(crate) const MAX_SAMPLE_GAP: Duration = Duration::from_millis(1_500);

#[derive(Default)]
pub(crate) struct DashboardMetrics {
    cpu: CpuUsageMonitor,
    disk: DiskUsageMonitor,
    network: NetworkUsageMonitor,
    last_sample: Option<Instant>,
}

impl DashboardMetrics {
    pub(crate) fn sample(&mut self) -> Sample {
        let now = Instant::now();
        if self
            .last_sample
            .is_some_and(|previous| now.duration_since(previous) > MAX_SAMPLE_GAP)
        {
            // Rates need a fresh baseline after a pause in observations.
            *self = Self::default();
        }
        self.last_sample = Some(now);
        Sample {
            captured_at: Some(SampleTimestamp {
                instant: now,
                wall: SystemTime::now(),
            }),
            power_source: match power_source::is_plugged_in() {
                Some(true) => PowerSourceReading::Available(PowerSourceProfile::PluggedIn),
                Some(false) => PowerSourceReading::Available(PowerSourceProfile::OnBattery),
                None => PowerSourceReading::Unavailable,
            },
            cpu: self.cpu.sample(),
            memory: sample_memory_usage(),
            io: self.disk.sample(),
            network: self.network.sample(),
        }
    }
}

#[cfg(feature = "iced-ui")]
#[derive(Debug)]
pub(crate) struct Sampler {
    channels: Result<
        (
            std::sync::mpsc::Sender<()>,
            std::sync::mpsc::Receiver<Sample>,
        ),
        String,
    >,
}

#[cfg(feature = "iced-ui")]
impl Default for Sampler {
    fn default() -> Self {
        let (request, requests) = std::sync::mpsc::channel();
        let (samples, response) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("winderust-dashboard".into())
            .spawn(move || {
                // PDH handles stay owned, sampled, and dropped on this worker thread.
                let mut metrics = DashboardMetrics::default();
                while requests.recv().is_ok() {
                    if samples.send(metrics.sample()).is_err() {
                        break;
                    }
                }
            });
        Self {
            channels: worker
                .map(|_| (request, response))
                .map_err(|error| error.to_string()),
        }
    }
}

#[cfg(feature = "iced-ui")]
impl Sampler {
    // Call from an application task once per second while Dashboard sampling is enabled.
    // Dropping Sampler disconnects requests and lets its worker drop all native monitors.
    pub(crate) fn sample(&mut self) -> Result<Sample, String> {
        let (request, response) = self.channels.as_ref().map_err(Clone::clone)?;
        request.send(()).map_err(|error| error.to_string())?;
        response.recv().map_err(|error| error.to_string())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum PowerSourceReading {
    #[default]
    Collecting,
    Unavailable,
    Available(PowerSourceProfile),
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sample {
    pub(crate) captured_at: Option<SampleTimestamp>,
    pub(crate) power_source: PowerSourceReading,
    pub(crate) cpu: CpuUsageSnapshot,
    pub(crate) memory: MemoryUsageSnapshot,
    pub(crate) io: IoUsageSnapshot,
    pub(crate) network: NetworkUsageSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SampleTimestamp {
    pub(crate) instant: Instant,
    pub(crate) wall: SystemTime,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemoryUsageSnapshot {
    pub percent: Option<f32>,
    pub used_physical_bytes: Option<u64>,
    pub total_physical_bytes: Option<u64>,
    pub system_commit: Option<SystemCommit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemCommit {
    pub committed_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IoUsageSnapshot {
    pub bytes_per_second: Option<f64>,
    pub read_bytes_per_second: Option<f64>,
    pub write_bytes_per_second: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NetworkUsageSnapshot {
    pub bytes_per_second: Option<f64>,
    pub download_bytes_per_second: Option<f64>,
    pub upload_bytes_per_second: Option<f64>,
}

#[derive(Default)]
pub struct IoUsageMonitor {
    previous: Option<IoCounterSample>,
    handles: BTreeMap<u32, IoProcess>,
}

#[derive(Debug, Default)]
pub struct NetworkUsageMonitor {
    previous: Option<NetworkCounterSample>,
}

#[derive(Debug)]
struct IoCounterSample {
    processes: BTreeMap<(u32, u64), (u64, u64)>,
    sampled_at: Instant,
}

struct IoProcess {
    handle: WinHandle,
    creation_time: u64,
}

#[derive(Debug)]
struct NetworkCounterSample {
    interfaces: BTreeMap<u64, (u64, u64)>,
    sampled_at: Instant,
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
    if status.PageSize == 0 {
        return MemoryUsageSnapshot::default();
    }
    let bytes = |pages: usize| (pages as u64).checked_mul(status.PageSize as u64);
    let physical = bytes(status.PhysicalTotal)
        .filter(|&total| total != 0)
        .zip(bytes(status.PhysicalAvailable))
        .and_then(|(total, available)| total.checked_sub(available).map(|used| (used, total)));
    let system_commit = bytes(status.CommitTotal)
        .zip(bytes(status.CommitLimit).filter(|&limit| limit != 0))
        .map(|(committed_bytes, limit_bytes)| SystemCommit {
            committed_bytes,
            limit_bytes,
        });

    MemoryUsageSnapshot {
        percent: physical.map(|(used, total)| (used as f64 * 100.0 / total as f64).floor() as f32),
        used_physical_bytes: physical.map(|(used, _)| used),
        total_physical_bytes: physical.map(|(_, total)| total),
        system_commit,
    }
}

impl IoUsageMonitor {
    pub fn sample(&mut self) -> IoUsageSnapshot {
        let current = match list_process_ids() {
            Ok(ids) => read_system_io_counters(&mut self.handles, ids),
            Err(_) => {
                self.release_handles();
                None
            }
        };
        self.update(current)
    }

    pub(crate) fn release_handles(&mut self) {
        self.handles.clear();
    }

    fn update(&mut self, current: Option<IoCounterSample>) -> IoUsageSnapshot {
        let previous = std::mem::replace(&mut self.previous, current);
        let (Some(previous), Some(current)) = (previous, self.previous.as_ref()) else {
            return IoUsageSnapshot::default();
        };
        let elapsed = current
            .sampled_at
            .duration_since(previous.sampled_at)
            .as_secs_f64();
        let Some((read, write)) = counter_rates(&previous.processes, &current.processes, elapsed)
        else {
            return IoUsageSnapshot::default();
        };
        IoUsageSnapshot {
            bytes_per_second: Some(read + write),
            read_bytes_per_second: Some(read),
            write_bytes_per_second: Some(write),
        }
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
        IoUsageSnapshot {
            read_bytes_per_second: read,
            write_bytes_per_second: write,
            bytes_per_second: read.zip(write).map(|(read, write)| read + write),
        }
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

impl NetworkUsageMonitor {
    pub fn sample(&mut self) -> NetworkUsageSnapshot {
        self.update(read_system_network_counters())
    }

    fn update(&mut self, current: Option<NetworkCounterSample>) -> NetworkUsageSnapshot {
        let previous = std::mem::replace(&mut self.previous, current);
        let (Some(previous), Some(current)) = (previous, self.previous.as_ref()) else {
            return NetworkUsageSnapshot::default();
        };
        let elapsed = current
            .sampled_at
            .duration_since(previous.sampled_at)
            .as_secs_f64();
        let Some((download, upload)) =
            counter_rates(&previous.interfaces, &current.interfaces, elapsed)
        else {
            return NetworkUsageSnapshot::default();
        };
        NetworkUsageSnapshot {
            bytes_per_second: Some(download + upload),
            download_bytes_per_second: Some(download),
            upload_bytes_per_second: Some(upload),
        }
    }
}

fn counter_rates<K: Ord>(
    previous: &BTreeMap<K, (u64, u64)>,
    current: &BTreeMap<K, (u64, u64)>,
    elapsed: f64,
) -> Option<(f64, f64)> {
    if elapsed <= 0.0 {
        return None;
    }
    let mut totals = None;
    for (identity, &(first, second)) in current {
        let Some(&(old_first, old_second)) = previous.get(identity) else {
            continue;
        };
        let (Some(first), Some(second)) =
            (first.checked_sub(old_first), second.checked_sub(old_second))
        else {
            continue;
        };
        let (total_first, total_second) = totals.get_or_insert((0u64, 0u64));
        *total_first = total_first.saturating_add(first);
        *total_second = total_second.saturating_add(second);
    }
    totals.map(|(first, second)| (first as f64 / elapsed, second as f64 / elapsed))
}

fn read_system_io_counters(
    handles: &mut BTreeMap<u32, IoProcess>,
    process_ids: Vec<u32>,
) -> Option<IoCounterSample> {
    let mut previous_handles = std::mem::take(handles);
    let mut processes = BTreeMap::new();
    for process_id in process_ids {
        let Some(process) = previous_handles
            .remove(&process_id)
            .or_else(|| IoProcess::open(process_id))
        else {
            continue;
        };
        let Some(counters) = process.counters() else {
            continue;
        };
        processes.insert(
            (process_id, process.creation_time),
            (counters.ReadTransferCount, counters.WriteTransferCount),
        );
        // Keeping the handle open pins this PID to the sampled process generation.
        handles.insert(process_id, process);
    }
    (!processes.is_empty()).then_some(IoCounterSample {
        processes,
        sampled_at: Instant::now(),
    })
}

impl IoProcess {
    fn open(process_id: u32) -> Option<Self> {
        if process_id == 0 {
            return None;
        }
        // SAFETY: process_id came from the system snapshot and the handle is not inheritable.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if handle.is_null() {
            return None;
        }
        let handle = WinHandle::new(handle);
        let creation_time = handle.process_creation_time()?;
        Some(Self {
            handle,
            creation_time,
        })
    }

    fn counters(&self) -> Option<IO_COUNTERS> {
        let mut counters = IO_COUNTERS::default();
        // SAFETY: the owned handle is still open and counters is writable for the call.
        let ok = unsafe { GetProcessIoCounters(self.handle.raw(), &mut counters) };
        (ok != 0).then_some(counters)
    }
}

fn read_system_network_counters() -> Option<NetworkCounterSample> {
    let mut table = std::ptr::null_mut::<MIB_IF_TABLE2>();
    // SAFETY: table is a writable out-pointer that is either left null or populated with a
    // Windows-owned allocation released below with FreeMibTable.
    let result = unsafe { GetIfTable2(&mut table) };
    if result != 0 || table.is_null() {
        return None;
    }

    let counters = network_counters_from_table(table);
    // SAFETY: table was allocated successfully by GetIfTable2 and is released exactly once.
    unsafe {
        FreeMibTable(table.cast());
    }
    counters
}

fn network_counters_from_table(table: *const MIB_IF_TABLE2) -> Option<NetworkCounterSample> {
    // SAFETY: The only caller passes a non-null GetIfTable2 allocation that remains live until
    // this function returns.
    let table = unsafe { &*table };
    // SAFETY: GetIfTable2 allocated NumEntries contiguous table rows.
    let rows =
        unsafe { std::slice::from_raw_parts(table.Table.as_ptr(), table.NumEntries as usize) };
    let mut interfaces = BTreeMap::new();

    for row in rows {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let first = read_system_io_counters(&mut monitor.handles, vec![pid]).unwrap();
        let tracked = &monitor.handles[&pid];
        let creation_time = tracked.creation_time;
        let handle = tracked.handle.raw();
        assert!(first.processes.contains_key(&(pid, creation_time)));

        let second = read_system_io_counters(&mut monitor.handles, vec![pid]).unwrap();
        assert!(second.processes.contains_key(&(pid, creation_time)));
        assert_eq!(monitor.handles[&pid].handle.raw(), handle);

        assert!(read_system_io_counters(&mut monitor.handles, Vec::new()).is_none());
        assert!(monitor.handles.is_empty());
    }

    #[test]
    fn io_rates_ignore_process_churn_and_reset_after_sampling_failure() {
        let now = Instant::now();
        type ProcessCounters = ((u32, u64), (u64, u64));
        let sample = |seconds, processes: &[ProcessCounters]| {
            Some(IoCounterSample {
                processes: processes.iter().copied().collect(),
                sampled_at: now + std::time::Duration::from_secs(seconds),
            })
        };
        let mut monitor = IoUsageMonitor::default();
        assert_eq!(
            monitor.update(sample(0, &[((1, 10), (100, 200)), ((2, 20), (9000, 9000))])),
            IoUsageSnapshot::default()
        );
        // Process 2 exited; its reused PID and a newly accessible process must establish baselines.
        let rates = monitor.update(sample(
            2,
            &[
                ((1, 10), (300, 600)),
                ((2, 30), (50000, 50000)),
                ((3, 40), (80000, 80000)),
            ],
        ));
        assert_eq!(rates.read_bytes_per_second, Some(100.0));
        assert_eq!(rates.write_bytes_per_second, Some(200.0));
        assert_eq!(rates.bytes_per_second, Some(300.0));
        assert_eq!(monitor.update(None), IoUsageSnapshot::default());
        assert_eq!(
            monitor.update(sample(4, &[((1, 10), (900, 900))])),
            IoUsageSnapshot::default()
        );
        assert_eq!(
            monitor.update(sample(5, &[((1, 10), (1, 1))])),
            IoUsageSnapshot::default()
        );
        assert_eq!(
            monitor
                .update(sample(6, &[((1, 10), (1, 1))]))
                .bytes_per_second,
            Some(0.0)
        );
    }
    #[test]
    fn network_rates_ignore_adapter_churn_and_reset_baselines() {
        let now = Instant::now();
        let sample = |seconds, interfaces: &[(u64, (u64, u64))]| {
            Some(NetworkCounterSample {
                interfaces: interfaces.iter().copied().collect(),
                sampled_at: now + std::time::Duration::from_secs(seconds),
            })
        };
        let mut monitor = NetworkUsageMonitor::default();
        assert_eq!(
            monitor.update(sample(0, &[(1, (100, 200))])),
            NetworkUsageSnapshot::default()
        );
        // Adapter 2 brings historical bytes; only adapter 1 has a comparable baseline.
        let rates = monitor.update(sample(2, &[(1, (300, 600)), (2, (90000, 90000))]));
        assert_eq!(rates.download_bytes_per_second, Some(100.0));
        assert_eq!(rates.upload_bytes_per_second, Some(200.0));
        // Its disappearance cannot erase adapter 1's traffic over a different interval.
        assert_eq!(
            monitor
                .update(sample(5, &[(1, (600, 1200))]))
                .bytes_per_second,
            Some(300.0)
        );
        assert_eq!(
            monitor
                .update(sample(6, &[(1, (700, 1400)), (2, (95000, 95000))]))
                .bytes_per_second,
            Some(300.0)
        );
        // Resetting either counter invalidates only that adapter's interval.
        assert_eq!(
            monitor
                .update(sample(7, &[(1, (800, 1600)), (2, (1, 96000))]))
                .bytes_per_second,
            Some(300.0)
        );
        assert_eq!(
            monitor
                .update(sample(8, &[(1, (900, 1800)), (2, (101, 96200))]))
                .bytes_per_second,
            Some(600.0)
        );
        assert_eq!(
            monitor.update(sample(9, &[])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor.update(sample(10, &[(1, (5000, 5000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(monitor.update(None), NetworkUsageSnapshot::default());
        assert_eq!(
            monitor.update(sample(12, &[(1, (6000, 6000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor.update(sample(12, &[(1, (6000, 6000))])),
            NetworkUsageSnapshot::default()
        );
        assert_eq!(
            monitor
                .update(sample(13, &[(1, (6000, 6000))]))
                .bytes_per_second,
            Some(0.0)
        );
    }
}
