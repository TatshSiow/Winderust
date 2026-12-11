use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use crate::{
    backend::crash_recovery::{
        forget_memory_priority_change, record_process_change, recovery_helper_has_exited,
        ProcessValue, RecoveryIntent,
    },
    config::ProcessMemoryPriority,
    foreground::ProcessActionTarget,
    platform::windows::{memory_priority as windows_memory_priority, ProcessOperationError},
    win_util::WinHandle,
};

use super::process::{
    open_process_for_property_query, open_process_for_set_information,
    restore_process_property_without_journal, transition_failure_error, ControlOwner,
    ProcessControlError, ProcessControlTarget, ProcessIdentity, ProcessPropertyOwnership,
    ProcessTargetKey,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone)]
pub(crate) struct MemoryPriorityClaim {
    pub(crate) target: ProcessControlTarget,
    pub(crate) owner: ControlOwner,
    pub(crate) priority: ProcessMemoryPriority,
    pub(crate) preservation: MemoryPriorityPreservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryPriorityApplyOutcome {
    Applied,
    Unchanged,
    Preserved,
    Shadowed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EffectiveMemoryPriorityOutcome {
    Applied,
    Unchanged,
    Preserved,
    RestoredBaseline,
}

impl From<EffectiveMemoryPriorityOutcome> for MemoryPriorityApplyOutcome {
    fn from(outcome: EffectiveMemoryPriorityOutcome) -> Self {
        match outcome {
            EffectiveMemoryPriorityOutcome::Applied => Self::Applied,
            EffectiveMemoryPriorityOutcome::Unchanged => Self::Unchanged,
            EffectiveMemoryPriorityOutcome::Preserved
            | EffectiveMemoryPriorityOutcome::RestoredBaseline => Self::Preserved,
        }
    }
}

#[derive(Debug)]
pub(crate) struct MemoryPriorityReleaseFailure {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) executable_path: String,
    pub(crate) error: ProcessControlError,
    pub(crate) pending_owner: Option<MemoryPriorityReleaseOwner>,
    pub(crate) tracked_static: bool,
}

#[derive(Debug, Default)]
pub(crate) struct MemoryPriorityReleaseSummary {
    pub(crate) restored_processes: usize,
    pub(crate) failures: Vec<MemoryPriorityReleaseFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MemoryPriorityReleaseOwner {
    MemoryPriority,
    AdaptiveEngine,
}

#[derive(Default)]
pub(crate) struct MemoryPriorityReleaseRetries {
    pub(crate) restored_by_owner: BTreeMap<MemoryPriorityReleaseOwner, usize>,
    pub(crate) failures: Vec<MemoryPriorityReleaseFailure>,
}

struct PendingMemoryPriorityRelease {
    origin: Option<MemoryPriorityReleaseOwner>,
    static_error: Option<ProcessControlError>,
}

fn queue_pending_release(
    pending: &mut BTreeMap<ProcessIdentity, PendingMemoryPriorityRelease>,
    identity: &ProcessIdentity,
    releasing_owner: Option<MemoryPriorityReleaseOwner>,
) {
    let entry = pending
        .entry(identity.clone())
        .or_insert(PendingMemoryPriorityRelease {
            origin: releasing_owner,
            static_error: None,
        });
    if releasing_owner.is_some() && entry.origin != releasing_owner {
        // More than one owner requested reconciliation before this release completed.
        entry.origin = None;
    }
}

struct ManagedMemoryPriority {
    baseline: u32,
    expected: u32,
    owner: ControlOwner,
    apply_sequence: u64,
    ownership: ProcessPropertyOwnership,
}

pub(crate) trait MemoryPriorityRecoveryIntent {
    fn commit(self) -> Result<(), String>;
    fn retain_pending(self) -> Result<(), String>;
}

impl MemoryPriorityRecoveryIntent for RecoveryIntent {
    fn commit(self) -> Result<(), String> {
        RecoveryIntent::commit(self)
    }

    fn retain_pending(self) -> Result<(), String> {
        RecoveryIntent::retain_pending(self)
    }
}

pub(crate) trait MemoryPriorityPlatform {
    type Process;
    type RecoveryIntent: MemoryPriorityRecoveryIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError>;
    fn query(&mut self, process: &Self::Process) -> Result<u32, ProcessControlError>;
    fn begin_change(
        &mut self,
        process: &Self::Process,
        original: u32,
        expected: u32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError>;
    fn apply(&mut self, process: &Self::Process, priority: u32) -> Result<(), ProcessControlError>;
    fn recovery_helper_has_exited(&mut self) -> bool;
    fn relinquish(&mut self, identity: &ProcessIdentity) -> Result<(), ProcessControlError>;
}

#[derive(Default)]
pub(crate) struct WindowsMemoryPriorityPlatform;

impl MemoryPriorityPlatform for WindowsMemoryPriorityPlatform {
    type Process = WinHandle;
    type RecoveryIntent = RecoveryIntent;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
        open_process_for_set_information(target, allow_cross_session_process_control)
    }

    fn query(&mut self, process: &Self::Process) -> Result<u32, ProcessControlError> {
        windows_memory_priority::query(process).map_err(process_error)
    }

    fn begin_change(
        &mut self,
        process: &Self::Process,
        original: u32,
        expected: u32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        record_process_change(
            process.raw(),
            ProcessValue::MemoryPriority(original),
            ProcessValue::MemoryPriority(expected),
        )
        .map_err(ProcessControlError::Failed)
    }

    fn apply(&mut self, process: &Self::Process, priority: u32) -> Result<(), ProcessControlError> {
        windows_memory_priority::set(process, priority).map_err(process_error)
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        recovery_helper_has_exited()
    }

    fn relinquish(&mut self, identity: &ProcessIdentity) -> Result<(), ProcessControlError> {
        forget_memory_priority_change(identity.id, identity.creation_time)
            .map_err(ProcessControlError::Failed)
    }
}

pub(crate) struct MemoryPriorityController<
    P: MemoryPriorityPlatform = WindowsMemoryPriorityPlatform,
> {
    platform: P,
    static_claims: BTreeMap<ProcessTargetKey, MemoryPriorityClaim>,
    adaptive_claims: BTreeMap<ProcessTargetKey, MemoryPriorityClaim>,
    managed: BTreeMap<ProcessIdentity, ManagedMemoryPriority>,
    next_apply_sequence: u64,
    pending_releases: BTreeMap<ProcessIdentity, PendingMemoryPriorityRelease>,
    next_release_retry: Option<Instant>,
}

impl Default for MemoryPriorityController {
    fn default() -> Self {
        Self::with_platform(WindowsMemoryPriorityPlatform)
    }
}

impl<P: MemoryPriorityPlatform> MemoryPriorityController<P> {
    fn with_platform(platform: P) -> Self {
        Self {
            platform,
            static_claims: BTreeMap::new(),
            adaptive_claims: BTreeMap::new(),
            managed: BTreeMap::new(),
            next_apply_sequence: 1,
            pending_releases: BTreeMap::new(),
            next_release_retry: None,
        }
    }

    pub(crate) fn apply_policy_claim(
        &mut self,
        claim: MemoryPriorityClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<MemoryPriorityApplyOutcome, ProcessControlError> {
        let owner = claim.owner;
        let key = claim.target.key();
        let (claims, _) = self.policy_claims_mut(owner)?;
        let previous = claims.insert(key.clone(), claim);
        let effective = self.effective_claim(&key).cloned().ok_or_else(|| {
            ProcessControlError::Failed("Memory Priority claim arbitration failed.".to_owned())
        })?;
        if effective.owner != owner {
            return Ok(MemoryPriorityApplyOutcome::Shadowed);
        }
        let result = self.apply_effective_claim(effective, allow_cross_session_process_control);
        if result.is_err() {
            let (claims, _) = self.policy_claims_mut(owner)?;
            if let Some(previous) = previous {
                claims.insert(key, previous);
            } else {
                claims.remove(&key);
            }
        }
        result.map(Into::into)
    }

    pub(crate) fn apply_process_list_action(
        &mut self,
        target: &ProcessActionTarget,
        priority: ProcessMemoryPriority,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<MemoryPriorityApplyOutcome, ProcessControlError> {
        self.apply_effective_claim(
            MemoryPriorityClaim {
                target: ProcessControlTarget::from_action_target(target).with_process_guard(guard),
                owner: ControlOwner::ProcessList,
                priority,
                preservation: MemoryPriorityPreservation::Exact,
            },
            allow_cross_session_process_control,
        )
        .map(Into::into)
    }

    pub(crate) fn restore_process_list_action(
        &mut self,
        target: &ProcessActionTarget,
        priority: ProcessMemoryPriority,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<bool, ProcessControlError> {
        let target = ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let (identity, process) = match self
            .platform
            .open(&target, allow_cross_session_process_control)
        {
            Ok(opened) => opened,
            Err(ProcessControlError::ProcessExited) => return Ok(false),
            Err(error) => return Err(error),
        };
        if !self.managed.get(&identity).is_some_and(|managed| {
            managed.owner == ControlOwner::ProcessList
                && managed.expected == memory_priority_raw(priority)
        }) {
            return Ok(false);
        }
        let result = match self.release_opened(&identity, &process) {
            Err(ProcessControlError::ProcessExited) => {
                self.forget_released_process(&identity).map(|()| false)
            }
            result => result,
        };
        match result {
            Ok(restored) => {
                self.managed.remove(&identity);
                self.pending_releases.remove(&identity);
                Ok(restored)
            }
            Err(error) => {
                queue_pending_release(&mut self.pending_releases, &identity, None);
                self.next_release_retry
                    .get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
                Err(error)
            }
        }
    }

    fn apply_effective_claim(
        &mut self,
        claim: MemoryPriorityClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<EffectiveMemoryPriorityOutcome, ProcessControlError> {
        let (identity, process) = self
            .platform
            .open(&claim.target, allow_cross_session_process_control)?;
        let stale_identities = self
            .managed
            .keys()
            .filter(|managed_identity| {
                managed_identity.id == identity.id && **managed_identity != identity
            })
            .cloned()
            .collect::<Vec<_>>();
        for stale_identity in stale_identities {
            self.forget_released_process(&stale_identity)?;
            self.managed.remove(&stale_identity);
            self.pending_releases.remove(&stale_identity);
        }

        let mut managed = self.managed.remove(&identity);
        let current = match self.platform.query(&process) {
            Ok(current) => current,
            Err(error) => {
                if let Some(managed) = managed {
                    self.managed.insert(identity, managed);
                }
                return Err(error);
            }
        };
        if managed.as_ref().is_some_and(|managed| {
            managed.ownership == ProcessPropertyOwnership::RelinquishPending
                || managed.expected != current
        }) {
            if let Err(error) = self.platform.relinquish(&identity) {
                if let Some(mut managed) = managed {
                    managed.ownership.note_failed_forget();
                    self.managed.insert(identity, managed);
                }
                return Err(error);
            }
            self.pending_releases.remove(&identity);
            managed = None;
        }

        let desired = memory_priority_raw(claim.priority);
        let baseline = managed.as_ref().map_or(current, |managed| managed.baseline);
        if priority_is_preserved(claim.preservation, baseline, desired) {
            if let Some(managed) = managed {
                self.managed.insert(identity.clone(), managed);
                let restored = self.release_identity(&identity)?;
                self.managed.remove(&identity);
                self.pending_releases.remove(&identity);
                if restored {
                    return Ok(EffectiveMemoryPriorityOutcome::RestoredBaseline);
                }
            }
            return Ok(EffectiveMemoryPriorityOutcome::Preserved);
        }

        if current == desired {
            if let Some(mut managed) = managed {
                if claim.owner.is_automatic() || managed.owner == ControlOwner::ProcessList {
                    managed.owner = claim.owner;
                    self.pending_releases.remove(&identity);
                }
                managed.expected = current;
                self.managed.insert(identity, managed);
            }
            return Ok(EffectiveMemoryPriorityOutcome::Unchanged);
        }

        let sequence = self.next_apply_sequence;
        self.next_apply_sequence = self.next_apply_sequence.wrapping_add(1).max(1);
        match apply_transition(&mut self.platform, &process, current, desired) {
            Ok(()) => {
                self.pending_releases.remove(&identity);
                self.managed.insert(
                    identity,
                    ManagedMemoryPriority {
                        baseline,
                        expected: desired,
                        owner: claim.owner,
                        apply_sequence: sequence,
                        ownership: managed
                            .as_ref()
                            .map_or(ProcessPropertyOwnership::Verified, |managed| {
                                managed.ownership
                            }),
                    },
                );
                Ok(EffectiveMemoryPriorityOutcome::Applied)
            }
            Err(failure) => {
                if failure.uncertain {
                    self.managed.insert(
                        identity,
                        ManagedMemoryPriority {
                            baseline,
                            expected: desired,
                            owner: claim.owner,
                            apply_sequence: sequence,
                            ownership: ProcessPropertyOwnership::Unconfirmed,
                        },
                    );
                } else if let Some(managed) = managed {
                    self.managed.insert(identity, managed);
                }
                Err(failure.error)
            }
        }
    }

    pub(crate) fn queue_guarded_process_list_releases(
        &mut self,
        guard: &crate::config::ProcessGuardSettings,
    ) {
        for (identity, managed) in &self.managed {
            if managed.owner == ControlOwner::ProcessList && guard.excludes(&identity.name) {
                // A saved guard invalidates every fallback claim on this exact process.
                let key = identity.key();
                self.static_claims.remove(&key);
                self.adaptive_claims.remove(&key);
                queue_pending_release(&mut self.pending_releases, identity, None);
                self.next_release_retry = Some(Instant::now());
            }
        }
    }

    pub(crate) fn release_policy_except(
        &mut self,
        owner: ControlOwner,
        active_targets: &BTreeSet<ProcessTargetKey>,
    ) -> MemoryPriorityReleaseSummary {
        if self.pending_releases.is_empty() {
            self.next_release_retry = None;
        }
        let (claims, release_owner) = match self.policy_claims_mut(owner) {
            Ok(policy) => policy,
            Err(error) => {
                return MemoryPriorityReleaseSummary {
                    failures: vec![MemoryPriorityReleaseFailure {
                        process_id: 0,
                        process_name: "Memory Priority".to_owned(),
                        executable_path: String::new(),
                        error,
                        pending_owner: None,
                        tracked_static: false,
                    }],
                    ..Default::default()
                };
            }
        };
        let stale_keys = claims
            .keys()
            .filter(|key| !active_targets.contains(*key))
            .cloned()
            .collect::<BTreeSet<_>>();
        claims.retain(|key, _| !stale_keys.contains(key));

        let mut reconcile_keys = stale_keys;
        reconcile_keys.extend(self.managed.iter().filter_map(|(identity, managed)| {
            let effective_owner = self
                .effective_claim(&identity.key())
                .map(|claim| claim.owner);
            (managed.owner == owner && effective_owner != Some(owner)).then(|| identity.key())
        }));

        let mut summary = MemoryPriorityReleaseSummary::default();
        for key in reconcile_keys {
            self.reconcile_policy_key(owner, Some(release_owner), &key, &mut summary);
        }
        if self.pending_releases.is_empty() {
            self.next_release_retry = None;
        } else {
            self.next_release_retry
                .get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
        }
        summary
    }

    pub(crate) fn release_retry_delay(&self, now: Instant) -> Option<Duration> {
        (!self.pending_releases.is_empty()).then(|| {
            self.next_release_retry
                .map_or(Duration::ZERO, |due| due.saturating_duration_since(now))
        })
    }

    pub(crate) fn retry_pending_releases(&mut self, now: Instant) -> MemoryPriorityReleaseRetries {
        let mut retries = MemoryPriorityReleaseRetries::default();
        if self.release_retry_delay(now) != Some(Duration::ZERO) {
            return retries;
        }
        let mut identities = self
            .pending_releases
            .iter()
            .filter_map(|(identity, pending)| {
                self.managed.get(identity).map(|managed| {
                    (
                        managed.apply_sequence,
                        identity.clone(),
                        managed.owner,
                        pending.origin,
                    )
                })
            })
            .collect::<Vec<_>>();
        identities.sort_by_key(|(sequence, ..)| std::cmp::Reverse(*sequence));
        let mut summary = MemoryPriorityReleaseSummary::default();
        for (_, identity, owner, origin) in identities {
            let restored_before = summary.restored_processes;
            self.reconcile_policy_key(owner, None, &identity.key(), &mut summary);
            let restored = summary.restored_processes - restored_before;
            if let (Some(origin), count @ 1..) = (origin, restored) {
                *retries.restored_by_owner.entry(origin).or_default() += count;
            }
        }
        retries.failures = summary.failures;
        self.pending_releases
            .retain(|identity, _| self.managed.contains_key(identity));
        self.next_release_retry =
            (!self.pending_releases.is_empty()).then(|| now + Duration::from_secs(1));
        retries
    }

    pub(crate) fn release_all_policy(
        &mut self,
        owner: ControlOwner,
    ) -> MemoryPriorityReleaseSummary {
        self.release_policy_except(owner, &BTreeSet::new())
    }

    fn reconcile_policy_key(
        &mut self,
        releasing_owner: ControlOwner,
        report_owner: Option<MemoryPriorityReleaseOwner>,
        key: &ProcessTargetKey,
        summary: &mut MemoryPriorityReleaseSummary,
    ) {
        let managed_identity = self
            .managed
            .keys()
            .find(|identity| identity.key() == *key)
            .cloned();
        let was_managed_by_releasing_owner = managed_identity.as_ref().is_some_and(|identity| {
            self.managed
                .get(identity)
                .is_some_and(|managed| managed.owner == releasing_owner)
        });
        if let Some(identity) = managed_identity.as_ref().filter(|identity| {
            self.managed
                .get(*identity)
                .is_some_and(|managed| managed.owner.is_automatic())
        }) {
            queue_pending_release(&mut self.pending_releases, identity, report_owner);
        }

        if let Some(claim) = self
            .effective_claim(key)
            .filter(|_| releasing_owner != ControlOwner::ProcessList)
            .cloned()
        {
            match self.apply_effective_claim(claim.clone(), true) {
                Ok(outcome) => {
                    summary.restored_processes += usize::from(
                        was_managed_by_releasing_owner
                            && outcome == EffectiveMemoryPriorityOutcome::RestoredBaseline,
                    );
                }
                Err(ProcessControlError::ProcessExited) => {
                    self.drop_exited_identity(managed_identity.as_ref(), summary);
                }
                Err(error) => {
                    let identity = self.managed.keys().find(|identity| identity.key() == *key);
                    if let Some(identity) = identity {
                        queue_pending_release(&mut self.pending_releases, identity, report_owner);
                    }
                    Self::record_release_failure(
                        &mut self.pending_releases,
                        identity,
                        release_failure_for_claim(&claim, error),
                        summary,
                    );
                }
            }
            return;
        }

        let Some(identity) = managed_identity else {
            return;
        };
        let Some(managed) = self.managed.get(&identity) else {
            return;
        };
        if !managed.owner.is_automatic() && !self.pending_releases.contains_key(&identity) {
            return;
        }
        match self.release_identity(&identity) {
            Ok(restored) => {
                summary.restored_processes += usize::from(restored);
                self.managed.remove(&identity);
                self.pending_releases.remove(&identity);
            }
            Err(ProcessControlError::ProcessExited) => {
                self.drop_exited_identity(Some(&identity), summary);
            }
            Err(error) => Self::record_release_failure(
                &mut self.pending_releases,
                Some(&identity),
                release_failure_for_identity(&identity, error),
                summary,
            ),
        }
    }

    fn record_release_failure(
        pending: &mut BTreeMap<ProcessIdentity, PendingMemoryPriorityRelease>,
        identity: Option<&ProcessIdentity>,
        mut failure: MemoryPriorityReleaseFailure,
        summary: &mut MemoryPriorityReleaseSummary,
    ) {
        if let Some(entry) = identity.and_then(|identity| pending.get_mut(identity)) {
            failure.pending_owner = entry.origin;
            if entry.origin == Some(MemoryPriorityReleaseOwner::MemoryPriority)
                || entry.static_error.is_some()
            {
                entry.static_error = Some(failure.error.clone());
                failure.tracked_static = true;
            }
        }
        summary.failures.push(failure);
    }

    pub(crate) fn static_release_failures(
        &self,
    ) -> impl Iterator<Item = (&ProcessIdentity, &ProcessControlError)> {
        self.pending_releases
            .iter()
            .filter_map(|(identity, pending)| {
                pending.static_error.as_ref().map(|error| (identity, error))
            })
    }

    fn drop_exited_identity(
        &mut self,
        identity: Option<&ProcessIdentity>,
        summary: &mut MemoryPriorityReleaseSummary,
    ) {
        let Some(identity) = identity else {
            return;
        };
        match self.forget_released_process(identity) {
            Ok(()) => {
                self.managed.remove(identity);
                self.pending_releases.remove(identity);
            }
            Err(error) => Self::record_release_failure(
                &mut self.pending_releases,
                Some(identity),
                release_failure_for_identity(identity, error),
                summary,
            ),
        }
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        self.static_claims.clear();
        self.adaptive_claims.clear();
        let mut identities = self
            .managed
            .iter()
            .map(|(identity, managed)| (managed.apply_sequence, identity.clone()))
            .collect::<Vec<_>>();
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.0));
        let mut summary = MemoryPriorityReleaseSummary::default();
        for (_, identity) in identities {
            match self.release_identity(&identity) {
                Ok(restored) => {
                    summary.restored_processes += usize::from(restored);
                    self.managed.remove(&identity);
                    self.pending_releases.remove(&identity);
                }
                Err(ProcessControlError::ProcessExited) => {
                    self.drop_exited_identity(Some(&identity), &mut summary);
                }
                Err(error) => summary
                    .failures
                    .push(release_failure_for_identity(&identity, error)),
            }
        }
        if summary.failures.is_empty() {
            Ok(())
        } else {
            Err(summary
                .failures
                .into_iter()
                .map(|failure| {
                    format!(
                        "{} ({}): {}",
                        failure.process_name, failure.process_id, failure.error
                    )
                })
                .collect::<Vec<_>>()
                .join("; "))
        }
    }

    fn release_identity(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<bool, ProcessControlError> {
        let target = identity.target();
        let (current, process) = self.platform.open(&target, true)?;
        if current != *identity {
            return Err(ProcessControlError::ProcessExited);
        }
        self.release_opened(identity, &process)
    }

    fn forget_released_process(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        let result = self.platform.relinquish(identity);
        if result.is_err() && self.platform.recovery_helper_has_exited() {
            return Ok(());
        }
        result
    }

    fn release_opened(
        &mut self,
        identity: &ProcessIdentity,
        process: &P::Process,
    ) -> Result<bool, ProcessControlError> {
        let Some(managed) = self.managed.get_mut(identity) else {
            return Ok(false);
        };
        if managed.ownership == ProcessPropertyOwnership::RelinquishPending {
            self.forget_released_process(identity)?;
            return Ok(false);
        }
        let current = self.platform.query(process)?;
        let baseline = managed.baseline;
        let restored = managed
            .ownership
            .observe_release(current, managed.expected, baseline);
        if managed.ownership == ProcessPropertyOwnership::Unconfirmed
            && current != baseline
            && self.platform.recovery_helper_has_exited()
        {
            return Err(ProcessControlError::Failed(
                "Memory Priority restoration remains unconfirmed.".to_owned(),
            ));
        }
        if current != managed.expected || current == baseline {
            managed.ownership = ProcessPropertyOwnership::RelinquishPending;
            self.forget_released_process(identity)?;
            return Ok(restored);
        }
        let transition = match self.platform.begin_change(process, current, baseline) {
            Ok(intent) => {
                apply_journaled_transition(&mut self.platform, process, current, baseline, intent)
            }
            Err(ProcessControlError::ProcessExited) => {
                return Err(ProcessControlError::ProcessExited);
            }
            Err(_)
                if managed.ownership == ProcessPropertyOwnership::Verified
                    && self.platform.recovery_helper_has_exited() =>
            {
                return restore_process_property_without_journal(
                    &mut self.platform,
                    &mut managed.ownership,
                    current,
                    baseline,
                    "Memory Priority",
                    |platform| platform.query(process),
                    |platform, value| platform.apply(process, value),
                );
            }
            Err(error) => Err(TransitionFailure::begin(error)),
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
            Err(failure) if failure.expected_preserved => {
                match self.forget_released_process(identity) {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        if let Some(managed) = self.managed.get_mut(identity) {
                            managed.expected = baseline;
                            managed.ownership = ProcessPropertyOwnership::RelinquishPending;
                        }
                        Err(ProcessControlError::Failed(format!(
                            "{} Recovery journal relinquish failed: {error}.",
                            failure.error
                        )))
                    }
                }
            }
            Err(failure) => {
                if failure.uncertain {
                    managed.ownership = ProcessPropertyOwnership::Unconfirmed;
                }
                Err(failure.error)
            }
        }
    }

    pub(crate) fn policy_managed_process_count(&self, owner: ControlOwner) -> usize {
        self.policy_managed_processes(owner).count()
    }

    pub(crate) fn policy_managed_processes(
        &self,
        owner: ControlOwner,
    ) -> impl Iterator<Item = &ProcessIdentity> {
        self.managed
            .iter()
            .filter(move |(_, managed)| managed.owner == owner)
            .map(|(identity, _)| identity)
    }

    pub(crate) fn has_managed_state(&self) -> bool {
        !self.managed.is_empty()
    }

    fn policy_claims_mut(
        &mut self,
        owner: ControlOwner,
    ) -> Result<
        (
            &mut BTreeMap<ProcessTargetKey, MemoryPriorityClaim>,
            MemoryPriorityReleaseOwner,
        ),
        ProcessControlError,
    > {
        match owner {
            ControlOwner::MemoryPriority => Ok((
                &mut self.static_claims,
                MemoryPriorityReleaseOwner::MemoryPriority,
            )),
            ControlOwner::AdaptiveEngine => Ok((
                &mut self.adaptive_claims,
                MemoryPriorityReleaseOwner::AdaptiveEngine,
            )),
            _ => Err(ProcessControlError::Failed(
                "This owner cannot control Memory Priority policy.".to_owned(),
            )),
        }
    }

    fn effective_claim(&self, key: &ProcessTargetKey) -> Option<&MemoryPriorityClaim> {
        self.static_claims
            .get(key)
            .or_else(|| self.adaptive_claims.get(key))
    }
}

impl<P: MemoryPriorityPlatform> Drop for MemoryPriorityController<P> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

struct TransitionFailure {
    error: ProcessControlError,
    uncertain: bool,
    expected_preserved: bool,
}

impl TransitionFailure {
    fn begin(error: ProcessControlError) -> Self {
        Self {
            error,
            uncertain: false,
            expected_preserved: false,
        }
    }
}

fn apply_transition<P: MemoryPriorityPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
    expected: u32,
) -> Result<(), TransitionFailure> {
    let intent = platform
        .begin_change(process, original, expected)
        .map_err(TransitionFailure::begin)?;
    apply_journaled_transition(platform, process, original, expected, intent)
}

fn apply_journaled_transition<P: MemoryPriorityPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
    expected: u32,
    intent: P::RecoveryIntent,
) -> Result<(), TransitionFailure> {
    if let Err(error) = platform.apply(process, expected) {
        return Err(compensate_with_intent(
            platform, process, original, intent, error,
        ));
    }
    match platform.query(process) {
        Ok(actual) if actual == expected => {}
        Ok(actual) => {
            return Err(compensate_with_intent(
                platform,
                process,
                original,
                intent,
                ProcessControlError::Failed(format!(
                    "Memory Priority verification returned {actual}, expected {expected}."
                )),
            ));
        }
        Err(error) => {
            return Err(compensate_with_intent(
                platform, process, original, intent, error,
            ));
        }
    }

    if let Err(error) = intent.commit() {
        let message = format!("Crash recovery commit failed: {error}");
        // The helper may have compacted this transition into an earlier baseline.
        // Keep the verified target so both pending and committed journals can unwind it.
        return Err(TransitionFailure {
            error: ProcessControlError::Failed(message),
            uncertain: true,
            expected_preserved: true,
        });
    }
    Ok(())
}

fn compensate_with_intent<P: MemoryPriorityPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
    intent: P::RecoveryIntent,
    primary_error: ProcessControlError,
) -> TransitionFailure {
    match restore_and_verify(platform, process, original) {
        Ok(()) => TransitionFailure {
            error: primary_error,
            uncertain: false,
            expected_preserved: false,
        },
        Err(compensation_error) => {
            let recovery_error = intent.retain_pending().err();
            TransitionFailure {
                error: transition_failure_error(primary_error, compensation_error, recovery_error),
                uncertain: true,
                expected_preserved: false,
            }
        }
    }
}

fn restore_and_verify<P: MemoryPriorityPlatform>(
    platform: &mut P,
    process: &P::Process,
    original: u32,
) -> Result<(), ProcessControlError> {
    platform.apply(process, original)?;
    let actual = platform.query(process)?;
    if actual == original {
        Ok(())
    } else {
        Err(ProcessControlError::Failed(format!(
            "Compensation returned {actual}, expected {original}."
        )))
    }
}

fn release_failure_for_claim(
    claim: &MemoryPriorityClaim,
    error: ProcessControlError,
) -> MemoryPriorityReleaseFailure {
    MemoryPriorityReleaseFailure {
        process_id: claim.target.id,
        process_name: claim.target.name.clone(),
        executable_path: claim.target.executable_path.to_string_lossy().into_owned(),
        error,
        pending_owner: None,
        tracked_static: false,
    }
}

fn release_failure_for_identity(
    identity: &ProcessIdentity,
    error: ProcessControlError,
) -> MemoryPriorityReleaseFailure {
    MemoryPriorityReleaseFailure {
        process_id: identity.id,
        process_name: identity.name.clone(),
        executable_path: identity.executable_path.to_string_lossy().into_owned(),
        error,
        pending_owner: None,
        tracked_static: false,
    }
}

fn process_error(error: ProcessOperationError) -> ProcessControlError {
    match error {
        ProcessOperationError::AccessDenied { operation } => ProcessControlError::AccessDenied(
            format!("Windows denied Memory Priority access during {operation}."),
        ),
        ProcessOperationError::Failed { operation, code } => {
            ProcessControlError::Failed(format!("{operation} failed with Windows error {code}."))
        }
    }
}

fn priority_is_preserved(
    preservation: MemoryPriorityPreservation,
    baseline: u32,
    desired: u32,
) -> bool {
    match preservation {
        MemoryPriorityPreservation::Exact => false,
        MemoryPriorityPreservation::PreserveHigher => baseline >= desired,
        MemoryPriorityPreservation::PreserveLower => baseline <= desired,
    }
}

pub(crate) const fn memory_priority_raw(priority: ProcessMemoryPriority) -> u32 {
    match priority {
        ProcessMemoryPriority::VeryLow => windows_memory_priority::VERY_LOW,
        ProcessMemoryPriority::Low => windows_memory_priority::LOW,
        ProcessMemoryPriority::Medium => windows_memory_priority::MEDIUM,
        ProcessMemoryPriority::BelowNormal => windows_memory_priority::BELOW_NORMAL,
        ProcessMemoryPriority::Normal => windows_memory_priority::NORMAL,
    }
}

pub(crate) const fn memory_priority_from_raw(raw: u32) -> Option<ProcessMemoryPriority> {
    match raw {
        windows_memory_priority::VERY_LOW => Some(ProcessMemoryPriority::VeryLow),
        windows_memory_priority::LOW => Some(ProcessMemoryPriority::Low),
        windows_memory_priority::MEDIUM => Some(ProcessMemoryPriority::Medium),
        windows_memory_priority::BELOW_NORMAL => Some(ProcessMemoryPriority::BelowNormal),
        windows_memory_priority::NORMAL => Some(ProcessMemoryPriority::Normal),
        _ => None,
    }
}

pub(crate) fn current_process_memory_priority(
    target: &ProcessActionTarget,
    allow_cross_session_process_control: bool,
) -> Result<ProcessMemoryPriority, ProcessControlError> {
    let mut platform = WindowsMemoryPriorityPlatform;
    let process = open_process_for_property_query(target, allow_cross_session_process_control)?;
    let raw = platform.query(&process)?;
    memory_priority_from_raw(raw).ok_or_else(|| {
        ProcessControlError::Unavailable(format!(
            "Windows reported unsupported Memory Priority value {raw}."
        ))
    })
}

#[cfg(test)]
mod tests;
