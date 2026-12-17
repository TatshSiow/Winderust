use super::bounded_suspension_duration;
use crate::{
    config::{AppSuspensionRule, AppSuspensionSettings},
    runtime::observations::tcp_activity::{
        payload_deltas, NetworkActivityCounters, NetworkConnectionSnapshot,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

pub(crate) type NetworkActivityThresholdsByProcess = BTreeMap<String, NetworkActivityThresholds>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NetworkActivityThresholds {
    pub(crate) bytes_in: u64,
    pub(crate) bytes_out: u64,
}

#[derive(Default)]
pub(crate) struct WakePolicy {
    pub(crate) network_thresholds: Option<NetworkActivityThresholds>,
    pub(crate) audio_enabled: bool,
}

impl WakePolicy {
    pub(crate) fn from_rule(settings: &AppSuspensionSettings, rule: &AppSuspensionRule) -> Self {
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

impl NetworkActivityThresholds {
    fn triggered_by(self, delta: NetworkActivityCounters) -> bool {
        if self.bytes_in == 0 && self.bytes_out == 0 {
            return delta.bytes_in > 0 || delta.bytes_out > 0;
        }
        (self.bytes_in > 0 && delta.bytes_in >= self.bytes_in)
            || (self.bytes_out > 0 && delta.bytes_out >= self.bytes_out)
    }
}

pub(crate) fn network_wake_duration(settings: &AppSuspensionSettings) -> Option<Duration> {
    (settings.network_wake_enabled && settings.network_wake_duration_seconds > 0)
        .then(|| bounded_suspension_duration(settings.network_wake_duration_seconds))
}

pub(crate) fn audio_wake_duration(settings: &AppSuspensionSettings) -> Option<Duration> {
    (settings.audio_wake_enabled && settings.audio_wake_duration_seconds > 0)
        .then(|| bounded_suspension_duration(settings.audio_wake_duration_seconds))
}

pub(crate) fn network_process_names_with_activity(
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
                    payload_deltas(previous_connections, connections)
                        .any(|delta| thresholds.triggered_by(delta))
                })
        })
        .map(|(process_name, _connections)| process_name.clone())
        .collect()
}

#[cfg(test)]
mod tests;
