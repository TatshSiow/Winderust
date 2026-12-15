use std::time::{Duration, Instant};

use crate::{
    backend::crash_recovery::{
        forget_power_plan_changes, record_power_plan_change, recovery_helper_has_exited,
        DeferredRecoveryIntent, RecoveryIntent,
    },
    config::PowerSourceProfile,
    features::power_plan_control::ByCpuLoadMatch,
    power::{
        adaptive_power_profile_transition,
        powercfg::{
            active_plan, apply_class1_core_parking_values, apply_processor_power_values,
            apply_processor_power_values_staged, delete_plan, duplicate_adaptive_plan,
            initialize_adaptive_plan, read_class1_core_parking_values, set_active,
            Class1CoreParkingValues,
        },
        AdaptivePowerBoostValues, AdaptivePowerProfile, ProcessorPowerSourceValues,
        ProcessorPowerValues,
    },
    rules::{DecisionOutcome, DecisionState, ExecutionFailureTracker, QualifiedPowerPlan},
};

const ACTIVE_PLAN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const SWITCH_RETRY_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PowerPlanOwner {
    OrdinaryAutomation,
    AdaptiveProcessorPower,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ManualPowerPlanError {
    #[error("The active power plan is managed by Adaptive Processor Power.")]
    ManagedByAdaptive,
    #[error("The managed Adaptive plan cannot be selected manually.")]
    ManagedTarget,
    #[error("Windows verified the selected power plan, but recovery is unconfirmed: {0}")]
    ActiveRecoveryPending(String),
    #[error("{0}")]
    SwitchFailed(String),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ActivePlanCheckError {
    #[error("{0}")]
    Read(String),
    #[error("{0}")]
    Operation(String),
}

impl From<ActivePlanCheckError> for String {
    fn from(error: ActivePlanCheckError) -> Self {
        match error {
            ActivePlanCheckError::Read(error) | ActivePlanCheckError::Operation(error) => error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AdaptiveProcessorPowerError {
    #[error("{0}")]
    Operation(String),
    #[error("Adaptive plan cleanup failed: {0}")]
    CleanupRetry(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PowerPlanStatus {
    pub(crate) active_plan_read_error: Option<String>,
    pub(crate) adaptive_processor_power_error: Option<AdaptiveProcessorPowerError>,
    pub(crate) adaptive_processor_power_waiting_for_source: bool,
    pub(crate) apply_failed: bool,
    pub(crate) restoring_previous: bool,
    pub(crate) rule_index: Option<usize>,
    pub(crate) owner: Option<PowerPlanOwner>,
    pub(crate) current_guid: Option<String>,
    pub(crate) target_guid: Option<String>,
    pub(crate) decision_state: Option<DecisionState>,
    pub(crate) reason: Option<String>,
    pub(crate) cpu_load_match: Option<ByCpuLoadMatch>,
    pub(crate) competing_modes: Vec<QualifiedPowerPlan>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AdaptivePowerPlanRequest {
    pub(crate) profile: AdaptivePowerProfile,
    pub(crate) baseline: ProcessorPowerValues,
    pub(crate) has_efficiency_cores: bool,
    pub(crate) background_pressure_profile: AdaptivePowerBoostValues,
    pub(crate) focus_and_launch_profile: AdaptivePowerBoostValues,
    pub(crate) restraint_core_parking: Option<RestraintCoreParking>,
}

impl AdaptivePowerPlanRequest {
    fn calibrated_values(
        self,
        profile: AdaptivePowerProfile,
    ) -> (ProcessorPowerSourceValues, ProcessorPowerSourceValues) {
        let normal = profile.calibrated_power_values(
            self.baseline,
            self.has_efficiency_cores,
            self.background_pressure_profile,
            self.focus_and_launch_profile,
        );
        let mut values = normal;
        if let Some(restraint) = self.restraint_core_parking {
            let source = match restraint.source {
                PowerSourceProfile::PluggedIn => &mut values.ac,
                PowerSourceProfile::OnBattery => &mut values.battery,
            };
            source.core_parking_min = source
                .core_parking_min
                .max(u32::from(restraint.minimum_percent_class0.min(100)));
        }
        (normal, values)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RestraintCoreParking {
    pub(crate) source: PowerSourceProfile,
    pub(crate) minimum_percent_class0: u8,
    pub(crate) minimum_percent_class1: u8,
}

struct AdaptiveProcessorValues {
    normal: ProcessorPowerSourceValues,
    applied: Option<ProcessorPowerSourceValues>,
    restraint_core_parking_may_be_applied: bool,
    normal_write_pending: bool,
}

impl AdaptiveProcessorValues {
    fn applied(normal: ProcessorPowerSourceValues, values: ProcessorPowerSourceValues) -> Self {
        Self {
            normal,
            applied: Some(values),
            restraint_core_parking_may_be_applied: values != normal,
            normal_write_pending: false,
        }
    }
}

struct ActiveAdaptivePowerPlan {
    original_guid: String,
    plan_guid: String,
    profile: AdaptivePowerProfile,
    values: Option<AdaptiveProcessorValues>,
    class1_core_parking: Option<AdaptiveClass1CoreParking>,
    lower_demand_since: Option<Instant>,
    active: bool,
}

struct AdaptiveClass1CoreParking {
    normal: Class1CoreParkingValues,
    applied: Option<Class1CoreParkingValues>,
}

impl ActiveAdaptivePowerPlan {
    fn has_restraint_core_parking_overlay(&self) -> bool {
        self.active
            && (self
                .values
                .as_ref()
                .is_some_and(|values| values.restraint_core_parking_may_be_applied)
                || self
                    .class1_core_parking
                    .as_ref()
                    .is_some_and(|state| state.applied != Some(state.normal)))
    }

    fn reconcile_class1_core_parking(
        &mut self,
        platform: &mut impl PowerPlanPlatform,
        restraint: Option<RestraintCoreParking>,
    ) -> Result<(), String> {
        let restraint = restraint.filter(|restraint| restraint.minimum_percent_class1 > 0);
        let state = match (&mut self.class1_core_parking, restraint) {
            (Some(state), _) => state,
            (slot, Some(_)) => {
                let normal = platform.read_class1_core_parking(&self.plan_guid)?;
                slot.insert(AdaptiveClass1CoreParking {
                    normal,
                    applied: Some(normal),
                })
            }
            (None, None) => return Ok(()),
        };
        if state.applied.is_none() {
            // Restore both slots after a partial write or failed reactivation before raising a floor.
            platform.apply_class1_core_parking(&self.plan_guid, state.normal, None)?;
            state.applied = Some(state.normal);
        }
        let mut values = state.normal;
        if let Some(restraint) = restraint {
            let minimum = match restraint.source {
                PowerSourceProfile::PluggedIn => &mut values.ac,
                PowerSourceProfile::OnBattery => &mut values.battery,
            };
            *minimum = (*minimum).max(u32::from(restraint.minimum_percent_class1.min(100)));
        }
        if Some(values) != state.applied {
            platform.apply_class1_core_parking(&self.plan_guid, values, state.applied.take())?;
            state.applied = Some(values);
        }
        if restraint.is_none() {
            self.class1_core_parking = None;
        }
        Ok(())
    }
}

pub(crate) trait PowerPlanRecoveryIntent {
    type Deferred: PowerPlanDeferredRecoveryIntent;

    fn commit(self) -> Result<(), (String, Self::Deferred)>;
    fn defer(self) -> Self::Deferred;
}

pub(crate) trait PowerPlanDeferredRecoveryIntent {
    fn resolve(&mut self, applied: bool) -> Result<(), String>;
}

impl PowerPlanDeferredRecoveryIntent for DeferredRecoveryIntent {
    fn resolve(&mut self, applied: bool) -> Result<(), String> {
        DeferredRecoveryIntent::resolve(self, applied)
    }
}

impl PowerPlanRecoveryIntent for RecoveryIntent {
    type Deferred = DeferredRecoveryIntent;

    fn commit(self) -> Result<(), (String, Self::Deferred)> {
        RecoveryIntent::commit_or_defer(self)
    }

    fn defer(self) -> Self::Deferred {
        RecoveryIntent::defer(self)
    }
}

pub(crate) trait PowerPlanPlatform {
    type RecoveryIntent: PowerPlanRecoveryIntent;

    fn active_guid(&mut self) -> Result<String, String>;
    fn begin_switch(
        &mut self,
        original_guid: &str,
        expected_guid: &str,
    ) -> Result<Self::RecoveryIntent, String>;
    fn recovery_helper_has_exited(&mut self) -> bool;
    fn forget_switches(&mut self) -> Result<(), String>;
    fn set_active(&mut self, guid: &str) -> Result<(), String>;
    fn duplicate_adaptive_plan(&mut self, source_guid: &str) -> Result<String, String>;
    fn initialize_adaptive_plan(&mut self, guid: &str, source_guid: &str) -> Result<(), String>;
    fn delete_plan(&mut self, guid: &str) -> Result<(), String>;
    fn apply_processor_values(
        &mut self,
        guid: &str,
        values: ProcessorPowerSourceValues,
        previous: Option<ProcessorPowerSourceValues>,
    ) -> Result<(), String>;
    fn read_class1_core_parking(&mut self, guid: &str) -> Result<Class1CoreParkingValues, String>;
    fn apply_class1_core_parking(
        &mut self,
        guid: &str,
        values: Class1CoreParkingValues,
        previous: Option<Class1CoreParkingValues>,
    ) -> Result<(), String>;
}

#[derive(Default)]
pub(crate) struct WindowsPowerPlanPlatform;

impl PowerPlanPlatform for WindowsPowerPlanPlatform {
    type RecoveryIntent = RecoveryIntent;

    fn active_guid(&mut self) -> Result<String, String> {
        active_plan().map(|plan| plan.guid)
    }

    fn begin_switch(
        &mut self,
        original_guid: &str,
        expected_guid: &str,
    ) -> Result<Self::RecoveryIntent, String> {
        record_power_plan_change(original_guid, expected_guid)
    }

    fn set_active(&mut self, guid: &str) -> Result<(), String> {
        set_active(guid)
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        recovery_helper_has_exited()
    }

    fn forget_switches(&mut self) -> Result<(), String> {
        forget_power_plan_changes()
    }

    fn duplicate_adaptive_plan(&mut self, source_guid: &str) -> Result<String, String> {
        duplicate_adaptive_plan(source_guid)
    }

    fn initialize_adaptive_plan(&mut self, guid: &str, source_guid: &str) -> Result<(), String> {
        initialize_adaptive_plan(guid, source_guid)
    }

    fn delete_plan(&mut self, guid: &str) -> Result<(), String> {
        delete_plan(guid)
    }

    fn apply_processor_values(
        &mut self,
        guid: &str,
        values: ProcessorPowerSourceValues,
        previous: Option<ProcessorPowerSourceValues>,
    ) -> Result<(), String> {
        if let Some(previous) = previous {
            apply_processor_power_values_staged(guid, values.into(), Some(previous.into()))
                .map_err(|error| error.to_string())
        } else {
            apply_processor_power_values(guid, values)
        }
    }

    fn read_class1_core_parking(&mut self, guid: &str) -> Result<Class1CoreParkingValues, String> {
        read_class1_core_parking_values(guid)
    }

    fn apply_class1_core_parking(
        &mut self,
        guid: &str,
        values: Class1CoreParkingValues,
        previous: Option<Class1CoreParkingValues>,
    ) -> Result<(), String> {
        apply_class1_core_parking_values(guid, values, previous)
    }
}

pub(crate) struct PowerPlanController<P: PowerPlanPlatform = WindowsPowerPlanPlatform> {
    platform: P,
    active_plan_read_error: Option<String>,
    current_guid: Option<String>,
    last_verified_application: Option<String>,
    ownership_release_pending: bool,
    uncertain_switch:
        Option<UncertainSwitch<<P::RecoveryIntent as PowerPlanRecoveryIntent>::Deferred>>,
    local_restore_conflict: Option<String>,
    ordinary_original_guid: Option<String>,
    ordinary_expected_guid: Option<String>,
    temporary_plan: Option<TemporaryPowerPlan>,
    adaptive_plan: Option<ActiveAdaptivePowerPlan>,
    setup_cleanup_due: Option<Instant>,
    last_decision: Option<DecisionOutcome>,
    restoring_previous: bool,
    next_active_plan_refresh: Option<Instant>,
    last_switch_attempt: Option<(String, Instant)>,
    switch_failures: ExecutionFailureTracker,
}

impl Default for PowerPlanController {
    fn default() -> Self {
        Self::with_platform(WindowsPowerPlanPlatform)
    }
}

#[cfg(test)]
impl PowerPlanController {
    pub(crate) fn temporary_adaptive_fixture() -> Self {
        Self {
            temporary_plan: Some(TemporaryPowerPlan {
                original_guid: "fixture-original".into(),
                expected_guid: "fixture-selected".into(),
                owner: TemporaryOwner::Time,
            }),
            adaptive_plan: Some(ActiveAdaptivePowerPlan {
                original_guid: "fixture-selected".into(),
                plan_guid: "fixture-adaptive".into(),
                profile: AdaptivePowerProfile::Responsive,
                values: None,
                class1_core_parking: None,
                lower_demand_since: None,
                active: true,
            }),
            ..Self::default()
        }
    }
}

impl<P: PowerPlanPlatform> PowerPlanController<P> {
    fn with_platform(platform: P) -> Self {
        Self {
            platform,
            active_plan_read_error: None,
            current_guid: None,
            last_verified_application: None,
            ownership_release_pending: false,
            uncertain_switch: None,
            local_restore_conflict: None,
            ordinary_original_guid: None,
            ordinary_expected_guid: None,
            temporary_plan: None,
            adaptive_plan: None,
            setup_cleanup_due: None,
            last_decision: None,
            restoring_previous: false,
            next_active_plan_refresh: None,
            last_switch_attempt: None,
            switch_failures: ExecutionFailureTracker::default(),
        }
    }

    pub(crate) fn adaptive_active(&self) -> bool {
        self.adaptive_plan.as_ref().is_some_and(|plan| plan.active)
    }

    fn is_managed_adaptive_plan(&self, guid: &str) -> bool {
        self.adaptive_plan
            .as_ref()
            .is_some_and(|plan| same_guid(&plan.plan_guid, guid))
    }

    pub(crate) fn has_focus_plan(&self) -> bool {
        self.temporary_plan
            .as_ref()
            .is_some_and(|plan| matches!(plan.owner, TemporaryOwner::Focus(_)))
            || self.uncertain_switch.as_ref().is_some_and(|pending| {
                matches!(
                    pending.effect,
                    SwitchEffect::Automatic(TemporaryEffect::Acquire(TemporaryOwner::Focus(_)))
                )
            })
    }

    pub(crate) fn has_temporary_plan(&self) -> bool {
        self.temporary_plan.is_some()
            || self.uncertain_switch.as_ref().is_some_and(|pending| {
                matches!(
                    pending.effect,
                    SwitchEffect::Automatic(TemporaryEffect::Acquire(_) | TemporaryEffect::Release)
                )
            })
    }

    pub(crate) fn cancel_temporary_restoration(&mut self) {
        self.temporary_plan = None;
        if let Some(UncertainSwitch {
            effect: SwitchEffect::Automatic(effect),
            ..
        }) = &mut self.uncertain_switch
        {
            // Cancel the optional return without discarding the recovery acknowledgement.
            *effect = TemporaryEffect::Release;
        }
    }

    pub(crate) fn temporary_release_retry_delay(&self) -> Option<Duration> {
        (self.has_temporary_plan()
            && (self.uncertain_switch.is_some()
                || self.next_active_plan_refresh.is_none()
                || self.last_decision.as_ref().is_some_and(|decision| {
                    !decision.restore_previous_plan
                        || self
                            .temporary_plan
                            .as_ref()
                            .is_some_and(|plan| plan.owner.observation_unavailable(decision))
                        || decision
                            .power_plan_guid
                            .as_deref()
                            .zip(self.current_guid.as_deref())
                            .is_none_or(|(target, current)| !same_guid(target, current))
                })))
        .then_some(Duration::from_secs(1))
    }

    pub(crate) fn idle_active_plan_refresh_delay(&self, now: Instant) -> Option<Duration> {
        if self.has_pending_cleanup()
            || self.temporary_plan.is_some()
            || self.ownership_release_pending
            || self.uncertain_switch.is_some()
        {
            return None;
        }
        self.next_active_plan_refresh
            .filter(|&refresh_at| refresh_at > now)
            .map(|refresh_at| refresh_at - now)
    }

    pub(crate) fn cleanup_retry_delay(&self, now: Instant) -> Option<Duration> {
        self.setup_cleanup_due
            .map(|due| due.saturating_duration_since(now))
    }

    pub(crate) fn retry_pending_cleanup(&mut self, now: Instant) -> Result<(), String> {
        if self.cleanup_retry_delay(now) == Some(Duration::ZERO) {
            self.setup_cleanup_due = Some(now + SWITCH_RETRY_INTERVAL);
            self.release_adaptive(now)?;
        }
        Ok(())
    }

    pub(crate) fn has_pending_cleanup(&self) -> bool {
        self.adaptive_plan.is_some()
    }

    pub(crate) fn clear_failures(&mut self) {
        self.switch_failures.clear();
    }

    pub(crate) fn clear_ordinary_decision(&mut self) {
        self.last_decision = None;
        self.restoring_previous = false;
    }

    fn clear_decision_explanations(&mut self) {
        if let Some(decision) = &mut self.last_decision {
            decision.cpu_load_match = None;
            decision.competing_modes.clear();
        }
    }

    pub(crate) fn current_guid(&self) -> Option<&str> {
        self.current_guid.as_deref()
    }

    pub(crate) fn cpu_load_rule_index(&self) -> Option<usize> {
        self.last_decision
            .as_ref()
            .filter(|decision| decision.state == DecisionState::ByCpuLoad)
            .and_then(|decision| decision.rule_index)
    }

    pub(crate) fn status(&self) -> PowerPlanStatus {
        let adaptive_target = self
            .current_guid
            .as_ref()
            .filter(|guid| self.is_managed_adaptive_plan(guid))
            .cloned();
        let decision_target = self
            .last_decision
            .as_ref()
            .and_then(|decision| decision.power_plan_guid.clone());
        let owner = if adaptive_target.is_some() {
            Some(PowerPlanOwner::AdaptiveProcessorPower)
        } else if decision_target.is_some() {
            Some(PowerPlanOwner::OrdinaryAutomation)
        } else {
            None
        };
        let ordinary_decision = self
            .last_decision
            .as_ref()
            .filter(|_| owner != Some(PowerPlanOwner::AdaptiveProcessorPower));
        PowerPlanStatus {
            active_plan_read_error: self.active_plan_read_error.clone(),
            adaptive_processor_power_error: None,
            adaptive_processor_power_waiting_for_source: false,
            apply_failed: decision_target.as_deref().is_some_and(|guid| {
                self.switch_failures
                    .has_key_failure(&switch_failure_key(guid))
            }),
            restoring_previous: self.restoring_previous,
            rule_index: self
                .last_decision
                .as_ref()
                .and_then(|decision| decision.rule_index),
            owner,
            current_guid: self.current_guid.clone(),
            target_guid: adaptive_target.or(decision_target),
            decision_state: self.last_decision.as_ref().map(|decision| decision.state),
            reason: self
                .last_decision
                .as_ref()
                .map(|decision| decision.reason.clone()),
            cpu_load_match: ordinary_decision.and_then(|decision| {
                decision.cpu_load_match.filter(|selection| {
                    !matches!(
                        selection,
                        ByCpuLoadMatch::MinimumHold | ByCpuLoadMatch::ReleaseThreshold
                    ) || decision
                        .power_plan_guid
                        .as_deref()
                        .zip(self.current_guid.as_deref())
                        .is_some_and(|(target, current)| same_guid(target, current))
                })
            }),
            competing_modes: ordinary_decision
                .map(|decision| decision.competing_modes.clone())
                .unwrap_or_default(),
        }
    }

    fn read_active_guid(&mut self) -> Result<String, String> {
        let result = self.platform.active_guid();
        if result.is_ok() {
            self.active_plan_read_error = None;
        }
        let explanations_still_current = result.as_ref().is_ok_and(|actual_guid| {
            !self.is_managed_adaptive_plan(actual_guid)
                && self
                    .current_guid
                    .as_deref()
                    .is_none_or(|current| same_guid(current, actual_guid))
        });
        if !explanations_still_current {
            self.clear_decision_explanations();
        }
        result
    }

    pub(crate) fn refresh_active_plan_for_status(
        &mut self,
        now: Instant,
        force: bool,
    ) -> Result<(), ActivePlanCheckError> {
        let result = if force {
            self.refresh_active_plan(now)
        } else {
            self.refresh_active_plan_if_due(now)
        };
        match &result {
            Err(ActivePlanCheckError::Read(error))
                if self.active_plan_read_error.as_ref() != Some(error) =>
            {
                crate::backend::diagnostics::error("power.managed_plan.recovery_failed", error);
                self.active_plan_read_error = Some(error.clone());
            }
            _ => {}
        }
        result
    }

    fn refresh_active_plan(&mut self, now: Instant) -> Result<(), ActivePlanCheckError> {
        self.next_active_plan_refresh = None;
        let actual_guid = self
            .read_active_guid()
            .map_err(ActivePlanCheckError::Read)?;
        self.observe_active_plan(&actual_guid)
            .map_err(ActivePlanCheckError::Operation)?;
        self.next_active_plan_refresh = Some(now + ACTIVE_PLAN_REFRESH_INTERVAL);
        self.cleanup_inactive_adaptive_plan()
            .map_err(ActivePlanCheckError::Operation)
    }

    fn observe_active_plan(&mut self, actual_guid: &str) -> Result<(), String> {
        // The active scheme is verified even if the recovery journal cannot release ownership.
        self.current_guid = Some(actual_guid.to_owned());
        if let Some(error) = &self.local_restore_conflict {
            return Err(error.clone());
        }
        if self.ownership_release_pending {
            return self.relinquish_ownership();
        }
        if let Some(mut uncertain) = self.uncertain_switch.take() {
            let transition = &uncertain.transition;
            let at_target = same_guid(actual_guid, &transition.target_guid);
            let at_previous = same_guid(actual_guid, &transition.previous_guid);
            if !at_target && (!at_previous || !uncertain.allow_previous) {
                if uncertain.recovery.is_none() {
                    return self
                        .stop_conflicting_local_restore(actual_guid, &transition.target_guid);
                }
                // Forget the whole chain in one acknowledged command. A failed
                // Commit was never compensated, so even its previous value now
                // represents a later external selection.
                self.uncertain_switch = Some(uncertain);
                return self.relinquish_ownership();
            }
            if let Err(error) = uncertain
                .recovery
                .as_mut()
                .map_or(Ok(()), |recovery| recovery.resolve(at_target))
            {
                self.uncertain_switch = Some(uncertain);
                return Err(format!(
                    "Resolving the pending power-plan change failed: {error}"
                ));
            }
            if at_target {
                let temporary_effect = match uncertain.effect {
                    SwitchEffect::Manual => return self.finish_manual_switch(actual_guid),
                    SwitchEffect::Automatic(effect) => effect,
                };
                let adaptive_transition = self.adaptive_plan.as_mut().is_some_and(|plan| {
                    if same_guid(&plan.plan_guid, actual_guid) {
                        plan.active = true;
                        true
                    } else if same_guid(&plan.plan_guid, &transition.previous_guid) {
                        plan.active = false;
                        true
                    } else {
                        false
                    }
                });
                if !adaptive_transition {
                    self.record_ordinary_switch(transition, temporary_effect);
                }
                self.last_verified_application = Some(actual_guid.to_owned());
            }
        }
        let external_break = self.ownership_release_pending
            || self
                .last_verified_application
                .as_deref()
                .is_some_and(|expected| !same_guid(expected, actual_guid));
        if external_break {
            self.relinquish_ownership()?;
        }
        Ok(())
    }

    fn relinquish_ownership(&mut self) -> Result<(), String> {
        self.clear_decision_explanations();
        // Keep the break latched until the journal acknowledges it or its owner has exited.
        self.ownership_release_pending = true;
        if let Err(error) = self.platform.forget_switches() {
            if !self.platform.recovery_helper_has_exited() {
                return Err(error);
            }
        }
        self.ownership_release_pending = false;
        self.uncertain_switch = None;
        self.temporary_plan = None;
        self.last_verified_application = None;
        self.clear_ordinary_ownership();
        self.last_switch_attempt = None;
        if let Some(plan) = self.adaptive_plan.as_mut().filter(|plan| plan.active) {
            plan.active = false;
        }
        Ok(())
    }

    pub(crate) fn switch_manual(
        &mut self,
        target_guid: &str,
        now: Instant,
    ) -> Result<bool, ManualPowerPlanError> {
        if self.is_managed_adaptive_plan(target_guid) {
            return Err(ManualPowerPlanError::ManagedTarget);
        }

        let previous_guid = self
            .read_active_guid()
            .map_err(ManualPowerPlanError::SwitchFailed)?;
        if let Err(error) = self.observe_active_plan(&previous_guid) {
            let target_is_active = same_guid(&previous_guid, target_guid);
            return Err(if target_is_active {
                ManualPowerPlanError::ActiveRecoveryPending(error)
            } else {
                ManualPowerPlanError::SwitchFailed(error)
            });
        }
        if self.is_managed_adaptive_plan(&previous_guid) {
            return Err(ManualPowerPlanError::ManagedByAdaptive);
        }
        if same_guid(&previous_guid, target_guid) {
            return Ok(false);
        }

        let transition = self
            .switch_from_current(previous_guid, target_guid, SwitchEffect::Manual)
            .map_err(|failure| {
                if failure.verified_target {
                    self.current_guid = Some(target_guid.to_owned());
                    ManualPowerPlanError::ActiveRecoveryPending(failure.detail)
                } else {
                    ManualPowerPlanError::SwitchFailed(failure.detail)
                }
            })?;
        self.finish_manual_switch(&transition.target_guid)
            .map_err(ManualPowerPlanError::ActiveRecoveryPending)?;
        self.clear_ordinary_decision();
        self.next_active_plan_refresh = Some(now);
        Ok(true)
    }

    fn finish_manual_switch(&mut self, target_guid: &str) -> Result<(), String> {
        self.current_guid = Some(target_guid.to_owned());
        self.relinquish_ownership().map_err(|error| {
            format!("Confirming the manual power-plan selection failed: {error}")
        })?;
        self.clear_switch_failure(target_guid);
        Ok(())
    }

    fn switch_active_verified(
        &mut self,
        target_guid: &str,
        temporary_effect: TemporaryEffect,
    ) -> Result<SwitchTransition, String> {
        let previous_guid = self.read_active_guid()?;
        self.observe_active_plan(&previous_guid)?;
        if let Some(plan) = self
            .adaptive_plan
            .as_mut()
            .filter(|plan| !plan.active && same_guid(&plan.plan_guid, target_guid))
        {
            plan.original_guid = previous_guid.clone();
        }
        self.switch_from_current(
            previous_guid,
            target_guid,
            SwitchEffect::Automatic(temporary_effect),
        )
        .map_err(|failure| failure.detail)
    }

    fn switch_from_current(
        &mut self,
        previous_guid: String,
        target_guid: &str,
        effect: SwitchEffect,
    ) -> Result<SwitchTransition, SwitchAttemptFailure> {
        let recovery = begin_switch_if_needed(&mut self.platform, &previous_guid, target_guid)
            .map_err(|detail| SwitchAttemptFailure {
                detail,
                verified_target: false,
            })?;
        self.finish_switch(previous_guid, target_guid, effect, recovery)
    }

    fn finish_switch(
        &mut self,
        previous_guid: String,
        target_guid: &str,
        effect: SwitchEffect,
        recovery: Option<P::RecoveryIntent>,
    ) -> Result<SwitchTransition, SwitchAttemptFailure> {
        match switch_from_verified(
            &mut self.platform,
            previous_guid.clone(),
            target_guid,
            recovery,
        ) {
            Ok(transition) => Ok(transition),
            Err(failure) => {
                let mut error = failure.message;
                let verified_target = matches!(
                    failure.state,
                    FailedSwitchState::Pending {
                        allow_previous: false,
                        ..
                    }
                );
                match failure.state {
                    FailedSwitchState::Previous => {
                        self.current_guid = Some(previous_guid);
                    }
                    FailedSwitchState::External(actual_guid) => {
                        self.current_guid = Some(actual_guid);
                        // The transaction has released its recovery intent (and journal lock).
                        if let Err(forget_error) = self.relinquish_ownership() {
                            error.push_str(&format!(
                                " Relinquishing power-plan ownership also failed: {forget_error}"
                            ));
                        }
                    }
                    FailedSwitchState::Pending {
                        recovery,
                        allow_previous,
                    } => {
                        self.clear_decision_explanations();
                        // A later observation must resolve our attempted mutation before it
                        // can be classified as an external change or a new baseline.
                        self.uncertain_switch = Some(UncertainSwitch {
                            transition: SwitchTransition {
                                previous_guid,
                                target_guid: target_guid.to_owned(),
                            },
                            recovery: Some(recovery),
                            allow_previous,
                            effect,
                        });
                    }
                }
                Err(SwitchAttemptFailure {
                    detail: error,
                    verified_target,
                })
            }
        }
    }

    fn restore_active_verified(
        &mut self,
        expected_guid: &str,
        original_guid: &str,
        temporary_effect: TemporaryEffect,
    ) -> Result<bool, String> {
        let actual_guid = self.read_active_guid()?;
        if self.ownership_release_pending || !same_guid(&actual_guid, expected_guid) {
            self.current_guid = Some(actual_guid);
            self.relinquish_ownership()?;
            return Ok(false);
        }
        let begin = begin_switch_if_needed(&mut self.platform, &actual_guid, original_guid);
        let transition = match begin {
            Ok(recovery) => {
                if recovery.is_some() {
                    // The active plan may have changed while the recovery helper acknowledged Begin.
                    let current = self.read_active_guid()?;
                    if !same_guid(&current, expected_guid) {
                        drop(recovery);
                        self.current_guid = Some(current);
                        self.relinquish_ownership()?;
                        return Ok(false);
                    }
                }
                self.finish_switch(
                    actual_guid,
                    original_guid,
                    SwitchEffect::Automatic(temporary_effect),
                    recovery,
                )
                .map_err(|failure| failure.detail)?
            }
            Err(_)
                if self.uncertain_switch.is_none()
                    && self.local_restore_conflict.is_none()
                    && self
                        .last_verified_application
                        .as_deref()
                        .is_some_and(|guid| same_guid(guid, expected_guid))
                    && self.platform.recovery_helper_has_exited() =>
            {
                let Some(transition) =
                    self.restore_after_helper_exit(expected_guid, original_guid, temporary_effect)?
                else {
                    return Ok(false);
                };
                transition
            }
            Err(error) => return Err(error),
        };
        if !matches!(temporary_effect, TemporaryEffect::Preserve) {
            self.record_ordinary_switch(&transition, temporary_effect);
        }
        Ok(true)
    }

    fn restore_after_helper_exit(
        &mut self,
        expected_guid: &str,
        original_guid: &str,
        effect: TemporaryEffect,
    ) -> Result<Option<SwitchTransition>, String> {
        let previous_guid = self.read_active_guid()?;
        if !same_guid(&previous_guid, expected_guid) {
            self.observe_active_plan(&previous_guid)?;
            return Ok(None);
        }
        // A verified release may restore its original scheme after the journal owner exits.
        let application = self.platform.set_active(original_guid);
        match self.platform.active_guid() {
            Ok(actual) if same_guid(&actual, original_guid) => Ok(Some(SwitchTransition {
                previous_guid,
                target_guid: actual,
            })),
            Ok(actual) if same_guid(&actual, &previous_guid) => {
                application?;
                Err(format!(
                    "Power-plan restoration still reports active plan {actual}."
                ))
            }
            Ok(actual) => self.stop_conflicting_local_restore(&actual, original_guid),
            Err(error) => {
                self.uncertain_switch = Some(UncertainSwitch {
                    transition: SwitchTransition {
                        previous_guid,
                        target_guid: original_guid.to_owned(),
                    },
                    recovery: None,
                    allow_previous: true,
                    effect: SwitchEffect::Automatic(effect),
                });
                Err(format!("Verifying the restored power plan failed: {error}"))
            }
        }
    }

    fn stop_conflicting_local_restore<T>(
        &mut self,
        actual: &str,
        original: &str,
    ) -> Result<T, String> {
        let error = format!(
            "Power-plan restoration remains unconfirmed. Expected {original}, but Windows reported {actual}."
        );
        self.current_guid = Some(actual.to_owned());
        self.local_restore_conflict = Some(error.clone());
        self.relinquish_ownership()?;
        Err(error)
    }

    fn record_ordinary_switch(
        &mut self,
        transition: &SwitchTransition,
        temporary_effect: TemporaryEffect,
    ) {
        self.ordinary_original_guid
            .get_or_insert_with(|| transition.previous_guid.clone());
        self.ordinary_expected_guid = Some(transition.target_guid.clone());
        self.current_guid = Some(transition.target_guid.clone());
        self.last_verified_application = Some(transition.target_guid.clone());
        if self
            .ordinary_original_guid
            .as_deref()
            .is_some_and(|original| same_guid(original, &transition.target_guid))
        {
            self.clear_ordinary_ownership();
        }
        match temporary_effect {
            TemporaryEffect::Preserve => {}
            TemporaryEffect::Acquire(owner) => {
                let plan = self
                    .temporary_plan
                    .get_or_insert_with(|| TemporaryPowerPlan {
                        original_guid: transition.previous_guid.clone(),
                        expected_guid: transition.target_guid.clone(),
                        owner,
                    });
                plan.expected_guid.clone_from(&transition.target_guid);
                plan.owner = owner;
            }
            TemporaryEffect::Release => self.temporary_plan = None,
        }
    }

    pub(crate) fn reconcile_ordinary(
        &mut self,
        decision: DecisionOutcome,
        now: Instant,
    ) -> Result<bool, String> {
        if !decision.restore_previous_plan {
            self.cancel_temporary_restoration();
        }
        let retained_cpu_match = matches!(
            decision.cpu_load_match,
            Some(ByCpuLoadMatch::MinimumHold | ByCpuLoadMatch::ReleaseThreshold)
        );
        self.last_decision = Some(decision);
        self.restoring_previous = false;
        if self.adaptive_active() {
            self.clear_decision_explanations();
            if !self.ownership_release_pending && self.uncertain_switch.is_none() {
                return Ok(false);
            }
        }
        self.refresh_active_plan_if_due(now)?;

        let decision = self
            .last_decision
            .as_ref()
            .ok_or_else(|| "Power-plan reconciliation lost its decision.".to_owned())?;
        let stop_requested = matches!(
            decision.state,
            DecisionState::Disabled | DecisionState::PausedWhilePluggedIn
        );
        if !stop_requested
            && self
                .temporary_plan
                .as_ref()
                .is_some_and(|plan| plan.owner.observation_unavailable(decision))
        {
            self.last_decision = Some(DecisionOutcome::without_power_plan(
                DecisionState::WaitingForObservation,
                "Waiting for required observations.",
            ));
            return Ok(false);
        }
        let Some(target_guid) = decision.power_plan_guid.clone() else {
            return self.restore_temporary_plan(now);
        };
        let temporary_effect = if decision.restore_previous_plan {
            TemporaryEffect::Acquire(TemporaryOwner::from_decision(decision)?)
        } else {
            TemporaryEffect::Release
        };
        if matches!(temporary_effect, TemporaryEffect::Acquire(_)) && self.temporary_plan.is_none()
        {
            // A cached match cannot establish the plan that preceded this episode.
            // Rebase external changes before deciding whether acquisition needs a switch.
            self.refresh_active_plan_for_status(now, true)?;
        }
        if self
            .current_guid
            .as_deref()
            .is_some_and(|current| same_guid(current, &target_guid))
        {
            match temporary_effect {
                TemporaryEffect::Acquire(owner) => {
                    if let Some(plan) = &mut self.temporary_plan {
                        plan.owner = owner;
                    }
                }
                TemporaryEffect::Release => self.temporary_plan = None,
                TemporaryEffect::Preserve => {}
            }
            self.clear_switch_failure(&target_guid);
            return Ok(false);
        }
        if retained_cpu_match {
            // A late read can invalidate the active plan after CPU Load chose to retain it.
            self.clear_ordinary_decision();
            return Ok(false);
        }
        if self.is_switch_suppressed(&target_guid)
            || self.last_switch_attempt.as_ref().is_some_and(|(guid, at)| {
                same_guid(guid, &target_guid)
                    && now.saturating_duration_since(*at) < SWITCH_RETRY_INTERVAL
            })
        {
            return Ok(false);
        }

        self.last_switch_attempt = Some((target_guid.clone(), now));
        match self.switch_active_verified(&target_guid, temporary_effect) {
            Ok(transition) => {
                self.clear_switch_failure(&target_guid);
                let applied = !same_guid(&transition.previous_guid, &transition.target_guid);
                if applied {
                    self.record_ordinary_switch(&transition, temporary_effect);
                }
                Ok(applied)
            }
            Err(error) => {
                self.record_switch_failure(&target_guid);
                Err(error)
            }
        }
    }

    fn restore_temporary_plan(&mut self, now: Instant) -> Result<bool, String> {
        let Some(plan) = self.temporary_plan.clone() else {
            return Ok(false);
        };
        let decision = self
            .last_decision
            .as_mut()
            .ok_or_else(|| "Temporary restoration has no power-plan decision.".to_owned())?;
        let previous_decision = decision.clone();
        decision.state = plan.owner.state();
        decision.rule_index = None;
        decision.power_plan_guid = Some(plan.original_guid.clone());
        decision.reason = format!(
            "{} no longer selects a plan; restoring the previous power plan.",
            plan.owner.label()
        );
        decision.restore_previous_plan = false;
        self.restoring_previous = true;
        if !same_guid(&plan.expected_guid, &plan.original_guid)
            && self.last_switch_attempt.as_ref().is_some_and(|(guid, at)| {
                same_guid(guid, &plan.original_guid)
                    && now.saturating_duration_since(*at) < SWITCH_RETRY_INTERVAL
            })
        {
            return Ok(false);
        }
        self.last_switch_attempt = Some((plan.original_guid.clone(), now));
        match self.restore_active_verified(
            &plan.expected_guid,
            &plan.original_guid,
            TemporaryEffect::Release,
        ) {
            Ok(restored) => {
                self.clear_switch_failure(&plan.original_guid);
                let applied = restored && !same_guid(&plan.expected_guid, &plan.original_guid);
                if !applied {
                    self.last_decision = Some(previous_decision);
                    self.restoring_previous = false;
                }
                Ok(applied)
            }
            Err(error) => {
                self.record_switch_failure(&plan.original_guid);
                Err(format!(
                    "Cannot restore the previous {} plan: {error}",
                    plan.owner.label()
                ))
            }
        }
    }

    pub(crate) fn reset_adaptive_demand(&mut self) {
        if let Some(plan) = &mut self.adaptive_plan {
            plan.lower_demand_since = None;
        }
    }

    pub(crate) fn reconcile_adaptive(
        &mut self,
        request: AdaptivePowerPlanRequest,
        now: Instant,
    ) -> Result<AdaptivePowerProfile, String> {
        if let Some(due) = self.setup_cleanup_due {
            if now < due {
                return Err("Adaptive plan setup cleanup is pending.".to_owned());
            }
            self.setup_cleanup_due = Some(now + SWITCH_RETRY_INTERVAL);
            self.release_adaptive(now)?;
        }
        self.refresh_active_plan_if_due(now)?;
        self.cleanup_inactive_adaptive_plan()?;

        if self.adaptive_plan.is_none() {
            if self.platform.recovery_helper_has_exited() {
                return Err(
                    "The recovery helper has exited; cannot create an Adaptive plan.".to_owned(),
                );
            }
            let original_guid = self.read_active_guid()?;
            self.observe_active_plan(&original_guid)?;
            let plan_guid = self.platform.duplicate_adaptive_plan(&original_guid)?;
            // Apply the restraint floor only after activation is verified.
            let (normal, _) = request.calibrated_values(request.profile);
            // Own the duplicate before even metadata or idle-state initialization can fail.
            // Activation failure can be uncertain; cleanup rechecks the actual active plan.
            self.adaptive_plan = Some(ActiveAdaptivePowerPlan {
                original_guid: original_guid.clone(),
                plan_guid: plan_guid.clone(),
                profile: request.profile,
                values: None,
                class1_core_parking: None,
                lower_demand_since: None,
                active: false,
            });
            self.setup_cleanup_due = Some(now + SWITCH_RETRY_INTERVAL);
            let transition = self
                .platform
                .initialize_adaptive_plan(&plan_guid, &original_guid)
                .and_then(|()| {
                    self.platform
                        .apply_processor_values(&plan_guid, normal, None)
                })
                .and_then(|()| self.switch_active_verified(&plan_guid, TemporaryEffect::Preserve));
            let transition = match transition {
                Ok(transition) => transition,
                Err(error) => {
                    return Err(adaptive_plan_setup_error(error, self.release_adaptive(now)));
                }
            };
            self.setup_cleanup_due = None;
            self.current_guid = Some(plan_guid.clone());
            self.last_verified_application = Some(plan_guid.clone());
            self.clear_decision_explanations();
            self.adaptive_plan = Some(ActiveAdaptivePowerPlan {
                original_guid: transition.previous_guid,
                plan_guid,
                profile: request.profile,
                values: Some(AdaptiveProcessorValues::applied(normal, normal)),
                class1_core_parking: None,
                lower_demand_since: None,
                active: true,
            });
        }

        let plan = self
            .adaptive_plan
            .as_mut()
            .ok_or_else(|| "Adaptive power plan was not initialized.".to_owned())?;
        let class1_result =
            plan.reconcile_class1_core_parking(&mut self.platform, request.restraint_core_parking);
        let lower_demand_elapsed = if request.profile < plan.profile {
            now.saturating_duration_since(*plan.lower_demand_since.get_or_insert(now))
        } else {
            plan.lower_demand_since = None;
            Duration::ZERO
        };
        let next_profile =
            adaptive_power_profile_transition(plan.profile, request.profile, lower_demand_elapsed);
        let (next_normal, next_values) = request.calibrated_values(next_profile);
        let normal_changed = next_profile != plan.profile
            || plan
                .values
                .as_ref()
                .is_none_or(|values| next_normal != values.normal);
        let state = plan.values.get_or_insert(AdaptiveProcessorValues {
            normal: next_normal,
            applied: None,
            restraint_core_parking_may_be_applied: false,
            normal_write_pending: false,
        });
        if Some(next_values) != state.applied {
            // A failed write may change either source slot before reaching activation.
            let previous = state.applied.take().filter(|_| !normal_changed);
            state.restraint_core_parking_may_be_applied |= next_values != next_normal;
            state.normal_write_pending |= normal_changed;
            self.platform
                .apply_processor_values(&plan.plan_guid, next_values, previous)?;
        }
        if normal_changed || state.normal_write_pending {
            plan.lower_demand_since = None;
        }
        plan.profile = next_profile;
        *state = AdaptiveProcessorValues::applied(next_normal, next_values);

        class1_result.map(|()| plan.profile)
    }

    pub(crate) fn clear_adaptive_restraint_core_parking(
        &mut self,
        now: Instant,
    ) -> Result<(), ActivePlanCheckError> {
        if !self
            .adaptive_plan
            .as_ref()
            .is_some_and(ActiveAdaptivePowerPlan::has_restraint_core_parking_overlay)
        {
            return Ok(());
        }
        self.refresh_active_plan_for_status(now, true)?;
        let Some(plan) = self.adaptive_plan.as_mut().filter(|plan| plan.active) else {
            return Ok(());
        };
        let class0_result = plan
            .values
            .as_mut()
            .filter(|state| state.restraint_core_parking_may_be_applied)
            .map_or(Ok(()), |state| {
                self.platform.apply_processor_values(
                    &plan.plan_guid,
                    state.normal,
                    state.applied.take(),
                )?;
                state.applied = Some(state.normal);
                state.restraint_core_parking_may_be_applied = false;
                Ok(())
            });
        class0_result
            .and(plan.reconcile_class1_core_parking(&mut self.platform, None))
            .map_err(ActivePlanCheckError::Operation)
    }

    pub(crate) fn release_adaptive(&mut self, now: Instant) -> Result<(), String> {
        self.refresh_active_plan(now)?;
        let Some(mut plan) = self.adaptive_plan.take() else {
            return Ok(());
        };

        if plan.active || self.setup_cleanup_due.is_some() {
            let current_matches = self
                .current_guid
                .as_deref()
                .is_some_and(|current| same_guid(current, &plan.plan_guid));
            if current_matches {
                match self.restore_active_verified(
                    &plan.plan_guid,
                    &plan.original_guid,
                    TemporaryEffect::Preserve,
                ) {
                    Ok(restored) => {
                        if restored {
                            self.current_guid = Some(plan.original_guid.clone());
                            self.last_verified_application = self.ordinary_expected_guid.clone();
                        }
                        plan.active = false;
                    }
                    Err(error) => {
                        self.adaptive_plan = Some(plan);
                        return Err(error);
                    }
                }
            } else {
                // An incomplete clone that was never activated does not break the
                // pre-existing ordinary plan's restoration chain.
                let untouched_source = !plan.active
                    && self.setup_cleanup_due.is_some()
                    && self
                        .current_guid
                        .as_deref()
                        .is_some_and(|current| same_guid(current, &plan.original_guid));
                if !untouched_source {
                    if let Err(error) = self.relinquish_ownership() {
                        self.adaptive_plan = Some(plan);
                        return Err(error);
                    }
                }
                plan.active = false;
            }
        }

        if let Err(error) = self.platform.delete_plan(&plan.plan_guid) {
            self.adaptive_plan = Some(plan);
            return Err(error);
        }
        self.setup_cleanup_due = None;
        Ok(())
    }

    pub(crate) fn shutdown(&mut self, now: Instant) -> Result<(), String> {
        let mut errors = Vec::new();
        if let Err(error) = self.release_adaptive(now) {
            errors.push(format!("restore adaptive power plan: {error}"));
        }
        if let Err(error) = self.restore_ordinary(now) {
            errors.push(format!("restore original power plan: {error}"));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    fn restore_ordinary(&mut self, now: Instant) -> Result<(), String> {
        self.refresh_active_plan(now)?;
        // The ordinary plan remains the Adaptive plan's baseline until that owner releases it.
        if self.adaptive_plan.as_ref().is_some_and(|plan| plan.active) {
            return Ok(());
        }
        let (Some(original_guid), Some(expected_guid)) = (
            self.ordinary_original_guid.clone(),
            self.ordinary_expected_guid.clone(),
        ) else {
            self.temporary_plan = None;
            self.clear_ordinary_ownership();
            return Ok(());
        };
        let current_matches = self
            .current_guid
            .as_deref()
            .is_some_and(|current| same_guid(current, &expected_guid));
        if !current_matches {
            self.clear_ordinary_ownership();
            return Ok(());
        }

        match self.restore_active_verified(
            &expected_guid,
            &original_guid,
            TemporaryEffect::Preserve,
        ) {
            Ok(restored) => {
                if restored {
                    self.current_guid = Some(original_guid);
                }
                self.last_verified_application = None;
                self.temporary_plan = None;
                self.clear_ordinary_ownership();
                Ok(())
            }
            Err(error) => Err(format!(
                "Cannot restore original power plan {original_guid}: {error}"
            )),
        }
    }

    fn refresh_active_plan_if_due(&mut self, now: Instant) -> Result<(), ActivePlanCheckError> {
        if let Some(error) = &self.local_restore_conflict {
            return Err(ActivePlanCheckError::Operation(error.clone()));
        }
        if self.ownership_release_pending
            || self.uncertain_switch.is_some()
            || self
                .next_active_plan_refresh
                .is_none_or(|refresh_at| now >= refresh_at)
        {
            self.refresh_active_plan(now)
        } else {
            Ok(())
        }
    }

    fn cleanup_inactive_adaptive_plan(&mut self) -> Result<(), String> {
        let Some(plan) = self.adaptive_plan.as_ref().filter(|plan| !plan.active) else {
            return Ok(());
        };
        if self.setup_cleanup_due.is_some() {
            return Ok(());
        }
        let guid = plan.plan_guid.clone();
        let actual = self.read_active_guid()?;
        if same_guid(&actual, &guid) {
            return Err("Inactive Adaptive plan is currently active; cleanup deferred.".to_owned());
        }
        self.platform.delete_plan(&guid)?;
        self.adaptive_plan = None;
        Ok(())
    }

    fn clear_ordinary_ownership(&mut self) {
        self.ordinary_original_guid = None;
        self.ordinary_expected_guid = None;
    }

    fn is_switch_suppressed(&self, target_guid: &str) -> bool {
        self.switch_failures
            .is_key_suppressed(&switch_failure_key(target_guid))
    }

    fn record_switch_failure(&mut self, target_guid: &str) {
        self.switch_failures
            .record_key_failure(&switch_failure_key(target_guid));
    }

    fn clear_switch_failure(&mut self, target_guid: &str) {
        self.switch_failures
            .clear_key_failure(&switch_failure_key(target_guid));
    }
}

struct SwitchTransition {
    previous_guid: String,
    target_guid: String,
}

#[derive(Debug, Clone)]
struct TemporaryPowerPlan {
    original_guid: String,
    expected_guid: String,
    owner: TemporaryOwner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemporaryOwner {
    Focus(Option<u32>),
    RunningApp,
    CpuLoad,
    ActivityIdle,
    ActivityActive,
    Time,
}

impl TemporaryOwner {
    fn from_decision(decision: &DecisionOutcome) -> Result<Self, String> {
        match decision.state {
            DecisionState::ByFocus => Ok(Self::Focus(decision.focus.process_id)),
            DecisionState::ByRunningApp => Ok(Self::RunningApp),
            DecisionState::ByCpuLoad => Ok(Self::CpuLoad),
            DecisionState::ByActivityIdle => Ok(Self::ActivityIdle),
            DecisionState::ByActivityActive => Ok(Self::ActivityActive),
            DecisionState::ByTime => Ok(Self::Time),
            _ => Err("Power-plan restoration was requested without a temporary owner.".into()),
        }
    }

    fn state(self) -> DecisionState {
        match self {
            Self::Focus(_) => DecisionState::ByFocus,
            Self::RunningApp => DecisionState::ByRunningApp,
            Self::CpuLoad => DecisionState::ByCpuLoad,
            Self::ActivityIdle => DecisionState::ByActivityIdle,
            Self::ActivityActive => DecisionState::ByActivityActive,
            Self::Time => DecisionState::ByTime,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Focus(_) => "By Focus",
            Self::RunningApp => "By Running App",
            Self::CpuLoad => "By CPU Load",
            Self::ActivityIdle | Self::ActivityActive => "By Activity",
            Self::Time => "By Time",
        }
    }

    fn observation_unavailable(self, decision: &DecisionOutcome) -> bool {
        let priority = |state| match state {
            DecisionState::ByFocus => 0,
            DecisionState::ByRunningApp => 1,
            DecisionState::ByCpuLoad => 2,
            DecisionState::ByActivityIdle | DecisionState::ByActivityActive => 3,
            DecisionState::ByTime => 4,
            _ => 5,
        };
        let selected_priority = priority(decision.state);
        if (!decision.running_app_known && selected_priority >= 1)
            || (!decision.cpu_load_known && selected_priority >= 2)
            || (!decision.activity_known && selected_priority >= 3)
        {
            return true;
        }
        match self {
            Self::Focus(process_id) => {
                decision.focus.enabled
                    && !decision.focus.known
                    && process_id
                        .zip(decision.focus.process_id)
                        .is_none_or(|(previous, current)| previous == current)
            }
            Self::RunningApp
            | Self::CpuLoad
            | Self::ActivityIdle
            | Self::ActivityActive
            | Self::Time => false,
        }
    }
}

#[derive(Clone, Copy)]
enum TemporaryEffect {
    Preserve,
    Acquire(TemporaryOwner),
    Release,
}

enum SwitchEffect {
    Automatic(TemporaryEffect),
    Manual,
}

struct UncertainSwitch<D> {
    transition: SwitchTransition,
    // A local restoration after confirmed helper exit can only wait for Windows readback.
    recovery: Option<D>,
    allow_previous: bool,
    effect: SwitchEffect,
}

#[derive(Debug)]
enum CompensationState {
    Previous,
    External(String),
    Uncertain,
}

struct SwitchAttemptFailure {
    detail: String,
    verified_target: bool,
}

struct SwitchFailure<D> {
    message: String,
    state: FailedSwitchState<D>,
}

enum FailedSwitchState<D> {
    Previous,
    External(String),
    Pending { recovery: D, allow_previous: bool },
}

fn begin_switch_if_needed<P: PowerPlanPlatform>(
    platform: &mut P,
    previous_guid: &str,
    target_guid: &str,
) -> Result<Option<P::RecoveryIntent>, String> {
    if same_guid(previous_guid, target_guid) {
        return Ok(None);
    }
    platform.begin_switch(previous_guid, target_guid).map(Some)
}

fn switch_from_verified<P: PowerPlanPlatform>(
    platform: &mut P,
    previous_guid: String,
    target_guid: &str,
    recovery: Option<P::RecoveryIntent>,
) -> Result<SwitchTransition, SwitchFailure<<P::RecoveryIntent as PowerPlanRecoveryIntent>::Deferred>>
{
    let Some(recovery) = recovery else {
        if !same_guid(&previous_guid, target_guid) {
            return Err(SwitchFailure {
                message: "Missing recovery intent for a power-plan change.".to_owned(),
                state: FailedSwitchState::Previous,
            });
        }
        return Ok(SwitchTransition {
            previous_guid,
            target_guid: target_guid.to_owned(),
        });
    };
    if let Err(error) = platform.set_active(target_guid) {
        return compensate_failed_switch(
            platform,
            &previous_guid,
            target_guid,
            recovery,
            format!("Power plan application failed: {error}"),
            None,
        );
    }
    match platform.active_guid() {
        Ok(actual_guid) if same_guid(&actual_guid, target_guid) => {
            if let Err((commit_error, recovery)) = recovery.commit() {
                // The helper may have already compacted this transition. Keep its
                // verified target in place: rolling back would make a committed
                // mismatch hide earlier baselines from crash recovery.
                return Err(SwitchFailure {
                    message: format!("Power-plan recovery commit failed: {commit_error}"),
                    state: FailedSwitchState::Pending {
                        recovery,
                        allow_previous: false,
                    },
                });
            }
            Ok(SwitchTransition {
                previous_guid,
                target_guid: target_guid.to_owned(),
            })
        }
        verification => {
            let verification_error = match &verification {
                Ok(actual_guid) => format!(
                    "Power plan verification expected {target_guid}, but Windows reported {actual_guid}."
                ),
                Err(error) => format!("Power plan verification failed: {error}"),
            };
            compensate_failed_switch(
                platform,
                &previous_guid,
                target_guid,
                recovery,
                verification_error,
                verification.ok(),
            )
        }
    }
}

fn compensate_failed_switch<P: PowerPlanPlatform>(
    platform: &mut P,
    previous_guid: &str,
    target_guid: &str,
    recovery: P::RecoveryIntent,
    operation_error: String,
    observed_guid: Option<String>,
) -> Result<SwitchTransition, SwitchFailure<<P::RecoveryIntent as PowerPlanRecoveryIntent>::Deferred>>
{
    let (compensation, state) =
        compensate_switch(platform, previous_guid, target_guid, observed_guid);
    let state = match state {
        CompensationState::Previous => {
            drop(recovery);
            FailedSwitchState::Previous
        }
        CompensationState::External(actual_guid) => {
            drop(recovery);
            FailedSwitchState::External(actual_guid)
        }
        CompensationState::Uncertain => FailedSwitchState::Pending {
            recovery: recovery.defer(),
            allow_previous: true,
        },
    };
    Err(SwitchFailure {
        message: compensated_switch_error(operation_error, compensation),
        state,
    })
}

fn compensate_switch<P: PowerPlanPlatform>(
    platform: &mut P,
    previous_guid: &str,
    target_guid: &str,
    observed_guid: Option<String>,
) -> (Result<(), String>, CompensationState) {
    // An observed external selection terminates this transaction's ownership.
    // Do not overwrite it even if another query would subsequently report our target.
    if let Some(actual_guid) = observed_guid {
        if !same_guid(&actual_guid, previous_guid) && !same_guid(&actual_guid, target_guid) {
            return (Ok(()), CompensationState::External(actual_guid));
        }
    }
    let actual_guid = match platform.active_guid() {
        Ok(actual_guid) => actual_guid,
        Err(error) => return (Err(error), CompensationState::Uncertain),
    };
    if same_guid(&actual_guid, previous_guid) {
        return (Ok(()), CompensationState::Previous);
    }
    if !same_guid(&actual_guid, target_guid) {
        return (Ok(()), CompensationState::External(actual_guid));
    }
    if let Err(error) = platform.set_active(previous_guid) {
        return (Err(error), CompensationState::Uncertain);
    }
    match platform.active_guid() {
        Ok(actual_guid) if same_guid(&actual_guid, previous_guid) => {
            (Ok(()), CompensationState::Previous)
        }
        Ok(actual_guid) if !same_guid(&actual_guid, target_guid) => {
            (Ok(()), CompensationState::External(actual_guid))
        }
        Ok(actual_guid) => (
            Err(format!("Power plan compensation expected {previous_guid}, but Windows reported {actual_guid}.")),
            CompensationState::Uncertain,
        ),
        Err(error) => (Err(error), CompensationState::Uncertain),
    }
}

fn same_guid(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn switch_failure_key(target_guid: &str) -> String {
    target_guid.trim().to_ascii_lowercase()
}

fn compensated_switch_error(operation_error: String, compensation: Result<(), String>) -> String {
    match compensation {
        Ok(()) => operation_error,
        Err(compensation_error) => {
            format!(
                "{operation_error} Restoring the previous plan also failed: {compensation_error}"
            )
        }
    }
}

fn adaptive_plan_setup_error(operation_error: String, cleanup: Result<(), String>) -> String {
    match cleanup {
        Ok(()) => operation_error,
        Err(cleanup_error) => {
            format!("{operation_error} Adaptive plan cleanup also failed: {cleanup_error}")
        }
    }
}

#[cfg(test)]
mod tests;
