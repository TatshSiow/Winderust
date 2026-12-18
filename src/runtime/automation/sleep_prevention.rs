//! Acquire only the evidence requested by Sleep Prevention, then reconcile once.
use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    config::Settings,
    control::sleep_prevention::SleepPreventionController,
    features::watchdog::sleep_prevention::{
        ObservationPlan, ProcessContext, SleepPreventionPolicy,
    },
    platform::windows::sleep_prevention::SleepPreventionPlatform,
    process_values::sleep_prevention::{
        SleepPreventionMode, SleepPreventionSnapshot, TemporarySleepPrevention,
        TemporarySleepPreventionDuration,
    },
    runtime::observations::CycleObservations,
};
use std::time::{Duration, Instant};

pub(super) struct SleepPreventionEnvironment<'a> {
    pub(super) windows_event_watcher_active: bool,
    pub(super) suspended_instances: &'a [(u32, u64)],
}

#[derive(Default)]
pub(super) struct SleepPreventionManager {
    policy: SleepPreventionPolicy,
    snapshot: SleepPreventionSnapshot,
}

impl SleepPreventionManager {
    pub(super) fn set_temporary(
        &mut self,
        kind: TemporarySleepPrevention,
        duration: Option<TemporarySleepPreventionDuration>,
        now: Instant,
    ) {
        self.policy.set_temporary(kind, duration, now);
    }

    pub(super) fn temporary_wait(&self, now: Instant) -> Option<Duration> {
        self.policy.temporary_wait(now)
    }

    pub(super) fn end_temporary_if_due(&mut self, now: Instant, permitted: bool) -> bool {
        self.policy.end_temporary_if_due(now, permitted)
    }

    pub(super) fn note_configuration(&mut self, settings: &Settings) {
        self.policy.note_configuration(settings);
    }

    pub(super) fn interrupted(&self, suspend_resume: bool, watcher_changed: bool) -> bool {
        self.policy.interrupted(suspend_resume, watcher_changed)
    }

    pub(super) fn update<P: SleepPreventionPlatform>(
        &mut self,
        controller: &mut SleepPreventionController<P>,
        configured: &Settings,
        environment: SleepPreventionEnvironment<'_>,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> SleepPreventionSnapshot {
        match self
            .policy
            .plan(configured, environment.windows_event_watcher_active)
        {
            ObservationPlan::Inactive { enabled } => {
                return self.apply(
                    controller,
                    SleepPreventionMode::Off,
                    SleepPreventionSnapshot {
                        enabled,
                        observation_known: true,
                        ..Default::default()
                    },
                    action_log,
                )
            }
            ObservationPlan::WatcherUnavailable => {
                return self.unavailable(
                    controller,
                    action_log,
                    &rust_i18n::t!("sleep_prevention.watcher_unavailable"),
                )
            }
            ObservationPlan::MatchApps => {}
        }
        let settings = &configured.sleep_prevention;
        let guard = &configured.advanced.process_guard;
        // The catalog may borrow this pass. Copy the read functions before borrowing.
        let reads = observations.priority_target_reads();
        let error = match observations.processes_for_path_matching(|process| {
            self.policy.needs_path_observation(process, settings, guard)
        }) {
            Ok(processes) => {
                let own_pid = std::process::id();
                let current_session = processes.first().and_then(|_| (reads.session)(own_pid));
                self.policy.observe(
                    settings,
                    guard,
                    &processes,
                    ProcessContext {
                        own_pid,
                        current_session,
                        allow_cross_session: configured.general.allow_cross_session_process_control,
                        is_helper: reads.helper,
                    },
                );
                None
            }
            Err(error) => {
                self.policy.catalog_unavailable(configured);
                Some(error)
            }
        };
        let (mode, snapshot) = self
            .policy
            .rule_decision(environment.suspended_instances, error);
        self.apply(controller, mode, snapshot, action_log)
    }

    pub(super) fn suppress_and_release<P: SleepPreventionPlatform>(
        &mut self,
        controller: &mut SleepPreventionController<P>,
        configured_settings: &Settings,
        action_log: &mut ActionLog,
    ) -> SleepPreventionSnapshot {
        self.policy.interrupt(configured_settings);
        let mut snapshot = self.snapshot.clone();
        snapshot.failed_actions = 0;
        snapshot.last_error = None;
        self.apply(controller, SleepPreventionMode::Off, snapshot, action_log)
    }

    pub(super) fn reset<P: SleepPreventionPlatform>(
        &mut self,
        controller: &mut SleepPreventionController<P>,
        action_log: &mut ActionLog,
    ) -> SleepPreventionSnapshot {
        self.policy.cancel_temporary();
        self.apply(
            controller,
            SleepPreventionMode::Off,
            SleepPreventionSnapshot {
                observation_known: true,
                ..Default::default()
            },
            action_log,
        )
    }

    pub(super) fn unavailable<P: SleepPreventionPlatform>(
        &mut self,
        controller: &mut SleepPreventionController<P>,
        action_log: &mut ActionLog,
        reason: &str,
    ) -> SleepPreventionSnapshot {
        let snapshot = self.policy.unavailable_snapshot(reason);
        self.apply(controller, SleepPreventionMode::Off, snapshot, action_log)
    }

    fn apply<P: SleepPreventionPlatform>(
        &mut self,
        controller: &mut SleepPreventionController<P>,
        mode: SleepPreventionMode,
        mut snapshot: SleepPreventionSnapshot,
        action_log: &mut ActionLog,
    ) -> SleepPreventionSnapshot {
        let before = controller.requests();
        let reason = rust_i18n::t!("sleep_prevention.request_reason");
        let requested = self.policy.requested_mode(mode);
        if let Err(error) = controller.reconcile(requested, &reason) {
            if requested == SleepPreventionMode::System && before.display {
                // A failed clear must not keep a display request alive after its last claim.
                let _ = controller.shutdown();
            }
            snapshot.last_error = Some(error.to_string());
        }
        if self
            .policy
            .release_unclaimed_system(mode, controller.requests())
        {
            let _ = controller.shutdown();
        }
        let after = controller.requests();
        self.policy.record_accepted(mode, after, &mut snapshot);
        if before != after {
            let (result, key) = if !after.system {
                (ActionLogResult::Restored, "sleep_prevention.log_released")
            } else if after.display {
                (
                    ActionLogResult::Applied,
                    "sleep_prevention.log_display_requested",
                )
            } else {
                (
                    if before.display {
                        ActionLogResult::Restored
                    } else {
                        ActionLogResult::Applied
                    },
                    "sleep_prevention.log_system_requested",
                )
            };
            action_log.record(
                ActionLogFeature::SleepPrevention,
                None,
                "System",
                result,
                rust_i18n::t!(key),
            );
        }
        if let Some(error) = &snapshot.last_error {
            snapshot.failed_actions = 1;
            if self.snapshot.last_error.as_ref() != Some(error) {
                action_log.record(
                    ActionLogFeature::SleepPrevention,
                    None,
                    "System",
                    ActionLogResult::Failed,
                    rust_i18n::t!("sleep_prevention.log_failed", error = error),
                );
            }
        }
        self.snapshot = snapshot.clone();
        snapshot
    }
}

#[cfg(test)]
mod tests;
