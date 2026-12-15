use super::*;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
};

const MAX_TCP_TABLE_BYTES: u32 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NetworkActivityCounters {
    pub(super) bytes_in: u64,
    pub(super) bytes_out: u64,
}

impl NetworkActivityCounters {
    pub(super) fn exceeds_threshold_since(
        self,
        previous: Self,
        thresholds: NetworkActivityThresholds,
    ) -> bool {
        let bytes_in = self.bytes_in.saturating_sub(previous.bytes_in);
        let bytes_out = self.bytes_out.saturating_sub(previous.bytes_out);
        if thresholds.bytes_in == 0 && thresholds.bytes_out == 0 {
            return bytes_in > 0 || bytes_out > 0;
        }
        (thresholds.bytes_in > 0 && bytes_in >= thresholds.bytes_in)
            || (thresholds.bytes_out > 0 && bytes_out >= thresholds.bytes_out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NetworkActivityThresholds {
    pub(super) bytes_in: u64,
    pub(super) bytes_out: u64,
}

#[derive(Default)]
pub(super) struct WakePolicy {
    pub(super) network_thresholds: Option<NetworkActivityThresholds>,
    pub(super) audio_enabled: bool,
}

impl WakePolicy {
    pub(super) fn from_rule(settings: &AppSuspensionSettings, rule: &AppSuspensionRule) -> Self {
        Self {
            network_thresholds: (settings.network_wake_enabled && rule.network_wake_enabled)
                .then_some(NetworkActivityThresholds {
                    bytes_in: rule.network_download_threshold_bytes,
                    bytes_out: rule.network_upload_threshold_bytes,
                }),
            audio_enabled: settings.audio_wake_enabled && rule.audio_wake_enabled,
        }
    }
}

#[derive(Default)]
struct WakeTargetPaths {
    network_thresholds: NetworkActivityThresholdsByProcess,
    audio_paths: BTreeSet<String>,
}

impl WakeTargetPaths {
    fn for_targets(targets: &BTreeMap<u32, TargetProcess>) -> Self {
        let mut paths = Self::default();
        for process in targets.values() {
            if let Some(thresholds) = process.wake.network_thresholds {
                paths.network_thresholds.insert(process.key(), thresholds);
            }
            if process.wake.audio_enabled {
                paths.audio_paths.insert(process.key());
            }
        }
        paths
    }
}

#[derive(Default)]
pub(super) struct WakeSample {
    // A failed read retains the last usable baseline. Skipping a read clears the baseline.
    pub(super) network_snapshot: Option<NetworkConnectionSnapshot>,
    pub(super) failed_actions: usize,
    pub(super) last_error: Option<String>,
}

type WakeReader<T> = fn(&BTreeMap<u32, TargetProcess>) -> Result<T, String>;

struct WakeReaders {
    network: WakeReader<NetworkConnectionSnapshot>,
    audio: WakeReader<BTreeSet<String>>,
}

impl AppSuspensionManager {
    pub(super) fn sample_wake_activity(
        &mut self,
        settings: &AppSuspensionSettings,
        target_processes: &BTreeMap<u32, TargetProcess>,
        manual_freeze_processes: &[String],
        now: Instant,
        action_log: &mut ActionLog,
    ) -> WakeSample {
        self.sample_wake_activity_with(
            settings,
            target_processes,
            manual_freeze_processes,
            now,
            action_log,
            WakeReaders {
                network: network_connection_snapshot,
                audio: audio_process_names_with_activity,
            },
        )
    }

    fn sample_wake_activity_with(
        &mut self,
        settings: &AppSuspensionSettings,
        target_processes: &BTreeMap<u32, TargetProcess>,
        manual_freeze_processes: &[String],
        now: Instant,
        action_log: &mut ActionLog,
        readers: WakeReaders,
    ) -> WakeSample {
        let paths = WakeTargetPaths::for_targets(target_processes);
        self.network_wake_windows
            .retain(|path, _window| !contains_process(manual_freeze_processes, path));
        self.audio_wake_windows
            .retain(|path, _window| !contains_process(manual_freeze_processes, path));
        if settings.network_wake_enabled {
            self.prune_network_wake_windows(
                |path| paths.network_thresholds.contains_key(path),
                now,
            );
        } else {
            self.network_wake_windows.clear();
        }
        if settings.audio_wake_enabled {
            self.prune_audio_wake_windows(&paths.audio_paths, now);
        } else {
            self.audio_wake_windows.clear();
        }

        let mut sample = WakeSample::default();
        if settings.network_wake_enabled
            && !paths.network_thresholds.is_empty()
            && !self.is_action_suppressed(
                NETWORK_DETECTION_FAILURE_KEY,
                "network activity detection",
                action_log,
            )
        {
            match (readers.network)(target_processes) {
                Ok(snapshot) => {
                    self.action_failure_suppression
                        .clear_key_failure(NETWORK_DETECTION_FAILURE_KEY);
                    let wake_paths = network_process_names_with_activity(
                        &self.network_snapshot,
                        &snapshot,
                        &paths.network_thresholds,
                    );
                    self.extend_network_wake_windows(settings, &wake_paths, now);
                    sample.network_snapshot = Some(snapshot);
                }
                Err(error) => {
                    self.record_detector_failure(
                        NETWORK_DETECTION_FAILURE_KEY,
                        error,
                        &mut sample,
                        action_log,
                    );
                }
            }
        } else {
            sample.network_snapshot = Some(BTreeMap::new());
        }
        if settings.audio_wake_enabled
            && !self.is_action_suppressed(
                AUDIO_DETECTION_FAILURE_KEY,
                "audio activity detection",
                action_log,
            )
        {
            let audio_activity = if paths.audio_paths.is_empty() {
                Ok(BTreeSet::new())
            } else {
                (readers.audio)(target_processes)
            };
            match audio_activity {
                Ok(wake_paths) => {
                    self.action_failure_suppression
                        .clear_key_failure(AUDIO_DETECTION_FAILURE_KEY);
                    self.extend_audio_wake_windows(settings, &wake_paths, now);
                }
                Err(error) => {
                    self.record_detector_failure(
                        AUDIO_DETECTION_FAILURE_KEY,
                        error,
                        &mut sample,
                        action_log,
                    );
                }
            }
        }
        sample
    }

    fn record_detector_failure(
        &mut self,
        key: &str,
        error: String,
        sample: &mut WakeSample,
        action_log: &mut ActionLog,
    ) {
        sample.failed_actions += 1;
        self.action_failure_suppression.record_key_failure(key);
        action_log.record(
            ActionLogFeature::AppSuspension,
            None,
            "",
            ActionLogResult::Failed,
            &error,
        );
        sample.last_error.get_or_insert(error);
    }
}

pub(super) fn network_wake_duration(settings: &AppSuspensionSettings) -> Option<Duration> {
    (settings.network_wake_enabled && settings.network_wake_duration_seconds > 0)
        .then(|| bounded_suspension_duration(settings.network_wake_duration_seconds))
}

pub(super) fn audio_wake_duration(settings: &AppSuspensionSettings) -> Option<Duration> {
    (settings.audio_wake_enabled && settings.audio_wake_duration_seconds > 0)
        .then(|| bounded_suspension_duration(settings.audio_wake_duration_seconds))
}

fn audio_process_names_with_activity(
    target_processes: &BTreeMap<u32, TargetProcess>,
) -> Result<BTreeSet<String>, String> {
    let active_process_ids = active_audio_process_ids()?;
    Ok(target_processes
        .iter()
        .filter(|(process_id, process)| {
            process.wake.audio_enabled && active_process_ids.contains(process_id)
        })
        .map(|(_process_id, process)| process.key())
        .collect())
}

fn network_connection_snapshot(
    target_processes: &BTreeMap<u32, TargetProcess>,
) -> Result<NetworkConnectionSnapshot, String> {
    let target_ids = network_target_ids(target_processes);
    let mut connections_by_pid: NetworkConnectionsByProcess = BTreeMap::new();

    add_tcp_connections(&mut connections_by_pid, &target_ids, AF_INET as u32)?;
    add_tcp_connections(&mut connections_by_pid, &target_ids, AF_INET6 as u32)?;

    let mut snapshot = target_processes
        .values()
        .filter(|process| process.wake.network_thresholds.is_some())
        .map(|process| (process.key(), BTreeMap::new()))
        .collect::<NetworkConnectionSnapshot>();
    for (process_id, connections) in connections_by_pid {
        let Some(process) = target_processes.get(&process_id) else {
            continue;
        };

        snapshot
            .entry(process.key())
            .or_insert_with(BTreeMap::new)
            .extend(connections);
    }

    Ok(snapshot)
}

fn network_target_ids(targets: &BTreeMap<u32, TargetProcess>) -> BTreeSet<u32> {
    targets
        .iter()
        .filter_map(|(&id, process)| process.wake.network_thresholds.is_some().then_some(id))
        .collect()
}

pub(super) fn network_process_names_with_activity(
    previous: &NetworkConnectionSnapshot,
    current: &NetworkConnectionSnapshot,
    thresholds_by_process: &NetworkActivityThresholdsByProcess,
) -> BTreeSet<String> {
    current
        .iter()
        .filter(|(process_name, connections)| {
            let Some(thresholds) = thresholds_by_process.get(*process_name) else {
                return false;
            };
            previous
                .get(*process_name)
                .is_some_and(|previous_connections| {
                    connections.iter().any(|(connection, activity)| {
                        match previous_connections.get(connection) {
                            Some(Some(previous_activity)) => activity.is_some_and(|activity| {
                                activity.exceeds_threshold_since(*previous_activity, *thresholds)
                            }),
                            Some(None) => false,
                            None => false,
                        }
                    })
                })
        })
        .map(|(process_name, _connections)| process_name.clone())
        .collect()
}

fn add_tcp_connections(
    connections_by_pid: &mut NetworkConnectionsByProcess,
    target_ids: &BTreeSet<u32>,
    address_family: u32,
) -> Result<(), String> {
    let buffer = query_ip_helper_table(|table, size| {
        // SAFETY: query_ip_helper_table passes either a null sizing buffer or aligned writable
        // storage of the byte count in size; address_family and table class are documented.
        unsafe {
            GetExtendedTcpTable(
                table,
                size,
                0,
                address_family,
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        }
    })?;

    if address_family == AF_INET as u32 {
        for row in table_rows::<MIB_TCPROW_OWNER_PID>(buffer.as_bytes())? {
            if target_ids.contains(&row.dwOwningPid) {
                let Some(connection) = tcp4_connection_key(&row) else {
                    continue;
                };
                let activity = tcp4_connection_activity(&row);

                connections_by_pid
                    .entry(row.dwOwningPid)
                    .or_default()
                    .insert(connection, activity);
            }
        }
    } else {
        for row in table_rows::<MIB_TCP6ROW_OWNER_PID>(buffer.as_bytes())? {
            if target_ids.contains(&row.dwOwningPid) {
                let Some(connection) = tcp6_connection_key(&row) else {
                    continue;
                };
                let activity = tcp6_connection_activity(&row);

                connections_by_pid
                    .entry(row.dwOwningPid)
                    .or_default()
                    .insert(connection, activity);
            }
        }
    }

    Ok(())
}

pub(super) fn tcp4_connection_key(row: &MIB_TCPROW_OWNER_PID) -> Option<String> {
    is_monitored_tcp_state(row.dwState).then(|| {
        format!(
            "tcp4:{}:{}:{}:{}",
            row.dwLocalAddr, row.dwLocalPort, row.dwRemoteAddr, row.dwRemotePort
        )
    })
}

pub(super) fn tcp6_connection_key(row: &MIB_TCP6ROW_OWNER_PID) -> Option<String> {
    is_monitored_tcp_state(row.dwState).then(|| {
        format!(
            "tcp6:{:?}:{}:{:?}:{}:{}:{}",
            row.ucLocalAddr,
            row.dwLocalScopeId,
            row.ucRemoteAddr,
            row.dwRemoteScopeId,
            row.dwLocalPort,
            row.dwRemotePort
        )
    })
}

pub(super) fn tcp4_connection_activity(
    row: &MIB_TCPROW_OWNER_PID,
) -> Option<NetworkActivityCounters> {
    let tcp_row = MIB_TCPROW_LH {
        Anonymous: MIB_TCPROW_LH_0 {
            dwState: row.dwState,
        },
        dwLocalAddr: row.dwLocalAddr,
        dwLocalPort: row.dwLocalPort,
        dwRemoteAddr: row.dwRemoteAddr,
        dwRemotePort: row.dwRemotePort,
    };
    enable_tcp4_data_stats(&tcp_row);
    tcp4_data_stats(&tcp_row)
}

pub(super) fn tcp6_connection_activity(
    row: &MIB_TCP6ROW_OWNER_PID,
) -> Option<NetworkActivityCounters> {
    let tcp_row = MIB_TCP6ROW {
        State: row.dwState as i32,
        LocalAddr: IN6_ADDR {
            u: IN6_ADDR_0 {
                Byte: row.ucLocalAddr,
            },
        },
        dwLocalScopeId: row.dwLocalScopeId,
        dwLocalPort: row.dwLocalPort,
        RemoteAddr: IN6_ADDR {
            u: IN6_ADDR_0 {
                Byte: row.ucRemoteAddr,
            },
        },
        dwRemoteScopeId: row.dwRemoteScopeId,
        dwRemotePort: row.dwRemotePort,
    };
    enable_tcp6_data_stats(&tcp_row);
    tcp6_data_stats(&tcp_row)
}

pub(super) fn enable_tcp4_data_stats(row: &MIB_TCPROW_LH) {
    let rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 1,
    };
    // SAFETY: row and rw are fully initialized for the synchronous call and the supplied size
    // matches TCP_ESTATS_DATA_RW_v0.
    unsafe {
        SetPerTcpConnectionEStats(
            row,
            TcpConnectionEstatsData,
            ptr::from_ref(&rw).cast(),
            0,
            mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
            0,
        );
    }
}

pub(super) fn enable_tcp6_data_stats(row: &MIB_TCP6ROW) {
    let rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 1,
    };
    // SAFETY: row and rw are fully initialized for the synchronous call and the supplied size
    // matches TCP_ESTATS_DATA_RW_v0.
    unsafe {
        SetPerTcp6ConnectionEStats(
            row,
            TcpConnectionEstatsData,
            ptr::from_ref(&rw).cast(),
            0,
            mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
            0,
        );
    }
}

fn read_tcp_data_stats(
    read: impl FnOnce(&mut TCP_ESTATS_DATA_RW_v0, &mut TCP_ESTATS_DATA_ROD_v0) -> u32,
) -> Option<NetworkActivityCounters> {
    let mut rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 0,
    };
    let mut rod = TCP_ESTATS_DATA_ROD_v0::default();
    // Windows can report success with undefined counters when collection is disabled.
    if read(&mut rw, &mut rod) != NO_ERROR || rw.EnableCollection == 0 {
        return None;
    }
    Some(NetworkActivityCounters {
        bytes_in: rod.DataBytesIn,
        bytes_out: rod.DataBytesOut,
    })
}

fn tcp4_data_stats(row: &MIB_TCPROW_LH) -> Option<NetworkActivityCounters> {
    read_tcp_data_stats(|rw, rod| {
        // SAFETY: row is initialized, the writable buffers match the version-zero data
        // structures and supplied sizes, and the unused static-data buffer is null.
        unsafe {
            GetPerTcpConnectionEStats(
                row,
                TcpConnectionEstatsData,
                ptr::from_mut(rw).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
                null_mut(),
                0,
                0,
                ptr::from_mut(rod).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32,
            )
        }
    })
}

fn tcp6_data_stats(row: &MIB_TCP6ROW) -> Option<NetworkActivityCounters> {
    read_tcp_data_stats(|rw, rod| {
        // SAFETY: row is initialized, the writable buffers match the version-zero data
        // structures and supplied sizes, and the unused static-data buffer is null.
        unsafe {
            GetPerTcp6ConnectionEStats(
                row,
                TcpConnectionEstatsData,
                ptr::from_mut(rw).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
                null_mut(),
                0,
                0,
                ptr::from_mut(rod).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32,
            )
        }
    })
}

pub(super) fn is_monitored_tcp_state(state: u32) -> bool {
    matches!(
        state,
        TCP_STATE_SYN_SENT | TCP_STATE_SYN_RECEIVED | TCP_STATE_ESTABLISHED
    )
}

#[derive(Default)]
struct TcpTable {
    words: Vec<u32>,
    bytes: usize,
}

impl TcpTable {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: bytes is at most the number of initialized bytes in words.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.bytes) }
    }
}

fn query_ip_helper_table(
    mut query: impl FnMut(*mut c_void, *mut u32) -> u32,
) -> Result<TcpTable, String> {
    const _: () = {
        assert!(mem::align_of::<u32>() >= mem::align_of::<MIB_TCPTABLE_OWNER_PID>());
        assert!(mem::align_of::<u32>() >= mem::align_of::<MIB_TCP6TABLE_OWNER_PID>());
    };
    let mut size = 0;
    let first_status = query(null_mut(), &mut size);
    if first_status != ERROR_INSUFFICIENT_BUFFER && first_status != NO_ERROR {
        return Err(format!(
            "TCP activity detection failed to size IP Helper table with error {first_status}."
        ));
    }

    let mut table = TcpTable::default();
    if size == 0 {
        return Ok(table);
    }

    for _ in 0..4 {
        if size > MAX_TCP_TABLE_BYTES {
            return Err("IP Helper TCP table exceeded the supported size.".into());
        }
        let capacity = size;
        let words = (capacity as usize).div_ceil(mem::size_of::<u32>());
        table
            .words
            .try_reserve_exact(words - table.words.len())
            .map_err(|error| format!("Could not allocate the IP Helper TCP table: {error}"))?;
        table.words.resize(words, 0);
        let status = query(table.words.as_mut_ptr().cast(), &mut size);
        if status == NO_ERROR {
            if size > capacity {
                return Err("IP Helper returned an invalid TCP table size.".into());
            }
            table.bytes = size as usize;
            return Ok(table);
        }
        if status != ERROR_INSUFFICIENT_BUFFER || size <= capacity {
            return Err(format!(
                "TCP activity detection failed to read IP Helper table with error {status}."
            ));
        }
    }
    Err("The IP Helper TCP table kept growing during capture.".into())
}

/// An IP Helper owner PID table row with its SDK table offset.
///
/// # Safety
/// The row must have a nonzero size and accept every initialized byte pattern.
pub(super) unsafe trait TcpOwnerRow: Copy + 'static {
    const TABLE_OFFSET: usize;
}

// SAFETY: All six fields are u32 and the offset comes from the SDK's IPv4 table layout.
unsafe impl TcpOwnerRow for MIB_TCPROW_OWNER_PID {
    const TABLE_OFFSET: usize = mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
}

// SAFETY: The two addresses are byte arrays, all other fields are u32, and the offset comes
// from the SDK's IPv6 table layout.
unsafe impl TcpOwnerRow for MIB_TCP6ROW_OWNER_PID {
    const TABLE_OFFSET: usize = mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
}

pub(super) fn table_rows<T: TcpOwnerRow>(
    buffer: &[u8],
) -> Result<impl Iterator<Item = T> + '_, &'static str> {
    const INVALID_TABLE: &str = "IP Helper returned an incomplete TCP table.";
    let count = if buffer.is_empty() {
        0
    } else {
        u32::from_ne_bytes(*buffer.first_chunk().ok_or(INVALID_TABLE)?) as usize
    };
    let row_size = mem::size_of::<T>();
    let rows = if count == 0 {
        &[]
    } else {
        let end = count
            .checked_mul(row_size)
            .and_then(|len| T::TABLE_OFFSET.checked_add(len))
            .ok_or(INVALID_TABLE)?;
        buffer.get(T::TABLE_OFFSET..end).ok_or(INVALID_TABLE)?
    };
    Ok(rows.chunks_exact(row_size).map(|row| {
        // SAFETY: each chunk contains one full row. TcpOwnerRow admits all byte patterns.
        unsafe { row.as_ptr().cast::<T>().read_unaligned() }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_sampling_reads_only_enabled_targets_and_keeps_the_first_failure() {
        use std::sync::atomic::{AtomicU8, Ordering};

        static READS: AtomicU8 = AtomicU8::new(0);
        let settings = AppSuspensionSettings {
            network_wake_enabled: true,
            audio_wake_enabled: true,
            ..Default::default()
        };
        let process = |name: &str, path: &str, network: bool, audio| TargetProcess {
            process_name: name.into(),
            executable_path: path.into(),
            creation_time: 1,
            is_service_account: Some(false),
            wake: WakePolicy {
                network_thresholds: network.then_some(NetworkActivityThresholds {
                    bytes_in: 0,
                    bytes_out: 0,
                }),
                audio_enabled: audio,
            },
        };
        let now = Instant::now();
        let baseline = BTreeMap::from([(r"C:\Apps\net.exe".to_owned(), BTreeMap::new())]);
        let mut manager = AppSuspensionManager {
            network_snapshot: baseline.clone(),
            ..Default::default()
        };
        let manual_path = r"C:\Apps\manual.exe";
        let mut log = ActionLog::default();
        let sample = manager.sample_wake_activity_with(
            &settings,
            &BTreeMap::from([
                (1, process("net.exe", r"C:\Apps\net.exe", true, false)),
                (2, process("audio.exe", r"C:\Apps\audio.exe", false, true)),
                (3, process("mixed.exe", r"C:\Apps\mixed.exe", true, true)),
                (4, process("manual.exe", manual_path, false, false)),
            ]),
            &[manual_path.to_owned()],
            now,
            &mut log,
            WakeReaders {
                network: |targets| {
                    assert_eq!(READS.fetch_add(1, Ordering::Relaxed), 0);
                    assert_eq!(network_target_ids(targets), BTreeSet::from([1, 3]));
                    Err("Network read failed".into())
                },
                audio: |targets| {
                    assert_eq!(READS.fetch_add(1, Ordering::Relaxed), 1);
                    assert_eq!(
                        WakeTargetPaths::for_targets(targets).audio_paths,
                        BTreeSet::from([
                            r"C:\Apps\audio.exe".to_owned(),
                            r"C:\Apps\mixed.exe".to_owned()
                        ])
                    );
                    Err("Audio read failed".into())
                },
            },
        );
        assert!(sample.network_snapshot.is_none());
        assert_eq!(manager.network_snapshot, baseline);
        assert_eq!(sample.failed_actions, 2);
        assert_eq!(sample.last_error.as_deref(), Some("Network read failed"));
        let mut entries = log.entries();
        entries.sort_by_key(|entry| entry.sequence);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.reason.as_str())
                .collect::<Vec<_>>(),
            ["Network read failed", "Audio read failed"],
        );
        assert!(manager
            .action_failure_suppression
            .has_key_failure(NETWORK_DETECTION_FAILURE_KEY));
        assert!(manager
            .action_failure_suppression
            .has_key_failure(AUDIO_DETECTION_FAILURE_KEY));

        let empty_sample = manager.sample_wake_activity_with(
            &settings,
            &BTreeMap::new(),
            &[],
            now,
            &mut log,
            WakeReaders {
                network: |_| panic!("no target requires network sampling"),
                audio: |_| panic!("no target requires audio sampling"),
            },
        );
        assert!(empty_sample.network_snapshot.unwrap().is_empty());
        assert_eq!(empty_sample.failed_actions, 0);
        assert!(!manager
            .action_failure_suppression
            .has_key_failure(AUDIO_DETECTION_FAILURE_KEY));
    }
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    #[test]
    fn tcp6_table_uses_the_sdk_offset_and_requires_the_complete_row() {
        let row_start = mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let mut buffer = vec![0; row_start + mem::size_of::<MIB_TCP6ROW_OWNER_PID>()];
        buffer[..4].copy_from_slice(&1_u32.to_ne_bytes());
        let pid_offset = row_start + mem::offset_of!(MIB_TCP6ROW_OWNER_PID, dwOwningPid);
        buffer[pid_offset..][..4].copy_from_slice(&42_u32.to_ne_bytes());
        let mut rows = table_rows::<MIB_TCP6ROW_OWNER_PID>(&buffer).unwrap();
        assert_eq!(rows.next().unwrap().dwOwningPid, 42);
        assert!(rows.next().is_none());
        assert!(table_rows::<MIB_TCP6ROW_OWNER_PID>(&buffer[..buffer.len() - 1]).is_err());
    }

    #[test]
    fn tcp_table_bounds_the_native_size_and_retries_growth() {
        let mut calls = 0;
        let table = query_ip_helper_table(|buffer, size| {
            calls += 1;
            // SAFETY: query_ip_helper_table passes the address of its live size word.
            let size = unsafe { &mut *size };
            match calls {
                1 => {
                    assert!(buffer.is_null());
                    *size = 4;
                    ERROR_INSUFFICIENT_BUFFER
                }
                2 => {
                    assert_eq!(*size, 4);
                    *size = 8;
                    ERROR_INSUFFICIENT_BUFFER
                }
                _ => {
                    assert_eq!(*size, 8);
                    assert!(buffer.cast::<u32>().is_aligned());
                    *size = 4;
                    NO_ERROR
                }
            }
        })
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(table.as_bytes(), &[0; 4]);

        let mut calls = 0;
        let result = query_ip_helper_table(|_, size| {
            calls += 1;
            // SAFETY: the helper supplies a live size word for each call.
            unsafe { *size += 4 };
            ERROR_INSUFFICIENT_BUFFER
        });
        assert!(result.is_err());
        assert_eq!(calls, 5);

        let result = query_ip_helper_table(|buffer, size| {
            // SAFETY: the helper supplies a live size word for each call.
            unsafe { *size += 4 };
            if buffer.is_null() {
                ERROR_INSUFFICIENT_BUFFER
            } else {
                NO_ERROR
            }
        });
        assert!(result.is_err());
    }

    #[test]
    fn tcp_counters_require_a_successful_read_with_collection_enabled() {
        let counters = NetworkActivityCounters {
            bytes_in: 120,
            bytes_out: 56,
        };
        for (status, enabled, expected) in [
            (NO_ERROR, 0, None),
            (ERROR_ACCESS_DENIED, 1, None),
            (NO_ERROR, 1, Some(counters)),
            (NO_ERROR, u8::MAX, Some(counters)),
        ] {
            let actual = read_tcp_data_stats(|rw, rod| {
                rw.EnableCollection = enabled;
                rod.DataBytesIn = counters.bytes_in;
                rod.DataBytesOut = counters.bytes_out;
                status
            });
            assert_eq!(actual, expected);
        }
    }
}
