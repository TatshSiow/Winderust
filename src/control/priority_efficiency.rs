use crate::platform::windows::process_properties::priority_efficiency::efficiency_mode_enabled;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Debug,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) use crate::platform::windows::priority_efficiency::PowerThrottlingState;

use crate::{
    backend::crash_recovery::{
        forget_power_throttling_change, forget_priority_class_change, record_process_change,
        recovery_helper_has_exited, ProcessValue, RecoveryIntent,
    },
    config::ProcessPrioritySetting,
    foreground::ProcessActionTarget,
    platform::windows::priority_efficiency::{
        self as windows_priority_efficiency, PowerThrottlingError,
    },
    process_values::AdaptiveRestraintState,
    win_util::WinHandle,
};

use super::process::{
    acquire_set_information, restore_process_property_without_journal, retained_process_error,
    ControlOwner, ProcessControlError, ProcessControlTarget, ProcessIdentity,
    ProcessPropertyOwnership as PropertyOwnership, ProcessTargetKey, ShutdownFailures,
};

#[cfg(test)]
pub(crate) use tests::EfficiencyVerificationFixture;

pub(crate) use crate::process_values::{PriorityClassPreservation, PriorityClassValue};

impl PriorityClassValue {
    pub(crate) const fn raw(self) -> u32 {
        match self {
            Self::Idle => windows_priority_efficiency::PRIORITY_IDLE,
            Self::BelowNormal => windows_priority_efficiency::PRIORITY_BELOW_NORMAL,
            Self::Normal => windows_priority_efficiency::PRIORITY_NORMAL,
            Self::AboveNormal => windows_priority_efficiency::PRIORITY_ABOVE_NORMAL,
            Self::High => windows_priority_efficiency::PRIORITY_HIGH,
            Self::Realtime => windows_priority_efficiency::PRIORITY_REALTIME,
        }
    }

    pub(crate) const fn from_raw(raw: u32) -> Option<Self> {
        match crate::platform::windows::process_properties::priority_efficiency::priority_setting(
            raw,
        ) {
            Some(setting) => Self::from_setting(setting),
            None => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PriorityClassClaim {
    pub(crate) target: ProcessControlTarget,
    pub(crate) owner: ControlOwner,
    pub(crate) priority: PriorityClassValue,
    pub(crate) preservation: PriorityClassPreservation,
}

#[derive(Debug, Clone)]
struct PowerThrottlingClaim {
    target: ProcessControlTarget,
    owner: ControlOwner,
    ignore_timer_resolution: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct EfficiencyModeClaim {
    pub(crate) target: ProcessControlTarget,
    pub(crate) owner: ControlOwner,
    pub(crate) ignore_timer_resolution: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessPropertyApplyOutcome {
    Applied,
    Unchanged,
    Preserved,
    Shadowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdaptiveRestraintPreflight {
    Eligible,
    Ineligible,
    BlockedBy(ControlOwner),
}

pub(crate) enum PriorityReplacement {
    Immediate(PriorityClassClaim),
    AfterSuppressionCheck(PriorityClassClaim),
}

pub(crate) struct DeferredPriority {
    claim: PriorityClassClaim,
    allow_cross_session: bool,
    release_power: bool,
}

#[derive(Default)]
pub(crate) struct ProcessPriorityResults {
    pub(crate) completed:
        BTreeMap<ProcessTargetKey, Result<ProcessPropertyApplyOutcome, ProcessControlError>>,
    pub(crate) deferred: BTreeMap<ProcessTargetKey, DeferredPriority>,
    pub(crate) release: Option<PriorityEfficiencyReleaseSummary>,
}

impl ProcessPriorityResults {
    pub(crate) fn is_empty(&self) -> bool {
        self.completed.is_empty() && self.deferred.is_empty()
    }
}

struct ProcessPriorityHandoff<'a> {
    active_targets: &'a BTreeSet<ProcessTargetKey>,
    has_stale_targets: Option<bool>,
    find: &'a mut dyn FnMut(&ProcessTargetKey, &PriorityClassClaim) -> Option<PriorityReplacement>,
    results: &'a mut ProcessPriorityResults,
    allow_cross_session: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PriorityEfficiencyReleaseFailure {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) property: &'static str,
    pub(crate) error: ProcessControlError,
}

#[derive(Debug, Default)]
pub(crate) struct PriorityEfficiencyReleaseSummary {
    pub(crate) restored_processes: usize,
    pub(crate) failures: Vec<PriorityEfficiencyReleaseFailure>,
}

#[derive(Default)]
pub(crate) struct PriorityEfficiencyReleaseRetries {
    pub(crate) process_priority_restored: Option<usize>,
    pub(crate) other: PriorityEfficiencyReleaseSummary,
    pub(crate) efficiency_mode: Option<PriorityEfficiencyReleaseSummary>,
    pub(crate) adaptive_restraint_power: Option<PriorityEfficiencyReleaseSummary>,
}

#[derive(Clone)]
struct PendingRelease {
    owner: ControlOwner,
    failure: PriorityEfficiencyReleaseFailure,
    adaptive_restraint: Option<ProcessIdentity>,
}

impl PowerThrottlingState {
    pub(crate) fn ignore_timer_resolution_enabled(self) -> bool {
        self.control_mask & windows_priority_efficiency::POWER_IGNORE_TIMER_RESOLUTION != 0
            && self.state_mask & windows_priority_efficiency::POWER_IGNORE_TIMER_RESOLUTION != 0
    }

    fn with_efficiency_enabled(self, ignore_timer_resolution: bool) -> Self {
        let previous_ignore = self.ignore_timer_resolution_enabled();
        let mut state = self;
        state.version = windows_priority_efficiency::POWER_CURRENT_VERSION;
        state.control_mask |= windows_priority_efficiency::POWER_EXECUTION_SPEED
            | windows_priority_efficiency::POWER_IGNORE_TIMER_RESOLUTION;
        state.state_mask |= windows_priority_efficiency::POWER_EXECUTION_SPEED;
        if ignore_timer_resolution || previous_ignore {
            state.state_mask |= windows_priority_efficiency::POWER_IGNORE_TIMER_RESOLUTION;
        } else {
            state.state_mask &= !windows_priority_efficiency::POWER_IGNORE_TIMER_RESOLUTION;
        }
        state
    }

    fn with_execution_speed_enabled(self) -> Self {
        let mut state = self;
        state.version = windows_priority_efficiency::POWER_CURRENT_VERSION;
        state.control_mask |= windows_priority_efficiency::POWER_EXECUTION_SPEED;
        state.state_mask |= windows_priority_efficiency::POWER_EXECUTION_SPEED;
        state
    }

    fn with_process_list_efficiency_disabled(self) -> Self {
        let mut state = self;
        state.version = windows_priority_efficiency::POWER_CURRENT_VERSION;
        state.control_mask |= windows_priority_efficiency::POWER_EXECUTION_SPEED;
        state.state_mask &= !windows_priority_efficiency::POWER_EXECUTION_SPEED;
        state
    }
}

#[derive(Clone)]
struct ManagedValue<T> {
    baseline: T,
    expected: T,
    owner: ControlOwner,
    process_list_efficiency: Option<bool>,
    apply_sequence: u64,
    ownership: PropertyOwnership,
}

impl<T> ManagedValue<T> {
    fn is_process_list_override(&self, efficiency: Option<bool>) -> bool {
        self.owner == ControlOwner::ProcessList && self.process_list_efficiency == efficiency
    }
}

#[derive(Clone, Copy)]
enum CompoundAction {
    Owner(ControlOwner),
    ProcessList(bool),
    RestoreProcessList(bool),
}

impl CompoundAction {
    fn owner(self) -> ControlOwner {
        match self {
            Self::Owner(owner) => owner,
            Self::ProcessList(_) | Self::RestoreProcessList(_) => ControlOwner::ProcessList,
        }
    }

    fn process_list_efficiency(self) -> Option<bool> {
        match self {
            Self::Owner(_) => None,
            Self::ProcessList(enabled) | Self::RestoreProcessList(enabled) => Some(enabled),
        }
    }
}

pub(crate) trait PriorityEfficiencyRecoveryIntent {
    fn commit(self) -> Result<(), String>;
    fn retain_pending(self, reason: &str) -> Result<(), String>;
    fn relinquish(self) -> Result<(), String>;
}

impl PriorityEfficiencyRecoveryIntent for RecoveryIntent {
    fn commit(self) -> Result<(), String> {
        RecoveryIntent::commit(self)
    }

    fn retain_pending(self, reason: &str) -> Result<(), String> {
        RecoveryIntent::retain_pending(self, reason)
    }

    fn relinquish(self) -> Result<(), String> {
        RecoveryIntent::relinquish_process(self)
    }
}

pub(crate) trait PriorityEfficiencyPlatform {
    type Process;
    type RecoveryIntent: PriorityEfficiencyRecoveryIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError>;
    fn query_priority(&mut self, process: &Self::Process) -> Result<u32, ProcessControlError>;
    fn query_power(
        &mut self,
        process: &Self::Process,
    ) -> Result<PowerThrottlingState, ProcessControlError>;
    fn begin_priority_change(
        &mut self,
        process: &Self::Process,
        original: u32,
        expected: u32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError>;
    fn recovery_helper_has_exited(&mut self) -> bool;
    fn begin_power_change(
        &mut self,
        process: &Self::Process,
        original: PowerThrottlingState,
        expected: PowerThrottlingState,
    ) -> Result<Self::RecoveryIntent, ProcessControlError>;
    fn apply_priority(
        &mut self,
        process: &Self::Process,
        priority: u32,
    ) -> Result<(), ProcessControlError>;
    fn apply_power(
        &mut self,
        process: &Self::Process,
        state: PowerThrottlingState,
    ) -> Result<(), ProcessControlError>;
    fn relinquish_priority(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError>;
    fn relinquish_power(&mut self, identity: &ProcessIdentity) -> Result<(), ProcessControlError>;
}

#[derive(Default)]
pub(crate) struct WindowsPriorityEfficiencyPlatform;

impl PriorityEfficiencyPlatform for WindowsPriorityEfficiencyPlatform {
    type Process = WinHandle;
    type RecoveryIntent = RecoveryIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
        acquire_set_information(target, allow_cross_session_process_control)
    }

    fn query_priority(&mut self, process: &Self::Process) -> Result<u32, ProcessControlError> {
        windows_priority_efficiency::query_priority(process)
            .map_err(|error| retained_process_error(process, ProcessControlError::from(error)))
    }

    fn query_power(
        &mut self,
        process: &Self::Process,
    ) -> Result<PowerThrottlingState, ProcessControlError> {
        windows_priority_efficiency::query_power(process)
            .map_err(|error| retained_process_error(process, power_throttling_error(error)))
    }

    fn begin_priority_change(
        &mut self,
        process: &Self::Process,
        original: u32,
        expected: u32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        record_process_change(
            process.raw(),
            ProcessValue::PriorityClass(original),
            ProcessValue::PriorityClass(expected),
        )
        .map_err(ProcessControlError::Recovery)
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        recovery_helper_has_exited()
    }

    fn begin_power_change(
        &mut self,
        process: &Self::Process,
        original: PowerThrottlingState,
        expected: PowerThrottlingState,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        record_process_change(
            process.raw(),
            ProcessValue::PowerThrottling {
                version: original.version,
                control_mask: original.control_mask,
                state_mask: original.state_mask,
            },
            ProcessValue::PowerThrottling {
                version: expected.version,
                control_mask: expected.control_mask,
                state_mask: expected.state_mask,
            },
        )
        .map_err(ProcessControlError::Recovery)
    }

    fn apply_priority(
        &mut self,
        process: &Self::Process,
        priority: u32,
    ) -> Result<(), ProcessControlError> {
        windows_priority_efficiency::set_priority(process, priority)
            .map_err(|error| retained_process_error(process, ProcessControlError::from(error)))
    }

    fn apply_power(
        &mut self,
        process: &Self::Process,
        state: PowerThrottlingState,
    ) -> Result<(), ProcessControlError> {
        windows_priority_efficiency::set_power(process, state)
            .map_err(|error| retained_process_error(process, power_throttling_error(error)))
    }

    fn relinquish_priority(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        forget_priority_class_change(identity.id, identity.creation_time)
            .map_err(ProcessControlError::Recovery)
    }

    fn relinquish_power(&mut self, identity: &ProcessIdentity) -> Result<(), ProcessControlError> {
        forget_power_throttling_change(identity.id, identity.creation_time)
            .map_err(ProcessControlError::Recovery)
    }
}

pub(crate) struct PriorityEfficiencyController<
    P: PriorityEfficiencyPlatform = WindowsPriorityEfficiencyPlatform,
> {
    platform: P,
    priority_claims: BTreeMap<ControlOwner, BTreeMap<ProcessTargetKey, PriorityClassClaim>>,
    adaptive_priority_yields: BTreeSet<ProcessTargetKey>,
    adaptive_power_external_yields: BTreeSet<ProcessTargetKey>,
    adaptive_power_needs_reconciliation: bool,
    power_claims: BTreeMap<ControlOwner, BTreeMap<ProcessTargetKey, PowerThrottlingClaim>>,
    managed_priorities: BTreeMap<ProcessIdentity, ManagedValue<u32>>,
    managed_power: BTreeMap<ProcessIdentity, ManagedValue<PowerThrottlingState>>,
    pending_priority_releases: BTreeMap<ProcessTargetKey, PendingRelease>,
    pending_power_releases: BTreeMap<ProcessTargetKey, PendingRelease>,
    release_retry_at: Option<Instant>,
    next_apply_sequence: u64,
}

impl Default for PriorityEfficiencyController {
    fn default() -> Self {
        Self::with_platform(WindowsPriorityEfficiencyPlatform)
    }
}

impl<P: PriorityEfficiencyPlatform> PriorityEfficiencyController<P> {
    fn with_platform(platform: P) -> Self {
        Self {
            platform,
            priority_claims: BTreeMap::new(),
            adaptive_priority_yields: BTreeSet::new(),
            adaptive_power_external_yields: BTreeSet::new(),
            adaptive_power_needs_reconciliation: false,
            power_claims: BTreeMap::new(),
            managed_priorities: BTreeMap::new(),
            managed_power: BTreeMap::new(),
            pending_priority_releases: BTreeMap::new(),
            pending_power_releases: BTreeMap::new(),
            release_retry_at: None,
            next_apply_sequence: 1,
        }
    }

    fn next_sequence(&mut self) -> u64 {
        let sequence = self.next_apply_sequence;
        self.next_apply_sequence = self.next_apply_sequence.wrapping_add(1).max(1);
        sequence
    }

    pub(crate) fn adaptive_restraint_preflight(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
        desired: Option<PriorityClassValue>,
        protect_non_normal_priority: bool,
    ) -> Result<AdaptiveRestraintPreflight, ProcessControlError> {
        use AdaptiveRestraintPreflight::{BlockedBy, Eligible, Ineligible};

        let key = target.key();
        let effective = self
            .effective_priority_claim(&key)
            .map(|claim| (claim.owner, claim.priority));
        if self.adaptive_priority_yields.contains(&key)
            || self.pending_priority_releases.contains_key(&key)
        {
            return Ok(Ineligible);
        }
        if let Some((owner, _)) =
            effective.filter(|(owner, _)| *owner != ControlOwner::AdaptiveEngine)
        {
            return Ok(BlockedBy(owner));
        }
        let (identity, process) = self
            .platform
            .open(target, allow_cross_session_process_control)?;
        let current = self.platform.query_priority(&process)?;
        if self.adaptive_priority_changed(&identity, current) {
            self.adaptive_priority_yields.insert(key);
            return Ok(Ineligible);
        }
        let normal = PriorityClassValue::Normal.raw();
        let eligible = |baseline| {
            if protect_non_normal_priority {
                baseline == normal
            } else {
                adaptive_baseline_eligible(PriorityClassValue::from_raw(baseline), desired)
            }
        };
        let allowed = self
            .managed_priorities
            .get(&identity)
            .filter(|managed| managed.expected == current)
            .map_or(eligible(current), |managed| {
                eligible(managed.baseline)
                    && match managed.owner {
                        ControlOwner::ProcessList => {
                            current == normal && managed.baseline == normal
                        }
                        ControlOwner::AdaptiveEngine => {
                            managed.ownership == PropertyOwnership::Verified
                                && effective.is_some_and(|(_, priority)| priority.raw() == current)
                        }
                        _ => false,
                    }
            });
        Ok(if allowed { Eligible } else { Ineligible })
    }

    pub(crate) fn adaptive_restraint_restore_pending(
        &self,
        id: u32,
        creation_time: u64,
        executable_path: &Path,
    ) -> bool {
        !self.pending_priority_releases.is_empty()
            && self
                .pending_priority_releases
                .get(&ProcessTargetKey::new(id, creation_time, executable_path))
                .is_some_and(|release| release.owner == ControlOwner::AdaptiveEngine)
    }

    pub(crate) fn apply_adaptive_restraint_power(
        &mut self,
        target: ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let owner = ControlOwner::AdaptiveEngine;
        let key = target.key();
        if self.pending_power_releases.contains_key(&key)
            || self.adaptive_power_external_yields.contains(&key)
            || self.effective_power_claim(&key).is_some()
        {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }
        let Some(expected) = self.expected_adaptive_priority(&key) else {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        };
        let (identity, process) = self
            .platform
            .open(&target, allow_cross_session_process_control)?;
        if !self.verified_adaptive_priority(&identity, expected) {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }
        let current_priority = self.platform.query_priority(&process)?;
        if current_priority != expected {
            self.rebase_broken_priority(&identity, current_priority)?;
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }

        self.relinquish_stale_power_identities(&identity)?;
        let current = self.platform.query_power(&process)?;
        let external_change = self
            .managed_power
            .get(&identity)
            .is_some_and(|managed| managed.owner == owner && managed.expected != current);
        if external_change {
            self.adaptive_power_external_yields.insert(key.clone());
            self.adaptive_power_needs_reconciliation = true;
        }
        self.rebase_broken_power(&identity, current)?;
        if external_change {
            return Ok(ProcessPropertyApplyOutcome::Preserved);
        }
        if self
            .managed_power
            .get(&identity)
            .is_some_and(|managed| managed.owner != owner)
        {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }
        if current.control_mask & windows_priority_efficiency::POWER_EXECUTION_SPEED != 0 {
            let outcome = if current.execution_speed_enabled() {
                ProcessPropertyApplyOutcome::Unchanged
            } else {
                ProcessPropertyApplyOutcome::Preserved
            };
            return Ok(outcome);
        }

        let desired = current.with_execution_speed_enabled();
        let result = self.apply_power_value(identity.clone(), &process, current, desired, owner);
        if let Some(managed) = self.managed_power.get(&identity) {
            self.adaptive_power_needs_reconciliation = true;
            if let Some(error) = result
                .as_ref()
                .err()
                .filter(|_| managed.ownership != PropertyOwnership::Verified)
            {
                self.defer_power_release(
                    owner,
                    &key,
                    release_failure_for_identity(&identity, "Power Throttling", error.clone()),
                );
            }
        }
        result
    }

    fn expected_adaptive_priority(&self, key: &ProcessTargetKey) -> Option<u32> {
        if self.adaptive_priority_yields.contains(key)
            || self.pending_priority_releases.contains_key(key)
        {
            return None;
        }
        self.effective_priority_claim(key)
            .filter(|claim| claim.owner == ControlOwner::AdaptiveEngine)
            .map(|claim| claim.priority.raw())
    }

    fn verified_adaptive_priority(&self, identity: &ProcessIdentity, expected: u32) -> bool {
        self.managed_priorities
            .get(identity)
            .is_some_and(|managed| {
                managed.owner == ControlOwner::AdaptiveEngine
                    && managed.ownership == PropertyOwnership::Verified
                    && managed.expected == expected
                    && verified_priority_reduction(managed.baseline, expected)
            })
    }

    pub(crate) fn apply_priority_claim(
        &mut self,
        claim: PriorityClassClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        validate_priority_owner(claim.owner)?;
        let owner = claim.owner;
        let key = claim.target.key();
        let previous = self
            .priority_claims
            .entry(owner)
            .or_default()
            .insert(key.clone(), claim);
        let Some(effective) = self.effective_priority_claim(&key).cloned() else {
            return Err(ProcessControlError::Failed(
                "Process Priority claim arbitration failed.".to_owned(),
            ));
        };
        if effective.owner != owner {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }
        let result = self.apply_effective_priority(effective, allow_cross_session_process_control);
        if result.is_err() {
            restore_claim(&mut self.priority_claims, owner, key, previous);
        }
        result
    }

    pub(crate) fn apply_efficiency_claim(
        &mut self,
        claim: EfficiencyModeClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        if claim.owner != ControlOwner::EfficiencyMode {
            return Err(ProcessControlError::Failed(
                "Only Efficiency Mode can submit an automatic Efficiency Mode claim.".to_owned(),
            ));
        }
        let key = claim.target.key();
        let priority_claim = PriorityClassClaim {
            target: claim.target.clone(),
            owner: claim.owner,
            priority: PriorityClassValue::Idle,
            preservation: PriorityClassPreservation::Exact,
        };
        let power_claim = PowerThrottlingClaim {
            target: claim.target,
            owner: claim.owner,
            ignore_timer_resolution: claim.ignore_timer_resolution,
        };
        let previous_priority = self
            .priority_claims
            .entry(claim.owner)
            .or_default()
            .insert(key.clone(), priority_claim.clone());
        let previous_power = self
            .power_claims
            .entry(claim.owner)
            .or_default()
            .insert(key.clone(), power_claim.clone());
        let is_effective = self
            .effective_priority_claim(&key)
            .is_some_and(|effective| effective.owner == claim.owner)
            && self
                .effective_power_claim(&key)
                .is_some_and(|effective| effective.owner == claim.owner);
        if !is_effective {
            return Ok(ProcessPropertyApplyOutcome::Shadowed);
        }
        let result = self.apply_compound(
            priority_claim,
            power_claim,
            allow_cross_session_process_control,
        );
        if result.is_err() {
            restore_claim(
                &mut self.priority_claims,
                claim.owner,
                key.clone(),
                previous_priority,
            );
            restore_claim(&mut self.power_claims, claim.owner, key, previous_power);
        } else {
            if self
                .pending_priority_releases
                .get(&key)
                .is_some_and(|entry| entry.owner == claim.owner)
            {
                self.pending_priority_releases.remove(&key);
            }
            if self.pending_power_releases.get(&key).is_some_and(|entry| {
                matches!(
                    entry.owner,
                    ControlOwner::EfficiencyMode | ControlOwner::AdaptiveEngine
                )
            }) {
                self.pending_power_releases.remove(&key);
            }
        }
        result
    }

    pub(crate) fn apply_process_list_priority(
        &mut self,
        target: &ProcessActionTarget,
        priority: ProcessPrioritySetting,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let priority = PriorityClassValue::from_setting(priority).filter(|priority| {
            matches!(
                priority,
                PriorityClassValue::Idle
                    | PriorityClassValue::BelowNormal
                    | PriorityClassValue::Normal
                    | PriorityClassValue::AboveNormal
            )
        });
        let priority = priority.ok_or_else(|| {
            ProcessControlError::Unavailable(
                "This priority is not available as a Process List action.".to_owned(),
            )
        })?;
        let target = ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let key = target.key();
        let outcome = self.apply_effective_priority(
            PriorityClassClaim {
                target,
                owner: ControlOwner::ProcessList,
                priority,
                preservation: PriorityClassPreservation::Exact,
            },
            allow_cross_session_process_control,
        )?;
        self.note_manual_priority(key);
        Ok(outcome)
    }

    pub(crate) fn apply_process_list_efficiency_mode(
        &mut self,
        target: &ProcessActionTarget,
        enabled: bool,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let control_target =
            ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let (identity, process) = self
            .platform
            .open(&control_target, allow_cross_session_process_control)?;
        self.relinquish_stale_priority_identities(&identity)?;
        self.relinquish_stale_power_identities(&identity)?;
        let current_priority = self.platform.query_priority(&process)?;
        if current_priority == windows_priority_efficiency::PRIORITY_REALTIME {
            return Err(ProcessControlError::AccessDenied(
                "Realtime processes are not changed by Process List actions.".to_owned(),
            ));
        }
        let current_power = self.platform.query_power(&process)?;
        self.rebase_broken_priority(&identity, current_priority)?;
        self.rebase_broken_power(&identity, current_power)?;

        let priority_baseline = self
            .managed_priorities
            .get(&identity)
            .map_or(current_priority, |managed| managed.baseline);
        let power_baseline = self
            .managed_power
            .get(&identity)
            .map_or(current_power, |managed| managed.baseline);
        let desired_priority = if enabled {
            windows_priority_efficiency::PRIORITY_IDLE
        } else if self
            .managed_priorities
            .get(&identity)
            .is_some_and(|managed| managed.owner == ControlOwner::ProcessList)
        {
            priority_baseline
        } else {
            windows_priority_efficiency::PRIORITY_NORMAL
        };
        let desired_power = if enabled {
            power_baseline.with_execution_speed_enabled()
        } else if self
            .managed_power
            .get(&identity)
            .is_some_and(|managed| managed.owner == ControlOwner::ProcessList)
        {
            power_baseline
        } else {
            current_power.with_process_list_efficiency_disabled()
        };

        let outcome = self.apply_compound_values(
            identity,
            process,
            current_priority,
            current_power,
            desired_priority,
            desired_power,
            CompoundAction::ProcessList(enabled),
        )?;
        let key = control_target.key();
        if self.pending_power_releases.get(&key).is_some_and(|entry| {
            matches!(
                entry.owner,
                ControlOwner::AdaptiveEngine | ControlOwner::ProcessList
            )
        }) {
            self.pending_power_releases.remove(&key);
        }
        self.note_manual_priority(key);
        Ok(outcome)
    }

    pub(crate) fn restore_process_list_priority(
        &mut self,
        target: &ProcessActionTarget,
        expected: ProcessPrioritySetting,
        allow: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<bool, ProcessControlError> {
        let Some(expected) =
            PriorityClassValue::from_setting(expected).map(PriorityClassValue::raw)
        else {
            return Ok(false);
        };
        let target = ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let Some((identity, process)) = self.open_process_list_restore(&target, allow)? else {
            return Ok(false);
        };
        if !self
            .managed_priorities
            .get(&identity)
            .is_some_and(|value| value.is_process_list_override(None) && value.expected == expected)
        {
            return Ok(false);
        }
        let result = match self.release_open_priority(&identity, &process) {
            Err(ProcessControlError::ProcessExited) => {
                self.forget_released_priority(&identity).map(|()| false)
            }
            result => result,
        };
        let key = identity.key();
        match result {
            Ok(restored) => {
                self.managed_priorities.remove(&identity);
                self.pending_priority_releases.remove(&key);
                Ok(restored)
            }
            Err(error) => {
                self.defer_priority_release(
                    ControlOwner::ProcessList,
                    &key,
                    release_failure_for_identity(&identity, "Process Priority", error.clone()),
                    None,
                );
                Err(error)
            }
        }
    }

    pub(crate) fn restore_process_list_efficiency_mode(
        &mut self,
        target: &ProcessActionTarget,
        expected: bool,
        allow: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<bool, ProcessControlError> {
        let target = ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let Some((identity, process)) = self.open_process_list_restore(&target, allow)? else {
            return Ok(false);
        };
        let priority = self.platform.query_priority(&process)?;
        let power = self.platform.query_power(&process)?;
        if efficiency_mode_enabled(priority, power) != expected {
            return Ok(false);
        }
        let mut priority_baseline = None;
        if let Some(value) = self
            .managed_priorities
            .get(&identity)
            .filter(|value| value.is_process_list_override(Some(expected)))
        {
            if value.expected == priority {
                priority_baseline = Some(value.baseline);
            } else {
                self.rebase_broken_priority(&identity, priority)?;
            }
        }
        let mut power_baseline = None;
        if let Some(value) = self
            .managed_power
            .get(&identity)
            .filter(|value| value.is_process_list_override(Some(expected)))
        {
            if value.expected == power {
                power_baseline = Some(value.baseline);
            } else {
                self.rebase_broken_power(&identity, power)?;
            }
        }
        if priority_baseline.is_none() && power_baseline.is_none() {
            return Ok(false);
        }
        let result = self.apply_compound_values(
            identity.clone(),
            process,
            priority,
            power,
            priority_baseline.unwrap_or(priority),
            power_baseline.unwrap_or(power),
            CompoundAction::RestoreProcessList(expected),
        );
        let key = identity.key();
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                // The compound transition may have verified only one baseline.
                // Finish both owned releases through the usual verified retry path.
                if priority_baseline.is_some() {
                    self.defer_priority_release(
                        ControlOwner::ProcessList,
                        &key,
                        release_failure_for_identity(&identity, "Process Priority", error.clone()),
                        None,
                    );
                }
                if power_baseline.is_some() {
                    self.defer_power_release(
                        ControlOwner::ProcessList,
                        &key,
                        release_failure_for_identity(&identity, "Power Throttling", error.clone()),
                    );
                }
                return Err(error);
            }
        };
        if priority_baseline.is_some() {
            self.managed_priorities.remove(&identity);
            self.pending_priority_releases.remove(&key);
        }
        if power_baseline.is_some() {
            self.managed_power.remove(&identity);
            self.pending_power_releases.remove(&key);
        }
        Ok(outcome == ProcessPropertyApplyOutcome::Applied)
    }

    fn open_process_list_restore(
        &mut self,
        target: &ProcessControlTarget,
        allow: bool,
    ) -> Result<Option<(ProcessIdentity, P::Process)>, ProcessControlError> {
        match self.platform.open(target, allow) {
            Ok(opened) => Ok(Some(opened)),
            Err(ProcessControlError::ProcessExited) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn note_manual_priority(&mut self, key: ProcessTargetKey) {
        if self
            .pending_priority_releases
            .get(&key)
            .is_some_and(|entry| entry.owner == ControlOwner::ProcessList)
        {
            self.pending_priority_releases.remove(&key);
        }
        if self
            .priority_claims
            .get(&ControlOwner::AdaptiveEngine)
            .is_some_and(|claims| claims.contains_key(&key))
        {
            self.adaptive_priority_yields.insert(key);
        }
    }

    fn apply_compound(
        &mut self,
        priority_claim: PriorityClassClaim,
        power_claim: PowerThrottlingClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let (identity, process) = self
            .platform
            .open(&priority_claim.target, allow_cross_session_process_control)?;
        self.relinquish_stale_priority_identities(&identity)?;
        self.relinquish_stale_power_identities(&identity)?;
        let current_priority = self.platform.query_priority(&process)?;
        let current_power = self.platform.query_power(&process)?;
        self.rebase_broken_priority(&identity, current_priority)?;
        self.rebase_broken_power(&identity, current_power)?;
        let power_baseline = self
            .managed_power
            .get(&identity)
            .map_or(current_power, |managed| managed.baseline);
        let desired_priority = priority_claim.priority.raw();
        let desired_power =
            power_baseline.with_efficiency_enabled(power_claim.ignore_timer_resolution);
        self.apply_compound_values(
            identity,
            process,
            current_priority,
            current_power,
            desired_priority,
            desired_power,
            CompoundAction::Owner(priority_claim.owner),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the compound transition keeps both observed and desired property values explicit"
    )]
    fn apply_compound_values(
        &mut self,
        identity: ProcessIdentity,
        process: P::Process,
        current_priority: u32,
        current_power: PowerThrottlingState,
        desired_priority: u32,
        desired_power: PowerThrottlingState,
        action: CompoundAction,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let owner = action.owner();
        let process_list_efficiency = action.process_list_efficiency();
        let restoring = matches!(action, CompoundAction::RestoreProcessList(_));
        let previous_priority_managed = self.managed_priorities.get(&identity).cloned();
        let previous_power_managed = self.managed_power.get(&identity).cloned();
        let priority_baseline = previous_priority_managed
            .as_ref()
            .map_or(current_priority, |managed| managed.baseline);
        let power_baseline = previous_power_managed
            .as_ref()
            .map_or(current_power, |managed| managed.baseline);

        let power_changed = current_power != desired_power;
        if power_changed {
            let sequence = self.next_sequence();
            match apply_power_transition(&mut self.platform, &process, current_power, desired_power)
            {
                Ok(()) => {
                    self.managed_power.insert(
                        identity.clone(),
                        ManagedValue {
                            baseline: power_baseline,
                            expected: desired_power,
                            owner,
                            process_list_efficiency,
                            apply_sequence: sequence,
                            ownership: PropertyOwnership::Verified,
                        },
                    );
                }
                Err(failure) => {
                    return Err(self.finish_power_failure(
                        identity,
                        power_baseline,
                        desired_power,
                        action,
                        sequence,
                        previous_power_managed,
                        failure,
                    ));
                }
            }
        } else if let Some(mut managed) = previous_power_managed.clone().filter(|_| !restoring) {
            managed.owner = owner;
            managed.process_list_efficiency = process_list_efficiency;
            managed.expected = desired_power;
            self.managed_power.insert(identity.clone(), managed);
        }

        let priority_changed = current_priority != desired_priority;
        let mut keep_managed_compound = false;
        let priority_result = if priority_changed {
            let sequence = self.next_sequence();
            match apply_priority_transition(
                &mut self.platform,
                &process,
                current_priority,
                desired_priority,
            ) {
                Ok(()) => {
                    self.managed_priorities.insert(
                        identity.clone(),
                        ManagedValue {
                            baseline: priority_baseline,
                            expected: desired_priority,
                            owner,
                            process_list_efficiency,
                            apply_sequence: sequence,
                            ownership: PropertyOwnership::Verified,
                        },
                    );
                    Ok(())
                }
                Err(failure) => {
                    keep_managed_compound = failure.status.blocks_compound_rollback();
                    Err(self.finish_priority_failure(
                        identity.clone(),
                        priority_baseline,
                        desired_priority,
                        action,
                        sequence,
                        previous_priority_managed.clone(),
                        failure,
                    ))
                }
            }
        } else {
            if let Some(mut managed) = previous_priority_managed.clone().filter(|_| !restoring) {
                // An unchanged standalone Process Priority choice keeps its
                // own restore behavior even when Efficiency Mode touches power.
                if managed.owner != ControlOwner::ProcessList
                    || managed.process_list_efficiency.is_some()
                {
                    managed.process_list_efficiency = process_list_efficiency;
                }
                managed.owner = owner;
                managed.expected = desired_priority;
                self.managed_priorities.insert(identity.clone(), managed);
            }
            Ok(())
        };

        if let Err(priority_error) = priority_result {
            if keep_managed_compound || priority_error == ProcessControlError::ProcessExited {
                // A committed or pending transition still owns either property's
                // baseline. Leave the ledgers for recovery or exact exit cleanup.
                return Err(priority_error);
            }
            if power_changed {
                let rollback_previous = self.managed_power.get(&identity).cloned();
                let rollback_sequence = self.next_sequence();
                let rollback = match self.platform.query_power(&process) {
                    Ok(actual) if actual == desired_power => apply_power_transition(
                        &mut self.platform,
                        &process,
                        desired_power,
                        current_power,
                    ),
                    Ok(actual) => Err(transition_relinquished(
                        "Power Throttling",
                        actual,
                        self.platform
                            .relinquish_power(&identity)
                            .map_err(|error| error.to_string()),
                    )),
                    Err(error) => Err(transition_rejected(error)),
                };
                match rollback {
                    Ok(()) => restore_managed_snapshot(
                        &mut self.managed_power,
                        identity,
                        previous_power_managed,
                    ),
                    Err(failure) => {
                        let error = self.finish_power_failure(
                            identity,
                            power_baseline,
                            current_power,
                            action,
                            rollback_sequence,
                            rollback_previous,
                            failure,
                        );
                        if error == ProcessControlError::ProcessExited {
                            return Err(error);
                        }
                        return Err(priority_error
                            .with_rollback_error("Efficiency Mode rollback also failed", error));
                    }
                }
            } else {
                restore_managed_snapshot(&mut self.managed_power, identity, previous_power_managed);
            }
            return Err(priority_error);
        }

        Ok(if power_changed || priority_changed {
            ProcessPropertyApplyOutcome::Applied
        } else {
            ProcessPropertyApplyOutcome::Unchanged
        })
    }

    fn apply_effective_priority(
        &mut self,
        claim: PriorityClassClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        if claim.owner == ControlOwner::AdaptiveEngine
            && self.adaptive_priority_yields.contains(&claim.target.key())
        {
            return Ok(ProcessPropertyApplyOutcome::Preserved);
        }
        let (identity, process) = self
            .platform
            .open(&claim.target, allow_cross_session_process_control)?;
        self.relinquish_stale_priority_identities(&identity)?;
        let current = self.platform.query_priority(&process)?;
        if claim.owner == ControlOwner::AdaptiveEngine
            && self.adaptive_priority_changed(&identity, current)
        {
            self.adaptive_priority_yields.insert(claim.target.key());
            self.rebase_broken_priority(&identity, current)?;
            return Ok(ProcessPropertyApplyOutcome::Preserved);
        }
        self.rebase_broken_priority(&identity, current)?;
        if claim.owner == ControlOwner::AdaptiveEngine
            && self
                .managed_priorities
                .get(&identity)
                .is_some_and(|managed| {
                    let normal = PriorityClassValue::Normal.raw();
                    managed.owner == ControlOwner::ProcessList
                        && (current != normal || managed.baseline != normal)
                })
        {
            return Ok(ProcessPropertyApplyOutcome::Preserved);
        }
        let managed = self.managed_priorities.remove(&identity);
        let baseline = managed.as_ref().map_or(current, |managed| managed.baseline);
        let desired = claim.priority.raw();
        if priority_is_preserved(claim.preservation, baseline, desired) {
            if let Some(managed) = managed {
                self.managed_priorities.insert(identity.clone(), managed);
                self.release_priority_identity(&identity)?;
                self.managed_priorities.remove(&identity);
            }
            return Ok(ProcessPropertyApplyOutcome::Preserved);
        }
        if current == desired {
            if let Some(mut managed) = managed {
                if claim.owner.is_automatic() || managed.owner == ControlOwner::AdaptiveEngine {
                    managed.owner = claim.owner;
                    managed.process_list_efficiency = None;
                }
                managed.expected = current;
                self.managed_priorities.insert(identity, managed);
            }
            return Ok(ProcessPropertyApplyOutcome::Unchanged);
        }

        let sequence = self.next_sequence();
        match apply_priority_transition(&mut self.platform, &process, current, desired) {
            Ok(()) => {
                self.managed_priorities.insert(
                    identity,
                    ManagedValue {
                        baseline,
                        expected: desired,
                        owner: claim.owner,
                        process_list_efficiency: None,
                        apply_sequence: sequence,
                        ownership: PropertyOwnership::Verified,
                    },
                );
                Ok(ProcessPropertyApplyOutcome::Applied)
            }
            Err(failure) => Err(self.finish_priority_failure(
                identity,
                baseline,
                desired,
                CompoundAction::Owner(claim.owner),
                sequence,
                managed,
                failure,
            )),
        }
    }

    fn apply_effective_power(
        &mut self,
        claim: PowerThrottlingClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let (identity, process) = self
            .platform
            .open(&claim.target, allow_cross_session_process_control)?;
        self.relinquish_stale_power_identities(&identity)?;
        let current = self.platform.query_power(&process)?;
        self.rebase_broken_power(&identity, current)?;
        let baseline = self
            .managed_power
            .get(&identity)
            .map_or(current, |managed| managed.baseline);
        let desired = baseline.with_efficiency_enabled(claim.ignore_timer_resolution);
        self.apply_power_value(identity, &process, current, desired, claim.owner)
    }

    fn apply_power_value(
        &mut self,
        identity: ProcessIdentity,
        process: &P::Process,
        current: PowerThrottlingState,
        desired: PowerThrottlingState,
        owner: ControlOwner,
    ) -> Result<ProcessPropertyApplyOutcome, ProcessControlError> {
        let managed = self.managed_power.remove(&identity);
        let baseline = managed.as_ref().map_or(current, |managed| managed.baseline);
        if current == desired {
            if let Some(mut managed) = managed {
                if owner.is_automatic() || managed.owner == ControlOwner::ProcessList {
                    managed.owner = owner;
                    managed.process_list_efficiency = None;
                }
                managed.expected = current;
                self.managed_power.insert(identity, managed);
            }
            return Ok(ProcessPropertyApplyOutcome::Unchanged);
        }

        let sequence = self.next_sequence();
        match apply_power_transition(&mut self.platform, process, current, desired) {
            Ok(()) => {
                self.managed_power.insert(
                    identity,
                    ManagedValue {
                        baseline,
                        expected: desired,
                        owner,
                        process_list_efficiency: None,
                        apply_sequence: sequence,
                        ownership: PropertyOwnership::Verified,
                    },
                );
                Ok(ProcessPropertyApplyOutcome::Applied)
            }
            Err(failure) => Err(self.finish_power_failure(
                identity,
                baseline,
                desired,
                CompoundAction::Owner(owner),
                sequence,
                managed,
                failure,
            )),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "failure handling must retain the exact baseline, expected value, owner, and prior ledger entry"
    )]
    fn finish_priority_failure(
        &mut self,
        identity: ProcessIdentity,
        baseline: u32,
        desired: u32,
        action: CompoundAction,
        sequence: u64,
        previous: Option<ManagedValue<u32>>,
        failure: TransitionFailure,
    ) -> ProcessControlError {
        if action.owner() == ControlOwner::AdaptiveEngine && failure.status.lost_ownership() {
            self.adaptive_priority_yields.insert(identity.key());
        }
        if let Some(ownership) = failure.status.pending_ownership() {
            self.managed_priorities.insert(
                identity,
                ManagedValue {
                    baseline,
                    expected: desired,
                    owner: action.owner(),
                    process_list_efficiency: action.process_list_efficiency(),
                    apply_sequence: sequence,
                    ownership,
                },
            );
        } else if failure.status == TransitionStatus::Relinquished {
            self.managed_priorities.remove(&identity);
        } else if let Some(previous) = previous {
            self.managed_priorities.insert(identity, previous);
        }
        failure.error
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "failure handling must retain the exact baseline, expected value, owner, and prior ledger entry"
    )]
    fn finish_power_failure(
        &mut self,
        identity: ProcessIdentity,
        baseline: PowerThrottlingState,
        desired: PowerThrottlingState,
        action: CompoundAction,
        sequence: u64,
        previous: Option<ManagedValue<PowerThrottlingState>>,
        failure: TransitionFailure,
    ) -> ProcessControlError {
        if let Some(ownership) = failure.status.pending_ownership() {
            self.managed_power.insert(
                identity,
                ManagedValue {
                    baseline,
                    expected: desired,
                    owner: action.owner(),
                    process_list_efficiency: action.process_list_efficiency(),
                    apply_sequence: sequence,
                    ownership,
                },
            );
        } else if failure.status == TransitionStatus::Relinquished {
            self.managed_power.remove(&identity);
        } else if let Some(previous) = previous {
            self.managed_power.insert(identity, previous);
        }
        failure.error
    }

    fn adaptive_priority_changed(&self, identity: &ProcessIdentity, current: u32) -> bool {
        self.managed_priorities
            .get(identity)
            .is_some_and(|managed| {
                managed.owner == ControlOwner::AdaptiveEngine && managed.expected != current
            })
    }

    fn rebase_broken_priority(
        &mut self,
        identity: &ProcessIdentity,
        current: u32,
    ) -> Result<(), ProcessControlError> {
        if let Some(managed) = self.managed_priorities.get_mut(identity).filter(|managed| {
            managed.ownership == PropertyOwnership::RelinquishPending || managed.expected != current
        }) {
            managed.ownership.note_failed_forget();
            self.platform.relinquish_priority(identity)?;
            self.managed_priorities.remove(identity);
        }
        Ok(())
    }

    fn rebase_broken_power(
        &mut self,
        identity: &ProcessIdentity,
        current: PowerThrottlingState,
    ) -> Result<(), ProcessControlError> {
        if let Some(managed) = self.managed_power.get_mut(identity).filter(|managed| {
            managed.ownership == PropertyOwnership::RelinquishPending || managed.expected != current
        }) {
            managed.ownership.note_failed_forget();
            self.platform.relinquish_power(identity)?;
            self.managed_power.remove(identity);
        }
        Ok(())
    }

    fn relinquish_stale_priority_identities(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        for stale_identity in identity.stale_identities(&self.managed_priorities) {
            self.platform.relinquish_priority(&stale_identity)?;
            self.managed_priorities.remove(&stale_identity);
        }
        Ok(())
    }

    fn relinquish_stale_power_identities(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        for stale_identity in identity.stale_identities(&self.managed_power) {
            self.platform.relinquish_power(&stale_identity)?;
            self.managed_power.remove(&stale_identity);
        }
        Ok(())
    }

    pub(crate) fn release_guarded_process_list(
        &mut self,
        guard: &crate::config::ProcessGuardSettings,
    ) -> PriorityEfficiencyReleaseSummary {
        let priority_keys = self
            .managed_priorities
            .iter()
            .filter(|(identity, managed)| {
                managed.owner == ControlOwner::ProcessList && guard.excludes(&identity.name)
            })
            .map(|(identity, _)| identity.key())
            .collect::<Vec<_>>();
        let power_keys = self
            .managed_power
            .iter()
            .filter(|(identity, managed)| {
                managed.owner == ControlOwner::ProcessList && guard.excludes(&identity.name)
            })
            .map(|(identity, _)| identity.key())
            .collect::<Vec<_>>();
        let mut summary = PriorityEfficiencyReleaseSummary::default();
        for key in priority_keys {
            self.priority_claims.retain(|_, claims| {
                claims.remove(&key);
                !claims.is_empty()
            });
            self.reconcile_priority_key(ControlOwner::ProcessList, &key, &mut summary, None);
        }
        for key in power_keys {
            self.power_claims.retain(|_, claims| {
                claims.remove(&key);
                !claims.is_empty()
            });
            self.reconcile_power_key(ControlOwner::ProcessList, &key, &mut summary);
        }
        summary
    }

    pub(crate) fn release_priority_policy_except(
        &mut self,
        owner: ControlOwner,
        active_targets: &BTreeSet<ProcessTargetKey>,
    ) -> PriorityEfficiencyReleaseSummary {
        let stale_keys = stale_policy_keys(
            &self.priority_claims,
            &self.managed_priorities,
            &self.pending_priority_releases,
            owner,
            active_targets,
        );
        remove_claim_keys(&mut self.priority_claims, owner, &stale_keys);
        let mut summary = PriorityEfficiencyReleaseSummary::default();
        for key in stale_keys {
            self.reconcile_priority_key(owner, &key, &mut summary, None);
        }
        summary
    }

    pub(crate) fn reconcile_adaptive_restraint_targets(
        &mut self,
        active_targets: &BTreeSet<ProcessTargetKey>,
        qualified_episodes: &BTreeSet<ProcessTargetKey>,
    ) -> PriorityEfficiencyReleaseSummary {
        self.adaptive_priority_yields
            .retain(|key| qualified_episodes.contains(key));
        self.release_priority_policy_except(ControlOwner::AdaptiveEngine, active_targets)
    }

    pub(crate) fn has_adaptive_restraint_power_state(&self) -> bool {
        self.adaptive_power_needs_reconciliation
    }

    pub(crate) fn release_adaptive_restraint_power_except(
        &mut self,
        active_targets: &BTreeSet<ProcessTargetKey>,
    ) -> PriorityEfficiencyReleaseSummary {
        let mut summary = PriorityEfficiencyReleaseSummary::default();
        if !self.adaptive_power_needs_reconciliation {
            return summary;
        }
        if !self.adaptive_power_external_yields.is_empty() {
            self.adaptive_power_external_yields = self
                .adaptive_restraint_processes()
                .filter(|(_, state)| *state == AdaptiveRestraintState::Verified)
                .map(|(identity, _)| identity.key())
                .filter(|key| self.adaptive_power_external_yields.contains(key))
                .collect();
        }
        let owner = ControlOwner::AdaptiveEngine;
        let mut still_active = false;
        let stale = self
            .managed_power
            .iter()
            .filter_map(|(identity, managed)| {
                if managed.owner != owner {
                    return None;
                }
                let key = identity.key();
                if self.pending_power_releases.contains_key(&key) {
                    return None;
                }
                if active_targets.contains(&key)
                    && self
                        .expected_adaptive_priority(&key)
                        .is_some_and(|expected| self.verified_adaptive_priority(identity, expected))
                {
                    still_active = true;
                    return None;
                }
                Some(key)
            })
            .collect::<Vec<_>>();
        for key in stale {
            self.reconcile_power_key(owner, &key, &mut summary);
        }
        self.adaptive_power_needs_reconciliation = still_active
            || !self.adaptive_power_external_yields.is_empty()
            || self
                .adaptive_restraint_power_release_failures()
                .next()
                .is_some();
        summary
    }

    pub(crate) fn release_efficiency_policy_except(
        &mut self,
        owner: ControlOwner,
        active_targets: &BTreeSet<ProcessTargetKey>,
    ) -> PriorityEfficiencyReleaseSummary {
        self.release_efficiency(owner, active_targets, None)
    }

    pub(crate) fn release_efficiency_policy_except_with_process_priority(
        &mut self,
        active_targets: &BTreeSet<ProcessTargetKey>,
        active_priority_targets: &BTreeSet<ProcessTargetKey>,
        mut find: impl FnMut(&ProcessTargetKey, &PriorityClassClaim) -> Option<PriorityReplacement>,
        results: &mut ProcessPriorityResults,
        allow_cross_session_process_control: bool,
    ) -> PriorityEfficiencyReleaseSummary {
        self.release_efficiency(
            ControlOwner::EfficiencyMode,
            active_targets,
            Some(&mut ProcessPriorityHandoff {
                active_targets: active_priority_targets,
                has_stale_targets: None,
                find: &mut find,
                results,
                allow_cross_session: allow_cross_session_process_control,
            }),
        )
    }

    fn release_efficiency(
        &mut self,
        owner: ControlOwner,
        active_targets: &BTreeSet<ProcessTargetKey>,
        mut handoff: Option<&mut ProcessPriorityHandoff<'_>>,
    ) -> PriorityEfficiencyReleaseSummary {
        let priority_keys = stale_policy_keys(
            &self.priority_claims,
            &self.managed_priorities,
            &self.pending_priority_releases,
            owner,
            active_targets,
        );
        let power_keys = stale_policy_keys(
            &self.power_claims,
            &self.managed_power,
            &self.pending_power_releases,
            owner,
            active_targets,
        );
        if let Some(handoff) = &handoff {
            // Both owners are withdrawing these exact keys. Do not expose a previous
            // Process Priority claim while releasing Efficiency Mode. Any failure
            // belongs to Efficiency Mode. The handoff guard below still checks
            // remaining Process Priority releases for possible sibling suppression.
            if let Some(claims) = self.priority_claims.get_mut(&ControlOwner::ProcessPriority) {
                for key in priority_keys.difference(handoff.active_targets) {
                    claims.remove(key);
                }
                if claims.is_empty() {
                    self.priority_claims.remove(&ControlOwner::ProcessPriority);
                }
            }
        }
        remove_claim_keys(&mut self.priority_claims, owner, &priority_keys);
        remove_claim_keys(&mut self.power_claims, owner, &power_keys);
        let mut summary = PriorityEfficiencyReleaseSummary::default();
        for key in priority_keys.union(&power_keys) {
            let before = summary.restored_processes;
            if priority_keys.contains(key) {
                self.reconcile_priority_key(owner, key, &mut summary, handoff.as_deref_mut());
                if let Some(deferred) = handoff
                    .as_mut()
                    .and_then(|h| h.results.deferred.get_mut(key))
                {
                    // Finish the pair together, in the usual priority then power order.
                    deferred.release_power = power_keys.contains(key);
                    continue;
                }
            }
            if power_keys.contains(key) {
                self.reconcile_power_key(owner, key, &mut summary);
            }
            summary.restored_processes = before
                + usize::from(
                    summary.restored_processes > before && !self.release_pending_for(owner, key),
                );
        }
        summary
    }

    pub(crate) fn release_all_priority_policy(
        &mut self,
        owner: ControlOwner,
    ) -> PriorityEfficiencyReleaseSummary {
        if owner == ControlOwner::AdaptiveEngine {
            self.adaptive_priority_yields.clear();
        }
        self.release_priority_policy_except(owner, &BTreeSet::new())
    }

    pub(crate) fn release_all_efficiency_policy(
        &mut self,
        owner: ControlOwner,
    ) -> PriorityEfficiencyReleaseSummary {
        self.release_efficiency_policy_except(owner, &BTreeSet::new())
    }

    fn reconcile_priority_key(
        &mut self,
        owner: ControlOwner,
        key: &ProcessTargetKey,
        summary: &mut PriorityEfficiencyReleaseSummary,
        handoff: Option<&mut ProcessPriorityHandoff<'_>>,
    ) {
        let identity = key.managed_identity(&self.managed_priorities).cloned();
        let was_adaptive_restraint = identity.as_ref().is_some_and(|identity| {
            self.managed_priorities
                .get(identity)
                .is_some_and(|managed| managed.owner == ControlOwner::AdaptiveEngine)
        });
        let failures = summary.failures.len();
        self.reconcile_priority_key_once(owner, key, identity.as_ref(), summary, handoff);
        if let Some(failure) = summary.failures.get(failures) {
            let adaptive_restraint = if was_adaptive_restraint {
                identity
            } else {
                self.pending_priority_releases
                    .get_mut(key)
                    .and_then(|pending| pending.adaptive_restraint.take())
            };
            self.defer_priority_release(owner, key, failure.clone(), adaptive_restraint);
        } else {
            self.pending_priority_releases.remove(key);
        }
    }

    fn defer_priority_release(
        &mut self,
        owner: ControlOwner,
        key: &ProcessTargetKey,
        failure: PriorityEfficiencyReleaseFailure,
        adaptive_restraint: Option<ProcessIdentity>,
    ) {
        if self.pending_priority_releases.is_empty() && self.pending_power_releases.is_empty() {
            self.release_retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
        self.pending_priority_releases.insert(
            key.clone(),
            PendingRelease {
                owner,
                failure,
                adaptive_restraint,
            },
        );
    }

    fn reconcile_priority_key_once(
        &mut self,
        releasing_owner: ControlOwner,
        key: &ProcessTargetKey,
        identity: Option<&ProcessIdentity>,
        summary: &mut PriorityEfficiencyReleaseSummary,
        handoff: Option<&mut ProcessPriorityHandoff<'_>>,
    ) {
        let managed = identity.and_then(|id| self.managed_priorities.get(id));
        let was_owned = managed.is_some_and(|managed| managed.owner == releasing_owner);
        if releasing_owner == ControlOwner::ProcessList && !was_owned {
            return;
        }
        if let Some(claim) = self
            .effective_priority_claim(key)
            .filter(|_| releasing_owner != ControlOwner::ProcessList)
            .cloned()
        {
            let replacement = handoff
                .filter(|_| {
                    was_owned
                        && claim.owner == ControlOwner::ProcessPriority
                        && !self.pending_priority_releases.contains_key(key)
                        && !self.pending_power_releases.contains_key(key)
                        && managed
                            .is_some_and(|value| value.ownership == PropertyOwnership::Verified)
                })
                .and_then(|handoff| {
                    // A failed Process Priority release can suppress a sibling before its turn.
                    let stale = *handoff.has_stale_targets.get_or_insert_with(|| {
                        !stale_policy_keys(
                            &self.priority_claims,
                            &self.managed_priorities,
                            &self.pending_priority_releases,
                            ControlOwner::ProcessPriority,
                            handoff.active_targets,
                        )
                        .is_empty()
                    });
                    let (next, defer) = match (handoff.find)(key, &claim)? {
                        PriorityReplacement::Immediate(next) => (next, stale),
                        PriorityReplacement::AfterSuppressionCheck(next) => (next, true),
                    };
                    let changed =
                        next.priority != claim.priority || next.preservation != claim.preservation;
                    (next.owner == claim.owner
                        && next.target == claim.target
                        && (!defer || changed))
                        .then_some((handoff, next, defer))
                });
            let result = if let Some((handoff, next, defer)) = replacement {
                // The verified selection supersedes this exact shadow, even if an
                // earlier sibling will suppress its replacement. Keep ownership
                // until the ordered pass either applies the claim or releases it.
                restore_claim(&mut self.priority_claims, claim.owner, key.clone(), None);
                if defer {
                    handoff.results.deferred.insert(
                        key.clone(),
                        DeferredPriority {
                            claim: next,
                            allow_cross_session: handoff.allow_cross_session,
                            release_power: false,
                        },
                    );
                    return;
                }
                let result = self.apply_priority_claim(next, handoff.allow_cross_session);
                handoff
                    .results
                    .completed
                    .insert(key.clone(), result.clone());
                result
            } else {
                self.apply_effective_priority(claim.clone(), true)
            };
            self.record_priority_reconciliation(
                result,
                &claim.target,
                identity,
                was_owned,
                summary,
            );
            return;
        }
        let Some(identity) = identity else {
            return;
        };
        if self
            .managed_priorities
            .get(identity)
            .is_some_and(|managed| {
                !managed.owner.is_automatic() && releasing_owner != ControlOwner::ProcessList
            })
        {
            return;
        }
        match self.release_priority_identity(identity) {
            Ok(restored) => {
                summary.restored_processes += usize::from(restored);
                self.managed_priorities.remove(identity);
            }
            Err(ProcessControlError::ProcessExited) => {
                self.drop_exited_priority(Some(identity), summary)
            }
            Err(error) => summary.failures.push(release_failure_for_identity(
                identity,
                "Process Priority",
                error,
            )),
        }
    }

    fn record_priority_reconciliation(
        &mut self,
        result: Result<ProcessPropertyApplyOutcome, ProcessControlError>,
        target: &ProcessControlTarget,
        identity: Option<&ProcessIdentity>,
        was_owned: bool,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) {
        match result {
            Ok(_) => summary.restored_processes += usize::from(was_owned),
            Err(ProcessControlError::ProcessExited) => self.drop_exited_priority(identity, summary),
            Err(error) => summary.failures.push(release_failure_for_target(
                target,
                "Process Priority",
                error,
            )),
        }
    }

    pub(crate) fn finish_deferred_priority(
        &mut self,
        deferred: DeferredPriority,
        authorized: bool,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) -> Option<Result<ProcessPropertyApplyOutcome, ProcessControlError>> {
        let owner = ControlOwner::EfficiencyMode;
        let DeferredPriority {
            claim,
            allow_cross_session,
            release_power,
        } = deferred;
        let key = claim.target.key();
        let before = summary.restored_processes;
        let outcome = if authorized {
            let failures = summary.failures.len();
            let identity = key.managed_identity(&self.managed_priorities).cloned();
            let result = self.apply_priority_claim(claim.clone(), allow_cross_session);
            self.record_priority_reconciliation(
                result.clone(),
                &claim.target,
                identity.as_ref(),
                true,
                summary,
            );
            if let Some(failure) = summary.failures.get(failures) {
                self.defer_priority_release(owner, &key, failure.clone(), None);
            }
            Some(result)
        } else {
            self.reconcile_priority_key(owner, &key, summary, None);
            None
        };
        if release_power {
            self.reconcile_power_key(owner, &key, summary);
        }
        summary.restored_processes = before
            + usize::from(
                summary.restored_processes > before && !self.release_pending_for(owner, &key),
            );
        outcome
    }

    fn reconcile_power_key(
        &mut self,
        owner: ControlOwner,
        key: &ProcessTargetKey,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) {
        let failures = summary.failures.len();
        self.reconcile_power_key_once(owner, key, summary);
        if let Some(failure) = summary.failures.get(failures) {
            self.defer_power_release(owner, key, failure.clone());
        } else {
            self.pending_power_releases.remove(key);
        }
    }

    fn defer_power_release(
        &mut self,
        owner: ControlOwner,
        key: &ProcessTargetKey,
        failure: PriorityEfficiencyReleaseFailure,
    ) {
        if self.pending_priority_releases.is_empty() && self.pending_power_releases.is_empty() {
            self.release_retry_at = Some(Instant::now() + Duration::from_secs(1));
        }
        self.pending_power_releases.insert(
            key.clone(),
            PendingRelease {
                owner,
                failure,
                adaptive_restraint: None,
            },
        );
    }

    fn reconcile_power_key_once(
        &mut self,
        releasing_owner: ControlOwner,
        key: &ProcessTargetKey,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) {
        let identity = key.managed_identity(&self.managed_power).cloned();
        let was_owned = identity.as_ref().is_some_and(|identity| {
            self.managed_power
                .get(identity)
                .is_some_and(|managed| managed.owner == releasing_owner)
        });
        if releasing_owner == ControlOwner::ProcessList && !was_owned {
            return;
        }
        let fallback_claim = match releasing_owner {
            ControlOwner::AdaptiveEngine if !was_owned => {
                return;
            }
            ControlOwner::AdaptiveEngine | ControlOwner::ProcessList => None,
            _ => self.effective_power_claim(key).cloned(),
        };
        if let Some(claim) = fallback_claim {
            match self.apply_effective_power(claim.clone(), true) {
                Ok(_) => summary.restored_processes += usize::from(was_owned),
                Err(ProcessControlError::ProcessExited) => {
                    self.drop_exited_power(identity.as_ref(), summary)
                }
                Err(error) => summary.failures.push(release_failure_for_target(
                    &claim.target,
                    "Power Throttling",
                    error,
                )),
            }
            return;
        }
        let Some(identity) = identity else {
            return;
        };
        if self.managed_power.get(&identity).is_some_and(|managed| {
            !managed.owner.is_automatic() && releasing_owner != ControlOwner::ProcessList
        }) {
            return;
        }
        match self.release_power_identity(&identity) {
            Ok(restored) => {
                summary.restored_processes += usize::from(restored);
                self.managed_power.remove(&identity);
            }
            Err(ProcessControlError::ProcessExited) => {
                self.drop_exited_power(Some(&identity), summary)
            }
            Err(error) => summary.failures.push(release_failure_for_identity(
                &identity,
                "Power Throttling",
                error,
            )),
        }
    }

    fn release_priority_identity(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<bool, ProcessControlError> {
        let (_, process) = self.platform.open(&identity.target(), true)?;
        self.release_open_priority(identity, &process)
    }

    fn forget_released_priority(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        match self.platform.relinquish_priority(identity) {
            // Only the confirmed exit of the retained helper makes a failed Forget final.
            Err(_) if self.platform.recovery_helper_has_exited() => Ok(()),
            result => result,
        }
    }

    fn release_open_priority(
        &mut self,
        identity: &ProcessIdentity,
        process: &P::Process,
    ) -> Result<bool, ProcessControlError> {
        let Some(managed) = self.managed_priorities.get(identity).cloned() else {
            return Ok(false);
        };
        if managed.ownership == PropertyOwnership::RelinquishPending {
            return self
                .finish_priority_relinquishment(identity)
                .map(|()| false);
        }
        let current = self.platform.query_priority(process)?;
        let mut ownership = managed.ownership;
        if ownership.observe_release(current, managed.expected, managed.baseline) {
            return Ok(true);
        }
        if let Some(owned) = self.managed_priorities.get_mut(identity) {
            owned.ownership = ownership;
        }
        if ownership == PropertyOwnership::Unconfirmed
            && current != managed.baseline
            && self.platform.recovery_helper_has_exited()
        {
            return Err(ProcessControlError::Failed(
                "Process Priority restoration remains unconfirmed.".to_owned(),
            ));
        }
        if current != managed.expected || current == managed.baseline {
            return self
                .finish_priority_relinquishment(identity)
                .map(|()| false);
        }
        let transition =
            match self
                .platform
                .begin_priority_change(process, current, managed.baseline)
            {
                Ok(intent) => apply_journaled_priority_transition(
                    &mut self.platform,
                    process,
                    current,
                    managed.baseline,
                    intent,
                ),
                Err(ProcessControlError::ProcessExited) => {
                    Err(transition_rejected(ProcessControlError::ProcessExited))
                }
                Err(_)
                    if ownership == PropertyOwnership::Verified
                        && self.platform.recovery_helper_has_exited() =>
                {
                    let result = restore_process_property_without_journal(
                        &mut self.platform,
                        &mut ownership,
                        managed.expected,
                        managed.baseline,
                        "Process Priority",
                        |platform| platform.query_priority(process),
                        |platform, value| platform.apply_priority(process, value),
                    );
                    if let Some(owned) = self.managed_priorities.get_mut(identity) {
                        owned.ownership = ownership;
                    }
                    return result;
                }
                Err(error) => Err(transition_rejected(error)),
            };
        match transition {
            Ok(()) => Ok(true),
            // Preserve a confirmed exit; otherwise recheck for exit during restoration.
            Err(failure)
                if failure.error == ProcessControlError::ProcessExited
                    || matches!(
                        self.platform.open(&identity.target(), true),
                        Err(ProcessControlError::ProcessExited)
                    ) =>
            {
                Err(ProcessControlError::ProcessExited)
            }
            Err(failure) if failure.status == TransitionStatus::CommitUnconfirmed => {
                match self.platform.relinquish_priority(identity) {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        if let Some(managed) = self.managed_priorities.get_mut(identity) {
                            managed.expected = managed.baseline;
                        }
                        Err(ProcessControlError::Recovery(format!(
                            "{} Recovery journal relinquish failed: {error}.",
                            failure.error
                        )))
                    }
                }
            }
            Err(failure) => finish_failed_release(&mut self.managed_priorities, identity, failure),
        }
    }

    fn finish_priority_relinquishment(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        if let Err(error) = self.platform.relinquish_priority(identity) {
            if !self.platform.recovery_helper_has_exited() {
                if let Some(managed) = self.managed_priorities.get_mut(identity) {
                    managed.ownership.note_failed_forget();
                }
                return Err(error);
            }
        }
        Ok(())
    }

    fn release_power_identity(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<bool, ProcessControlError> {
        let Some(managed) = self.managed_power.get(identity).cloned() else {
            return Ok(false);
        };
        let (_, process) = self.platform.open(&identity.target(), true)?;
        if managed.ownership == PropertyOwnership::RelinquishPending {
            return self.finish_power_relinquishment(identity).map(|()| false);
        }
        let current = self.platform.query_power(&process)?;
        let mut ownership = managed.ownership;
        if ownership.observe_release(current, managed.expected, managed.baseline) {
            return Ok(true);
        }
        if let Some(owned) = self.managed_power.get_mut(identity) {
            owned.ownership = ownership;
        }
        if ownership == PropertyOwnership::Unconfirmed
            && current != managed.baseline
            && self.platform.recovery_helper_has_exited()
        {
            return Err(ProcessControlError::Failed(
                "Power Throttling restoration remains unconfirmed.".to_owned(),
            ));
        }
        if current != managed.expected || current == managed.baseline {
            return self.finish_power_relinquishment(identity).map(|()| false);
        }
        let transition = match self
            .platform
            .begin_power_change(&process, current, managed.baseline)
        {
            Ok(intent) => apply_journaled_power_transition(
                &mut self.platform,
                &process,
                current,
                managed.baseline,
                intent,
            ),
            Err(_)
                if ownership == PropertyOwnership::Verified
                    && self.platform.recovery_helper_has_exited() =>
            {
                let result = restore_process_property_without_journal(
                    &mut self.platform,
                    &mut ownership,
                    managed.expected,
                    managed.baseline,
                    "Power Throttling",
                    |platform| platform.query_power(&process),
                    |platform, value| platform.apply_power(&process, value),
                );
                if let Some(owned) = self.managed_power.get_mut(identity) {
                    owned.ownership = ownership;
                }
                return result;
            }
            Err(error) => Err(transition_rejected(error)),
        };
        match transition {
            Ok(()) => Ok(true),
            // Preserve a confirmed exit; otherwise recheck for exit during restoration.
            Err(failure)
                if failure.error == ProcessControlError::ProcessExited
                    || matches!(
                        self.platform.open(&identity.target(), true),
                        Err(ProcessControlError::ProcessExited)
                    ) =>
            {
                Err(ProcessControlError::ProcessExited)
            }
            Err(failure) if failure.status == TransitionStatus::CommitUnconfirmed => {
                match self.platform.relinquish_power(identity) {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        if let Some(managed) = self.managed_power.get_mut(identity) {
                            managed.expected = managed.baseline;
                        }
                        Err(ProcessControlError::Recovery(format!(
                            "{} Recovery journal relinquish failed: {error}.",
                            failure.error
                        )))
                    }
                }
            }
            Err(failure) => finish_failed_release(&mut self.managed_power, identity, failure),
        }
    }

    fn finish_power_relinquishment(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        if let Err(error) = self.platform.relinquish_power(identity) {
            if !self.platform.recovery_helper_has_exited() {
                if let Some(managed) = self.managed_power.get_mut(identity) {
                    managed.ownership.note_failed_forget();
                }
                return Err(error);
            }
        }
        Ok(())
    }

    fn drop_exited_priority(
        &mut self,
        identity: Option<&ProcessIdentity>,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) {
        let Some(identity) = identity else {
            return;
        };
        match self.forget_released_priority(identity) {
            Ok(()) => {
                self.managed_priorities.remove(identity);
            }
            Err(error) => summary.failures.push(release_failure_for_identity(
                identity,
                "Process Priority",
                error,
            )),
        }
    }

    fn drop_exited_power(
        &mut self,
        identity: Option<&ProcessIdentity>,
        summary: &mut PriorityEfficiencyReleaseSummary,
    ) {
        let Some(identity) = identity else {
            return;
        };
        match self.finish_power_relinquishment(identity) {
            Ok(()) => {
                self.managed_power.remove(identity);
            }
            Err(error) => summary.failures.push(release_failure_for_identity(
                identity,
                "Power Throttling",
                error,
            )),
        }
    }

    pub(crate) fn policy_managed_process_count(&self, owner: ControlOwner) -> usize {
        self.policy_managed_processes(owner).count()
    }

    pub(crate) fn has_adaptive_restraint_claims(&self) -> bool {
        self.priority_claims
            .contains_key(&ControlOwner::AdaptiveEngine)
    }

    pub(crate) fn has_policy_claims(&self) -> bool {
        self.priority_claims
            .values()
            .any(|claims| !claims.is_empty())
            || self.power_claims.values().any(|claims| !claims.is_empty())
    }

    pub(crate) fn adaptive_restraint_processes(
        &self,
    ) -> impl Iterator<Item = (&ProcessIdentity, AdaptiveRestraintState)> + Clone {
        let pending = self
            .pending_priority_releases
            .values()
            .filter_map(|release| {
                release
                    .adaptive_restraint
                    .as_ref()
                    .map(|identity| (identity, AdaptiveRestraintState::RestorationPending))
            });
        let managed = self
            .managed_priorities
            .iter()
            .filter_map(|(identity, managed)| {
                if managed.owner != ControlOwner::AdaptiveEngine {
                    return None;
                }
                if let Some(release) = identity.target_entry(&self.pending_priority_releases) {
                    // The pending release already carries this exact process.
                    return release
                        .adaptive_restraint
                        .is_none()
                        .then_some((identity, AdaptiveRestraintState::RestorationPending));
                }
                if managed.ownership != PropertyOwnership::Verified {
                    return Some((identity, AdaptiveRestraintState::ConfirmationPending));
                }
                let effective = priority_owner_precedence()
                    .iter()
                    .find_map(|owner| identity.target_entry(self.priority_claims.get(owner)?))?;
                (effective.owner == ControlOwner::AdaptiveEngine
                    && managed.expected == effective.priority.raw()
                    && verified_priority_reduction(managed.baseline, managed.expected))
                .then_some((identity, AdaptiveRestraintState::Verified))
            });
        pending.chain(managed)
    }

    pub(crate) fn policy_managed_processes(
        &self,
        owner: ControlOwner,
    ) -> impl Iterator<Item = &ProcessIdentity> {
        let priorities = self
            .managed_priorities
            .iter()
            .filter(move |(_, managed)| managed.owner == owner)
            .map(|(identity, _)| identity);
        let power_only = self
            .managed_power
            .iter()
            .filter(move |(identity, managed)| {
                managed.owner == owner
                    && self
                        .managed_priorities
                        .get(*identity)
                        .is_none_or(|priority| priority.owner != owner)
            })
            .map(|(identity, _)| identity);
        priorities.chain(power_only)
    }

    pub(crate) fn release_retry_delay(&self, now: Instant) -> Option<Duration> {
        if self.pending_priority_releases.is_empty() && self.pending_power_releases.is_empty() {
            return None;
        }
        self.release_retry_at
            .map(|due| due.saturating_duration_since(now))
    }

    pub(crate) fn process_priority_release_failures(
        &self,
    ) -> impl Iterator<Item = &PriorityEfficiencyReleaseFailure> {
        self.pending_priority_releases
            .values()
            .filter(|entry| entry.owner == ControlOwner::ProcessPriority)
            .map(|entry| &entry.failure)
    }

    pub(crate) fn efficiency_mode_release_failures(
        &self,
    ) -> impl Iterator<Item = &PriorityEfficiencyReleaseFailure> {
        self.pending_priority_releases
            .values()
            .chain(self.pending_power_releases.values())
            .filter(|entry| entry.owner == ControlOwner::EfficiencyMode)
            .map(|entry| &entry.failure)
    }

    pub(crate) fn adaptive_restraint_power_release_failures(
        &self,
    ) -> impl Iterator<Item = &PriorityEfficiencyReleaseFailure> {
        self.pending_power_releases
            .values()
            .filter(|entry| entry.owner == ControlOwner::AdaptiveEngine)
            .map(|entry| &entry.failure)
    }

    fn release_pending_for(&self, owner: ControlOwner, key: &ProcessTargetKey) -> bool {
        self.pending_priority_releases
            .get(key)
            .into_iter()
            .chain(self.pending_power_releases.get(key))
            .any(|entry| entry.owner == owner)
    }

    pub(crate) fn retry_pending_releases(
        &mut self,
        now: Instant,
    ) -> PriorityEfficiencyReleaseRetries {
        self.retry_releases(now, false)
    }

    pub(crate) fn has_pending_priority_release(&self) -> bool {
        !self.pending_priority_releases.is_empty()
            && self.verified_priority_releases().next().is_some()
    }

    fn verified_priority_releases(
        &self,
    ) -> impl Iterator<Item = (&ProcessIdentity, &PendingRelease)> {
        self.managed_priorities
            .iter()
            .filter_map(move |(identity, managed)| {
                if managed.ownership != PropertyOwnership::Verified {
                    return None;
                }
                let pending = identity.target_entry(&self.pending_priority_releases)?;
                // Only baseline releases qualify. A manual override or a policy
                // handoff cannot be replaced after the journal has stopped.
                (managed.owner.is_automatic() == pending.owner.is_automatic()
                    && !self
                        .priority_claims
                        .values()
                        .any(|claims| identity.target_entry(claims).is_some()))
                .then_some((identity, pending))
            })
    }

    pub(crate) fn retry_priority_after_helper_exit(
        &mut self,
        now: Instant,
    ) -> PriorityEfficiencyReleaseRetries {
        self.retry_releases(now, true)
    }

    fn retry_releases(
        &mut self,
        now: Instant,
        after_helper_exit: bool,
    ) -> PriorityEfficiencyReleaseRetries {
        let mut retries = PriorityEfficiencyReleaseRetries::default();
        if self.release_retry_delay(now) != Some(Duration::ZERO) {
            return retries;
        }
        let priority = if after_helper_exit {
            self.verified_priority_releases()
                .map(|(identity, pending)| (identity.key(), pending.clone()))
                .collect()
        } else {
            self.pending_priority_releases.clone()
        }
        .into_iter()
        .map(|(key, pending)| (ManagedProperty::Priority, key, pending));
        let power = if after_helper_exit {
            BTreeMap::new()
        } else {
            self.pending_power_releases.clone()
        }
        .into_iter()
        .map(|(key, pending)| (ManagedProperty::Power, key, pending));
        for (property, key, pending) in priority.chain(power) {
            let owner = pending.owner;
            let static_priority = matches!(property, ManagedProperty::Priority)
                && owner == ControlOwner::ProcessPriority;
            // Reconciliation also counts handoffs, which do not restore the baseline.
            let restores_baseline =
                static_priority && self.effective_priority_claim(&key).is_none();
            let mut outcome = PriorityEfficiencyReleaseSummary::default();
            match property {
                ManagedProperty::Priority => {
                    self.reconcile_priority_key(owner, &key, &mut outcome, None)
                }
                ManagedProperty::Power => self.reconcile_power_key(owner, &key, &mut outcome),
            }
            if static_priority {
                let restored = retries.process_priority_restored.get_or_insert_default();
                if restores_baseline {
                    *restored += outcome.restored_processes;
                }
            } else if owner == ControlOwner::EfficiencyMode {
                let background = retries.efficiency_mode.get_or_insert_default();
                if outcome.restored_processes != 0 && !self.release_pending_for(owner, &key) {
                    background.restored_processes += 1;
                }
                background.failures.extend(
                    outcome
                        .failures
                        .into_iter()
                        .filter(|failure| failure != &pending.failure),
                );
            } else if owner == ControlOwner::AdaptiveEngine
                && matches!(property, ManagedProperty::Power)
            {
                let adaptive = retries.adaptive_restraint_power.get_or_insert_default();
                adaptive.restored_processes += outcome.restored_processes;
                adaptive.failures.extend(
                    outcome
                        .failures
                        .into_iter()
                        .filter(|failure| failure != &pending.failure),
                );
            } else {
                retries.other.restored_processes += outcome.restored_processes;
                retries.other.failures.extend(outcome.failures);
            }
        }
        self.release_retry_at = Some(now + Duration::from_secs(1));
        retries
    }

    pub(crate) fn has_managed_state(&self) -> bool {
        !self.managed_priorities.is_empty()
            || !self.managed_power.is_empty()
            || !self.pending_priority_releases.is_empty()
            || !self.pending_power_releases.is_empty()
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        self.pending_priority_releases.clear();
        self.pending_power_releases.clear();
        self.release_retry_at = None;
        self.priority_claims.clear();
        self.adaptive_priority_yields.clear();
        self.adaptive_power_external_yields.clear();
        self.adaptive_power_needs_reconciliation = false;
        self.power_claims.clear();
        let mut releases = self
            .managed_priorities
            .iter()
            .map(|(identity, managed)| {
                (
                    managed.apply_sequence,
                    ManagedProperty::Priority,
                    identity.clone(),
                )
            })
            .chain(self.managed_power.iter().map(|(identity, managed)| {
                (
                    managed.apply_sequence,
                    ManagedProperty::Power,
                    identity.clone(),
                )
            }))
            .collect::<Vec<_>>();
        releases.sort_by_key(|release| std::cmp::Reverse(release.0));
        let mut failures = ShutdownFailures::default();
        for (_, property, identity) in releases {
            let result = match property {
                ManagedProperty::Priority => self.release_priority_identity(&identity),
                ManagedProperty::Power => self.release_power_identity(&identity),
            };
            let result = match result {
                Err(ProcessControlError::ProcessExited) => match property {
                    ManagedProperty::Priority => self.forget_released_priority(&identity),
                    ManagedProperty::Power => self.platform.relinquish_power(&identity),
                },
                result => result.map(|_| ()),
            };
            match result {
                Ok(_) => match property {
                    ManagedProperty::Priority => {
                        self.managed_priorities.remove(&identity);
                    }
                    ManagedProperty::Power => {
                        self.managed_power.remove(&identity);
                    }
                },
                Err(ProcessControlError::ProcessExited) => {
                    let relinquish = match property {
                        ManagedProperty::Priority => self.finish_priority_relinquishment(&identity),
                        ManagedProperty::Power => self.finish_power_relinquishment(&identity),
                    };
                    if let Err(error) = relinquish {
                        failures
                            .record(format_args!("{} ({})", identity.name, identity.id), &error);
                    }
                    self.managed_priorities.remove(&identity);
                    self.managed_power.remove(&identity);
                }
                Err(error) => {
                    failures.record(format_args!("{} ({})", identity.name, identity.id), &error)
                }
            }
        }
        failures.finish()
    }

    fn effective_priority_claim(&self, key: &ProcessTargetKey) -> Option<&PriorityClassClaim> {
        priority_owner_precedence()
            .iter()
            .find_map(|owner| self.priority_claims.get(owner)?.get(key))
    }

    fn effective_power_claim(&self, key: &ProcessTargetKey) -> Option<&PowerThrottlingClaim> {
        self.power_claims
            .get(&ControlOwner::EfficiencyMode)?
            .get(key)
    }
}

impl<P: PriorityEfficiencyPlatform> Drop for PriorityEfficiencyController<P> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[derive(Clone, Copy)]
enum ManagedProperty {
    Priority,
    Power,
}

struct TransitionFailure {
    error: ProcessControlError,
    status: TransitionStatus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransitionStatus {
    Rejected,
    Pending,
    CommitUnconfirmed,
    Relinquished,
    RelinquishPending,
}

impl TransitionStatus {
    fn pending_ownership(self) -> Option<PropertyOwnership> {
        match self {
            Self::Pending | Self::CommitUnconfirmed => Some(PropertyOwnership::Unconfirmed),
            Self::RelinquishPending => Some(PropertyOwnership::RelinquishPending),
            Self::Rejected | Self::Relinquished => None,
        }
    }

    fn blocks_compound_rollback(self) -> bool {
        self.pending_ownership().is_some()
    }

    fn lost_ownership(self) -> bool {
        matches!(self, Self::Relinquished | Self::RelinquishPending)
    }
}

fn apply_priority_transition<P: PriorityEfficiencyPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
    expected: u32,
) -> Result<(), TransitionFailure> {
    let intent = platform
        .begin_priority_change(process, original, expected)
        .map_err(transition_rejected)?;
    apply_journaled_priority_transition(platform, process, original, expected, intent)
}

fn apply_journaled_priority_transition<P: PriorityEfficiencyPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
    expected: u32,
    intent: P::RecoveryIntent,
) -> Result<(), TransitionFailure> {
    apply_journaled_property_transition(
        platform,
        (original, expected),
        intent,
        "Process Priority",
        |platform| platform.query_priority(process),
        |platform, value| platform.apply_priority(process, value),
    )
}

fn apply_power_transition<P: PriorityEfficiencyPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: PowerThrottlingState,
    expected: PowerThrottlingState,
) -> Result<(), TransitionFailure> {
    let intent = platform
        .begin_power_change(process, original, expected)
        .map_err(transition_rejected)?;
    apply_journaled_power_transition(platform, process, original, expected, intent)
}

fn apply_journaled_power_transition<P: PriorityEfficiencyPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: PowerThrottlingState,
    expected: PowerThrottlingState,
    intent: P::RecoveryIntent,
) -> Result<(), TransitionFailure> {
    apply_journaled_property_transition(
        platform,
        (original, expected),
        intent,
        "Power Throttling",
        |platform| platform.query_power(process),
        |platform, value| platform.apply_power(process, value),
    )
}

fn apply_journaled_property_transition<P, V>(
    platform: &mut P,
    (original, expected): (V, V),
    intent: P::RecoveryIntent,
    property: &str,
    mut query: impl FnMut(&mut P) -> Result<V, ProcessControlError>,
    mut apply: impl FnMut(&mut P, V) -> Result<(), ProcessControlError>,
) -> Result<(), TransitionFailure>
where
    P: PriorityEfficiencyPlatform,
    V: Copy + Eq + Debug,
{
    // Begin waits for the helper, so its original value can become stale.
    let current = query(platform).map_err(transition_rejected)?;
    if current != original {
        return Err(transition_relinquished(
            property,
            current,
            intent.relinquish(),
        ));
    }
    let application = apply(platform, expected);
    let readback = query(platform);
    let error = match (application, &readback) {
        (Ok(()), Ok(actual)) if *actual == expected => return finish_transition_commit(intent),
        (Err(error), _) => error,
        (Ok(()), Err(error)) => error.clone(),
        (Ok(()), Ok(actual)) => ProcessControlError::Failed(format!(
            "{property} verification returned {actual:?}, expected {expected:?}."
        )),
    };
    if matches!(error, ProcessControlError::ProcessExited) {
        return Err(transition_rejected(error));
    }
    let observed = match readback.or_else(|_| query(platform)) {
        Ok(observed) => observed,
        Err(read_error) => return Err(transition_pending(error, read_error, intent)),
    };
    if observed == original {
        return Err(transition_rejected(error));
    }
    if observed != expected {
        return Err(transition_relinquished(
            property,
            observed,
            intent.relinquish(),
        ));
    }

    // Only a matching readback permits a compensating write.
    let compensation = apply(platform, original);
    let compensation_error = match query(platform) {
        Ok(actual) if actual == original => return Err(transition_rejected(error)),
        Ok(actual) if actual != expected => {
            return Err(transition_relinquished(
                property,
                actual,
                intent.relinquish(),
            ));
        }
        Ok(actual) => compensation.err().unwrap_or_else(|| {
            ProcessControlError::Failed(format!(
                "{property} compensation returned {actual:?}, expected {original:?}."
            ))
        }),
        Err(read_error) => compensation.err().unwrap_or(read_error),
    };
    Err(transition_pending(error, compensation_error, intent))
}

fn finish_transition_commit<I: PriorityEfficiencyRecoveryIntent>(
    intent: I,
) -> Result<(), TransitionFailure> {
    if let Err(error) = intent.commit() {
        let message = format!("Crash recovery commit failed: {error}");
        // The helper may already have compacted an older baseline into this
        // verified target. Retain it rather than create an unjournaled rollback.
        return Err(TransitionFailure {
            error: ProcessControlError::Failed(message),
            status: TransitionStatus::CommitUnconfirmed,
        });
    }
    Ok(())
}

fn transition_pending(
    primary_error: ProcessControlError,
    compensation_error: ProcessControlError,
    intent: impl PriorityEfficiencyRecoveryIntent,
) -> TransitionFailure {
    if compensation_error == ProcessControlError::ProcessExited {
        return transition_rejected(compensation_error);
    }
    let mut message = format!("{primary_error} Compensation failed: {compensation_error}.");
    if let Err(error) = intent.retain_pending(&message) {
        message.push_str(&format!(" Recovery journal update failed: {error}."));
    }
    TransitionFailure {
        error: ProcessControlError::Recovery(message),
        status: TransitionStatus::Pending,
    }
}

fn transition_relinquished(
    property: &str,
    observed: impl Debug,
    relinquished: Result<(), String>,
) -> TransitionFailure {
    let message = format!("{property} ownership ended after Windows reported {observed:?}.");
    let (message, status) = match relinquished {
        Ok(()) => (message, TransitionStatus::Relinquished),
        Err(error) => (
            format!("{message} Recovery journal relinquishment is unconfirmed: {error}."),
            TransitionStatus::RelinquishPending,
        ),
    };
    TransitionFailure {
        error: ProcessControlError::Failed(message),
        status,
    }
}

fn transition_rejected(error: ProcessControlError) -> TransitionFailure {
    TransitionFailure {
        error,
        status: TransitionStatus::Rejected,
    }
}

fn finish_failed_release<T>(
    managed: &mut BTreeMap<ProcessIdentity, ManagedValue<T>>,
    identity: &ProcessIdentity,
    failure: TransitionFailure,
) -> Result<bool, ProcessControlError> {
    if failure.status == TransitionStatus::Relinquished {
        managed.remove(identity);
    } else if let Some(ownership) = failure.status.pending_ownership() {
        if let Some(owned) = managed.get_mut(identity) {
            owned.ownership = ownership;
        }
    }
    Err(failure.error)
}

fn priority_is_preserved(
    preservation: PriorityClassPreservation,
    baseline: u32,
    desired: u32,
) -> bool {
    let baseline = PriorityClassValue::from_raw(baseline);
    let desired = PriorityClassValue::from_raw(desired);
    match preservation {
        PriorityClassPreservation::Exact => false,
        PriorityClassPreservation::OnlyNormal => baseline != Some(PriorityClassValue::Normal),
        PriorityClassPreservation::LowerKnownClass => {
            desired.is_none_or(|desired| !adaptive_baseline_eligible(baseline, Some(desired)))
        }
        PriorityClassPreservation::PreserveHigher => baseline
            .zip(desired)
            .is_some_and(|(baseline, desired)| baseline.rank() >= desired.rank()),
        PriorityClassPreservation::PreserveLower => baseline
            .zip(desired)
            .is_some_and(|(baseline, desired)| baseline.rank() <= desired.rank()),
    }
}

fn adaptive_baseline_eligible(
    baseline: Option<PriorityClassValue>,
    desired: Option<PriorityClassValue>,
) -> bool {
    baseline.is_some_and(|baseline| {
        baseline != PriorityClassValue::Realtime
            && desired.is_none_or(|desired| baseline.rank() > desired.rank())
    })
}

fn verified_priority_reduction(baseline: u32, expected: u32) -> bool {
    PriorityClassValue::from_raw(expected).is_some_and(|expected| {
        adaptive_baseline_eligible(PriorityClassValue::from_raw(baseline), Some(expected))
    })
}

fn priority_owner_precedence() -> &'static [ControlOwner] {
    &[
        ControlOwner::EfficiencyMode,
        ControlOwner::ProcessPriority,
        ControlOwner::AdaptiveEngine,
    ]
}

fn validate_priority_owner(owner: ControlOwner) -> Result<(), ProcessControlError> {
    if priority_owner_precedence().contains(&owner) {
        Ok(())
    } else {
        Err(ProcessControlError::Failed(
            "This owner cannot submit automatic Process Priority claims.".to_owned(),
        ))
    }
}

fn restore_claim<C>(
    claims: &mut BTreeMap<ControlOwner, BTreeMap<ProcessTargetKey, C>>,
    owner: ControlOwner,
    key: ProcessTargetKey,
    previous: Option<C>,
) {
    let owner_claims = claims.entry(owner).or_default();
    if let Some(previous) = previous {
        owner_claims.insert(key, previous);
    } else {
        owner_claims.remove(&key);
    }
    if owner_claims.is_empty() {
        claims.remove(&owner);
    }
}

fn stale_policy_keys<C, T>(
    claims: &BTreeMap<ControlOwner, BTreeMap<ProcessTargetKey, C>>,
    managed: &BTreeMap<ProcessIdentity, ManagedValue<T>>,
    pending_releases: &BTreeMap<ProcessTargetKey, PendingRelease>,
    owner: ControlOwner,
    active_targets: &BTreeSet<ProcessTargetKey>,
) -> BTreeSet<ProcessTargetKey> {
    // A failed apply can retain a verified write after rolling back its claim.
    let managed_keys = managed
        .iter()
        .filter(|(_, value)| value.owner == owner)
        .map(|(identity, _)| identity.key())
        .filter(|key| !pending_releases.contains_key(key) && !active_targets.contains(key));
    claims
        .get(&owner)
        .into_iter()
        .flat_map(BTreeMap::keys)
        .filter(|&key| !active_targets.contains(key))
        .cloned()
        .chain(managed_keys)
        .collect()
}

fn remove_claim_keys<C>(
    claims: &mut BTreeMap<ControlOwner, BTreeMap<ProcessTargetKey, C>>,
    owner: ControlOwner,
    keys: &BTreeSet<ProcessTargetKey>,
) {
    if keys.is_empty() {
        return;
    }
    if let Some(owner_claims) = claims.get_mut(&owner) {
        owner_claims.retain(|key, _| !keys.contains(key));
        if owner_claims.is_empty() {
            claims.remove(&owner);
        }
    }
}

fn restore_managed_snapshot<T>(
    managed: &mut BTreeMap<ProcessIdentity, ManagedValue<T>>,
    identity: ProcessIdentity,
    previous: Option<ManagedValue<T>>,
) {
    if let Some(previous) = previous {
        managed.insert(identity, previous);
    } else {
        managed.remove(&identity);
    }
}

fn release_failure_for_target(
    target: &ProcessControlTarget,
    property: &'static str,
    error: ProcessControlError,
) -> PriorityEfficiencyReleaseFailure {
    PriorityEfficiencyReleaseFailure {
        process_id: target.id,
        process_name: target.name.clone(),
        executable_path: target.executable_path.to_string_lossy().into_owned(),
        property,
        error,
    }
}

fn release_failure_for_identity(
    identity: &ProcessIdentity,
    property: &'static str,
    error: ProcessControlError,
) -> PriorityEfficiencyReleaseFailure {
    PriorityEfficiencyReleaseFailure {
        process_id: identity.id,
        process_name: identity.name.clone(),
        executable_path: identity.executable_path.to_string_lossy().into_owned(),
        property,
        error,
    }
}

fn power_throttling_error(error: PowerThrottlingError) -> ProcessControlError {
    crate::platform::windows::process_properties::priority_efficiency::power_throttling_error(error)
        .into()
}

#[cfg(test)]
use super::process::open_process_for_property_query;
#[cfg(test)]
use crate::platform::windows::process_properties::current_efficiency_mode;

#[cfg(test)]
pub(crate) fn current_process_priority(
    target: &ProcessActionTarget,
    allow: bool,
) -> Result<ProcessPrioritySetting, ProcessControlError> {
    Ok(
        crate::platform::windows::process_properties::ProcessProperties::open(target, allow)?
            .priority()?,
    )
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::blocked_handoff::{BlockedHandoffFixture, HandoffFailure};
#[cfg(test)]
pub(crate) use tests::{with_disposable_priority_process, with_guarded_efficiency_process};
