use super::*;
use FakeEvent::{Power, Priority};

pub(crate) struct BlockedHandoffFixture(PriorityEfficiencyController<FakePlatform>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoffFailure {
    IdentityUnavailable,
    OpenDenied,
    PriorityRead,
    PriorityRecheck,
}

impl HandoffFailure {
    fn pending_opens(self, preserve: bool) -> &'static [bool] {
        // Local-only replacement, optional restoration and exit check, then power restoration.
        match (preserve, self) {
            (false, _) => &[false, true],
            (true, Self::PriorityRecheck) => &[false, true, true, true],
            (true, _) => &[false, true, true],
        }
    }
}

impl BlockedHandoffFixture {
    pub(crate) fn new() -> Self {
        let mut platform = platform_with(7, 1, NORMAL_PRIORITY_CLASS);
        let mut sibling = platform.processes[&7].clone();
        sibling.identity.id = 8;
        sibling.identity.creation_time = 2;
        platform.processes.insert(8, sibling);
        Self(PriorityEfficiencyController::with_platform(platform))
    }

    pub(crate) fn controller(
        &mut self,
    ) -> &mut PriorityEfficiencyController<impl PriorityEfficiencyPlatform> {
        &mut self.0
    }

    pub(crate) fn block(&mut self) {
        self.0.platform.events.clear();
        self.0.platform.recovery_blocked = true;
    }

    pub(crate) fn assert_pending(&self) -> Instant {
        let c = &self.0;
        assert!(c.platform.events.is_empty());
        assert!(c.effective_priority_claim(&target(7, 1).key()).is_none());
        let sibling = &c.platform.processes[&8].identity;
        assert_eq!(
            c.effective_priority_claim(&sibling.key()).unwrap().priority,
            PriorityClassValue::BelowNormal
        );
        assert_eq!(c.efficiency_mode_release_failures().count(), 4);
        assert!(c
            .efficiency_mode_release_failures()
            .all(|failure| failure.error.is_mutation_recovery_blocked()));
        assert!(c.process_priority_release_failures().next().is_none());
        c.release_retry_at.unwrap()
    }

    pub(crate) fn confirm_helper_exit(&mut self) {
        self.0.platform.recovery_helper_exited = true;
    }

    pub(crate) fn assert_only_unclaimed_priority_restored(&self) {
        assert_eq!(self.0.platform.events, [Priority(7, NORMAL_PRIORITY_CLASS)]);
        assert_eq!(self.0.platform.processes[&8].priority, IDLE_PRIORITY_CLASS);
        assert_eq!(self.0.managed_power.len(), 2);
        assert_eq!(self.0.efficiency_mode_release_failures().count(), 3);
    }

    pub(crate) fn resume_journal(&mut self) {
        self.0.platform.recovery_blocked = false;
    }

    pub(crate) fn assert_resumed(&self) {
        let c = &self.0;
        assert_eq!(
            c.platform.events,
            [
                Priority(8, ABOVE_NORMAL_PRIORITY_CLASS),
                Priority(7, NORMAL_PRIORITY_CLASS),
                Power(7, baseline_power()),
                Power(8, baseline_power()),
            ]
        );
        let owned = &c.managed_priorities[&c.platform.processes[&8].identity];
        assert_eq!(owned.owner, ControlOwner::ProcessPriority);
        assert_eq!(owned.baseline, NORMAL_PRIORITY_CLASS);
        assert_eq!(owned.expected, ABOVE_NORMAL_PRIORITY_CLASS);
        assert_eq!(c.managed_priorities.len(), 1);
        assert!(c.managed_power.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
    }

    pub(crate) fn assert_shadowed(&mut self) {
        let c = &mut self.0;
        let process = &c.platform.processes[&7];
        assert_eq!(
            c.priority_claims[&ControlOwner::ProcessPriority][&process.identity.key()].priority,
            PriorityClassValue::BelowNormal
        );
        assert_eq!(
            c.managed_priorities[&process.identity].owner,
            ControlOwner::EfficiencyMode
        );
        assert_eq!(process.priority, IDLE_PRIORITY_CLASS);
        let throttled = baseline_power().with_efficiency_enabled(true);
        assert_eq!(process.power, throttled);
        assert_eq!(
            c.platform.events,
            [Power(7, throttled), Priority(7, IDLE_PRIORITY_CLASS)]
        );
        c.platform.events.clear();
        c.platform.open_sessions.clear();
    }

    pub(crate) fn fail_handoff(&mut self, failure: HandoffFailure, preserve: bool) {
        let platform = &mut self.0.platform;
        let errors = match failure {
            HandoffFailure::IdentityUnavailable => &mut platform.unavailable_identity,
            HandoffFailure::OpenDenied => &mut platform.denied_opens,
            HandoffFailure::PriorityRead | HandoffFailure::PriorityRecheck => {
                &mut platform.priority_query_failures
            }
        };
        if preserve {
            // The first open and read must succeed before the controller elects to preserve.
            errors.push_back(false);
        }
        if failure == HandoffFailure::PriorityRecheck {
            errors.push_back(false);
        }
        errors.push_back(true);
    }

    pub(crate) fn assert_handoff_pending(
        &self,
        failure: HandoffFailure,
        preserve: bool,
    ) -> Instant {
        let c = &self.0;
        let process = &c.platform.processes[&7];
        let owned = &c.managed_priorities[&process.identity];
        assert_eq!(owned.owner, ControlOwner::EfficiencyMode);
        assert_eq!(owned.baseline, NORMAL_PRIORITY_CLASS);
        assert_eq!(owned.expected, IDLE_PRIORITY_CLASS);
        assert!(owned.ownership == PropertyOwnership::Verified);
        assert_eq!(process.priority, IDLE_PRIORITY_CLASS);
        let recheck = failure == HandoffFailure::PriorityRecheck;
        assert_eq!(c.platform.priority_begins, 1 + usize::from(recheck));
        assert!(c.platform.priority_query_failures.is_empty());
        assert_eq!(c.platform.retained_intents.get(), 0);
        assert_eq!(c.platform.open_sessions, failure.pending_opens(preserve));
        assert_eq!(c.platform.events, [Power(7, baseline_power())]);
        let error = &c.efficiency_mode_release_failures().next().unwrap().error;
        assert!(matches!(
            (failure, error),
            (
                HandoffFailure::IdentityUnavailable,
                ProcessControlError::IdentityUnavailable(_)
            ) | (
                HandoffFailure::OpenDenied,
                ProcessControlError::AccessDenied(_)
            ) | (
                HandoffFailure::PriorityRead | HandoffFailure::PriorityRecheck,
                ProcessControlError::Failed(_)
            )
        ));
        c.release_retry_at.unwrap()
    }

    pub(crate) fn assert_handoff_released(&mut self, failure: HandoffFailure, preserve: bool) {
        let c = &mut self.0;
        assert_eq!(c.platform.open_sessions.pop(), Some(true));
        assert_eq!(c.platform.open_sessions, failure.pending_opens(preserve));
        assert_eq!(
            c.platform.events,
            [
                Power(7, baseline_power()),
                Priority(7, NORMAL_PRIORITY_CLASS)
            ]
        );
        let recheck = failure == HandoffFailure::PriorityRecheck;
        assert_eq!(c.platform.priority_begins, 2 + usize::from(recheck));
        assert!(!c.has_managed_state());
        assert!(c.priority_claims.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
        c.platform.events.clear();
        c.platform.open_sessions.clear();
        c.platform.priority_begins = 0;
    }

    pub(crate) fn assert_baseline_preserved(&mut self) {
        let c = &mut self.0;
        assert_eq!(c.platform.open_sessions, [false]);
        assert_eq!(c.platform.processes[&7].priority, NORMAL_PRIORITY_CLASS);
        assert_eq!(c.platform.priority_begins, 0);
        assert!(c.platform.events.is_empty());
        assert!(!c.has_managed_state());
        c.platform.open_sessions.clear();
    }

    pub(crate) fn assert_handed_off(&mut self, after_retry: bool) {
        let c = &mut self.0;
        let process = &c.platform.processes[&7];
        assert_eq!(process.priority, ABOVE_NORMAL_PRIORITY_CLASS);
        assert_eq!(process.power, baseline_power());
        assert!(c.managed_power.is_empty() && c.power_claims.is_empty());
        let owned = &c.managed_priorities[&process.identity];
        assert_eq!(owned.owner, ControlOwner::ProcessPriority);
        assert_eq!(owned.baseline, NORMAL_PRIORITY_CLASS);
        assert_eq!(owned.expected, ABOVE_NORMAL_PRIORITY_CLASS);
        assert!(owned.ownership == PropertyOwnership::Verified);
        if after_retry {
            assert_eq!(c.platform.open_sessions, [false]);
            assert_eq!(
                c.platform.events,
                [Priority(7, ABOVE_NORMAL_PRIORITY_CLASS)]
            );
        } else {
            assert_eq!(c.platform.open_sessions, [false, true]);
            assert_eq!(
                c.platform.events,
                [
                    Priority(7, ABOVE_NORMAL_PRIORITY_CLASS),
                    Power(7, baseline_power())
                ]
            );
        }
        assert_eq!(c.platform.priority_begins, if after_retry { 1 } else { 2 });
        c.platform.events.clear();
        c.platform.open_sessions.clear();
    }

    pub(crate) fn assert_restored(&self) {
        let c = &self.0;
        assert_eq!(c.platform.processes[&7].priority, NORMAL_PRIORITY_CLASS);
        assert_eq!(c.platform.processes[&7].power, baseline_power());
        assert!(!c.has_managed_state());
        assert!(c.priority_claims.is_empty() && c.power_claims.is_empty());
        assert_eq!(c.release_retry_delay(Instant::now()), None);
        assert_eq!(c.platform.open_sessions, [true]);
        assert_eq!(c.platform.events, [Priority(7, NORMAL_PRIORITY_CLASS)]);
    }
}
