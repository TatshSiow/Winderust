use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    crash_recovery::{self, RecoveryIntent},
    foreground::{process_runs_as_service_account_from_handle, ProcessActionTarget},
    platform::windows::{
        job::{self as windows_job, JobHandle, JobObjectError},
        process as windows_process, suspension as windows_suspension,
    },
    win_util::WinHandle,
};

use super::process::{
    open_process_for_job_assignment, open_process_for_observation, ProcessControlError,
    ProcessControlTarget, ProcessIdentity, ProcessTargetKey,
};

pub(crate) use crate::process_values::SuspensionError;

pub(crate) fn suspension_error_message(error: &SuspensionError) -> String {
    error.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuspensionTarget {
    pub(crate) process: ProcessControlTarget,
    pub(crate) is_service_account: Option<bool>,
}

impl SuspensionTarget {
    pub(crate) fn automatic(
        id: u32,
        name: String,
        executable_path: PathBuf,
        creation_time: u64,
        is_service_account: Option<bool>,
    ) -> Self {
        Self {
            process: ProcessControlTarget::automatic(id, name, executable_path, creation_time),
            is_service_account,
        }
    }

    pub(crate) fn from_action_target(target: &ProcessActionTarget) -> Self {
        Self {
            process: ProcessControlTarget::from_action_target(target),
            is_service_account: target.is_service_account,
        }
    }

    pub(crate) fn with_process_guard(
        mut self,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Self {
        self.process = self.process.with_process_guard(guard);
        self
    }

    pub(crate) fn key(&self) -> ProcessTargetKey {
        self.process.key()
    }
}

#[cfg(test)]
pub(crate) fn process_is_suspendable(target: &ProcessActionTarget) -> bool {
    !crate::config::is_builtin_process_excluded(&target.name)
        && target.session_id.is_some_and(|session_id| session_id != 0)
        && target.is_service_account == Some(false)
}

fn require_interactive_session(session_id: Option<u32>) -> Result<(), SuspensionError> {
    match session_id {
        None => Err(SuspensionError::IdentityUnavailable(
            "Could not verify the target Windows session.".to_owned(),
        )),
        Some(0) => Err(SuspensionError::AccessDenied),
        Some(_) => Ok(()),
    }
}

pub(crate) fn verify_unmanaged_resume_target(
    target: &SuspensionTarget,
    allow_cross_session_process_control: bool,
) -> Result<(), SuspensionError> {
    if target.is_service_account != Some(false) {
        return Err(SuspensionError::AccessDenied);
    }
    let (identity, process) =
        open_process_for_observation(&target.process, allow_cross_session_process_control)
            .map_err(map_process_control_error)?;
    require_interactive_session(identity.session_id)?;
    if process_runs_as_service_account_from_handle(&process) != Some(false) {
        return Err(SuspensionError::AccessDenied);
    }
    if windows_process::poll_exit(&process)
        .map_err(|error| map_process_control_error(error.into()))?
    {
        return Err(SuspensionError::ProcessExited);
    }
    Ok(())
}

pub(crate) trait SuspensionPlatform {
    type Handle;
    type Intent;

    fn assign(
        &mut self,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Handle), SuspensionError>;
    fn contains_process(
        &mut self,
        handle: &Self::Handle,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<bool, SuspensionError>;
    fn job_has_no_active_processes(&self, handle: &Self::Handle) -> bool;
    fn begin_freeze(
        &mut self,
        identity: &ProcessIdentity,
        handle: &Self::Handle,
    ) -> Result<Self::Intent, SuspensionError>;
    fn set_frozen(&mut self, handle: &Self::Handle, frozen: bool) -> Result<(), SuspensionError>;
    fn commit_freeze(&mut self, intent: Self::Intent) -> Result<(), SuspensionError>;
    fn forget(&mut self, handle: &Self::Handle) -> Result<(), SuspensionError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SuspensionState {
    Thawed,
    Frozen,
    FrozenCompensationPending,
    ThawedCleanupPending { release_after_cleanup: bool },
}

struct RetryState {
    next_attempt: Instant,
    delay: Duration,
    message: String,
}

struct ManagedSuspension<H> {
    identity: ProcessIdentity,
    handle: H,
    state: SuspensionState,
    app_suspension_phase: Option<bool>,
    cpu_limiter_phase: Option<bool>,
    recovery_armed: bool,
    retry: Option<RetryState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuspensionFreezeOutcome {
    Frozen,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuspensionThawOutcome {
    Thawed,
    HeldByCpuLimiter,
    Unchanged,
}

const RETRY_INITIAL: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);

pub(crate) type CleanupReporter = fn(u32, &SuspensionError);

pub(crate) struct SuspensionController<P: SuspensionPlatform = WindowsSuspensionPlatform> {
    platform: P,
    report_cleanup_error: CleanupReporter,
    managed: BTreeMap<ProcessTargetKey, ManagedSuspension<P::Handle>>,
}

#[cfg(test)]
impl Default for SuspensionController<WindowsSuspensionPlatform> {
    fn default() -> Self {
        Self::new(WindowsSuspensionPlatform)
    }
}

impl SuspensionController<WindowsSuspensionPlatform> {
    pub(crate) fn windows(report_cleanup_error: CleanupReporter) -> Self {
        Self::with_reporter(WindowsSuspensionPlatform, report_cleanup_error)
    }

    pub(crate) fn app_suspension_blocks_restart(
        &self,
        targets: &[ProcessActionTarget],
        allow_cross_session_process_control: bool,
        guard: &crate::config::ProcessGuardSettings,
    ) -> Result<bool, String> {
        let frozen_jobs = self
            .managed
            .values()
            .filter(|managed| {
                // A failed thaw can clear the freeze request while the job stays frozen.
                managed
                    .app_suspension_phase
                    .is_some_and(|frozen| frozen || managed.retry.is_some())
                    && matches!(
                        managed.state,
                        SuspensionState::Frozen | SuspensionState::FrozenCompensationPending
                    )
            })
            .map(|managed| {
                managed
                    .handle
                    .job_handle
                    .as_ref()
                    .ok_or("App Suspension job handle is unavailable.")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if frozen_jobs.is_empty() {
            return Ok(false);
        }
        // The restart parent can pass the entire job to its replacement, including its freeze.
        for target in targets {
            let (_, process) = open_process_for_observation(
                &ProcessControlTarget::from_action_target(target).with_process_guard(guard),
                allow_cross_session_process_control,
            )
            .map_err(|error| error.to_string())?;
            for job in &frozen_jobs {
                if windows_job::process_is_in_job(&process, Some(job))
                    .ok_or("Could not verify App Suspension job membership.")?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl<P> SuspensionController<P>
where
    P: SuspensionPlatform,
{
    #[cfg(test)]
    pub(crate) fn new(platform: P) -> Self {
        Self::with_reporter(platform, |_, _| {})
    }

    fn with_reporter(platform: P, report_cleanup_error: CleanupReporter) -> Self {
        Self {
            platform,
            report_cleanup_error,
            managed: BTreeMap::new(),
        }
    }

    pub(crate) fn freeze(
        &mut self,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<SuspensionFreezeOutcome, SuspensionError> {
        let key = target.key();
        let stale_keys = self
            .managed
            .keys()
            .filter(|candidate| candidate.id == target.process.id && **candidate != key)
            .cloned()
            .collect::<Vec<_>>();
        for stale_key in stale_keys {
            self.release_key(&stale_key, true)?;
        }

        if !self.managed.contains_key(&key) {
            let (identity, handle) = self
                .platform
                .assign(target, allow_cross_session_process_control)?;
            self.managed.insert(
                key.clone(),
                ManagedSuspension {
                    identity,
                    handle,
                    state: SuspensionState::Thawed,
                    app_suspension_phase: None,
                    cpu_limiter_phase: None,
                    recovery_armed: false,
                    retry: None,
                },
            );
        }

        if let Some(managed) = self.managed.get_mut(&key) {
            managed.app_suspension_phase = Some(true);
        }

        self.prepare_for_freeze(&key)?;
        if self
            .managed
            .get(&key)
            .is_some_and(|managed| managed.state == SuspensionState::Frozen)
        {
            return Ok(SuspensionFreezeOutcome::Unchanged);
        }

        if self
            .managed
            .get(&key)
            .is_some_and(|managed| managed.recovery_armed)
        {
            self.ensure_retry_due(&key, false)?;
            let apply_result = {
                let managed = self
                    .managed
                    .get(&key)
                    .ok_or(SuspensionError::ProcessExited)?;
                self.platform.set_frozen(&managed.handle, true)
            };
            if let Err(error) = apply_result {
                return Err(self.retain_failure(&key, error, false));
            }
            let managed = self
                .managed
                .get_mut(&key)
                .ok_or(SuspensionError::ProcessExited)?;
            managed.state = SuspensionState::Frozen;
            managed.retry = None;
            return Ok(SuspensionFreezeOutcome::Frozen);
        }

        let intent_result = {
            let managed = self
                .managed
                .get(&key)
                .ok_or(SuspensionError::ProcessExited)?;
            self.platform
                .begin_freeze(&managed.identity, &managed.handle)
        };
        let intent = match intent_result {
            Ok(intent) => intent,
            Err(error) => {
                self.managed.remove(&key);
                return Err(error);
            }
        };
        let apply_result = {
            let managed = self
                .managed
                .get(&key)
                .ok_or(SuspensionError::ProcessExited)?;
            self.platform.set_frozen(&managed.handle, true)
        };
        if let Err(error) = apply_result {
            drop(intent);
            self.managed.remove(&key);
            return Err(error);
        }

        match self.platform.commit_freeze(intent) {
            Ok(()) => {
                let managed = self
                    .managed
                    .get_mut(&key)
                    .ok_or(SuspensionError::ProcessExited)?;
                managed.state = SuspensionState::Frozen;
                managed.recovery_armed = true;
                managed.retry = None;
                Ok(SuspensionFreezeOutcome::Frozen)
            }
            Err(commit_error) => {
                let thaw_result = {
                    let managed = self
                        .managed
                        .get(&key)
                        .ok_or(SuspensionError::ProcessExited)?;
                    self.platform.set_frozen(&managed.handle, false)
                };
                match thaw_result {
                    Err(thaw_error) => {
                        let message =
                            format!("{} Compensation also failed: {}", commit_error, thaw_error);
                        let managed = self
                            .managed
                            .get_mut(&key)
                            .ok_or(SuspensionError::ProcessExited)?;
                        managed.state = SuspensionState::FrozenCompensationPending;
                        schedule_retry(managed, message.clone());
                        Err(SuspensionError::Failed(message))
                    }
                    Ok(()) => {
                        let forget_result = {
                            let managed = self
                                .managed
                                .get(&key)
                                .ok_or(SuspensionError::ProcessExited)?;
                            self.platform.forget(&managed.handle)
                        };
                        if let Err(forget_error) = forget_result {
                            let message = format!(
                                "{} Recovery cleanup also failed: {}",
                                commit_error, forget_error
                            );
                            let managed = self
                                .managed
                                .get_mut(&key)
                                .ok_or(SuspensionError::ProcessExited)?;
                            managed.state = SuspensionState::ThawedCleanupPending {
                                release_after_cleanup: true,
                            };
                            schedule_retry(managed, message.clone());
                            return Err(SuspensionError::Recovery(message));
                        }
                        self.managed.remove(&key);
                        Err(commit_error)
                    }
                }
            }
        }
    }

    pub(crate) fn thaw_keep_process(
        &mut self,
        process_id: u32,
        force: bool,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        let Some(key) = self.key_for_process_id(process_id) else {
            return Ok(SuspensionThawOutcome::Unchanged);
        };
        self.thaw_app_suspension(&key, force)
    }

    pub(crate) fn thaw_keep_target(
        &mut self,
        target: &SuspensionTarget,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        let key = target.key();
        if !self.managed.contains_key(&key) {
            return Err(SuspensionError::ProcessExited);
        }
        self.thaw_app_suspension(&key, true)
    }

    fn thaw_app_suspension(
        &mut self,
        key: &ProcessTargetKey,
        force: bool,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        // Inspect the previous request before withdrawing it, including on a failed thaw.
        let result = self.thaw_keep_key(key, force);
        if let Some(managed) = self.managed.get_mut(key) {
            managed.app_suspension_phase = Some(false);
        }
        result
    }

    pub(super) fn set_cpu_limiter_phase(
        &mut self,
        target: &SuspensionTarget,
        frozen: bool,
        allow_cross_session_process_control: bool,
    ) -> Result<(), SuspensionError> {
        let key = target.key();
        if frozen {
            let app_suspension_phase = self
                .managed
                .get(&key)
                .and_then(|managed| managed.app_suspension_phase);
            if let Some(managed) = self.managed.get_mut(&key) {
                managed.cpu_limiter_phase = Some(true);
            }
            let result = self.freeze(target, allow_cross_session_process_control);
            if let Some(managed) = self.managed.get_mut(&key) {
                managed.app_suspension_phase = app_suspension_phase;
                managed.cpu_limiter_phase = Some(true);
            }
            result.map(|_| ())
        } else {
            let stale_keys = self
                .managed
                .keys()
                .filter(|candidate| candidate.id == target.process.id && **candidate != key)
                .cloned()
                .collect::<Vec<_>>();
            for stale_key in stale_keys {
                self.release_key(&stale_key, true)?;
            }
            if !self.managed.contains_key(&key) {
                let (identity, handle) = self
                    .platform
                    .assign(target, allow_cross_session_process_control)?;
                self.managed.insert(
                    key.clone(),
                    ManagedSuspension {
                        identity,
                        handle,
                        state: SuspensionState::Thawed,
                        app_suspension_phase: None,
                        cpu_limiter_phase: Some(false),
                        recovery_armed: false,
                        retry: None,
                    },
                );
                return Ok(());
            }
            if let Some(managed) = self.managed.get_mut(&key) {
                managed.cpu_limiter_phase = Some(false);
            }
            if self
                .managed
                .get(&key)
                .is_some_and(|managed| managed.app_suspension_phase == Some(true))
            {
                return Ok(());
            }
            self.thaw_keep_key(&key, false).map(|_| ())
        }
    }

    pub(super) fn cpu_limiter_job_contains(
        &mut self,
        owner: &SuspensionTarget,
        candidate: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<bool, SuspensionError> {
        let Some(managed) = self.managed.get(&owner.key()) else {
            return Ok(false);
        };
        // The CPU Limiter worker still owns this job while it retries thawing.
        self.platform.contains_process(
            &managed.handle,
            candidate,
            allow_cross_session_process_control,
        )
    }

    pub(super) fn release_cpu_limiter_target(
        &mut self,
        target: &SuspensionTarget,
        force: bool,
    ) -> Result<bool, SuspensionError> {
        let key = target.key();
        let Some(app_suspension_phase) = self
            .managed
            .get(&key)
            .map(|managed| managed.app_suspension_phase)
        else {
            return Ok(false);
        };
        if let Some(managed) = self.managed.get_mut(&key) {
            managed.cpu_limiter_phase = None;
        }
        match app_suspension_phase {
            Some(true) => Ok(true),
            Some(false) => self.thaw_keep_key(&key, force).map(|_| true),
            None => self.release_key(&key, force).map(|_| true),
        }
    }

    pub(crate) fn release_process(
        &mut self,
        process_id: u32,
        force: bool,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        let keys = self
            .managed
            .keys()
            .filter(|key| key.id == process_id)
            .cloned()
            .collect::<Vec<_>>();
        let mut outcome = SuspensionThawOutcome::Unchanged;
        for key in keys {
            let Some(managed) = self.managed.get(&key) else {
                continue;
            };
            let current = if managed.cpu_limiter_phase.is_some() {
                let thaw = self.thaw_keep_key(&key, force)?;
                if let Some(managed) = self.managed.get_mut(&key) {
                    managed.app_suspension_phase = None;
                }
                thaw
            } else {
                self.release_key(&key, force)?
            };
            if current != SuspensionThawOutcome::Unchanged {
                outcome = current;
            }
        }
        Ok(outcome)
    }

    pub(crate) fn has_managed_state(&self) -> bool {
        !self.managed.is_empty()
    }

    pub(crate) fn managed_process_paths(&self) -> impl Iterator<Item = (u32, &Path)> + '_ {
        self.managed
            .iter()
            .filter(|(_key, managed)| managed.app_suspension_phase.is_some())
            .map(|(key, managed)| (key.id, managed.identity.executable_path.as_path()))
    }

    pub(crate) fn managed_process_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.managed_process_paths().map(|(id, _path)| id)
    }

    pub(crate) fn contains_process(&self, process_id: u32) -> bool {
        self.managed_process_ids().any(|id| id == process_id)
    }

    pub(crate) fn matches_target(&self, target: &SuspensionTarget) -> bool {
        self.managed
            .get(&target.key())
            .is_some_and(|managed| managed.app_suspension_phase.is_some())
    }

    pub(crate) fn matches_process_path(&self, process_id: u32, executable_path: &Path) -> bool {
        self.managed_process_paths().any(|(id, path)| {
            id == process_id && crate::foreground::same_executable_path(path, executable_path)
        })
    }

    pub(crate) fn is_frozen_process(&self, process_id: u32) -> bool {
        self.managed.iter().any(|(key, managed)| {
            key.id == process_id
                && managed.app_suspension_phase.is_some()
                && matches!(
                    managed.state,
                    SuspensionState::Frozen | SuspensionState::FrozenCompensationPending
                )
        })
    }

    pub(crate) fn is_frozen_target(&self, key: &ProcessTargetKey) -> bool {
        self.managed.get(key).is_some_and(|managed| {
            matches!(
                managed.state,
                SuspensionState::Frozen | SuspensionState::FrozenCompensationPending
            )
        })
    }

    pub(crate) fn release_empty_app_suspension(&mut self, key: &ProcessTargetKey) {
        let can_release = self.managed.get(key).is_some_and(|managed| {
            managed.app_suspension_phase == Some(true)
                && managed.cpu_limiter_phase.is_none()
                && managed.state == SuspensionState::Frozen
                && self.ensure_retry_due(key, false).is_ok()
                && self.platform.job_has_no_active_processes(&managed.handle)
        });
        if can_release {
            // Release failures stay attached to the exact Job for reporting and retry.
            let _ = self.release_key(key, false);
        }
    }

    pub(crate) fn app_suspension_retry_error(&self) -> Option<&str> {
        self.managed.values().find_map(|managed| {
            let retry = managed.retry.as_ref()?;
            // A temporarily thawed App Suspension claim can coexist with a CPU Limiter retry.
            (managed.app_suspension_phase == Some(true)).then_some(retry.message.as_str())
        })
    }

    pub(crate) fn reconcile_pending(&mut self, force: bool) {
        let pending_keys = self
            .managed
            .iter()
            .filter(|(_key, managed)| {
                matches!(
                    managed.state,
                    SuspensionState::FrozenCompensationPending
                        | SuspensionState::ThawedCleanupPending { .. }
                )
            })
            .map(|(key, _managed)| key.clone())
            .collect::<Vec<_>>();

        for key in pending_keys {
            let state = self.managed.get(&key).map(|managed| managed.state);
            let result = match state {
                Some(SuspensionState::FrozenCompensationPending) => {
                    self.release_key(&key, force).map(|_| ())
                }
                Some(SuspensionState::ThawedCleanupPending { .. }) => {
                    self.finish_cleanup(&key, force)
                }
                Some(SuspensionState::Thawed | SuspensionState::Frozen) | None => continue,
            };
            match result {
                Err(error) if error.should_report() => {
                    (self.report_cleanup_error)(key.id, &error);
                }
                Ok(()) | Err(_) => {}
            }
        }
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        let keys = self.managed.keys().cloned().collect::<Vec<_>>();
        let mut errors = Vec::new();
        for key in keys {
            if let Err(error) = self.release_key(&key, true) {
                errors.push(format!("PID {}: {error}", key.id));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(" "))
        }
    }

    fn prepare_for_freeze(&mut self, key: &ProcessTargetKey) -> Result<(), SuspensionError> {
        let Some(state) = self.managed.get(key).map(|managed| managed.state) else {
            return Err(SuspensionError::ProcessExited);
        };
        match state {
            SuspensionState::Thawed | SuspensionState::Frozen => Ok(()),
            SuspensionState::FrozenCompensationPending => {
                self.release_key(key, false)?;
                Err(SuspensionError::RetryPending(
                    "The previous failed suspension transaction was cleaned up; retry the request."
                        .to_owned(),
                ))
            }
            SuspensionState::ThawedCleanupPending {
                release_after_cleanup,
            } => {
                self.finish_cleanup(key, false)?;
                if release_after_cleanup || !self.managed.contains_key(key) {
                    Err(SuspensionError::RetryPending(
                        "The previous failed suspension transaction was cleaned up; retry the request."
                            .to_owned(),
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn thaw_keep_key(
        &mut self,
        key: &ProcessTargetKey,
        force: bool,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        let Some(managed) = self.managed.get(key) else {
            return Ok(SuspensionThawOutcome::Unchanged);
        };
        if managed.cpu_limiter_phase == Some(true) {
            let shared = managed.app_suspension_phase == Some(true) && self.is_frozen_target(key);
            return Ok(if shared {
                SuspensionThawOutcome::HeldByCpuLimiter
            } else {
                SuspensionThawOutcome::Unchanged
            });
        }
        let state = managed.state;
        if let SuspensionState::Thawed = state {
            if managed.recovery_armed && managed.cpu_limiter_phase.is_none() {
                if let Some(managed) = self.managed.get_mut(key) {
                    managed.state = SuspensionState::ThawedCleanupPending {
                        release_after_cleanup: false,
                    };
                }
                self.finish_cleanup(key, force)?;
            }
            return Ok(SuspensionThawOutcome::Unchanged);
        }
        if matches!(state, SuspensionState::ThawedCleanupPending { .. }) {
            self.finish_cleanup(key, force)?;
            return Ok(SuspensionThawOutcome::Unchanged);
        }
        self.ensure_retry_due(key, force)?;
        let was_retry = self
            .managed
            .get(key)
            .is_some_and(|managed| managed.retry.is_some());
        let thaw_result = {
            let managed = self
                .managed
                .get(key)
                .ok_or(SuspensionError::ProcessExited)?;
            self.platform.set_frozen(&managed.handle, false)
        };
        if let Err(error) = thaw_result {
            return Err(self.retain_failure(key, error, was_retry));
        }
        {
            let managed = self
                .managed
                .get_mut(key)
                .ok_or(SuspensionError::ProcessExited)?;
            if managed.cpu_limiter_phase == Some(false) {
                managed.state = SuspensionState::Thawed;
                managed.retry = None;
                return Ok(SuspensionThawOutcome::Thawed);
            }
            managed.state = SuspensionState::ThawedCleanupPending {
                release_after_cleanup: false,
            };
            managed.retry = None;
        }
        self.finish_cleanup(key, true)?;
        Ok(SuspensionThawOutcome::Thawed)
    }

    fn release_key(
        &mut self,
        key: &ProcessTargetKey,
        force: bool,
    ) -> Result<SuspensionThawOutcome, SuspensionError> {
        let Some(state) = self.managed.get(key).map(|managed| managed.state) else {
            return Ok(SuspensionThawOutcome::Unchanged);
        };
        if state == SuspensionState::Thawed {
            if self
                .managed
                .get(key)
                .is_some_and(|managed| managed.recovery_armed)
            {
                if let Some(managed) = self.managed.get_mut(key) {
                    managed.state = SuspensionState::ThawedCleanupPending {
                        release_after_cleanup: true,
                    };
                }
                self.finish_cleanup(key, force)?;
            } else {
                self.managed.remove(key);
            }
            return Ok(SuspensionThawOutcome::Unchanged);
        }
        if matches!(state, SuspensionState::ThawedCleanupPending { .. }) {
            if let Some(managed) = self.managed.get_mut(key) {
                managed.state = SuspensionState::ThawedCleanupPending {
                    release_after_cleanup: true,
                };
            }
            self.finish_cleanup(key, force)?;
            return Ok(SuspensionThawOutcome::Unchanged);
        }

        self.ensure_retry_due(key, force)?;
        let was_retry = self
            .managed
            .get(key)
            .is_some_and(|managed| managed.retry.is_some());
        let thaw_result = {
            let managed = self
                .managed
                .get(key)
                .ok_or(SuspensionError::ProcessExited)?;
            self.platform.set_frozen(&managed.handle, false)
        };
        if let Err(error) = thaw_result {
            return Err(self.retain_failure(key, error, was_retry));
        }
        {
            let managed = self
                .managed
                .get_mut(key)
                .ok_or(SuspensionError::ProcessExited)?;
            managed.state = SuspensionState::ThawedCleanupPending {
                release_after_cleanup: true,
            };
            managed.retry = None;
        }
        self.finish_cleanup(key, true)?;
        Ok(SuspensionThawOutcome::Thawed)
    }

    fn finish_cleanup(
        &mut self,
        key: &ProcessTargetKey,
        force: bool,
    ) -> Result<(), SuspensionError> {
        self.ensure_retry_due(key, force)?;
        let was_retry = self
            .managed
            .get(key)
            .is_some_and(|managed| managed.retry.is_some());
        let forget_result = {
            let managed = self
                .managed
                .get(key)
                .ok_or(SuspensionError::ProcessExited)?;
            self.platform.forget(&managed.handle)
        };
        if let Err(error) = forget_result {
            return Err(self.retain_failure(key, error, was_retry));
        }
        let release_after_cleanup = self.managed.get(key).is_some_and(|managed| {
            matches!(
                managed.state,
                SuspensionState::ThawedCleanupPending {
                    release_after_cleanup: true
                }
            )
        });
        if release_after_cleanup {
            self.managed.remove(key);
        } else if let Some(managed) = self.managed.get_mut(key) {
            managed.state = SuspensionState::Thawed;
            managed.recovery_armed = false;
            managed.retry = None;
        }
        Ok(())
    }

    fn ensure_retry_due(&self, key: &ProcessTargetKey, force: bool) -> Result<(), SuspensionError> {
        let Some(retry) = self
            .managed
            .get(key)
            .and_then(|managed| managed.retry.as_ref())
        else {
            return Ok(());
        };
        if force || Instant::now() >= retry.next_attempt {
            Ok(())
        } else {
            Err(SuspensionError::RetryPending(retry.message.clone()))
        }
    }

    fn retain_failure(
        &mut self,
        key: &ProcessTargetKey,
        error: SuspensionError,
        was_retry: bool,
    ) -> SuspensionError {
        let message = error.to_string();
        if let Some(managed) = self.managed.get_mut(key) {
            schedule_retry(managed, message.clone());
        }
        if was_retry {
            SuspensionError::RetryPending(message)
        } else if matches!(error, SuspensionError::Recovery(_)) {
            error
        } else {
            SuspensionError::Failed(message)
        }
    }

    fn key_for_process_id(&self, process_id: u32) -> Option<ProcessTargetKey> {
        self.managed
            .keys()
            .find(|key| key.id == process_id)
            .cloned()
    }
}

impl<P> Drop for SuspensionController<P>
where
    P: SuspensionPlatform,
{
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn schedule_retry<H>(managed: &mut ManagedSuspension<H>, message: String) {
    let delay = managed
        .retry
        .as_ref()
        .map_or(RETRY_INITIAL, |retry| (retry.delay * 2).min(RETRY_MAX));
    managed.retry = Some(RetryState {
        next_attempt: Instant::now() + delay,
        delay,
        message,
    });
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct WindowsSuspensionPlatform;

pub(crate) struct WindowsSuspensionHandle {
    job_handle: Option<JobHandle>,
    job_name: Option<String>,
    process_handle: Option<WinHandle>,
    #[cfg(test)]
    fail_next_thaw: std::cell::Cell<bool>,
}

// SAFETY: these are owned Win32 process and Job Object handles, which may be used and closed from
// another thread. SuspensionController serializes all access when shared with CPU Limiter.
unsafe impl Send for WindowsSuspensionHandle {}

impl SuspensionPlatform for WindowsSuspensionPlatform {
    type Handle = WindowsSuspensionHandle;
    type Intent = RecoveryIntent;

    fn assign(
        &mut self,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<(ProcessIdentity, Self::Handle), SuspensionError> {
        if target.is_service_account != Some(false) {
            return Err(SuspensionError::AccessDenied);
        }
        let (identity, process_handle) =
            open_process_for_job_assignment(&target.process, allow_cross_session_process_control)
                .map_err(map_process_control_error)?;
        require_interactive_session(identity.session_id)?;
        if process_runs_as_service_account_from_handle(&process_handle) != Some(false) {
            return Err(SuspensionError::AccessDenied);
        }

        let job_name = crash_recovery::suspension_job_name(identity.id, identity.creation_time);
        let created = windows_job::create_job(&job_name).map_err(map_job_object_error)?;
        let job_handle = created.handle;
        if created.already_existed {
            match windows_job::process_is_in_job(&process_handle, Some(&job_handle)) {
                Some(true) => {}
                Some(false) => return Err(SuspensionError::NotSupported),
                None => {
                    return Err(SuspensionError::Failed(
                        "Could not verify the existing suspension job.".to_owned(),
                    ));
                }
            }
        } else {
            if let Err(error) =
                windows_job::assign_process(&job_handle, &process_handle, identity.id)
            {
                if windows_job::process_is_in_job(&process_handle, None) == Some(true) {
                    return Err(SuspensionError::NotSupported);
                }
                return Err(map_job_object_error(error));
            }
        }

        Ok((
            identity,
            WindowsSuspensionHandle {
                job_handle: Some(job_handle),
                job_name: Some(job_name),
                process_handle: Some(process_handle),
                #[cfg(test)]
                fail_next_thaw: Default::default(),
            },
        ))
    }

    fn contains_process(
        &mut self,
        handle: &Self::Handle,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<bool, SuspensionError> {
        if target.is_service_account != Some(false) {
            return Err(SuspensionError::AccessDenied);
        }
        let (identity, process_handle) =
            open_process_for_job_assignment(&target.process, allow_cross_session_process_control)
                .map_err(map_process_control_error)?;
        require_interactive_session(identity.session_id)?;
        if process_runs_as_service_account_from_handle(&process_handle) != Some(false) {
            return Err(SuspensionError::AccessDenied);
        }
        let job_handle = handle
            .job_handle
            .as_ref()
            .ok_or(SuspensionError::ProcessExited)?;
        windows_job::process_is_in_job(&process_handle, Some(job_handle)).ok_or_else(|| {
            SuspensionError::Failed("Could not query suspension job membership.".to_owned())
        })
    }

    fn job_has_no_active_processes(&self, handle: &Self::Handle) -> bool {
        handle
            .job_handle
            .as_ref()
            .is_some_and(windows_job::has_no_active_processes)
    }

    fn begin_freeze(
        &mut self,
        _identity: &ProcessIdentity,
        handle: &Self::Handle,
    ) -> Result<Self::Intent, SuspensionError> {
        let job_name = handle
            .job_name
            .as_deref()
            .ok_or(SuspensionError::ProcessExited)?;
        let process_handle = handle
            .process_handle
            .as_ref()
            .ok_or(SuspensionError::ProcessExited)?;
        crash_recovery::record_suspended_job(job_name, process_handle.raw())
            .map_err(SuspensionError::Recovery)
    }

    fn set_frozen(&mut self, handle: &Self::Handle, frozen: bool) -> Result<(), SuspensionError> {
        let Some(job_handle) = &handle.job_handle else {
            #[cfg(test)]
            if !frozen && handle.fail_next_thaw.take() {
                return Err(SuspensionError::Failed("test thaw failed".to_owned()));
            }
            #[cfg(test)]
            return Ok(());
            #[cfg(not(test))]
            return Err(SuspensionError::ProcessExited);
        };
        windows_suspension::set_frozen(job_handle, frozen).map_err(map_job_object_error)
    }

    fn commit_freeze(&mut self, intent: Self::Intent) -> Result<(), SuspensionError> {
        intent.commit().map_err(SuspensionError::Recovery)
    }

    fn forget(&mut self, handle: &Self::Handle) -> Result<(), SuspensionError> {
        let Some(job_name) = &handle.job_name else {
            #[cfg(test)]
            return Ok(());
            #[cfg(not(test))]
            return Err(SuspensionError::ProcessExited);
        };
        crash_recovery::forget_suspended_job(job_name).map_err(SuspensionError::Recovery)
    }
}

#[cfg(test)]
impl SuspensionController<WindowsSuspensionPlatform> {
    pub(crate) fn insert_inert(&mut self, target: SuspensionTarget, frozen: bool) {
        let identity = ProcessIdentity::new(
            target.process.id,
            target.process.name.clone(),
            target.process.executable_path.clone(),
            target.process.creation_time,
            Some(1),
        );
        self.managed.insert(
            target.key(),
            ManagedSuspension {
                identity,
                handle: WindowsSuspensionHandle {
                    job_handle: None,
                    job_name: None,
                    process_handle: None,
                    fail_next_thaw: Default::default(),
                },
                state: if frozen {
                    SuspensionState::Frozen
                } else {
                    SuspensionState::Thawed
                },
                app_suspension_phase: Some(frozen),
                cpu_limiter_phase: None,
                recovery_armed: frozen,
                retry: None,
            },
        );
    }

    pub(crate) fn set_inert_limiter_claim(&mut self, target: &SuspensionTarget, held: bool) {
        let managed = &self.managed[&target.key()];
        assert!(managed.handle.job_handle.is_none() && managed.recovery_armed);
        if held {
            self.set_cpu_limiter_phase(target, true, true).unwrap();
        } else {
            assert!(self.release_cpu_limiter_target(target, true).unwrap());
        }
    }

    pub(crate) fn fail_next_inert_thaw(&self, target: &SuspensionTarget) {
        self.managed[&target.key()].handle.fail_next_thaw.set(true);
    }

    pub(crate) fn insert_inert_compensation_pending(&mut self, target: SuspensionTarget) {
        let key = target.key();
        self.insert_inert(target, true);
        if let Some(managed) = self.managed.get_mut(&key) {
            managed.state = SuspensionState::FrozenCompensationPending;
            managed.retry = Some(RetryState {
                next_attempt: Instant::now(),
                delay: RETRY_INITIAL,
                message: "test compensation pending".to_owned(),
            });
        }
    }
}

fn map_process_control_error(error: ProcessControlError) -> SuspensionError {
    match error {
        ProcessControlError::AccessDenied(_) => SuspensionError::AccessDenied,
        ProcessControlError::ProcessExited => SuspensionError::ProcessExited,
        ProcessControlError::Recovery(message) => SuspensionError::Recovery(message),
        ProcessControlError::IdentityUnavailable(reason) => {
            SuspensionError::IdentityUnavailable(reason)
        }
        ProcessControlError::Unavailable(reason) | ProcessControlError::Failed(reason) => {
            SuspensionError::Failed(reason)
        }
    }
}

fn map_job_object_error(error: JobObjectError) -> SuspensionError {
    match error {
        JobObjectError::AccessDenied => SuspensionError::AccessDenied,
        JobObjectError::ProcessExited => SuspensionError::ProcessExited,
        JobObjectError::NotSupported => SuspensionError::NotSupported,
        JobObjectError::Unsupported => SuspensionError::Unsupported,
        JobObjectError::Failed(message) => SuspensionError::Failed(message),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::VecDeque,
        process::{Child, Command, Stdio},
        rc::Rc,
    };

    use super::*;

    #[test]
    fn suspension_defers_an_unknown_session_but_denies_session_zero() {
        assert!(matches!(
            require_interactive_session(None),
            Err(SuspensionError::IdentityUnavailable(_))
        ));
        assert_eq!(
            require_interactive_session(Some(0)),
            Err(SuspensionError::AccessDenied)
        );
        assert_eq!(require_interactive_session(Some(1)), Ok(()));
    }

    #[test]
    fn suspension_distinguishes_unverified_identity_from_unavailable_operations() {
        let reason = "query failed";
        assert_eq!(
            map_process_control_error(ProcessControlError::IdentityUnavailable(reason.into())),
            SuspensionError::IdentityUnavailable(reason.into())
        );
        assert_eq!(
            map_process_control_error(ProcessControlError::Unavailable(reason.into())),
            SuspensionError::Failed(reason.into())
        );
    }

    #[derive(Default)]
    struct FakeState {
        allow_cross_session: Vec<bool>,
        freeze_calls: Vec<bool>,
        job_active_processes: Option<u32>,
        forget_calls: usize,
        begin_results: VecDeque<Result<(), SuspensionError>>,
        freeze_results: VecDeque<Result<(), SuspensionError>>,
        commit_results: VecDeque<Result<(), SuspensionError>>,
        forget_results: VecDeque<Result<(), SuspensionError>>,
    }

    #[derive(Clone)]
    struct FakePlatform(Rc<RefCell<FakeState>>);

    impl SuspensionPlatform for FakePlatform {
        type Handle = u32;
        type Intent = ();

        fn assign(
            &mut self,
            target: &SuspensionTarget,
            allow_cross_session_process_control: bool,
        ) -> Result<(ProcessIdentity, Self::Handle), SuspensionError> {
            self.0
                .borrow_mut()
                .allow_cross_session
                .push(allow_cross_session_process_control);
            Ok((
                ProcessIdentity::new(
                    target.process.id,
                    target.process.name.clone(),
                    target.process.executable_path.clone(),
                    target.process.creation_time,
                    Some(1),
                ),
                target.process.id,
            ))
        }

        fn contains_process(
            &mut self,
            _handle: &Self::Handle,
            _target: &SuspensionTarget,
            _allow_cross_session_process_control: bool,
        ) -> Result<bool, SuspensionError> {
            Ok(false)
        }

        fn job_has_no_active_processes(&self, _handle: &Self::Handle) -> bool {
            self.0.borrow().job_active_processes == Some(0)
        }

        fn begin_freeze(
            &mut self,
            _identity: &ProcessIdentity,
            _handle: &Self::Handle,
        ) -> Result<Self::Intent, SuspensionError> {
            self.0
                .borrow_mut()
                .begin_results
                .pop_front()
                .unwrap_or(Ok(()))
        }

        fn set_frozen(
            &mut self,
            _handle: &Self::Handle,
            frozen: bool,
        ) -> Result<(), SuspensionError> {
            let mut state = self.0.borrow_mut();
            state.freeze_calls.push(frozen);
            state.freeze_results.pop_front().unwrap_or(Ok(()))
        }

        fn commit_freeze(&mut self, _intent: Self::Intent) -> Result<(), SuspensionError> {
            self.0
                .borrow_mut()
                .commit_results
                .pop_front()
                .unwrap_or(Ok(()))
        }

        fn forget(&mut self, _handle: &Self::Handle) -> Result<(), SuspensionError> {
            let mut state = self.0.borrow_mut();
            state.forget_calls += 1;
            state.forget_results.pop_front().unwrap_or(Ok(()))
        }
    }

    fn target(creation_time: u64) -> SuspensionTarget {
        SuspensionTarget::automatic(
            42,
            "app.exe".to_owned(),
            PathBuf::from(r"C:\Apps\app.exe"),
            creation_time,
            Some(false),
        )
    }

    fn controller() -> (SuspensionController<FakePlatform>, Rc<RefCell<FakeState>>) {
        let state = Rc::new(RefCell::new(FakeState::default()));
        (
            SuspensionController::new(FakePlatform(Rc::clone(&state))),
            state,
        )
    }

    #[test]
    fn freeze_propagates_cross_session_policy_and_is_idempotent() {
        let (mut controller, state) = controller();

        assert_eq!(
            controller.freeze(&target(7), false).unwrap(),
            SuspensionFreezeOutcome::Frozen
        );
        assert_eq!(
            controller.freeze(&target(7), true).unwrap(),
            SuspensionFreezeOutcome::Unchanged
        );
        assert_eq!(state.borrow().allow_cross_session, vec![false]);
        assert_eq!(state.borrow().freeze_calls, vec![true]);
    }

    #[test]
    fn failed_recovery_begin_releases_a_new_thawed_job() {
        let (mut controller, state) = controller();
        let blocked =
            SuspensionError::Recovery(crate::action_log::MUTATION_RECOVERY_BLOCKED.into());
        state
            .borrow_mut()
            .begin_results
            .push_back(Err(blocked.clone()));

        assert_eq!(controller.freeze(&target(7), true), Err(blocked));
        assert!(!controller.contains_process(42));
        assert!(state.borrow().freeze_calls.is_empty());
    }

    #[test]
    fn failed_initial_freeze_releases_a_new_job() {
        let (mut controller, state) = controller();
        state
            .borrow_mut()
            .freeze_results
            .push_back(Err(SuspensionError::Failed("freeze failed".to_owned())));

        assert!(controller.freeze(&target(7), true).is_err());
        assert!(!controller.contains_process(42));
        assert_eq!(state.borrow().freeze_calls, vec![true]);
    }

    #[test]
    fn commit_failure_is_compensated_before_returning() {
        let (mut controller, state) = controller();
        state
            .borrow_mut()
            .commit_results
            .push_back(Err(SuspensionError::Failed("commit failed".to_owned())));

        assert!(controller.freeze(&target(7), true).is_err());
        assert_eq!(state.borrow().freeze_calls, vec![true, false]);
        assert_eq!(state.borrow().forget_calls, 1);
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn failed_journal_commit_and_forget_preserve_recovery_error_and_cleanup_ownership() {
        let (mut controller, state) = controller();
        {
            let mut state = state.borrow_mut();
            state
                .commit_results
                .push_back(Err(SuspensionError::Recovery("commit failed".into())));
            state
                .forget_results
                .push_back(Err(SuspensionError::Recovery("forget failed".into())));
        }
        let error = controller.freeze(&target(7), true).unwrap_err();
        assert!(matches!(error, SuspensionError::Recovery(_)));
        assert!(error.to_string().contains("commit failed"));
        assert!(error.to_string().contains("forget failed"));
        assert!(controller.contains_process(42));
        assert!(!controller.is_frozen_process(42));
        controller.shutdown().unwrap();
        assert_eq!(state.borrow().freeze_calls, [true, false]);
        assert_eq!(state.borrow().forget_calls, 2);
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn failed_commit_compensation_retries_a_later_cleanup_failure_without_thawing_twice() {
        use std::cell::Cell;
        thread_local! { static REPORTS: Cell<usize> = const { Cell::new(0) }; }
        let state = Rc::new(RefCell::new(FakeState::default()));
        let mut controller =
            SuspensionController::with_reporter(FakePlatform(Rc::clone(&state)), |pid, error| {
                assert_eq!(pid, 42);
                assert!(error.to_string().contains("forget failed"));
                REPORTS.set(REPORTS.get() + 1);
            });
        {
            let mut state = state.borrow_mut();
            state
                .commit_results
                .push_back(Err(SuspensionError::Recovery("commit failed".to_owned())));
            state.freeze_results.push_back(Ok(()));
            state
                .freeze_results
                .push_back(Err(SuspensionError::Failed("thaw failed".to_owned())));
            state
                .forget_results
                .push_back(Err(SuspensionError::Failed("forget failed".to_owned())));
        }

        assert!(matches!(
            controller.freeze(&target(7), true),
            Err(SuspensionError::Failed(_))
        ));
        assert!(controller.contains_process(42));
        assert!(controller.is_frozen_process(42));
        assert_eq!(state.borrow().freeze_calls, vec![true, false]);

        assert!(matches!(
            controller.freeze(&target(7), true),
            Err(SuspensionError::RetryPending(_))
        ));
        assert_eq!(state.borrow().freeze_calls, vec![true, false]);

        controller.reconcile_pending(true);
        assert_eq!(REPORTS.get(), 1);
        assert_eq!(state.borrow().freeze_calls, vec![true, false, false]);
        assert_eq!(state.borrow().forget_calls, 1);
        assert!(!controller.is_frozen_process(42));
        assert!(controller.contains_process(42));

        controller.reconcile_pending(true);
        assert_eq!(REPORTS.get(), 1);
        assert_eq!(state.borrow().freeze_calls, vec![true, false, false]);
        assert_eq!(state.borrow().forget_calls, 2);
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn failed_freeze_on_a_reusable_thawed_job_does_not_leave_managed_state() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();
        controller.thaw_keep_process(42, true).unwrap();
        state
            .borrow_mut()
            .begin_results
            .push_back(Err(SuspensionError::Failed("begin failed".to_owned())));

        assert!(controller.freeze(&target(7), true).is_err());
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn failed_set_on_a_reusable_thawed_job_does_not_leave_managed_state() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();
        controller.thaw_keep_process(42, true).unwrap();
        state
            .borrow_mut()
            .freeze_results
            .push_back(Err(SuspensionError::Failed("freeze failed".to_owned())));

        assert!(controller.freeze(&target(7), true).is_err());
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn pending_forget_is_retried_without_another_thaw() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();
        state
            .borrow_mut()
            .forget_results
            .push_back(Err(SuspensionError::Failed("forget failed".to_owned())));

        assert!(controller.thaw_keep_process(42, true).is_err());
        let calls_after_failure = state.borrow().freeze_calls.clone();

        controller.reconcile_pending(true);
        assert_eq!(state.borrow().freeze_calls, calls_after_failure);
        assert!(controller.contains_process(42));
        assert!(!controller.is_frozen_process(42));
    }

    #[test]
    fn manual_retry_finishes_cleanup_without_reporting_another_thaw() {
        let (mut controller, state) = controller();
        let target = target(7);
        controller.freeze(&target, true).unwrap();
        state
            .borrow_mut()
            .forget_results
            .push_back(Err(SuspensionError::Recovery("forget failed".to_owned())));
        assert!(controller.thaw_keep_target(&target).is_err());
        assert_eq!(
            controller.thaw_keep_target(&target),
            Ok(SuspensionThawOutcome::Unchanged)
        );
        assert_eq!(state.borrow().freeze_calls, [true, false]);
        assert_eq!(state.borrow().forget_calls, 2);
    }

    #[test]
    fn failed_thaw_retains_frozen_state_for_retry() {
        for shared_job in [false, true] {
            let (mut controller, state) = controller();
            let target = target(7);
            if shared_job {
                controller
                    .set_cpu_limiter_phase(&target, false, true)
                    .unwrap();
            }
            controller.freeze(&target, true).unwrap();
            state
                .borrow_mut()
                .freeze_results
                .push_back(Err(SuspensionError::Failed("thaw failed".to_owned())));

            assert!(controller.release_process(42, true).is_err());
            assert!(controller.is_frozen_process(42));

            assert_eq!(
                controller.release_process(42, true),
                Ok(SuspensionThawOutcome::Thawed)
            );
            assert!(!controller.contains_process(42));
            assert!(!controller.is_frozen_target(&target.key()));
        }
    }

    #[test]
    fn restart_preflight_checks_retained_app_suspension_thaws() {
        let mut controller = SuspensionController::default();
        let target = target(7);
        controller.insert_inert(target.clone(), true);
        let managed = controller.managed.get_mut(&target.key()).unwrap();
        managed.app_suspension_phase = Some(false);
        schedule_retry(managed, "thaw failed".to_owned());

        // The inert job has no Windows handle, so preflight must fail closed until thawed.
        assert!(controller
            .app_suspension_blocks_restart(&[], false, &Default::default())
            .is_err());
        controller.thaw_keep_target(&target).unwrap();
        assert_eq!(
            controller.app_suspension_blocks_restart(&[], false, &Default::default()),
            Ok(false)
        );
    }

    #[test]
    fn manual_suspension_releases_only_a_confirmed_empty_job() {
        let (mut controller, state) = controller();
        let target = target(7);
        let key = target.key();
        controller.freeze(&target, true).unwrap();

        for count in [Some(1), None] {
            state.borrow_mut().job_active_processes = count;
            controller.release_empty_app_suspension(&key);
            assert!(controller.is_frozen_target(&key));
        }

        state.borrow_mut().job_active_processes = Some(0);
        controller.release_empty_app_suspension(&key);
        assert!(!controller.contains_process(target.process.id));
        assert_eq!(state.borrow().freeze_calls, vec![true, false]);
        assert_eq!(state.borrow().forget_calls, 1);
    }

    #[test]
    fn forget_failure_retries_cleanup_without_refreezing_or_rethawing() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();
        state
            .borrow_mut()
            .forget_results
            .push_back(Err(SuspensionError::Recovery("forget failed".to_owned())));

        assert!(matches!(
            controller.release_process(42, true),
            Err(SuspensionError::Recovery(_))
        ));
        assert!(!controller.is_frozen_process(42));
        let calls_after_failure = state.borrow().freeze_calls.clone();

        assert_eq!(
            controller.release_process(42, true),
            Ok(SuspensionThawOutcome::Unchanged)
        );
        assert_eq!(state.borrow().freeze_calls, calls_after_failure);
        assert!(!controller.contains_process(42));
    }

    #[test]
    fn pid_reuse_releases_the_old_job_before_assigning_the_new_instance() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();

        controller.freeze(&target(8), true).unwrap();

        assert_eq!(state.borrow().allow_cross_session, vec![true, true]);
        assert_eq!(state.borrow().freeze_calls, vec![true, false, true]);
        assert!(controller.matches_target(&target(8)));
        assert!(!controller.matches_target(&target(7)));
    }

    #[test]
    fn exact_target_thaw_rejects_a_reused_pid() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();

        assert_eq!(
            controller.thaw_keep_target(&target(8)),
            Err(SuspensionError::ProcessExited)
        );
        assert!(controller.is_frozen_process(42));
        assert_eq!(state.borrow().freeze_calls, vec![true]);
    }

    #[test]
    fn cpu_limiter_awake_phase_cannot_thaw_app_suspension() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();

        controller
            .set_cpu_limiter_phase(&target(7), false, true)
            .unwrap();

        assert!(controller.is_frozen_process(42));
        assert_eq!(state.borrow().freeze_calls, vec![true]);
    }

    #[test]
    fn app_suspension_release_cannot_thaw_a_frozen_cpu_limiter_phase() {
        let (mut controller, state) = controller();
        let target = target(7);
        controller
            .set_cpu_limiter_phase(&target, true, true)
            .unwrap();
        controller.freeze(&target, true).unwrap();

        assert_eq!(
            controller.thaw_keep_target(&target),
            Ok(SuspensionThawOutcome::HeldByCpuLimiter)
        );
        assert_eq!(
            controller.thaw_keep_target(&target),
            Ok(SuspensionThawOutcome::Unchanged)
        );
        assert_eq!(
            controller.release_process(target.process.id, true),
            Ok(SuspensionThawOutcome::Unchanged)
        );
        assert!(controller.is_frozen_target(&target.key()));
        assert_eq!(state.borrow().freeze_calls, vec![true]);
        assert_eq!(state.borrow().forget_calls, 0);
    }

    #[test]
    fn both_withdrawal_orders_keep_the_job_frozen_and_recoverable_until_last_release() {
        for limiter_first in [false, true] {
            let (mut controller, state) = controller();
            let target = target(7);
            controller.freeze(&target, true).unwrap();
            controller
                .set_cpu_limiter_phase(&target, true, true)
                .unwrap();
            let key = target.key();
            for first in [true, false] {
                if limiter_first == first {
                    assert!(controller
                        .release_cpu_limiter_target(&target, true)
                        .unwrap());
                } else {
                    let expected = if first {
                        SuspensionThawOutcome::HeldByCpuLimiter
                    } else {
                        SuspensionThawOutcome::Thawed
                    };
                    assert_eq!(controller.release_process(key.id, true), Ok(expected));
                }
                assert_eq!(controller.is_frozen_target(&key), first);
                if first {
                    assert_eq!(state.borrow().freeze_calls, [true]);
                    assert_eq!(state.borrow().forget_calls, 0);
                }
            }
            assert_eq!(state.borrow().freeze_calls, [true, false]);
            assert_eq!(state.borrow().forget_calls, 1);
            assert!(!controller.contains_process(key.id));
        }
    }

    #[test]
    fn cpu_limiter_keeps_recovery_armed_across_duty_cycles() {
        let (mut controller, state) = controller();
        controller
            .set_cpu_limiter_phase(&target(7), true, true)
            .unwrap();
        controller
            .set_cpu_limiter_phase(&target(7), false, true)
            .unwrap();
        controller
            .set_cpu_limiter_phase(&target(7), true, true)
            .unwrap();

        assert_eq!(state.borrow().freeze_calls, vec![true, false, true]);
        assert_eq!(state.borrow().forget_calls, 0);

        controller
            .release_cpu_limiter_target(&target(7), true)
            .unwrap();

        assert_eq!(state.borrow().freeze_calls, vec![true, false, true, false]);
        assert_eq!(state.borrow().forget_calls, 1);
    }

    #[test]
    fn cpu_limiter_only_targets_are_not_reported_as_app_suspension() {
        let target = target(7);
        let (mut controller, _state) = controller();
        controller
            .set_cpu_limiter_phase(&target, true, true)
            .unwrap();

        assert!(!controller.contains_process(42));
        assert!(controller.managed_process_ids().next().is_none());
        assert!(!controller.matches_target(&target));
        assert!(!controller.is_frozen_process(42));
        assert!(controller.is_frozen_target(&target.key()));
    }

    #[test]
    fn shutdown_is_idempotent() {
        let (mut controller, state) = controller();
        controller.freeze(&target(7), true).unwrap();

        controller.shutdown().unwrap();
        controller.shutdown().unwrap();

        assert_eq!(state.borrow().freeze_calls, vec![true, false]);
        assert_eq!(state.borrow().forget_calls, 1);
    }

    #[test]
    #[ignore = "uses the undocumented Job Object freeze contract; run in explicit Windows integration QA"]
    fn released_live_process_can_reuse_its_exact_named_job() -> Result<(), String> {
        struct DisposableChild(Child);

        impl Drop for DisposableChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let system_root = std::env::var_os("SystemRoot")
            .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
        let executable = Path::new(&system_root).join("System32").join("ping.exe");
        let child = Command::new(&executable)
            .args(["127.0.0.1", "-n", "120", "-w", "1000"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Failed to start disposable test process: {error}"))?;
        let child = DisposableChild(child);
        let action_target =
            crate::foreground::capture_process_action_target(child.0.id(), &executable, true)
                .map_err(|error| error.to_string())?;
        let target = SuspensionTarget::from_action_target(&action_target);
        let mut controller = SuspensionController::default();

        controller
            .freeze(&target, true)
            .map_err(|error| error.to_string())?;
        controller
            .release_process(action_target.id, true)
            .map_err(|error| error.to_string())?;
        controller
            .freeze(&target, true)
            .map_err(|error| error.to_string())?;
        controller.shutdown()?;
        Ok(())
    }
}
