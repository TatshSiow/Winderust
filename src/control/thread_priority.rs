use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    backend::crash_recovery::{
        forget_thread_priority_change, record_thread_priority_change, recovery_helper_has_exited,
        RecoveryIntent,
    },
    config::ProcessThreadPrioritySetting,
    foreground::ProcessActionTarget,
    platform::windows::{
        thread_priority::{self as windows_thread_priority, ThreadPriorityError},
        thread_suspension,
    },
    win_util::WinHandle,
};

use super::process::{
    apply_journaled_change, open_process_for_thread_control, open_process_for_thread_snapshot,
    ControlOwner, ProcessControlError, ProcessControlTarget, ProcessIdentity, ProcessProperties,
    ProcessRecoveryIntent, ProcessTargetKey, ShutdownFailures, TransitionFailure,
};

#[cfg(test)]
use windows_thread_priority::{
    PRIORITY_ABOVE_NORMAL as THREAD_PRIORITY_ABOVE_NORMAL,
    PRIORITY_BELOW_NORMAL as THREAD_PRIORITY_BELOW_NORMAL,
    PRIORITY_HIGHEST as THREAD_PRIORITY_HIGHEST, PRIORITY_LOWEST as THREAD_PRIORITY_LOWEST,
    PRIORITY_NORMAL as THREAD_PRIORITY_NORMAL,
    PRIORITY_TIME_CRITICAL as THREAD_PRIORITY_TIME_CRITICAL,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadPriorityPreservation {
    Exact,
    PreserveHigher,
    PreserveLower,
}

#[derive(Debug, Clone)]
pub(crate) struct ThreadPriorityClaim {
    pub(crate) target: ProcessControlTarget,
    pub(crate) owner: ControlOwner,
    pub(crate) priority: ProcessThreadPrioritySetting,
    pub(crate) preservation: ThreadPriorityPreservation,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ThreadPriorityApplyOutcome {
    pub(crate) applied_threads: usize,
    pub(crate) unchanged_threads: usize,
    pub(crate) preserved_threads: usize,
}

#[derive(Debug)]
pub(crate) struct ThreadPriorityReleaseFailure {
    pub(crate) process_id: u32,
    pub(crate) process_name: String,
    pub(crate) thread_id: u32,
    pub(crate) error: ProcessControlError,
}

#[derive(Debug, Default)]
pub(crate) struct ThreadPriorityReleaseSummary {
    pub(crate) restored_threads: usize,
    pub(crate) failures: Vec<ThreadPriorityReleaseFailure>,
}

#[derive(Debug, Clone)]
pub(crate) struct ThreadIdentity {
    pub(crate) process: Arc<ProcessIdentity>,
    pub(crate) id: u32,
    pub(crate) creation_time: u64,
}

impl PartialEq for ThreadIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.process == other.process
            && self.id == other.id
            && self.creation_time == other.creation_time
    }
}

impl Eq for ThreadIdentity {}

impl PartialOrd for ThreadIdentity {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ThreadIdentity {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (&self.process, self.id, self.creation_time).cmp(&(
            &other.process,
            other.id,
            other.creation_time,
        ))
    }
}

struct ManagedThreadPriority {
    baseline: i32,
    expected: i32,
    owner: ControlOwner,
    apply_sequence: u64,
    // Local restoration requires an acknowledged chain with no observed break.
    verified: bool,
}

/// One operation's discovery, including a cached failure. Never stored on the controller.
#[derive(Default)]
pub(crate) struct ThreadInventory {
    result: Option<Result<BTreeMap<u32, Vec<u32>>, ProcessControlError>>,
    process_snapshots_left: usize,
}

impl ThreadInventory {
    pub(crate) fn for_policy(target_count: usize) -> Self {
        // Keep the cost bounded even if more targets need work than the planner estimated.
        Self {
            process_snapshots_left: if target_count <= 4 { target_count } else { 0 },
            ..Self::default()
        }
    }

    pub(crate) fn failed(&self) -> bool {
        matches!(self.result, Some(Err(_)))
    }

    fn ids<P: ThreadPriorityPlatform>(
        &mut self,
        platform: &mut P,
        process_id: u32,
    ) -> Result<&[u32], ProcessControlError> {
        match self
            .result
            .get_or_insert_with(|| platform.thread_inventory())
        {
            Ok(inventory) => Ok(inventory.get(&process_id).map_or(&[], Vec::as_slice)),
            Err(error) => Err(error.clone()),
        }
    }
}

pub(crate) trait ThreadPriorityPlatform {
    type Process;
    type Thread;
    type RecoveryIntent: ProcessRecoveryIntent;

    fn open_process(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError>;
    fn thread_inventory(&mut self) -> Result<BTreeMap<u32, Vec<u32>>, ProcessControlError>;
    fn process_thread_ids(
        &mut self,
        target: &ProcessControlTarget,
        identity: &ProcessIdentity,
        allow_cross_session_process_control: bool,
    ) -> Option<Vec<u32>>;
    fn open_thread(
        &mut self,
        process: &Self::Process,
        identity: &Arc<ProcessIdentity>,
        thread_id: u32,
    ) -> Result<(ThreadIdentity, Self::Thread), ProcessControlError>;
    fn denied_thread_is_stale(&mut self, identity: &ThreadIdentity) -> bool;
    fn open_managed_thread(
        &mut self,
        process: &Self::Process,
        identity: &ThreadIdentity,
    ) -> Result<Self::Thread, ProcessControlError> {
        match self.open_thread(process, &identity.process, identity.id) {
            Ok((current, thread)) if current == *identity => Ok(thread),
            Ok(_) => Err(ProcessControlError::ProcessExited),
            Err(ProcessControlError::AccessDenied(_)) if self.denied_thread_is_stale(identity) => {
                Err(ProcessControlError::ProcessExited)
            }
            Err(error) => Err(error),
        }
    }
    fn query(&mut self, thread: &Self::Thread) -> Result<i32, ProcessControlError>;
    fn begin_change(
        &mut self,
        process: &Self::Process,
        thread: &Self::Thread,
        original: i32,
        expected: i32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError>;
    fn recovery_helper_has_exited(&mut self) -> bool;
    fn apply(&mut self, thread: &Self::Thread, priority: i32) -> Result<(), ProcessControlError>;
    fn relinquish(&mut self, identity: &ThreadIdentity) -> Result<(), ProcessControlError>;
}

#[derive(Default)]
pub(crate) struct WindowsThreadPriorityPlatform;

pub(crate) struct WindowsThread {
    owner_process_id: u32,
    creation_time: u64,
    handle: windows_thread_priority::ThreadHandle,
}

impl WindowsThread {
    fn validate(&self) -> Result<(), ProcessControlError> {
        windows_thread_priority::ensure_active(&self.handle).map_err(map_thread_priority_error)?;
        let owner_process_id = windows_thread_priority::owner_process_id(&self.handle)
            .map_err(map_thread_priority_error)?;
        if owner_process_id != self.owner_process_id {
            return Err(ProcessControlError::ProcessExited);
        }
        let creation_time = windows_thread_priority::creation_time(&self.handle)
            .map_err(map_thread_priority_error)?;
        if creation_time != self.creation_time {
            return Err(ProcessControlError::ProcessExited);
        }
        Ok(())
    }
}

impl ThreadPriorityPlatform for WindowsThreadPriorityPlatform {
    type Process = WinHandle;
    type Thread = WindowsThread;
    type RecoveryIntent = RecoveryIntent;

    fn open_process(
        &mut self,
        target: &ProcessControlTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
        open_process_for_thread_control(target, allow_cross_session_process_control)
    }

    fn thread_inventory(&mut self) -> Result<BTreeMap<u32, Vec<u32>>, ProcessControlError> {
        windows_thread_priority::thread_inventory().map_err(map_thread_priority_error)
    }

    fn process_thread_ids(
        &mut self,
        target: &ProcessControlTarget,
        identity: &ProcessIdentity,
        allow_cross_session_process_control: bool,
    ) -> Option<Vec<u32>> {
        // This optional discovery path requires more query access than ordinary thread control.
        let (observed, handle) =
            open_process_for_thread_snapshot(target, allow_cross_session_process_control).ok()?;
        if observed != *identity {
            return None;
        }
        let threads = thread_suspension::capture_threads(handle.raw()).ok()?;
        Some(threads.into_iter().map(|thread| thread.id).collect())
    }

    fn open_thread(
        &mut self,
        _: &Self::Process,
        identity: &Arc<ProcessIdentity>,
        thread_id: u32,
    ) -> Result<(ThreadIdentity, Self::Thread), ProcessControlError> {
        let handle =
            windows_thread_priority::open_thread(thread_id).map_err(map_thread_priority_error)?;
        let owner_process_id = windows_thread_priority::owner_process_id(&handle)
            .map_err(map_thread_priority_error)?;
        if owner_process_id != identity.id {
            return Err(ProcessControlError::ProcessExited);
        }
        let creation_time =
            windows_thread_priority::creation_time(&handle).map_err(map_thread_priority_error)?;
        Ok((
            ThreadIdentity {
                process: Arc::clone(identity),
                id: thread_id,
                creation_time,
            },
            WindowsThread {
                owner_process_id,
                creation_time,
                handle,
            },
        ))
    }

    fn denied_thread_is_stale(&mut self, identity: &ThreadIdentity) -> bool {
        windows_thread_priority::denied_thread_is_stale(
            identity.process.id,
            identity.id,
            identity.creation_time,
        )
    }

    fn query(&mut self, thread: &Self::Thread) -> Result<i32, ProcessControlError> {
        thread.validate()?;
        windows_thread_priority::query_priority(&thread.handle).map_err(map_thread_priority_error)
    }

    fn begin_change(
        &mut self,
        process: &Self::Process,
        thread: &Self::Thread,
        original: i32,
        expected: i32,
    ) -> Result<Self::RecoveryIntent, ProcessControlError> {
        thread.validate()?;
        record_thread_priority_change(process.raw(), thread.handle.raw(), original, expected)
            .map_err(ProcessControlError::Recovery)
    }

    fn apply(&mut self, thread: &Self::Thread, priority: i32) -> Result<(), ProcessControlError> {
        thread.validate()?;
        windows_thread_priority::set_priority(&thread.handle, priority)
            .map_err(map_thread_priority_error)
    }

    fn recovery_helper_has_exited(&mut self) -> bool {
        recovery_helper_has_exited()
    }

    fn relinquish(&mut self, identity: &ThreadIdentity) -> Result<(), ProcessControlError> {
        forget_thread_priority_change(
            identity.process.id,
            identity.process.creation_time,
            identity.id,
            identity.creation_time,
        )
        .map_err(ProcessControlError::Recovery)
    }
}

pub(crate) struct ThreadPriorityController<
    P: ThreadPriorityPlatform = WindowsThreadPriorityPlatform,
> {
    platform: P,
    managed: BTreeMap<ThreadIdentity, ManagedThreadPriority>,
    next_apply_sequence: u64,
    pending_releases: BTreeSet<ThreadIdentity>,
    next_release_retry: Option<Instant>,
}

impl Default for ThreadPriorityController {
    fn default() -> Self {
        Self::with_platform(WindowsThreadPriorityPlatform)
    }
}

impl<P: ThreadPriorityPlatform> ThreadPriorityController<P> {
    fn with_platform(platform: P) -> Self {
        Self {
            platform,
            managed: BTreeMap::new(),
            next_apply_sequence: 1,
            pending_releases: BTreeSet::new(),
            next_release_retry: None,
        }
    }

    pub(crate) fn apply_policy_claim(
        &mut self,
        inventory: &mut ThreadInventory,
        claim: ThreadPriorityClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ThreadPriorityApplyOutcome, ProcessControlError> {
        if !matches!(
            claim.owner,
            ControlOwner::ThreadPriority | ControlOwner::AdaptiveEngine
        ) {
            return Err(ProcessControlError::Failed(
                "This owner cannot control Thread Priority policy.".to_owned(),
            ));
        }
        self.apply_process_claim(inventory, claim, allow_cross_session_process_control)
    }

    pub(crate) fn apply_process_list_action(
        &mut self,
        target: &ProcessActionTarget,
        priority: ProcessThreadPrioritySetting,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<ThreadPriorityApplyOutcome, ProcessControlError> {
        self.apply_process_claim(
            &mut ThreadInventory::default(),
            ThreadPriorityClaim {
                target: ProcessControlTarget::from_action_target(target).with_process_guard(guard),
                owner: ControlOwner::ProcessList,
                priority,
                preservation: ThreadPriorityPreservation::Exact,
            },
            allow_cross_session_process_control,
        )
    }

    pub(crate) fn restore_process_list_action(
        &mut self,
        target: &ProcessActionTarget,
        priority: ProcessThreadPrioritySetting,
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<bool, ProcessControlError> {
        let Some(expected) = thread_priority_value(priority) else {
            return Ok(false);
        };
        let target = ProcessControlTarget::from_action_target(target).with_process_guard(guard);
        let (process_identity, process) = match self
            .platform
            .open_process(&target, allow_cross_session_process_control)
        {
            Ok(opened) => opened,
            Err(ProcessControlError::ProcessExited) => return Ok(false),
            Err(error) => return Err(error),
        };
        let mut identities = self
            .managed_threads_for_pid(process_identity.id)
            .filter(|(identity, managed)| {
                *identity.process == process_identity
                    && managed.owner == ControlOwner::ProcessList
                    && managed.expected == expected
            })
            .map(|(identity, managed)| (managed.apply_sequence, identity.clone()))
            .collect::<Vec<_>>();
        identities.sort_by_key(|(sequence, _)| std::cmp::Reverse(*sequence));
        let mut restored = false;
        let mut first_error = None;
        for (_, identity) in identities {
            let result = self.release_opened(&identity, &process);
            match self.finish_release(&identity, result) {
                Ok(released) => restored |= released,
                Err(error) => {
                    self.pending_releases.insert(identity);
                    self.next_release_retry
                        .get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(restored), Err)
    }

    fn apply_process_claim(
        &mut self,
        inventory: &mut ThreadInventory,
        claim: ThreadPriorityClaim,
        allow_cross_session_process_control: bool,
    ) -> Result<ThreadPriorityApplyOutcome, ProcessControlError> {
        let desired = thread_priority_value(claim.priority).ok_or_else(|| {
            ProcessControlError::Failed(
                "This thread priority is not available as a process action.".to_owned(),
            )
        })?;
        let (process_identity, process) = match self
            .platform
            .open_process(&claim.target, allow_cross_session_process_control)
        {
            Ok(opened) => opened,
            Err(ProcessControlError::ProcessExited) => {
                self.relinquish_target(&claim.target.key())?;
                return Err(ProcessControlError::ProcessExited);
            }
            Err(error) => return Err(error),
        };
        self.relinquish_reused_process_identities(&process_identity)?;
        let candidates = if claim.owner == ControlOwner::ThreadPriority
            && inventory.result.is_none()
            && inventory.process_snapshots_left > 0
        {
            inventory.process_snapshots_left -= 1;
            self.platform.process_thread_ids(
                &claim.target,
                &process_identity,
                allow_cross_session_process_control,
            )
        } else {
            None
        };
        let mut thread_ids = candidates.as_deref().unwrap_or_default();
        let mut seen_thread_ids = thread_ids.iter().copied().collect::<BTreeSet<_>>();
        // Resolve an incomplete or contradictory capture before writing any thread. All
        // remaining targets share the same fallback, including a discovery failure.
        if thread_ids.is_empty()
            || seen_thread_ids.len() != thread_ids.len()
            || seen_thread_ids.contains(&0)
            || self
                .managed_threads_for_pid(process_identity.id)
                .any(|(thread, _)| !seen_thread_ids.contains(&thread.id))
        {
            thread_ids = inventory.ids(&mut self.platform, process_identity.id)?;
            seen_thread_ids = thread_ids.iter().copied().collect();
        }
        let process_identity = Arc::new(process_identity);
        let mut outcome = ThreadPriorityApplyOutcome::default();
        let mut first_error = None;
        for &thread_id in thread_ids {
            let result = self
                .platform
                .open_thread(&process, &process_identity, thread_id)
                .and_then(|(identity, thread)| {
                    self.relinquish_reused_thread_identity(&identity)?;
                    self.apply_thread_claim(
                        &process,
                        &thread,
                        identity,
                        claim.owner,
                        desired,
                        claim.preservation,
                    )
                });
            match result {
                Ok(ThreadApply::Applied) => outcome.applied_threads += 1,
                Ok(ThreadApply::Unchanged) => outcome.unchanged_threads += 1,
                Ok(ThreadApply::Preserved) => outcome.preserved_threads += 1,
                Err(ProcessControlError::ProcessExited) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Err(error) =
            self.relinquish_missing_threads(&process, &process_identity, &seen_thread_ids)
        {
            first_error.get_or_insert(error);
        }
        if let Some(error) = first_error {
            Err(error)
        } else if !thread_ids.is_empty()
            && outcome.applied_threads + outcome.unchanged_threads + outcome.preserved_threads == 0
        {
            Err(ProcessControlError::ProcessExited)
        } else {
            Ok(outcome)
        }
    }

    fn apply_thread_claim(
        &mut self,
        process: &P::Process,
        thread: &P::Thread,
        identity: ThreadIdentity,
        owner: ControlOwner,
        desired: i32,
        preservation: ThreadPriorityPreservation,
    ) -> Result<ThreadApply, ProcessControlError> {
        let mut managed = self.managed.remove(&identity);
        let current = match self.platform.query(thread) {
            Ok(current) => current,
            Err(error) => {
                if let Some(managed) = managed {
                    self.managed.insert(identity, managed);
                }
                return Err(error);
            }
        };
        if managed
            .as_ref()
            .is_some_and(|managed| managed.expected != current)
        {
            if let Err(error) = self.platform.relinquish(&identity) {
                if let Some(mut managed) = managed {
                    managed.verified = false;
                    self.managed.insert(identity, managed);
                }
                return Err(error);
            }
            self.pending_releases.remove(&identity);
            managed = None;
        }

        let baseline = managed.as_ref().map_or(current, |managed| managed.baseline);
        // Background-mode threads can report offsets such as -4 that the Win32 setter
        // cannot restore. Leave them untouched rather than acquiring an unrestorable baseline.
        if !matches!(
            baseline,
            windows_thread_priority::PRIORITY_IDLE
                | windows_thread_priority::PRIORITY_LOWEST
                | windows_thread_priority::PRIORITY_BELOW_NORMAL
                | windows_thread_priority::PRIORITY_NORMAL
                | windows_thread_priority::PRIORITY_ABOVE_NORMAL
                | windows_thread_priority::PRIORITY_HIGHEST
                | windows_thread_priority::PRIORITY_TIME_CRITICAL
        ) || priority_is_preserved(preservation, baseline, desired)
        {
            if let Some(managed) = managed {
                self.managed.insert(identity.clone(), managed);
                // The same claim still holds both verified handles. Recheck live priority before restoring.
                let result = self.release_thread(&identity, process, thread);
                let exited = matches!(result, Err(ProcessControlError::ProcessExited));
                self.finish_release(&identity, result)?;
                if exited {
                    return Err(ProcessControlError::ProcessExited);
                }
            }
            return Ok(ThreadApply::Preserved);
        }
        if current == desired {
            if let Some(mut managed) = managed {
                if owner.is_automatic() || managed.owner == ControlOwner::ProcessList {
                    managed.owner = owner;
                    self.pending_releases.remove(&identity);
                }
                managed.expected = current;
                self.managed.insert(identity, managed);
            }
            return Ok(ThreadApply::Unchanged);
        }

        let sequence = self.next_apply_sequence;
        self.next_apply_sequence = self.next_apply_sequence.wrapping_add(1).max(1);
        match apply_transition(&mut self.platform, process, thread, current, desired) {
            Ok(()) => {
                self.pending_releases.remove(&identity);
                self.managed.insert(
                    identity,
                    ManagedThreadPriority {
                        baseline,
                        expected: desired,
                        owner,
                        apply_sequence: sequence,
                        verified: managed.as_ref().is_none_or(|managed| managed.verified),
                    },
                );
                Ok(ThreadApply::Applied)
            }
            Err(failure) => {
                if failure.uncertain {
                    self.managed.insert(
                        identity,
                        ManagedThreadPriority {
                            baseline,
                            expected: desired,
                            owner,
                            apply_sequence: sequence,
                            verified: false,
                        },
                    );
                } else if let Some(managed) = managed {
                    self.managed.insert(identity, managed);
                }
                Err(failure.error)
            }
        }
    }

    fn managed_threads_for_pid(
        &self,
        process_id: u32,
    ) -> impl Iterator<Item = (&ThreadIdentity, &ManagedThreadPriority)> {
        // Process identity sorts by PID, then creation time and normalized path.
        let first = ThreadIdentity {
            process: Arc::new(ProcessIdentity::new(
                process_id,
                String::new(),
                PathBuf::new(),
                0,
                None,
            )),
            id: 0,
            creation_time: 0,
        };
        self.managed
            .range(first..)
            .take_while(move |(thread, _)| thread.process.id == process_id)
    }

    fn relinquish_reused_process_identities(
        &mut self,
        identity: &ProcessIdentity,
    ) -> Result<(), ProcessControlError> {
        if self.managed.is_empty() {
            return Ok(());
        }
        let stale = self
            .managed_threads_for_pid(identity.id)
            .filter(|(thread, _)| thread.process.as_ref() != identity)
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>();
        self.relinquish_identities(stale)
    }

    fn relinquish_target(&mut self, target: &ProcessTargetKey) -> Result<(), ProcessControlError> {
        let stale = self
            .managed_threads_for_pid(target.id)
            .filter(|(thread, _)| thread.process.matches_target_key(target))
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>();
        self.relinquish_identities(stale)
    }

    fn relinquish_reused_thread_identity(
        &mut self,
        identity: &ThreadIdentity,
    ) -> Result<(), ProcessControlError> {
        let stale = self
            .managed
            .range(
                ThreadIdentity {
                    creation_time: 0,
                    ..identity.clone()
                }..=ThreadIdentity {
                    creation_time: u64::MAX,
                    ..identity.clone()
                },
            )
            .filter(|(thread, _)| thread.creation_time != identity.creation_time)
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>();
        self.relinquish_identities(stale)
    }

    fn relinquish_missing_threads(
        &mut self,
        process_handle: &P::Process,
        process: &Arc<ProcessIdentity>,
        seen_thread_ids: &BTreeSet<u32>,
    ) -> Result<(), ProcessControlError> {
        let stale = self
            .managed
            .range(
                ThreadIdentity {
                    process: process.clone(),
                    id: 0,
                    creation_time: 0,
                }..=ThreadIdentity {
                    process: process.clone(),
                    id: u32::MAX,
                    creation_time: u64::MAX,
                },
            )
            .filter(|(thread, _)| !seen_thread_ids.contains(&thread.id))
            .map(|(thread, _)| thread.clone())
            .collect::<Vec<_>>();
        let mut first_error = None;
        for identity in stale {
            // Absence from an earlier snapshot is not proof of exit. Keep live or uncertain
            // identities owned; only discard confirmed exits or replacement generations.
            let check = self
                .platform
                .open_managed_thread(process_handle, &identity)
                .and_then(|thread| self.platform.query(&thread).map(|_| ()));
            let result = match check {
                Err(ProcessControlError::ProcessExited) => {
                    self.relinquish_identities(vec![identity])
                }
                other => other,
            };
            if let Err(error) = result {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn relinquish_identities(
        &mut self,
        identities: Vec<ThreadIdentity>,
    ) -> Result<(), ProcessControlError> {
        for identity in identities {
            self.platform.relinquish(&identity)?;
            self.managed.remove(&identity);
            self.pending_releases.remove(&identity);
        }
        Ok(())
    }

    pub(crate) fn queue_guarded_process_list_releases(
        &mut self,
        guard: &crate::config::ProcessGuardSettings,
    ) {
        for (identity, managed) in &self.managed {
            if managed.owner == ControlOwner::ProcessList && guard.excludes(&identity.process.name)
            {
                self.pending_releases.insert(identity.clone());
                self.next_release_retry = Some(Instant::now());
            }
        }
    }

    pub(crate) fn release_policy_except(
        &mut self,
        active_targets: &BTreeSet<ProcessTargetKey>,
    ) -> ThreadPriorityReleaseSummary {
        if self.pending_releases.is_empty() {
            self.next_release_retry = None;
        }
        // Threads for the same exact process are adjacent in the managed map.
        let mut identities = Vec::new();
        let mut previous = None;
        let mut active = false;
        for (identity, managed) in &self.managed {
            if !managed.owner.is_automatic() {
                continue;
            }
            if previous != Some(&identity.process) {
                previous = Some(&identity.process);
                active = active_targets.contains(&identity.process.key());
            }
            if !active {
                identities.push((managed.apply_sequence, identity.clone()));
            }
        }
        self.pending_releases
            .extend(identities.iter().map(|(_, identity)| identity.clone()));
        let summary = self.release_identities(identities);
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

    pub(crate) fn retry_pending_releases(&mut self, now: Instant) -> ThreadPriorityReleaseSummary {
        if self.release_retry_delay(now) != Some(Duration::ZERO) {
            return ThreadPriorityReleaseSummary::default();
        }
        let identities = self
            .pending_releases
            .iter()
            .filter_map(|identity| {
                self.managed
                    .get(identity)
                    .map(|managed| (managed.apply_sequence, identity.clone()))
            })
            .collect();
        let summary = self.release_identities(identities);
        self.pending_releases
            .retain(|identity| self.managed.contains_key(identity));
        self.next_release_retry =
            (!self.pending_releases.is_empty()).then(|| now + Duration::from_secs(1));
        summary
    }

    pub(crate) fn release_all_policy(&mut self) -> ThreadPriorityReleaseSummary {
        self.release_policy_except(&BTreeSet::new())
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        let identities = self
            .managed
            .iter()
            .map(|(identity, managed)| (managed.apply_sequence, identity.clone()))
            .collect::<Vec<_>>();
        let summary = self.release_identities(identities);
        let mut failures = ShutdownFailures::default();
        for failure in summary.failures {
            failures.record(
                format_args!(
                    "{} (process {}, thread {})",
                    failure.process_name, failure.process_id, failure.thread_id
                ),
                &failure.error,
            );
        }
        failures.finish()
    }

    fn release_identities(
        &mut self,
        mut identities: Vec<(u64, ThreadIdentity)>,
    ) -> ThreadPriorityReleaseSummary {
        identities.sort_by_key(|identity| std::cmp::Reverse(identity.0));
        let mut summary = ThreadPriorityReleaseSummary::default();
        let mut opened = None;
        for (_, identity) in identities {
            let result = self.release_identity(&identity, &mut opened);
            match self.finish_release(&identity, result) {
                Ok(restored) => summary.restored_threads += usize::from(restored),
                Err(error) => summary.failures.push(release_failure(&identity, error)),
            }
        }
        summary
    }

    fn finish_release(
        &mut self,
        identity: &ThreadIdentity,
        result: Result<bool, ProcessControlError>,
    ) -> Result<bool, ProcessControlError> {
        let restored = match result {
            Err(ProcessControlError::ProcessExited) => {
                self.relinquish_released_thread(identity)?;
                false
            }
            result => result?,
        };
        self.managed.remove(identity);
        self.pending_releases.remove(identity);
        Ok(restored)
    }

    fn relinquish_released_thread(
        &mut self,
        identity: &ThreadIdentity,
    ) -> Result<(), ProcessControlError> {
        let result = self.platform.relinquish(identity);
        if result.is_err() && self.platform.recovery_helper_has_exited() {
            return Ok(());
        }
        result
    }

    fn release_identity(
        &mut self,
        identity: &ThreadIdentity,
        opened: &mut Option<(Arc<ProcessIdentity>, P::Process)>,
    ) -> Result<bool, ProcessControlError> {
        // Siblings from one claim share the exact identity, including its guard decision.
        if let Some((previous, process)) = opened {
            if Arc::ptr_eq(previous, &identity.process) {
                return self.release_opened(identity, process);
            }
        }
        let target = identity.process.target();
        let (process_identity, process) = self.platform.open_process(&target, true)?;
        if process_identity != *identity.process {
            return Err(ProcessControlError::ProcessExited);
        }
        let (_, process) = opened.insert((Arc::clone(&identity.process), process));
        self.release_opened(identity, process)
    }

    fn release_opened(
        &mut self,
        identity: &ThreadIdentity,
        process: &P::Process,
    ) -> Result<bool, ProcessControlError> {
        let thread = self.platform.open_managed_thread(process, identity)?;
        self.release_thread(identity, process, &thread)
    }

    fn release_thread(
        &mut self,
        identity: &ThreadIdentity,
        process: &P::Process,
        thread: &P::Thread,
    ) -> Result<bool, ProcessControlError> {
        let Some(managed) = self.managed.get_mut(identity) else {
            return Ok(false);
        };
        let current = self.platform.query(thread)?;
        let baseline = managed.baseline;
        if !managed.verified && current != baseline && self.platform.recovery_helper_has_exited() {
            return Err(ProcessControlError::Failed(
                "Thread Priority restoration remains unconfirmed.".to_owned(),
            ));
        }
        if current != managed.expected || current == managed.baseline {
            managed.verified = false;
            self.relinquish_released_thread(identity)?;
            return Ok(false);
        }
        let transition = match self
            .platform
            .begin_change(process, thread, current, baseline)
        {
            Ok(intent) => {
                apply_journaled_transition(&mut self.platform, thread, current, baseline, intent)
            }
            Err(ProcessControlError::ProcessExited) => {
                return Err(ProcessControlError::ProcessExited);
            }
            Err(_) if managed.verified && self.platform.recovery_helper_has_exited() => {
                // Only this thread's captured value can be released without the exited helper.
                if self.platform.query(thread)? != current {
                    return Ok(false);
                }
                return restore_and_verify(&mut self.platform, thread, baseline, |actual| {
                    if actual != current {
                        managed.verified = false;
                    }
                })
                .map(|()| true);
            }
            Err(error) => Err(TransitionFailure::resolved(error)),
        };
        match transition {
            Ok(()) => Ok(true),
            // Preserve a confirmed exit; otherwise recheck for exit during restoration.
            Err(failure)
                if failure.error == ProcessControlError::ProcessExited
                    || matches!(
                        self.platform.query(thread),
                        Err(ProcessControlError::ProcessExited)
                    ) =>
            {
                Err(ProcessControlError::ProcessExited)
            }
            Err(failure) if failure.expected_preserved => {
                match self.relinquish_released_thread(identity) {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        if let Some(managed) = self.managed.get_mut(identity) {
                            managed.expected = baseline;
                        }
                        Err(ProcessControlError::Recovery(format!(
                            "{} Recovery journal relinquish failed: {error}.",
                            failure.error
                        )))
                    }
                }
            }
            Err(failure) => Err(failure.error),
        }
    }

    pub(crate) fn policy_managed_process_count(&self) -> usize {
        // Thread identities sort by exact process identity first.
        let mut previous = None;
        let mut count = 0;
        for (identity, managed) in &self.managed {
            if managed.owner.is_automatic() && previous != Some(&identity.process) {
                previous = Some(&identity.process);
                count += 1;
            }
        }
        count
    }

    pub(crate) fn has_managed_state(&self) -> bool {
        !self.managed.is_empty()
    }
}

impl<P: ThreadPriorityPlatform> Drop for ThreadPriorityController<P> {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[derive(Clone, Copy)]
enum ThreadApply {
    Applied,
    Unchanged,
    Preserved,
}

fn apply_transition<P: ThreadPriorityPlatform>(
    platform: &mut P,
    process: &P::Process,
    thread: &P::Thread,
    original: i32,
    expected: i32,
) -> Result<(), TransitionFailure> {
    let intent = platform
        .begin_change(process, thread, original, expected)
        .map_err(TransitionFailure::resolved)?;
    apply_journaled_transition(platform, thread, original, expected, intent)
}

fn apply_journaled_transition<P: ThreadPriorityPlatform>(
    platform: &mut P,
    thread: &P::Thread,
    original: i32,
    expected: i32,
    intent: P::RecoveryIntent,
) -> Result<(), TransitionFailure> {
    apply_journaled_change(
        platform,
        intent,
        |platform| {
            platform.apply(thread, expected)?;
            let actual = platform.query(thread)?;
            if actual == expected {
                Ok(())
            } else {
                Err(ProcessControlError::Failed(format!(
                    "Thread Priority verification returned {}, expected {}.",
                    thread_priority_label(actual),
                    thread_priority_label(expected)
                )))
            }
        },
        |platform| restore_and_verify(platform, thread, original, |_| {}),
    )
}

fn restore_and_verify<P: ThreadPriorityPlatform>(
    platform: &mut P,
    thread: &P::Thread,
    priority: i32,
    on_mismatch: impl FnOnce(i32),
) -> Result<(), ProcessControlError> {
    platform.apply(thread, priority)?;
    let actual = platform.query(thread)?;
    if actual == priority {
        Ok(())
    } else {
        on_mismatch(actual);
        Err(ProcessControlError::Failed(format!(
            "Thread Priority restoration returned {}, expected {}.",
            thread_priority_label(actual),
            thread_priority_label(priority)
        )))
    }
}

fn release_failure(
    identity: &ThreadIdentity,
    error: ProcessControlError,
) -> ThreadPriorityReleaseFailure {
    ThreadPriorityReleaseFailure {
        process_id: identity.process.id,
        process_name: identity.process.name.clone(),
        thread_id: identity.id,
        error,
    }
}

fn priority_is_preserved(
    preservation: ThreadPriorityPreservation,
    baseline: i32,
    desired: i32,
) -> bool {
    match preservation {
        ThreadPriorityPreservation::Exact => false,
        ThreadPriorityPreservation::PreserveHigher => baseline >= desired,
        ThreadPriorityPreservation::PreserveLower => baseline <= desired,
    }
}

pub(crate) fn current_process_thread_priority(
    target: &ProcessActionTarget,
    allow_cross_session_process_control: bool,
    inventory: &mut ThreadInventory,
) -> Result<Option<ProcessThreadPrioritySetting>, String> {
    ProcessProperties::open(target, allow_cross_session_process_control)
        .map_err(|error| error.to_string())?
        .thread_priority(inventory)
}

impl ProcessProperties {
    pub(crate) fn thread_priority(
        &self,
        inventory: &mut ThreadInventory,
    ) -> Result<Option<ProcessThreadPrioritySetting>, String> {
        let thread_ids = inventory
            .ids(&mut WindowsThreadPriorityPlatform, self.id)
            .map_err(|error| error.to_string())?;
        if thread_ids.is_empty() {
            return Err(ProcessControlError::ProcessExited.to_string());
        }
        let mut current = None;
        for &thread_id in thread_ids {
            let priority = windows_thread_priority::query_thread_for_process(thread_id, self.id)
                .map_err(map_thread_priority_error)
                .map_err(|error| error.to_string())?;
            if current.is_some_and(|existing| existing != priority) {
                return Ok(None);
            }
            current = Some(priority);
        }
        current.map(thread_priority_setting_from_value).transpose()
    }
}

pub(crate) fn thread_priority_is_actionable(priority: ProcessThreadPrioritySetting) -> bool {
    thread_priority_value(priority).is_some()
}

fn thread_priority_value(priority: ProcessThreadPrioritySetting) -> Option<i32> {
    match priority {
        ProcessThreadPrioritySetting::Default => None,
        ProcessThreadPrioritySetting::TimeCritical => {
            Some(windows_thread_priority::PRIORITY_TIME_CRITICAL)
        }
        ProcessThreadPrioritySetting::Highest => Some(windows_thread_priority::PRIORITY_HIGHEST),
        ProcessThreadPrioritySetting::AboveNormal => {
            Some(windows_thread_priority::PRIORITY_ABOVE_NORMAL)
        }
        ProcessThreadPrioritySetting::Normal => Some(windows_thread_priority::PRIORITY_NORMAL),
        ProcessThreadPrioritySetting::BelowNormal => {
            Some(windows_thread_priority::PRIORITY_BELOW_NORMAL)
        }
        ProcessThreadPrioritySetting::Lowest => Some(windows_thread_priority::PRIORITY_LOWEST),
        ProcessThreadPrioritySetting::Idle => Some(windows_thread_priority::PRIORITY_IDLE),
    }
}

fn thread_priority_setting_from_value(
    priority: i32,
) -> Result<ProcessThreadPrioritySetting, String> {
    ProcessThreadPrioritySetting::ADVANCED_ALL
        .into_iter()
        .find(|&level| thread_priority_value(level) == Some(priority))
        .ok_or_else(|| format!("Windows returned unsupported Thread Priority value {priority}."))
}

fn thread_priority_label(priority: i32) -> &'static str {
    match priority {
        windows_thread_priority::PRIORITY_TIME_CRITICAL => "Time Critical",
        windows_thread_priority::PRIORITY_HIGHEST => "Highest",
        windows_thread_priority::PRIORITY_ABOVE_NORMAL => "Above Normal",
        windows_thread_priority::PRIORITY_NORMAL => "Normal",
        windows_thread_priority::PRIORITY_BELOW_NORMAL => "Below Normal",
        windows_thread_priority::PRIORITY_LOWEST => "Lowest",
        windows_thread_priority::PRIORITY_IDLE => "Idle",
        _ => "Unknown",
    }
}

fn map_thread_priority_error(error: ThreadPriorityError) -> ProcessControlError {
    match error {
        ThreadPriorityError::AccessDenied => {
            ProcessControlError::AccessDenied("Access denied.".to_owned())
        }
        ThreadPriorityError::ThreadExited => ProcessControlError::ProcessExited,
        ThreadPriorityError::Failed {
            operation,
            thread_id: Some(thread_id),
            code,
        } => ProcessControlError::Failed(format!(
            "{operation}({thread_id}) failed with error {code}."
        )),
        ThreadPriorityError::Failed {
            operation,
            thread_id: None,
            code,
        } => ProcessControlError::Failed(format!("{operation} failed with error {code}.")),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::Mutex,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn thread_readback_distinguishes_normal_from_unavailable_values() {
        assert_eq!(
            thread_priority_setting_from_value(windows_thread_priority::PRIORITY_NORMAL),
            Ok(ProcessThreadPrioritySetting::Normal)
        );
        assert!(thread_priority_setting_from_value(3).is_err());
    }

    #[derive(Clone)]
    struct FakeThread {
        creation_time: u64,
        priority: i32,
    }

    struct FakeProcess {
        identity: ProcessIdentity,
        threads: BTreeMap<u32, FakeThread>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FakeFailure {
        IdentityUnavailable,
        ProcessSnapshot,
        Inventory,
        OpenExited,
        OpenDenied,
        BeginExited,
        RecoveryBlocked,
        QueryDenied,
        ApplyExited,
        VerifyExited,
        Begin,
        Apply,
        Verify,
        Commit,
        Relinquish,
    }

    struct FakeIntent {
        fail: bool,
        completed: bool,
        events: Arc<Mutex<Vec<String>>>,
    }

    impl Drop for FakeIntent {
        fn drop(&mut self) {
            if !self.completed {
                self.events.lock().unwrap().push("cancel".to_owned());
            }
        }
    }

    impl ProcessRecoveryIntent for FakeIntent {
        fn commit(mut self) -> Result<(), String> {
            self.completed = true;
            self.events.lock().unwrap().push("commit".to_owned());
            if self.fail {
                Err("commit failed".to_owned())
            } else {
                Ok(())
            }
        }

        fn retain_pending(mut self, _reason: &str) -> Result<(), String> {
            self.completed = true;
            self.events
                .lock()
                .unwrap()
                .push("retain_pending".to_owned());
            Ok(())
        }
    }

    struct FakePlatform {
        process: FakeProcess,
        other_threads: BTreeMap<u32, Vec<u32>>,
        snapshot_ids: Option<Vec<u32>>,
        snapshot_sessions: Vec<bool>,
        process_opens: usize,
        thread_opens: usize,
        queries: usize,
        failures: VecDeque<FakeFailure>,
        events: Arc<Mutex<Vec<String>>>,
        helper_exited: bool,
        next_applied_priority: Option<i32>,
    }

    impl FakePlatform {
        fn new(priorities: &[i32]) -> Self {
            let threads = priorities
                .iter()
                .enumerate()
                .map(|(index, priority)| {
                    (
                        100 + index as u32,
                        FakeThread {
                            creation_time: 1000 + index as u64,
                            priority: *priority,
                        },
                    )
                })
                .collect();
            Self {
                process: FakeProcess {
                    identity: process_identity(7),
                    threads,
                },
                other_threads: BTreeMap::new(),
                snapshot_ids: None,
                snapshot_sessions: Vec::new(),
                process_opens: 0,
                thread_opens: 0,
                queries: 0,
                failures: VecDeque::new(),
                events: Arc::new(Mutex::new(Vec::new())),
                helper_exited: false,
                next_applied_priority: None,
            }
        }

        fn fail_next(&mut self, failure: FakeFailure) {
            self.failures.push_back(failure);
        }

        fn take_failure(&mut self, failure: FakeFailure) -> bool {
            if self.failures.front() == Some(&failure) {
                self.failures.pop_front();
                true
            } else {
                false
            }
        }
    }

    impl ThreadPriorityPlatform for FakePlatform {
        type Process = u32;
        type Thread = u32;
        type RecoveryIntent = FakeIntent;

        fn open_process(
            &mut self,
            target: &ProcessControlTarget,
            _: bool,
        ) -> Result<(ProcessIdentity, Self::Process), ProcessControlError> {
            self.process_opens += 1;
            if self.take_failure(FakeFailure::IdentityUnavailable) {
                return Err(ProcessControlError::Unavailable(
                    "identity unavailable".into(),
                ));
            }
            if target.id != self.process.identity.id
                || target.creation_time != self.process.identity.creation_time
            {
                return Err(ProcessControlError::ProcessExited);
            }
            Ok((self.process.identity.clone(), target.id))
        }

        fn thread_inventory(&mut self) -> Result<BTreeMap<u32, Vec<u32>>, ProcessControlError> {
            self.events.lock().unwrap().push("inventory".into());
            if self.take_failure(FakeFailure::Inventory) {
                return Err(ProcessControlError::Failed("inventory failed".into()));
            }
            let mut inventory = self.other_threads.clone();
            inventory.insert(
                self.process.identity.id,
                self.process.threads.keys().copied().collect(),
            );
            Ok(inventory)
        }

        fn process_thread_ids(
            &mut self,
            target: &ProcessControlTarget,
            identity: &ProcessIdentity,
            allow_cross_session_process_control: bool,
        ) -> Option<Vec<u32>> {
            assert_eq!(target.key(), identity.key());
            self.snapshot_sessions
                .push(allow_cross_session_process_control);
            if self.take_failure(FakeFailure::ProcessSnapshot) {
                return None;
            }
            Some(
                self.snapshot_ids
                    .clone()
                    .unwrap_or_else(|| self.process.threads.keys().copied().collect()),
            )
        }

        fn open_thread(
            &mut self,
            _: &Self::Process,
            identity: &Arc<ProcessIdentity>,
            thread_id: u32,
        ) -> Result<(ThreadIdentity, Self::Thread), ProcessControlError> {
            self.thread_opens += 1;
            if self.take_failure(FakeFailure::OpenExited) {
                return Err(ProcessControlError::ProcessExited);
            }
            if self.take_failure(FakeFailure::OpenDenied) {
                return Err(ProcessControlError::AccessDenied("open denied".into()));
            }
            let thread = self
                .process
                .threads
                .get(&thread_id)
                .ok_or(ProcessControlError::ProcessExited)?;
            Ok((
                ThreadIdentity {
                    process: identity.clone(),
                    id: thread_id,
                    creation_time: thread.creation_time,
                },
                thread_id,
            ))
        }

        fn denied_thread_is_stale(&mut self, identity: &ThreadIdentity) -> bool {
            self.events.lock().unwrap().push("probe".into());
            self.other_threads.iter().any(|(owner, threads)| {
                *owner != identity.process.id && threads.contains(&identity.id)
            })
        }

        fn query(&mut self, thread: &Self::Thread) -> Result<i32, ProcessControlError> {
            self.queries += 1;
            if self.take_failure(FakeFailure::QueryDenied) {
                return Err(ProcessControlError::AccessDenied("query denied".into()));
            }
            let priority = self
                .process
                .threads
                .get(thread)
                .map(|thread| thread.priority)
                .ok_or(ProcessControlError::ProcessExited)?;
            if priority != THREAD_PRIORITY_NORMAL && self.take_failure(FakeFailure::VerifyExited) {
                self.process.threads.remove(thread);
                return Err(ProcessControlError::ProcessExited);
            }
            if priority != THREAD_PRIORITY_NORMAL && self.take_failure(FakeFailure::Verify) {
                Err(ProcessControlError::Failed("query failed".to_owned()))
            } else {
                Ok(priority)
            }
        }

        fn begin_change(
            &mut self,
            _: &Self::Process,
            _: &Self::Thread,
            _: i32,
            _: i32,
        ) -> Result<Self::RecoveryIntent, ProcessControlError> {
            self.events.lock().unwrap().push("begin".to_owned());
            if self.take_failure(FakeFailure::BeginExited) {
                return Err(ProcessControlError::ProcessExited);
            }
            if self.take_failure(FakeFailure::RecoveryBlocked) {
                return Err(ProcessControlError::Recovery(
                    crate::action_log::MUTATION_RECOVERY_BLOCKED.to_owned(),
                ));
            }
            if self.helper_exited || self.take_failure(FakeFailure::Begin) {
                return Err(ProcessControlError::Failed("begin failed".to_owned()));
            }
            let fail = self.take_failure(FakeFailure::Commit);
            Ok(FakeIntent {
                fail,
                completed: false,
                events: Arc::clone(&self.events),
            })
        }

        fn apply(
            &mut self,
            thread: &Self::Thread,
            priority: i32,
        ) -> Result<(), ProcessControlError> {
            self.events
                .lock()
                .unwrap()
                .push(format!("apply:{thread}:{priority}"));
            if self.take_failure(FakeFailure::ApplyExited) {
                self.process.threads.remove(thread);
                return Err(ProcessControlError::ProcessExited);
            }
            if self.take_failure(FakeFailure::Apply) {
                return Err(ProcessControlError::Failed("apply failed".to_owned()));
            }
            let actual = self.next_applied_priority.take().unwrap_or(priority);
            self.process
                .threads
                .get_mut(thread)
                .ok_or(ProcessControlError::ProcessExited)?
                .priority = actual;
            Ok(())
        }

        fn recovery_helper_has_exited(&mut self) -> bool {
            self.helper_exited
        }

        fn relinquish(&mut self, identity: &ThreadIdentity) -> Result<(), ProcessControlError> {
            self.events.lock().unwrap().push(format!(
                "relinquish:{}:{}:{}:{}",
                identity.process.id,
                identity.process.creation_time,
                identity.id,
                identity.creation_time
            ));
            if self.helper_exited || self.take_failure(FakeFailure::Relinquish) {
                Err(ProcessControlError::Failed("relinquish failed".to_owned()))
            } else {
                Ok(())
            }
        }
    }

    fn process_identity(creation_time: u64) -> ProcessIdentity {
        ProcessIdentity::new(
            42,
            "app.exe".to_owned(),
            PathBuf::from(r"C:\Apps\app.exe"),
            creation_time,
            Some(1),
        )
    }

    fn target(creation_time: u64) -> ProcessControlTarget {
        ProcessControlTarget::automatic(
            42,
            "app.exe".to_owned(),
            PathBuf::from(r"C:\Apps\app.exe"),
            creation_time,
        )
    }

    fn claim(
        owner: ControlOwner,
        priority: ProcessThreadPrioritySetting,
        preservation: ThreadPriorityPreservation,
    ) -> ThreadPriorityClaim {
        ThreadPriorityClaim {
            target: target(7),
            owner,
            priority,
            preservation,
        }
    }

    fn action_target() -> ProcessActionTarget {
        ProcessActionTarget {
            id: 42,
            name: "app.exe".to_owned(),
            executable_path: PathBuf::from(r"C:\Apps\app.exe"),
            creation_time: 7,
            session_id: Some(1),
            is_service_account: Some(false),
        }
    }

    #[test]
    fn denied_thread_reopens_keep_ownership_until_replacement_is_confirmed() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        // A new claim has no original thread generation to retire.
        controller.platform.fail_next(FakeFailure::OpenDenied);
        assert!(matches!(
            controller.apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true),
            Err(ProcessControlError::AccessDenied(_))
        ));
        assert!(!controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "probe"));
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
            .unwrap();
        controller.platform.events.lock().unwrap().clear();

        controller.platform.fail_next(FakeFailure::OpenDenied);
        let denied = controller.release_all_policy();
        assert!(matches!(
            denied.failures[0].error,
            ProcessControlError::AccessDenied(_)
        ));
        assert!(controller.has_managed_state());
        assert_eq!(controller.pending_releases.len(), 1);

        controller.platform.process.threads.remove(&100);
        controller.platform.other_threads.insert(73, vec![100]);
        controller.platform.fail_next(FakeFailure::OpenDenied);
        let released = controller.release_all_policy();
        assert!(released.failures.is_empty());
        assert_eq!(released.restored_threads, 0);
        assert!(!controller.has_managed_state());
        assert_eq!(
            *controller.platform.events.lock().unwrap(),
            ["probe", "probe", "relinquish:42:7:100:1000"]
        );
    }

    #[test]
    fn failed_and_partial_replacements_keep_exact_pending_releases() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0, 0]));
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        assert_eq!(controller.release_all_policy().failures.len(), 2);
        assert_eq!(controller.policy_managed_process_count(), 1);
        let due = controller.next_release_retry.unwrap();
        for failure in [FakeFailure::IdentityUnavailable, FakeFailure::Inventory] {
            controller.platform.fail_next(failure);
            assert!(controller
                .apply_process_list_action(
                    &action_target(),
                    ProcessThreadPrioritySetting::AboveNormal,
                    true,
                    &Default::default()
                )
                .is_err());
            assert_eq!(controller.pending_releases.len(), 2);
            assert!(controller.release_retry_delay(Instant::now()).is_some());
            for _ in 0..8 {
                assert!(controller
                    .release_policy_except(&BTreeSet::from([target(7).key()]))
                    .failures
                    .is_empty());
                assert_eq!(controller.next_release_retry, Some(due));
            }
        }
        // The first thread fails; the second accepts the replacement.
        controller.platform.fail_next(FakeFailure::QueryDenied);
        assert!(controller
            .apply_process_list_action(
                &action_target(),
                ProcessThreadPrioritySetting::AboveNormal,
                true,
                &Default::default()
            )
            .is_err());
        assert_eq!(
            controller
                .pending_releases
                .iter()
                .map(|id| id.id)
                .collect::<Vec<_>>(),
            vec![100]
        );
        let now = due - Duration::from_millis(1);
        assert_eq!(controller.retry_pending_releases(now).restored_threads, 0);
        assert_eq!(controller.retry_pending_releases(due).restored_threads, 1);
        assert_eq!(controller.policy_managed_process_count(), 0);
        assert_eq!(controller.platform.process.threads[&100].priority, 0);
        assert_eq!(
            controller.platform.process.threads[&101].priority,
            THREAD_PRIORITY_ABOVE_NORMAL
        );
        assert!(controller.release_retry_delay(now).is_none());
        controller.shutdown().unwrap();
    }

    #[test]
    fn inventory_is_lazy_shared_and_fresh_between_operations() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        let mut inventory = ThreadInventory::default();
        assert!(controller.platform.events.lock().unwrap().is_empty());
        controller
            .apply_policy_claim(&mut inventory, policy.clone(), true)
            .unwrap();
        let writes = controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.starts_with("apply:"))
            .count();
        let outcome = controller
            .apply_policy_claim(&mut inventory, policy.clone(), true)
            .unwrap();
        assert_eq!(outcome.unchanged_threads, 1);
        assert!(inventory
            .ids(&mut controller.platform, 999)
            .unwrap()
            .is_empty());
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| *e == "inventory")
                .count(),
            1
        );
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.starts_with("apply:"))
                .count(),
            writes
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
            .unwrap();
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| *e == "inventory")
                .count(),
            2
        );
    }

    #[test]
    fn multiple_process_targets_share_discovery_but_not_thread_candidates() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        controller.platform.other_threads.insert(99, vec![200]);
        let mut policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        let mut inventory = ThreadInventory::default();
        assert_eq!(
            controller
                .apply_policy_claim(&mut inventory, policy.clone(), true)
                .unwrap()
                .applied_threads,
            1
        );
        controller.platform.process.identity.id = 99;
        controller.platform.process.threads = BTreeMap::from([(
            200,
            FakeThread {
                creation_time: 2000,
                priority: 0,
            },
        )]);
        policy.target.id = 99;
        assert_eq!(
            controller
                .apply_policy_claim(&mut inventory, policy, true)
                .unwrap()
                .applied_threads,
            1
        );
        assert_eq!(controller.managed.len(), 2);
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| *e == "inventory")
                .count(),
            1
        );
        assert_eq!(
            controller.platform.process.threads[&200].priority,
            THREAD_PRIORITY_BELOW_NORMAL
        );
        controller.shutdown().unwrap();
    }

    #[test]
    fn small_policy_passes_bound_process_snapshots_and_keep_live_checks() {
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::AboveNormal,
            ThreadPriorityPreservation::Exact,
        );
        for (count, attempts) in [(0, 0), (1, 1), (4, 4), (5, 0)] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
            let mut inventory = ThreadInventory::for_policy(count);
            for _ in 0..6 {
                controller
                    .apply_policy_claim(&mut inventory, policy.clone(), false)
                    .unwrap();
            }
            assert_eq!(controller.platform.snapshot_sessions, vec![false; attempts]);
            assert_eq!(controller.platform.process_opens, 6);
            assert_eq!(controller.platform.thread_opens, 6);
            assert_eq!(
                controller
                    .platform
                    .events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| *e == "inventory")
                    .count(),
                1
            );
        }

        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        let mut inventory = ThreadInventory::for_policy(2);
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        assert!(matches!(
            controller.apply_policy_claim(&mut inventory, policy.clone(), true),
            Err(ProcessControlError::Unavailable(_))
        ));
        assert_eq!(controller.platform.thread_opens, 0);
        let mut adaptive = policy;
        adaptive.owner = ControlOwner::AdaptiveEngine;
        controller
            .apply_policy_claim(&mut inventory, adaptive, true)
            .unwrap();
        assert!(controller.platform.snapshot_sessions.is_empty());
    }

    #[test]
    fn unusable_process_snapshots_fall_back_before_writing_and_share_discovery() {
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::AboveNormal,
            ThreadPriorityPreservation::Exact,
        );
        for invalid in [
            None,
            Some(vec![]),
            Some(vec![0, 100, 101]),
            Some(vec![100, 100, 101]),
            Some(vec![100]),
        ] {
            let mut controller =
                ThreadPriorityController::with_platform(FakePlatform::new(&[0, 0]));
            controller
                .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
                .unwrap();
            controller.platform.events.lock().unwrap().clear();
            if invalid.is_none() {
                controller.platform.fail_next(FakeFailure::ProcessSnapshot);
            }
            controller.platform.snapshot_ids = invalid;
            let mut changed = policy.clone();
            changed.priority = ProcessThreadPrioritySetting::BelowNormal;
            let mut inventory = ThreadInventory::for_policy(2);
            for expected in [2, 0] {
                let outcome = controller
                    .apply_policy_claim(&mut inventory, changed.clone(), true)
                    .unwrap();
                assert_eq!(outcome.applied_threads, expected);
            }
            assert_eq!(controller.platform.snapshot_sessions, [true]);
            assert!(!inventory.failed());
            let events = controller.platform.events.lock().unwrap();
            assert_eq!(events[0], "inventory");
            assert_eq!(events.iter().filter(|e| *e == "inventory").count(), 1);
        }
    }

    #[test]
    fn inventory_failure_is_cached_and_does_not_block_release() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        let mut inventory = ThreadInventory::for_policy(3);
        controller
            .apply_policy_claim(&mut inventory, policy.clone(), true)
            .unwrap();
        controller.platform.events.lock().unwrap().clear();
        controller.platform.fail_next(FakeFailure::ProcessSnapshot);
        controller.platform.fail_next(FakeFailure::Inventory);
        for _ in 0..3 {
            assert!(controller
                .apply_policy_claim(&mut inventory, policy.clone(), true)
                .is_err());
            assert_eq!(controller.managed.len(), 1);
        }
        assert!(inventory.failed());
        assert_eq!(controller.platform.snapshot_sessions, [true, true]);
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| *e == "inventory")
                .count(),
            1
        );
        assert!(controller.release_all_policy().failures.is_empty());
        assert_eq!(controller.platform.process.threads[&100].priority, 0);
        assert!(controller.managed.is_empty());
    }

    #[test]
    fn stale_empty_inventory_retains_new_live_and_uncertain_threads() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[]));
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        let mut old = ThreadInventory::default();
        assert_eq!(
            controller
                .apply_policy_claim(&mut old, policy.clone(), true)
                .unwrap(),
            ThreadPriorityApplyOutcome::default()
        );
        controller.platform.process.threads.insert(
            100,
            FakeThread {
                creation_time: 1000,
                priority: 0,
            },
        );
        controller
            .apply_process_list_action(
                &action_target(),
                ProcessThreadPrioritySetting::BelowNormal,
                true,
                &Default::default(),
            )
            .unwrap();
        controller
            .apply_policy_claim(&mut old, policy.clone(), true)
            .unwrap();
        assert_eq!(controller.managed.len(), 1);
        controller.platform.fail_next(FakeFailure::QueryDenied);
        assert!(matches!(
            controller.apply_policy_claim(&mut old, policy.clone(), true),
            Err(ProcessControlError::AccessDenied(_))
        ));
        assert_eq!(controller.managed.len(), 1);
        controller.platform.process.threads.remove(&100);
        controller
            .apply_policy_claim(&mut old, policy, true)
            .unwrap();
        assert!(controller.managed.is_empty());
    }

    #[test]
    fn uncertain_identity_keeps_recovery_and_disabled_cleanup_retries() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0]));
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .unwrap();
        controller.platform.events.lock().unwrap().clear();
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        assert!(controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .is_err());
        assert_eq!(controller.managed.len(), 1);
        assert!(controller.platform.events.lock().unwrap().is_empty());
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        assert_eq!(controller.release_all_policy().failures.len(), 1);
        let now = Instant::now();
        assert!(controller.release_retry_delay(now).is_some());
        assert_eq!(
            controller
                .retry_pending_releases(now + Duration::from_secs(2))
                .restored_threads,
            1
        );
        assert_eq!(controller.platform.process.threads[&100].priority, 0);
        assert!(controller.managed.is_empty());
        assert!(controller.release_retry_delay(now).is_none());

        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .unwrap();
        controller
            .platform
            .fail_next(FakeFailure::IdentityUnavailable);
        controller.release_all_policy();
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
            .unwrap();
        assert!(controller.release_retry_delay(now).is_none());
        assert_eq!(
            controller
                .retry_pending_releases(now + Duration::from_secs(5))
                .restored_threads,
            0
        );
        controller.shutdown().unwrap();
    }

    #[test]
    fn priority_mapping_uses_thread_offsets() {
        assert_eq!(
            thread_priority_value(ProcessThreadPrioritySetting::TimeCritical),
            Some(THREAD_PRIORITY_TIME_CRITICAL)
        );
        assert_eq!(
            thread_priority_value(ProcessThreadPrioritySetting::Highest),
            Some(THREAD_PRIORITY_HIGHEST)
        );
        assert_eq!(
            thread_priority_value(ProcessThreadPrioritySetting::Default),
            None
        );
    }

    #[test]
    fn unmanaged_matching_threads_are_not_adopted() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);

        let result = controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::Normal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();

        assert_eq!(result.unchanged_threads, 2);
        assert!(!controller.has_managed_state());
    }

    #[test]
    fn mixed_process_list_baselines_are_captured_and_restored_individually() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_LOWEST]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let target = action_target();
        let guard = Default::default();

        let result = controller
            .apply_process_list_action(
                &target,
                ProcessThreadPrioritySetting::AboveNormal,
                true,
                &guard,
            )
            .unwrap();
        assert_eq!(result.applied_threads, 2);
        controller
            .apply_process_list_action(
                &target,
                ProcessThreadPrioritySetting::BelowNormal,
                true,
                &guard,
            )
            .unwrap();
        assert!(!controller
            .restore_process_list_action(
                &target,
                ProcessThreadPrioritySetting::AboveNormal,
                true,
                &guard,
            )
            .unwrap());
        assert!(controller
            .restore_process_list_action(
                &target,
                ProcessThreadPrioritySetting::BelowNormal,
                true,
                &guard,
            )
            .unwrap());

        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_NORMAL
        );
        assert_eq!(
            controller.platform.process.threads[&101].priority,
            THREAD_PRIORITY_LOWEST
        );
        assert!(!controller.has_managed_state());
    }

    #[test]
    fn unsupported_baselines_are_preserved_for_manual_and_automatic_claims() {
        for owner in [
            ControlOwner::ProcessList,
            ControlOwner::ThreadPriority,
            ControlOwner::AdaptiveEngine,
        ] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[
                -4,
                3,
                THREAD_PRIORITY_NORMAL,
            ]));
            let outcome = controller
                .apply_process_claim(
                    &mut ThreadInventory::default(),
                    claim(
                        owner,
                        ProcessThreadPrioritySetting::BelowNormal,
                        ThreadPriorityPreservation::Exact,
                    ),
                    true,
                )
                .unwrap();
            assert_eq!(outcome.preserved_threads, 2);
            assert_eq!(outcome.applied_threads, 1);
            assert_eq!(controller.managed.len(), 1);
            assert_eq!(controller.platform.process.threads[&100].priority, -4);
            assert_eq!(controller.platform.process.threads[&101].priority, 3);
            controller.shutdown().unwrap();
            assert_eq!(
                controller.platform.process.threads[&102].priority,
                THREAD_PRIORITY_NORMAL
            );
            assert!(!controller.has_managed_state());
        }
    }

    #[test]
    fn process_list_action_is_superseded_by_automatic_policy() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_process_list_action(
                &action_target(),
                ProcessThreadPrioritySetting::AboveNormal,
                true,
                &Default::default(),
            )
            .unwrap();
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();

        let managed = controller.managed.values().next().unwrap();
        assert_eq!(managed.owner, ControlOwner::ThreadPriority);
        assert_eq!(managed.baseline, THREAD_PRIORITY_NORMAL);
        assert_eq!(managed.expected, THREAD_PRIORITY_BELOW_NORMAL);
    }

    #[test]
    fn static_to_adaptive_replacement_keeps_the_first_baseline() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::AdaptiveEngine,
                    ProcessThreadPrioritySetting::AboveNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();

        let managed = controller.managed.values().next().unwrap();
        assert_eq!(managed.owner, ControlOwner::AdaptiveEngine);
        assert_eq!(managed.baseline, THREAD_PRIORITY_NORMAL);
    }

    #[test]
    fn preservation_uses_the_original_baseline_and_releases_managed_state() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL; 2]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        let result = controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::AdaptiveEngine,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::PreserveHigher,
                ),
                true,
            )
            .unwrap();

        assert_eq!(result.preserved_threads, 2);
        assert_eq!(controller.platform.process_opens, 2);
        assert_eq!(controller.platform.thread_opens, 4);
        // Each thread gets two reads on apply, then classification, fresh release and verification.
        assert_eq!(controller.platform.queries, 10);
        assert!(!controller.has_managed_state());
        assert!(controller
            .platform
            .process
            .threads
            .values()
            .all(|thread| thread.priority == THREAD_PRIORITY_NORMAL));
    }

    #[test]
    fn preserved_release_retains_failures_and_cleans_up_a_confirmed_exit() {
        let mut controller =
            ThreadPriorityController::with_platform(FakePlatform::new(&[THREAD_PRIORITY_NORMAL]));
        let policy = |preservation| {
            claim(
                ControlOwner::ThreadPriority,
                ProcessThreadPrioritySetting::BelowNormal,
                preservation,
            )
        };
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                policy(ThreadPriorityPreservation::Exact),
                true,
            )
            .unwrap();
        let preserve = policy(ThreadPriorityPreservation::PreserveHigher);
        controller.platform.fail_next(FakeFailure::Begin);
        assert_eq!(controller.release_all_policy().failures.len(), 1);
        controller.platform.fail_next(FakeFailure::Begin);
        assert!(controller
            .apply_policy_claim(&mut ThreadInventory::default(), preserve.clone(), true)
            .is_err());
        assert!(controller.has_managed_state());
        assert!(controller.release_retry_delay(Instant::now()).is_some());
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_BELOW_NORMAL
        );
        controller.platform.fail_next(FakeFailure::ApplyExited);
        assert!(matches!(
            controller.apply_policy_claim(&mut ThreadInventory::default(), preserve, true),
            Err(ProcessControlError::ProcessExited)
        ));
        assert!(!controller.has_managed_state());
        assert!(controller.release_retry_delay(Instant::now()).is_none());
        assert!(controller
            .platform
            .events
            .lock()
            .unwrap()
            .ends_with(&["cancel".into(), "relinquish:42:7:100:1000".into()]));
    }

    #[test]
    fn new_threads_are_discovered_and_exited_threads_are_relinquished() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::for_policy(1), policy.clone(), true)
            .unwrap();
        controller.platform.process.threads.insert(
            101,
            FakeThread {
                creation_time: 1001,
                priority: THREAD_PRIORITY_NORMAL,
            },
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::for_policy(1), policy.clone(), true)
            .unwrap();
        assert_eq!(controller.managed.len(), 2);
        assert_eq!(controller.platform.snapshot_sessions, [true, true]);
        assert!(!controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "inventory"));
        controller.platform.process.threads.remove(&100);
        controller
            .apply_policy_claim(&mut ThreadInventory::for_policy(1), policy, true)
            .unwrap();

        assert_eq!(controller.managed.len(), 1);
        assert!(controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "relinquish:42:7:100:1000"));
    }

    #[test]
    fn a_thread_that_exits_during_enumeration_does_not_block_its_siblings() {
        let mut platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_NORMAL]);
        platform.fail_next(FakeFailure::OpenExited);
        let mut controller = ThreadPriorityController::with_platform(platform);

        let outcome = controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();

        assert_eq!(outcome.applied_threads, 1);
        assert_eq!(controller.managed.len(), 1);
    }

    #[test]
    fn thread_id_reuse_relinquishes_the_old_exact_identity() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .unwrap();
        let thread = controller.platform.process.threads.get_mut(&100).unwrap();
        thread.creation_time = 2000;
        thread.priority = THREAD_PRIORITY_NORMAL;
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
            .unwrap();

        assert_eq!(controller.managed.len(), 1);
        assert_eq!(
            controller.managed.keys().next().unwrap().creation_time,
            2000
        );
    }

    #[test]
    fn process_id_reuse_relinquishes_every_old_thread_identity() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller.platform.process.identity = process_identity(8);
        let thread = controller.platform.process.threads.get_mut(&100).unwrap();
        thread.creation_time = 2000;
        thread.priority = THREAD_PRIORITY_NORMAL;

        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                ThreadPriorityClaim {
                    target: target(8),
                    owner: ControlOwner::ThreadPriority,
                    priority: ProcessThreadPrioritySetting::BelowNormal,
                    preservation: ThreadPriorityPreservation::Exact,
                },
                true,
            )
            .unwrap();

        assert_eq!(controller.managed.len(), 1);
        assert_eq!(
            controller
                .managed
                .keys()
                .next()
                .unwrap()
                .process
                .creation_time,
            8
        );
        assert!(controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "relinquish:42:7:100:1000"));
    }

    #[test]
    fn active_threads_share_one_identity_and_release_only_the_inactive_generation() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[0, 0]));
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        let mut threads = controller.managed.keys();
        let first = threads.next().unwrap();
        assert!(Arc::ptr_eq(
            &first.process,
            &threads.next().unwrap().process
        ));
        let older = ThreadIdentity {
            process: Arc::new(process_identity(6)),
            ..first.clone()
        };
        controller.managed.insert(
            older,
            ManagedThreadPriority {
                baseline: THREAD_PRIORITY_NORMAL,
                expected: THREAD_PRIORITY_BELOW_NORMAL,
                owner: ControlOwner::ThreadPriority,
                apply_sequence: 0,
                verified: true,
            },
        );
        let summary = controller.release_policy_except(&BTreeSet::from([target(7).key()]));
        assert!(summary.failures.is_empty());
        assert_eq!(summary.restored_threads, 0);
        assert_eq!(controller.managed.len(), 2);
        assert!(controller
            .managed
            .keys()
            .all(|id| id.process.creation_time == 7));
        let opens = controller.platform.process_opens;
        assert_eq!(controller.release_all_policy().restored_threads, 2);
        assert_eq!(controller.platform.process_opens - opens, 1);
    }

    #[test]
    fn reused_process_lookup_checks_all_generations_of_only_that_pid() {
        let platform = FakePlatform::new(&[]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let current = process_identity(8);
        let mut previous_pid = current.clone();
        previous_pid.id -= 1;
        let mut next_pid = current.clone();
        next_pid.id += 1;
        let previous_path = ProcessIdentity::new(
            current.id,
            "another.exe".to_owned(),
            PathBuf::from(r"C:\Apps\another.exe"),
            current.creation_time,
            current.session_id,
        );
        let thread = |process, id| ThreadIdentity {
            process: Arc::new(process),
            id,
            creation_time: 0,
        };
        let retained = [
            thread(previous_pid, 100),
            thread(current.clone(), 100),
            thread(next_pid, 100),
        ];
        let stale = [thread(process_identity(0), 100), thread(previous_path, 101)];
        for identity in retained.iter().chain(&stale) {
            controller.managed.insert(
                identity.clone(),
                ManagedThreadPriority {
                    baseline: THREAD_PRIORITY_NORMAL,
                    expected: THREAD_PRIORITY_BELOW_NORMAL,
                    owner: ControlOwner::ThreadPriority,
                    apply_sequence: 1,
                    verified: true,
                },
            );
            controller.pending_releases.insert(identity.clone());
        }

        controller
            .relinquish_reused_process_identities(&current)
            .unwrap();

        assert!(controller.managed.keys().eq(&retained));
        assert!(controller.pending_releases.iter().eq(&retained));
        assert_eq!(
            *controller.platform.events.lock().unwrap(),
            ["relinquish:42:0:100:0", "relinquish:42:8:101:0"]
        );
    }

    #[test]
    fn stale_process_observation_relinquishes_the_exited_exact_instance() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .unwrap();
        controller.platform.process.identity = process_identity(8);

        assert_eq!(
            controller.apply_policy_claim(&mut ThreadInventory::default(), policy, true),
            Err(ProcessControlError::ProcessExited)
        );
        assert!(!controller.has_managed_state());
        assert!(controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| event == "relinquish:42:7:100:1000"));
    }

    #[test]
    fn external_break_relinquishes_and_rebases_before_reassertion() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        let policy = claim(
            ControlOwner::ThreadPriority,
            ProcessThreadPrioritySetting::BelowNormal,
            ThreadPriorityPreservation::Exact,
        );
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
            .unwrap();
        controller
            .platform
            .process
            .threads
            .get_mut(&100)
            .unwrap()
            .priority = THREAD_PRIORITY_ABOVE_NORMAL;
        controller
            .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
            .unwrap();

        assert_eq!(
            controller.managed.values().next().unwrap().baseline,
            THREAD_PRIORITY_ABOVE_NORMAL
        );
    }

    #[test]
    fn helper_exit_does_not_restore_after_an_unacknowledged_drift() {
        for during_claim in [false, true] {
            let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
            let mut controller = ThreadPriorityController::with_platform(platform);
            let policy = claim(
                ControlOwner::ThreadPriority,
                ProcessThreadPrioritySetting::BelowNormal,
                ThreadPriorityPreservation::Exact,
            );
            controller
                .apply_policy_claim(&mut ThreadInventory::default(), policy.clone(), true)
                .unwrap();
            controller
                .platform
                .process
                .threads
                .get_mut(&100)
                .unwrap()
                .priority = THREAD_PRIORITY_ABOVE_NORMAL;
            controller.platform.fail_next(FakeFailure::Relinquish);
            if during_claim {
                assert!(controller
                    .apply_policy_claim(&mut ThreadInventory::default(), policy, true)
                    .is_err());
            } else {
                assert!(controller.shutdown().is_err());
            }
            assert!(controller.has_managed_state());

            controller.platform.helper_exited = true;
            controller
                .platform
                .process
                .threads
                .get_mut(&100)
                .unwrap()
                .priority = THREAD_PRIORITY_BELOW_NORMAL;
            assert!(controller.shutdown().is_err());
            assert_eq!(
                controller.platform.process.threads[&100].priority,
                THREAD_PRIORITY_BELOW_NORMAL
            );
        }
    }

    #[test]
    fn external_break_is_not_overwritten_during_release() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller
            .platform
            .process
            .threads
            .get_mut(&100)
            .unwrap()
            .priority = THREAD_PRIORITY_ABOVE_NORMAL;

        let summary = controller.release_all_policy();

        assert!(summary.failures.is_empty());
        assert!(!controller.has_managed_state());
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_ABOVE_NORMAL
        );
    }

    #[test]
    fn failed_thread_priority_changes_leave_the_original_priority_unmanaged() {
        for failure in [FakeFailure::Begin, FakeFailure::Apply, FakeFailure::Verify] {
            let mut platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
            platform.fail_next(failure);
            let mut controller = ThreadPriorityController::with_platform(platform);
            let policy = claim(
                ControlOwner::ThreadPriority,
                ProcessThreadPrioritySetting::BelowNormal,
                ThreadPriorityPreservation::Exact,
            );
            let result =
                controller.apply_policy_claim(&mut ThreadInventory::default(), policy, true);
            assert!(result.is_err(), "{failure:?}");
            assert!(
                controller.platform.failures.is_empty(),
                "missed {failure:?}"
            );
            assert_eq!(
                controller.platform.process.threads[&100].priority, THREAD_PRIORITY_NORMAL,
                "{failure:?}"
            );
            assert!(!controller.has_managed_state(), "{failure:?}");
        }
    }

    #[test]
    fn commit_failure_retains_verified_target_and_the_first_baseline() {
        for replacing in [false, true] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[
                THREAD_PRIORITY_NORMAL,
            ]));
            if replacing {
                controller
                    .apply_policy_claim(
                        &mut ThreadInventory::default(),
                        claim(
                            ControlOwner::ThreadPriority,
                            ProcessThreadPrioritySetting::BelowNormal,
                            ThreadPriorityPreservation::Exact,
                        ),
                        true,
                    )
                    .unwrap();
            }
            controller.platform.fail_next(FakeFailure::Commit);
            let error = controller
                .apply_policy_claim(
                    &mut ThreadInventory::default(),
                    claim(
                        ControlOwner::ThreadPriority,
                        ProcessThreadPrioritySetting::AboveNormal,
                        ThreadPriorityPreservation::Exact,
                    ),
                    true,
                )
                .unwrap_err();
            assert!(error.to_string().contains("commit failed"));
            assert_eq!(
                controller.platform.process.threads[&100].priority,
                THREAD_PRIORITY_ABOVE_NORMAL
            );
            let managed = controller.managed.values().next().unwrap();
            assert_eq!(
                (managed.baseline, managed.expected),
                (THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL)
            );
            let events = controller.platform.events.lock().unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.starts_with("apply:"))
                    .count(),
                if replacing { 2 } else { 1 }
            );
            assert!(!events.iter().any(|event| event.starts_with("relinquish:")));
            drop(events);
            controller.shutdown().unwrap();
            assert_eq!(
                controller.platform.process.threads[&100].priority,
                THREAD_PRIORITY_NORMAL
            );
            assert!(!controller.has_managed_state());
        }
    }

    #[test]
    fn confirmed_exit_cancels_before_the_next_thread_and_stops_writes() {
        for failures in [
            vec![FakeFailure::ApplyExited],
            vec![FakeFailure::VerifyExited],
            vec![FakeFailure::Verify, FakeFailure::ApplyExited],
        ] {
            let mut platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL; 2]);
            let exits_during_rollback = failures.len() == 2;
            platform.failures.extend(failures);
            let mut controller = ThreadPriorityController::with_platform(platform);
            let outcome = controller
                .apply_policy_claim(
                    &mut ThreadInventory::default(),
                    claim(
                        ControlOwner::ThreadPriority,
                        ProcessThreadPrioritySetting::BelowNormal,
                        ThreadPriorityPreservation::Exact,
                    ),
                    true,
                )
                .unwrap();
            assert_eq!(outcome.applied_threads, 1);
            assert_eq!(controller.managed.len(), 1);
            assert_eq!(controller.managed.keys().next().unwrap().id, 101);
            let mut expected = vec!["inventory", "begin", "apply:100:-1"];
            if exits_during_rollback {
                expected.push("apply:100:0");
            }
            expected.extend(["cancel", "begin", "apply:101:-1", "commit"]);
            assert_eq!(*controller.platform.events.lock().unwrap(), expected);
            controller.shutdown().unwrap();
            assert_eq!(
                controller.platform.process.threads[&101].priority,
                THREAD_PRIORITY_NORMAL
            );
        }
    }

    #[test]
    fn unverified_compensation_retains_a_pending_edge_to_the_first_baseline() {
        let mut controller =
            ThreadPriorityController::with_platform(FakePlatform::new(&[THREAD_PRIORITY_NORMAL]));
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller.platform.events.lock().unwrap().clear();
        controller.platform.fail_next(FakeFailure::Apply);
        controller.platform.fail_next(FakeFailure::Verify);
        assert!(controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::AboveNormal,
                    ThreadPriorityPreservation::Exact
                ),
                true,
            )
            .is_err());
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_BELOW_NORMAL
        );
        let managed = controller.managed.values().next().unwrap();
        assert_eq!(
            (managed.baseline, managed.expected),
            (THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL)
        );
        let events = controller.platform.events.lock().unwrap();
        assert!(events.iter().any(|event| event == "retain_pending"));
        assert!(!events
            .iter()
            .any(|event| event == "commit" || event.starts_with("relinquish:")));
    }

    #[test]
    fn failed_compensation_keeps_uncertain_state_for_later_release() {
        let mut platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        platform.fail_next(FakeFailure::Apply);
        platform.fail_next(FakeFailure::Apply);
        let mut controller = ThreadPriorityController::with_platform(platform);

        assert!(controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .is_err());
        assert!(controller.has_managed_state());
        assert!(controller.release_all_policy().failures.is_empty());
        assert!(!controller.has_managed_state());
    }

    #[test]
    fn shutdown_reports_repeated_recovery_blocks_once_and_attempts_every_thread() {
        let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(
            &[THREAD_PRIORITY_NORMAL; 403],
        ));
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        // Reverse release order starts at 502. Leave thread 100 able to restore.
        controller.platform.fail_next(FakeFailure::QueryDenied);
        controller
            .platform
            .failures
            .extend([FakeFailure::RecoveryBlocked; 200]);
        controller.platform.fail_next(FakeFailure::Begin);
        controller
            .platform
            .failures
            .extend([FakeFailure::RecoveryBlocked; 200]);
        let message = controller.shutdown().unwrap_err();
        assert_eq!(
            message,
            format!(
                "app.exe (process 42, thread 502): query denied; \
                 app.exe (process 42, thread 501): {} (399 additional cleanup attempts blocked); \
                 app.exe (process 42, thread 301): begin failed",
                crate::action_log::MUTATION_RECOVERY_BLOCKED
            )
        );
        assert_eq!(controller.managed.len(), 402);
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_NORMAL
        );
        controller.shutdown().unwrap();
        assert!(!controller.has_managed_state());
    }

    #[test]
    fn helper_exit_releases_only_verified_thread_claims() {
        for committed in [true, false] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[
                THREAD_PRIORITY_NORMAL,
            ]));
            let policy_claim = || {
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                )
            };
            if !committed {
                controller.platform.fail_next(FakeFailure::Commit);
            }
            assert_eq!(
                controller
                    .apply_policy_claim(&mut ThreadInventory::default(), policy_claim(), true)
                    .is_ok(),
                committed
            );
            controller.platform.fail_next(FakeFailure::Begin);
            assert!(controller.shutdown().is_err());
            assert_eq!(
                controller.platform.process.threads[&100].priority,
                THREAD_PRIORITY_BELOW_NORMAL
            );

            controller.platform.helper_exited = true;
            assert_eq!(controller.shutdown().is_ok(), committed);
            assert_eq!(controller.has_managed_state(), !committed);
            if committed {
                assert!(controller
                    .apply_policy_claim(&mut ThreadInventory::default(), policy_claim(), true)
                    .is_err());
                assert_eq!(
                    controller.platform.process.threads[&100].priority,
                    THREAD_PRIORITY_NORMAL
                );
            } else {
                assert_eq!(
                    controller.platform.process.threads[&100].priority,
                    THREAD_PRIORITY_BELOW_NORMAL
                );
            }
        }
    }

    #[test]
    fn helper_exit_retries_owned_readback_without_overwriting_observed_drift() {
        for readback in [THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[
                THREAD_PRIORITY_NORMAL,
            ]));
            controller
                .apply_policy_claim(
                    &mut ThreadInventory::default(),
                    claim(
                        ControlOwner::ThreadPriority,
                        ProcessThreadPrioritySetting::BelowNormal,
                        ThreadPriorityPreservation::Exact,
                    ),
                    true,
                )
                .unwrap();
            controller.platform.helper_exited = true;
            controller.platform.next_applied_priority = Some(readback);
            assert!(controller.shutdown().is_err());
            assert!(controller.has_managed_state());
            assert_eq!(controller.platform.process.threads[&100].priority, readback);
            controller
                .platform
                .process
                .threads
                .get_mut(&100)
                .unwrap()
                .priority = THREAD_PRIORITY_BELOW_NORMAL;
            let still_owned = readback == THREAD_PRIORITY_BELOW_NORMAL;
            assert_eq!(controller.shutdown().is_ok(), still_owned);
            assert_eq!(controller.has_managed_state(), !still_owned);
            assert_eq!(
                controller.platform.process.threads[&100].priority,
                if still_owned {
                    THREAD_PRIORITY_NORMAL
                } else {
                    THREAD_PRIORITY_BELOW_NORMAL
                }
            );
        }
    }

    #[test]
    fn shutdown_keeps_confirmed_exit_when_followup_query_is_denied() {
        let mut controller =
            ThreadPriorityController::with_platform(FakePlatform::new(&[THREAD_PRIORITY_NORMAL]));
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller.platform.fail_next(FakeFailure::BeginExited);
        controller.platform.fail_next(FakeFailure::QueryDenied);
        assert!(controller.shutdown().is_ok());
        assert!(!controller.has_managed_state());
    }

    #[test]
    fn shutdown_cleans_up_threads_exiting_during_restore_and_retries_journal_failures() {
        for fail_relinquish in [false, true] {
            let mut controller = ThreadPriorityController::with_platform(FakePlatform::new(&[
                THREAD_PRIORITY_NORMAL,
            ]));
            controller
                .apply_policy_claim(
                    &mut ThreadInventory::default(),
                    claim(
                        ControlOwner::ThreadPriority,
                        ProcessThreadPrioritySetting::BelowNormal,
                        ThreadPriorityPreservation::Exact,
                    ),
                    true,
                )
                .unwrap();
            controller.platform.fail_next(FakeFailure::ApplyExited);
            if fail_relinquish {
                controller.platform.fail_next(FakeFailure::Relinquish);
            }
            assert_eq!(controller.shutdown().is_err(), fail_relinquish);
            assert_eq!(controller.has_managed_state(), fail_relinquish);
            {
                let events = controller.platform.events.lock().unwrap();
                assert!(events.ends_with(&["cancel".into(), "relinquish:42:7:100:1000".into()]));
                assert!(!events.iter().any(|event| event == "retain_pending"));
            }
            assert!(controller.shutdown().is_ok());
            assert!(!controller.has_managed_state());
        }
    }

    #[test]
    fn release_commit_failure_keeps_baseline_and_relinquishes_recovery() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller.platform.fail_next(FakeFailure::Commit);

        let summary = controller.release_all_policy();

        assert!(summary.failures.is_empty());
        assert_eq!(summary.restored_threads, 1);
        assert!(!controller.has_managed_state());
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_NORMAL
        );
    }

    #[test]
    fn failed_release_relinquish_retries_without_reapplying() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL]);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        controller.platform.fail_next(FakeFailure::Commit);
        controller.platform.fail_next(FakeFailure::Relinquish);

        let first = controller.release_all_policy();
        assert_eq!(first.failures.len(), 1);
        assert!(controller.has_managed_state());
        assert_eq!(
            controller.platform.process.threads[&100].priority,
            THREAD_PRIORITY_NORMAL
        );
        let apply_count = controller
            .platform
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.starts_with("apply:"))
            .count();

        let second = controller.release_all_policy();
        assert!(second.failures.is_empty());
        assert!(!controller.has_managed_state());
        assert_eq!(
            controller
                .platform
                .events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.starts_with("apply:"))
                .count(),
            apply_count
        );
    }

    #[test]
    fn shutdown_restores_in_reverse_application_order() {
        let platform = FakePlatform::new(&[THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_NORMAL]);
        let events = Arc::clone(&platform.events);
        let mut controller = ThreadPriorityController::with_platform(platform);
        controller
            .apply_policy_claim(
                &mut ThreadInventory::default(),
                claim(
                    ControlOwner::ThreadPriority,
                    ProcessThreadPrioritySetting::BelowNormal,
                    ThreadPriorityPreservation::Exact,
                ),
                true,
            )
            .unwrap();
        events.lock().unwrap().clear();
        controller.shutdown().unwrap();

        let applied = events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.starts_with("apply:"))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            applied,
            vec!["apply:101:0".to_owned(), "apply:100:0".to_owned()]
        );
    }
}

#[cfg(test)]
mod native_tests;
