use super::*;
pub(super) use crate::runtime::observations::tcp_activity::NetworkConnectionSnapshot;
use crate::{
    audio_activity::active_audio_process_ids,
    features::watchdog::app_suspension::wake::{
        network_process_names_with_activity, NetworkActivityThresholdsByProcess,
    },
    platform::windows::{tcp_activity::visit_target_connections, tcp_statistics},
    runtime::observations::tcp_activity::NetworkConnections,
};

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
            .retain(|path, _window| matching_process_path(manual_freeze_processes, path).is_none());
        self.audio_wake_windows
            .retain(|path, _window| matching_process_path(manual_freeze_processes, path).is_none());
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
    let mut connections_by_pid: BTreeMap<u32, NetworkConnections> = BTreeMap::new();
    visit_target_connections(&target_ids, |process_id, key, connection| {
        tcp_statistics::enable_collection(connection);
        let counters = connection.counters();
        connections_by_pid
            .entry(process_id)
            .or_default()
            .insert(key, counters);
    })?;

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

#[cfg(test)]
mod tests;
