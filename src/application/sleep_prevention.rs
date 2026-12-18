//! Limit the editor to submitting a temporary Sleep Prevention request.
use std::{
    sync::mpsc::{self, Receiver},
    time::{Instant, SystemTime},
};

use crate::{
    platform::windows::local_clock::local_time,
    process_values::sleep_prevention::{
        TemporarySleepPrevention, TemporarySleepPreventionDuration,
    },
    runtime::automation::{RuntimeCommandError, RuntimeHandle},
};

pub(crate) struct TemporaryRequests<'a>(&'a RuntimeHandle);

impl<'a> TemporaryRequests<'a> {
    pub(crate) fn new(runtime: &'a RuntimeHandle) -> Self {
        Self(runtime)
    }

    pub(crate) fn submit(
        &self,
        kind: TemporarySleepPrevention,
        duration: Option<TemporarySleepPreventionDuration>,
    ) -> Result<Receiver<Result<(), RuntimeCommandError>>, String> {
        let (sender, receiver) = mpsc::sync_channel(1);
        self.0
            .request_temporary_sleep_prevention(kind, duration, sender)
            .map_err(|error| error.to_string())?;
        Ok(receiver)
    }
}

/// Only display uses wall time. Expiry stays on the monotonic clock.
pub(crate) fn local_end_time(until: Instant) -> Option<String> {
    let end = SystemTime::now() + until.saturating_duration_since(Instant::now());
    let local = local_time(jiff::Timestamp::try_from(end).ok()?).ok()?;
    Some(local.strftime("%H:%M").to_string())
}

#[cfg(test)]
#[test]
#[ignore = "briefly holds real Windows system and display power requests"]
fn native_temporary_sleep_prevention_accepts_and_releases_both_requests() {
    use crate::{
        application::settings::RuntimeSettingsSnapshot,
        config::{Settings, SettingsRevision},
    };
    use std::time::Duration;
    use TemporarySleepPrevention::{KeepAwake, KeepDisplayOn};

    let mut settings = Settings::default();
    settings.general.enabled = false;
    let runtime = RuntimeHandle::start(&RuntimeSettingsSnapshot {
        value: settings.into(),
        persisted_revision: SettingsRevision::initial(),
        runtime_revision: SettingsRevision::initial(),
    });
    let requests = TemporaryRequests::new(&runtime);
    let request = |kind, duration| {
        requests
            .submit(kind, duration)
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    };
    let status = || runtime.status_snapshot_since(0).unwrap().feature_status;

    request(
        KeepAwake,
        TemporarySleepPreventionDuration::from_minutes(17),
    );
    let awake = &status().sleep_prevention;
    assert!(awake.system_requested && !awake.display_requested);
    assert!(awake.temporary.until(KeepAwake).is_some());
    request(
        KeepDisplayOn,
        TemporarySleepPreventionDuration::from_minutes(37),
    );
    let both = &status().sleep_prevention;
    assert!(both.system_requested && both.display_requested);
    assert!(both.temporary.until(KeepAwake).is_some());
    assert!(both.temporary.until(KeepDisplayOn).is_some());
    request(KeepAwake, None);
    let display = &status().sleep_prevention;
    assert!(display.system_requested && display.display_requested);
    assert!(display.temporary.until(KeepAwake).is_none());
    assert!(display.temporary.until(KeepDisplayOn).is_some());
    request(KeepDisplayOn, None);
    let stopped = &status().sleep_prevention;
    assert!(!stopped.system_requested && !stopped.display_requested);
    assert!(!stopped.temporary.any_active());
    assert_eq!(stopped.last_error, None);
    runtime.shutdown().unwrap();
}
