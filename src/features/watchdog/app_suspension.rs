//! App Suspension policy. The caller supplies verified observations and one pass timestamp.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::{
    config::{AppSuspensionSettings, ProcessGuardSettings},
    process_values::app_suspension::AppSuspensionStatus,
    rules::ExecutionFailureTracker,
};
use wake::WakePolicy;

pub(crate) mod targets;
pub(crate) mod wake;
pub(crate) use targets::has_enabled_rules;

pub(crate) const NETWORK_DETECTION_FAILURE_KEY: &str = "network-detection";
pub(crate) const AUDIO_DETECTION_FAILURE_KEY: &str = "audio-detection";

pub(crate) struct Inactive {
    pub(crate) status: AppSuspensionStatus,
    pub(crate) reason: &'static str,
    pub(crate) enabled: bool,
    pub(crate) clear_failures: bool,
}

/// Disable and empty-rule transitions reset failures. A capability failure
/// remains sticky while the configured rules stay active.
pub(crate) fn inactive(
    automation_enabled: bool,
    settings: &AppSuspensionSettings,
    guard: &ProcessGuardSettings,
    unsupported: bool,
) -> Option<Inactive> {
    use AppSuspensionStatus::*;
    let (status, reason) = if !automation_enabled {
        (AutomationDisabled, "automation disabled")
    } else if !settings.enabled {
        (Disabled, "App Suspension disabled")
    } else if !has_enabled_rules(settings, guard) {
        (NoRulesConfigured, "no App Suspension rules are enabled")
    } else if unsupported {
        (Unsupported, "Job Object freeze unsupported")
    } else {
        return None;
    };
    Some(Inactive {
        enabled: automation_enabled && settings.enabled,
        clear_failures: status != Unsupported,
        status,
        reason,
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NetworkWakeWindow {
    pub(crate) wake_until: Instant,
    max_until: Instant,
    suppress_until: Instant,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AudioWakeWindow {
    pub(crate) wake_until: Instant,
}

pub(crate) struct TrackedApp {
    pub(crate) background_since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemporaryThawReason {
    Fallback,
    NetworkWake,
    AudioWake,
    UserIntent,
}

#[derive(Clone, Copy)]
pub(crate) enum WakeActivity {
    Network,
    Audio,
}

pub(crate) fn user_intent_deadline(now: Instant) -> Instant {
    now + Duration::from_secs(10)
}

fn bounded_suspension_duration(seconds: u64) -> Duration {
    Duration::from_secs(seconds.min(AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TemporaryThawState {
    None,
    Active,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuspensionLifecycleState {
    IntentActive,
    BackgroundGrace,
    ReadyToSuspend,
    ManualFreeze,
}

impl SuspensionLifecycleState {
    pub(crate) fn should_suspend(self) -> bool {
        matches!(self, Self::ReadyToSuspend | Self::ManualFreeze)
    }

    pub(crate) fn waits_for_wake_detection(
        self,
        policy: &WakePolicy,
        detector_failures: &ExecutionFailureTracker,
    ) -> bool {
        self == Self::ReadyToSuspend
            && ((detector_failures.has_key_failure(NETWORK_DETECTION_FAILURE_KEY)
                && policy.network_thresholds.is_some())
                || (detector_failures.has_key_failure(AUDIO_DETECTION_FAILURE_KEY)
                    && policy.audio_enabled))
    }

    pub(crate) fn is_manual_freeze(self) -> bool {
        matches!(self, Self::ManualFreeze)
    }
}

pub(crate) struct ThawSchedule {
    interval: Duration,
    pub(crate) duration: Duration,
}

impl ThawSchedule {
    pub(crate) fn due(&self, now: Instant, suspended_since: Instant) -> bool {
        now.duration_since(suspended_since) >= self.interval
    }
}

pub(crate) fn scheduled_thaw(settings: &AppSuspensionSettings) -> Option<ThawSchedule> {
    (settings.temporary_thaw_enabled
        && settings.temporary_thaw_interval_seconds > 0
        && settings.temporary_thaw_duration_seconds > 0)
        .then(|| ThawSchedule {
            interval: Duration::from_secs(settings.temporary_thaw_interval_seconds),
            duration: bounded_suspension_duration(settings.temporary_thaw_duration_seconds),
        })
}

/// Activity can extend an existing hold, but a shorter or equal deadline
/// must not replace the original wake reason.
pub(crate) fn longer_hold(
    previous: (Instant, TemporaryThawReason),
    requested: (Instant, TemporaryThawReason),
) -> (Instant, TemporaryThawReason) {
    if requested.0 > previous.0 {
        requested
    } else {
        previous
    }
}

pub(crate) fn active_wake_until(now: Instant, until: Instant) -> Option<Instant> {
    (now < until).then_some(until)
}

impl AudioWakeWindow {
    pub(crate) fn start(now: Instant, duration: Duration) -> Self {
        Self {
            wake_until: now + duration,
        }
    }

    pub(crate) fn retain(self, now: Instant) -> bool {
        now < self.wake_until
    }
}

impl NetworkWakeWindow {
    pub(crate) fn start(now: Instant, duration: Duration) -> Self {
        Self {
            wake_until: now + duration,
            max_until: now + duration.saturating_mul(2),
            suppress_until: now + duration.saturating_mul(3),
        }
    }

    pub(crate) fn extend(&mut self, now: Instant, duration: Duration) {
        if now < self.max_until {
            self.wake_until = self.wake_until.max((now + duration).min(self.max_until));
        }
    }

    pub(crate) fn retain(self, now: Instant) -> bool {
        now < self.suppress_until
    }
}

impl TemporaryThawState {
    pub(crate) fn at(now: Instant, until: Instant) -> Self {
        if now < until {
            Self::Active
        } else {
            Self::Expired
        }
    }
}

/// A manual request skips grace. A current thaw defers it, while an expired
/// one qualifies immediately, even when the next freeze must await a detector.
pub(crate) fn advance_grace(
    tracked: &mut BTreeMap<String, TrackedApp>,
    app_key: String,
    manual: bool,
    thaw: TemporaryThawState,
    now: Instant,
    delay: Duration,
) -> SuspensionLifecycleState {
    use SuspensionLifecycleState::*;
    if manual {
        tracked.remove(&app_key);
        return ManualFreeze;
    }
    match thaw {
        TemporaryThawState::Active => IntentActive,
        TemporaryThawState::Expired => {
            tracked.insert(
                app_key,
                TrackedApp {
                    background_since: now.checked_sub(delay).unwrap_or(now),
                },
            );
            ReadyToSuspend
        }
        TemporaryThawState::None => {
            let app = tracked.entry(app_key).or_insert(TrackedApp {
                background_since: now,
            });
            if now.duration_since(app.background_since) < delay {
                BackgroundGrace
            } else {
                ReadyToSuspend
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_keep_the_longest_deadline_and_preserve_the_first_reason_on_ties() {
        let now = Instant::now();
        let until = now + Duration::from_secs(5);
        let first = (until, TemporaryThawReason::UserIntent);
        for earlier in [now, until] {
            assert_eq!(
                longer_hold(first, (earlier, TemporaryThawReason::NetworkWake)),
                first
            );
        }
        let later = (
            until + Duration::from_secs(1),
            TemporaryThawReason::AudioWake,
        );
        assert_eq!(longer_hold(first, later), later);
        assert_eq!(active_wake_until(until, until), None);
        assert_eq!(active_wake_until(until, later.0), Some(later.0));
    }

    #[test]
    fn scheduled_thaw_is_inclusive_and_never_bypasses_disable() {
        let start = Instant::now();
        let mut settings = AppSuspensionSettings {
            temporary_thaw_enabled: true,
            temporary_thaw_interval_seconds: 60,
            temporary_thaw_duration_seconds: 5,
            ..Default::default()
        };
        let schedule = scheduled_thaw(&settings).unwrap();
        let deadline = start + Duration::from_secs(60);
        assert!(!schedule.due(deadline - Duration::from_nanos(1), start));
        assert!(schedule.due(deadline, start));
        assert_eq!(schedule.duration, Duration::from_secs(5));
        settings.temporary_thaw_enabled = false;
        assert!(scheduled_thaw(&settings).is_none());
    }
}
