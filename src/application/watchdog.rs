//! Borrowed Watchdog inputs, status visibility and manual command submission.
use std::sync::mpsc::sync_channel;

use super::{sleep_prevention::TemporaryRequests, CommandReply};
use crate::{
    config::KeepRunningRule,
    features::watchdog::keep_running::{KeepRunningSnapshot, KeepRunningState},
    memory_trim_values::MemoryTrimSnapshot,
    process_values::{
        app_suspension::AppSuspensionSnapshot,
        instance_limits::{InstanceLimitsStatus, PreviewRequest},
        sleep_prevention::SleepPreventionSnapshot,
    },
    runtime::automation::{RuntimeFeatureStatus, RuntimeHandle},
};

pub(crate) struct WatchdogCommands<'a>(&'a RuntimeHandle);

impl<'a> WatchdogCommands<'a> {
    pub(crate) fn new(runtime: &'a RuntimeHandle) -> Self {
        Self(runtime)
    }

    pub(crate) fn temporary_requests(self) -> TemporaryRequests<'a> {
        TemporaryRequests::new(self.0)
    }

    pub(crate) fn view_instance_limits(&self, visible: bool) {
        self.0.view_instance_limits(visible);
    }

    pub(crate) fn preview_instance_limit(
        &self,
        shown: &InstanceLimitsStatus,
        request: PreviewRequest,
    ) -> bool {
        self.0.preview_instance_limit(shown, request)
    }

    pub(crate) fn trim_now(&self) -> Result<CommandReply<MemoryTrimSnapshot>, String> {
        let (sender, receiver) = sync_channel(1);
        self.0
            .request_memory_trim_now(sender)
            .map_err(|error| error.to_string())?;
        Ok(receiver.into())
    }

    pub(crate) fn resume_keep_running(&self, rule: &KeepRunningRule) -> Result<(), String> {
        self.0
            .request_keep_running_resume(rule.launch_executable().to_owned())
            .map_err(|error| error.to_string())
    }

    pub(crate) fn set_suspended(
        &self,
        path: &str,
        freeze: bool,
    ) -> Result<CommandReply<AppSuspensionSnapshot>, String> {
        self.0
            .request_app_suspension_path_action(path, freeze)
            .map(CommandReply::from)
            .map_err(|error| error.to_string())
    }
}

pub(crate) struct WatchdogStatus<'a> {
    pub(crate) instance_limits: Option<&'a InstanceLimitsStatus>,
    pub(crate) app_suspension: &'a AppSuspensionSnapshot,
    pub(crate) sleep_prevention: &'a SleepPreventionSnapshot,
    pub(crate) keep_running: KeepRunningStatus<'a>,
}

impl<'a> WatchdogStatus<'a> {
    pub(crate) fn new(
        status: &'a RuntimeFeatureStatus,
        instance_limits: Option<&'a InstanceLimitsStatus>,
    ) -> Self {
        Self {
            instance_limits,
            app_suspension: &status.app_suspension,
            sleep_prevention: &status.sleep_prevention,
            keep_running: KeepRunningStatus(&status.keep_running),
        }
    }
}

pub(crate) struct KeepRunningStatus<'a>(&'a KeepRunningSnapshot);

pub(crate) struct KeepRunningRow<'a> {
    pub(crate) label_key: &'static str,
    pub(crate) paused: bool,
    pub(crate) attempts: Option<usize>,
    pub(crate) next_retry_seconds: Option<u64>,
    pub(crate) last_error: Option<&'a str>,
}

impl<'a> KeepRunningStatus<'a> {
    pub(crate) fn last_error(&self) -> Option<&'a str> {
        self.0.last_error.as_deref()
    }

    pub(crate) fn has_rule_details(&self) -> bool {
        !self.0.rules.is_empty()
    }

    pub(crate) fn row(&self, enabled: bool, rule: &KeepRunningRule) -> KeepRunningRow<'a> {
        // An unsaved disable masks the saved state but retains the attempt history.
        let entry = self.0.rule_status(rule);
        let state = if enabled && rule.enabled {
            entry.map(|entry| entry.state)
        } else {
            Some(KeepRunningState::Disabled)
        };
        KeepRunningRow {
            label_key: state.map_or("common.unknown", KeepRunningState::label_key),
            paused: matches!(state, Some(KeepRunningState::Paused(_))),
            attempts: entry.map(|entry| entry.attempts),
            next_retry_seconds: entry.and_then(|entry| entry.next_retry_seconds),
            last_error: entry.and_then(|entry| entry.last_error.as_deref()),
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct WatchdogFixture {
    app_suspension: AppSuspensionSnapshot,
    sleep_prevention: SleepPreventionSnapshot,
    keep_running: KeepRunningSnapshot,
}

#[cfg(test)]
impl WatchdogFixture {
    pub(crate) fn paused(rule: KeepRunningRule) -> Self {
        use crate::features::watchdog::keep_running::{KeepRunningRuleSnapshot, PauseReason};

        let mut fixture = Self::default();
        fixture.keep_running.enabled = true;
        fixture.keep_running.rules.push(KeepRunningRuleSnapshot {
            rule: rule.into(),
            state: KeepRunningState::Paused(PauseReason::RetryBudgetExhausted),
            attempts: 3,
            next_retry_seconds: None,
            last_error: Some("Rule stopped after three attempts".into()),
        });
        fixture
    }

    pub(crate) fn status(&self) -> WatchdogStatus<'_> {
        WatchdogStatus {
            instance_limits: None,
            app_suspension: &self.app_suspension,
            sleep_prevention: &self.sleep_prevention,
            keep_running: KeepRunningStatus(&self.keep_running),
        }
    }
}

#[test]
fn keep_running_resume_requires_a_matching_enabled_draft() {
    let mut rule = KeepRunningRule::new(r"C:\Apps\sample.exe".into());
    let fixture = WatchdogFixture::paused(rule.clone());
    let status = fixture.status().keep_running;

    let paused = status.row(true, &rule);
    assert!(paused.paused);
    assert_eq!(paused.label_key, "keep_running.paused_budget");
    let disabled = status.row(false, &rule);
    assert!(!disabled.paused);
    assert_eq!(disabled.label_key, "common.off");
    assert_eq!(disabled.attempts, Some(3));
    assert_eq!(disabled.last_error, paused.last_error);

    rule.arguments.push_str("--other");
    let changed = status.row(true, &rule);
    assert!(!changed.paused);
    assert_eq!(changed.label_key, "common.unknown");
    assert_eq!(changed.attempts, None);
    assert_eq!(changed.last_error, None);
}
