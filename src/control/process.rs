use std::{
    cmp::Ordering,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::{
    action_log::MUTATION_RECOVERY_BLOCKED,
    backend::crash_recovery::RecoveryIntent,
    config::{executable_path_key, ProcessGuardSettings},
    foreground::{
        ensure_process_action_target_access_on_handle, process_session_id,
        query_process_image_path, same_executable_path, same_process_name, ProcessActionAccess,
        ProcessActionTarget,
    },
    platform::windows::{
        process::{self as windows_process, ProcessAccess, ProcessOpenError},
        ProcessOperationError,
    },
    win_util::WinHandle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ControlOwner {
    EfficiencyMode,
    CpuSetsSoft,
    CpuLimiter,
    DynamicPriorityBoost,
    GpuPriority,
    IoPriority,
    InstanceBalancing,
    MemoryPriority,
    ProcessPriority,
    ProcessorAffinityHard,
    ThreadPriority,
    AdaptiveEngine,
    ProcessList,
}

impl ControlOwner {
    pub(crate) fn is_automatic(self) -> bool {
        !matches!(self, Self::ProcessList)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcessControlTarget {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) executable_path: PathBuf,
    pub(crate) creation_time: u64,
    guard_disabled: bool,
}

impl ProcessControlTarget {
    pub(crate) fn automatic(
        id: u32,
        name: String,
        executable_path: PathBuf,
        creation_time: u64,
    ) -> Self {
        Self {
            id,
            name,
            executable_path,
            creation_time,
            guard_disabled: false,
        }
    }

    pub(crate) fn from_action_target(target: &ProcessActionTarget) -> Self {
        Self {
            id: target.id,
            name: target.name.clone(),
            executable_path: target.executable_path.clone(),
            creation_time: target.creation_time,
            guard_disabled: false,
        }
    }

    pub(crate) fn with_process_guard(mut self, guard: &ProcessGuardSettings) -> Self {
        self.guard_disabled = guard.allows_listed_path(&self.executable_path);
        self
    }

    pub(crate) fn guard_disabled(&self) -> bool {
        self.guard_disabled
    }

    pub(crate) fn key(&self) -> ProcessTargetKey {
        ProcessTargetKey::new(self.id, self.creation_time, &self.executable_path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ProcessTargetKey {
    pub(crate) id: u32,
    pub(super) creation_time: u64,
    executable_path: String,
}

impl ProcessTargetKey {
    pub(crate) fn new(id: u32, creation_time: u64, executable_path: &Path) -> Self {
        Self {
            id,
            creation_time,
            executable_path: executable_path_key(executable_path).to_ascii_lowercase(),
        }
    }

    pub(super) fn managed_identity<'a, T>(
        &self,
        managed: &'a BTreeMap<ProcessIdentity, T>,
    ) -> Option<&'a ProcessIdentity> {
        ProcessIdentity::for_pid(managed, self.id)
            .find(|identity| identity.matches_target_key(self))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProcessIdentity {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) executable_path: PathBuf,
    pub(crate) creation_time: u64,
    pub(crate) session_id: Option<u32>,
    executable_path_key: String,
    guard_disabled: bool,
}

impl PartialEq for ProcessIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.creation_time == other.creation_time
            && self.executable_path_key == other.executable_path_key
    }
}

impl Eq for ProcessIdentity {}

impl PartialOrd for ProcessIdentity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProcessIdentity {
    fn cmp(&self, other: &Self) -> Ordering {
        (
            self.id,
            self.creation_time,
            self.executable_path_key.as_str(),
        )
            .cmp(&(
                other.id,
                other.creation_time,
                other.executable_path_key.as_str(),
            ))
    }
}

impl ProcessIdentity {
    pub(crate) fn new(
        id: u32,
        name: String,
        executable_path: PathBuf,
        creation_time: u64,
        session_id: Option<u32>,
    ) -> Self {
        let executable_path_key = executable_path_key(&executable_path).to_ascii_lowercase();
        Self {
            id,
            name,
            executable_path,
            creation_time,
            session_id,
            executable_path_key,
            guard_disabled: false,
        }
    }

    pub(crate) fn target(&self) -> ProcessControlTarget {
        ProcessControlTarget {
            id: self.id,
            name: self.name.clone(),
            executable_path: self.executable_path.clone(),
            creation_time: self.creation_time,
            guard_disabled: self.guard_disabled,
        }
    }

    pub(crate) fn key(&self) -> ProcessTargetKey {
        ProcessTargetKey {
            id: self.id,
            creation_time: self.creation_time,
            executable_path: self.executable_path_key.clone(),
        }
    }

    pub(super) fn matches_target_key(&self, key: &ProcessTargetKey) -> bool {
        self.id == key.id
            && self.creation_time == key.creation_time
            && self.executable_path_key == key.executable_path
    }

    fn for_pid<T>(managed: &BTreeMap<Self, T>, id: u32) -> impl Iterator<Item = &Self> {
        // Ord groups all generations and normalized paths for a PID, including u32::MAX.
        let first = Self::new(id, String::new(), PathBuf::new(), 0, None);
        managed
            .range(first..)
            .map(|(identity, _)| identity)
            .take_while(move |identity| identity.id == id)
    }

    pub(super) fn stale_identities<T>(&self, managed: &BTreeMap<Self, T>) -> Vec<Self> {
        Self::for_pid(managed, self.id)
            .filter(|&identity| identity != self)
            .cloned()
            .collect()
    }

    pub(super) fn target_entry<'a, T>(
        &self,
        entries: &'a BTreeMap<ProcessTargetKey, T>,
    ) -> Option<&'a T> {
        let start = ProcessTargetKey {
            id: self.id,
            creation_time: self.creation_time,
            executable_path: String::new(),
        };
        entries
            .range(start..)
            .take_while(|(key, _)| key.id == self.id && key.creation_time == self.creation_time)
            .find_map(|(key, entry)| self.matches_target_key(key).then_some(entry))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ProcessControlError {
    #[error("{0}")]
    AccessDenied(String),
    #[error("Process exited.")]
    ProcessExited,
    #[error("{0}")]
    Unavailable(String),
    /// A journal failure must never count against the target application's rules.
    #[error("{0}")]
    Recovery(String),
    #[error("{0}")]
    Failed(String),
}

impl ProcessControlError {
    pub(crate) fn is_mutation_recovery_blocked(&self) -> bool {
        matches!(self, Self::Recovery(reason) if reason == MUTATION_RECOVERY_BLOCKED)
    }

    pub(super) fn with_rollback_error(self, context: &str, rollback: Self) -> Self {
        let message = format!("{self} {context}: {rollback}");
        if matches!(self, Self::Recovery(_)) || matches!(rollback, Self::Recovery(_)) {
            Self::Recovery(message)
        } else {
            Self::Failed(message)
        }
    }
}

/// Keep the first blocked target in release order without repeating the same
/// session-wide journal error for every process or thread in a shutdown report.
#[derive(Default)]
pub(super) struct ShutdownFailures {
    message: String,
    blocked_end: Option<usize>,
    additional_blocked: usize,
}

impl ShutdownFailures {
    pub(super) fn record(&mut self, target: std::fmt::Arguments<'_>, error: &ProcessControlError) {
        let blocked = error.is_mutation_recovery_blocked();
        if blocked && self.blocked_end.is_some() {
            self.additional_blocked += 1;
            return;
        }
        if !self.message.is_empty() {
            self.message.push_str("; ");
        }
        self.message.push_str(&format!("{target}: {error}"));
        if blocked {
            self.blocked_end = Some(self.message.len());
        }
    }

    pub(super) fn finish(mut self) -> Result<(), String> {
        if self.message.is_empty() {
            return Ok(());
        }
        if let Some(end) = self.blocked_end.filter(|_| self.additional_blocked > 0) {
            let attempts = if self.additional_blocked == 1 {
                "attempt"
            } else {
                "attempts"
            };
            self.message.insert_str(
                end,
                &format!(
                    " ({} additional cleanup {attempts} blocked)",
                    self.additional_blocked
                ),
            );
        }
        Err(self.message)
    }
}

pub(crate) trait ProcessRecoveryIntent {
    fn commit(self) -> Result<(), String>;
    fn retain_pending(self, reason: &str) -> Result<(), String>;
}

impl ProcessRecoveryIntent for RecoveryIntent {
    fn commit(self) -> Result<(), String> {
        RecoveryIntent::commit(self)
    }

    fn retain_pending(self, reason: &str) -> Result<(), String> {
        RecoveryIntent::retain_pending(self, reason)
    }
}

pub(super) struct TransitionFailure {
    pub(super) error: ProcessControlError,
    pub(super) uncertain: bool,
    pub(super) expected_preserved: bool,
}

impl TransitionFailure {
    pub(super) fn resolved(error: ProcessControlError) -> Self {
        Self {
            error,
            uncertain: false,
            expected_preserved: false,
        }
    }
}

pub(super) fn apply_journaled_change<P>(
    platform: &mut P,
    intent: impl ProcessRecoveryIntent,
    apply_and_verify: impl FnOnce(&mut P) -> Result<(), ProcessControlError>,
    restore_and_verify: impl FnOnce(&mut P) -> Result<(), ProcessControlError>,
) -> Result<(), TransitionFailure> {
    let primary = match apply_and_verify(platform) {
        // Commit may already have compacted an earlier baseline. Keep the verified
        // target so the helper can unwind either the pending or committed edge.
        Ok(()) => {
            return intent.commit().map_err(|error| TransitionFailure {
                error: ProcessControlError::Recovery(format!(
                    "Crash recovery commit failed: {error}"
                )),
                uncertain: true,
                expected_preserved: true,
            })
        }
        Err(error) => error,
    };

    // Drop cancels this Begin on a confirmed exit or a verified rollback. Never
    // write again after exit, and leave prior records to exact-identity cleanup.
    if primary == ProcessControlError::ProcessExited {
        return Err(TransitionFailure::resolved(primary));
    }
    let compensation = match restore_and_verify(platform) {
        Ok(()) => return Err(TransitionFailure::resolved(primary)),
        Err(error @ ProcessControlError::ProcessExited) => {
            return Err(TransitionFailure::resolved(error))
        }
        Err(error) => error,
    };
    let mut message = format!("{primary} Compensation failed: {compensation}.");
    if let Err(error) = intent.retain_pending(&message) {
        message.push_str(&format!(" Recovery journal update failed: {error}."));
    }
    Err(TransitionFailure {
        error: ProcessControlError::Recovery(message),
        uncertain: true,
        expected_preserved: false,
    })
}

pub(super) fn retained_process_error(
    process: &WinHandle,
    error: ProcessControlError,
) -> ProcessControlError {
    // A retained-handle API failure alone never proves exit. Check the same
    // process object before deciding whether compensation is still needed.
    if error == ProcessControlError::ProcessExited {
        return error;
    }
    classify_identity_failure(error, windows_process::exit_confirmed(process))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessPropertyOwnership {
    Verified,
    Unconfirmed,
    RelinquishPending,
    // The setter succeeded after helper exit, but the immediate readback failed.
    AwaitingReadback,
}

impl ProcessPropertyOwnership {
    pub(super) fn note_failed_forget(&mut self) {
        *self = match *self {
            Self::Verified | Self::RelinquishPending => Self::RelinquishPending,
            Self::Unconfirmed | Self::AwaitingReadback => Self::Unconfirmed,
        };
    }

    pub(super) fn observe_release<V: Copy + Eq>(
        &mut self,
        current: V,
        expected: V,
        baseline: V,
    ) -> bool {
        if *self != Self::AwaitingReadback {
            return false;
        }
        *self = if current == expected {
            Self::Verified
        } else {
            Self::Unconfirmed
        };
        current == baseline
    }
}

// Call only after a failed journal Begin and confirmed exit of its exact helper.
pub(super) fn restore_process_property_without_journal<P, V: Copy + Eq + std::fmt::Debug>(
    platform: &mut P,
    ownership: &mut ProcessPropertyOwnership,
    expected: V,
    baseline: V,
    property: &str,
    mut query: impl FnMut(&mut P) -> Result<V, ProcessControlError>,
    apply: impl FnOnce(&mut P, V) -> Result<(), ProcessControlError>,
) -> Result<bool, ProcessControlError> {
    if query(platform)? != expected {
        return Ok(false);
    }
    let application = apply(platform, baseline);
    if application == Err(ProcessControlError::ProcessExited) {
        return Err(ProcessControlError::ProcessExited);
    }
    if application.is_ok() {
        *ownership = ProcessPropertyOwnership::AwaitingReadback;
    }
    let actual = query(platform)?;
    if actual == baseline {
        return Ok(true);
    }
    *ownership = if actual == expected {
        ProcessPropertyOwnership::Verified
    } else {
        ProcessPropertyOwnership::Unconfirmed
    };
    application?;
    Err(ProcessControlError::Failed(format!(
        "{property} restoration returned {actual:?}, expected {baseline:?}."
    )))
}

impl From<ProcessOperationError> for ProcessControlError {
    fn from(error: ProcessOperationError) -> Self {
        match error {
            ProcessOperationError::AccessDenied { operation } => {
                Self::AccessDenied(format!("Windows denied access during {operation}."))
            }
            ProcessOperationError::Failed { operation, code } => {
                Self::Failed(format!("{operation} failed with error {code}."))
            }
        }
    }
}

pub(crate) fn open_process_for_set_information(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::SetInformation,
        ProcessActionAccess::SetInformation,
    )
}

pub(crate) fn open_process_for_thread_control(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::SafetyOnly,
        ProcessActionAccess::SafetyOnly,
    )
}

pub(crate) fn open_process_for_observation(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::Observation,
        ProcessActionAccess::SafetyOnly,
    )
}

pub(crate) fn open_process_for_thread_snapshot(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::ThreadSnapshot,
        ProcessActionAccess::SafetyOnly,
    )
}

pub(crate) fn open_process_for_working_set_trim(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::WorkingSetTrim,
        ProcessActionAccess::TrimWorkingSet,
    )
}

pub(crate) fn open_process_for_termination(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::Termination,
        ProcessActionAccess::Terminate,
    )
}

pub(super) fn open_process_for_restart(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    let (identity, process) = open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::Restart,
        ProcessActionAccess::Terminate,
    )?;
    let current_session = process_session_id(std::process::id()).ok_or_else(|| {
        ProcessControlError::Unavailable("Winderust's Windows session is unavailable.".to_owned())
    })?;
    if identity.session_id != Some(current_session)
        || crate::foreground::process_runs_as_service_account_from_handle(&process) != Some(false)
    {
        return Err(ProcessControlError::AccessDenied(
            "Restart requires a non-service app in Winderust's Windows session.".to_owned(),
        ));
    }
    Ok((identity, process))
}

pub(crate) fn open_process_for_job_assignment(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    open_process_with_access(
        target,
        allow_cross_session_process_control,
        ProcessAccess::JobAssignment,
        ProcessActionAccess::AssignToJob,
    )
}

fn open_process_with_access(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
    desired_access: ProcessAccess,
    action_access: ProcessActionAccess,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    let (mut identity, handle) =
        open_identified_process(target, allow_cross_session_process_control, desired_access)?;
    let action_target = ProcessActionTarget {
        id: identity.id,
        name: identity.name.clone(),
        executable_path: identity.executable_path.clone(),
        creation_time: identity.creation_time,
        session_id: identity.session_id,
        is_service_account: None,
    };
    ensure_process_action_target_access_on_handle(
        &action_target,
        action_access,
        &handle,
        target.guard_disabled,
    )
    .map_err(ProcessControlError::AccessDenied)?;
    // A released claim must still be able to restore this exact process after the guard is saved on.
    identity.guard_disabled = target.guard_disabled;
    Ok((identity, handle))
}

/// Holds the verified process object across property reads so its PID cannot be reused.
pub(crate) struct ProcessProperties {
    pub(super) id: u32,
    pub(super) handle: WinHandle,
}

impl ProcessProperties {
    pub(crate) fn open(
        target: &ProcessActionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<Self, ProcessControlError> {
        Ok(Self {
            id: target.id,
            handle: open_process_for_property_query(target, allow_cross_session_process_control)?,
        })
    }
}

pub(crate) fn open_process_for_property_query(
    target: &ProcessActionTarget,
    allow_cross_session_process_control: bool,
) -> Result<WinHandle, ProcessControlError> {
    open_identified_process(
        &ProcessControlTarget::from_action_target(target),
        allow_cross_session_process_control,
        ProcessAccess::SafetyOnly,
    )
    .map(|(_, handle)| handle)
}

fn open_identified_process(
    target: &ProcessControlTarget,
    allow_cross_session_process_control: bool,
    desired_access: ProcessAccess,
) -> Result<(ProcessIdentity, WinHandle), ProcessControlError> {
    let current_process_id = std::process::id();
    if target.id == 0
        || target.id == current_process_id
        || crate::backend::is_helper_process(target.id)
    {
        return Err(ProcessControlError::AccessDenied(
            "Winderust cannot modify this process.".to_owned(),
        ));
    }
    if !target.executable_path.is_absolute() {
        return Err(ProcessControlError::ProcessExited);
    }

    let handle = windows_process::open(target.id, desired_access)
        .map_err(|error| open_process_error(target.id, error))?;
    let creation_time = validate_identity_observation(
        target,
        handle.process_times().map(|(creation, _)| creation),
        || query_process_image_path(&handle),
    )
    .map_err(|error| classify_identity_failure(error, windows_process::exit_confirmed(&handle)))?;

    let session_id = process_session_id(target.id);
    if !allow_cross_session_process_control {
        let current_session_id = process_session_id(current_process_id).ok_or_else(|| {
            ProcessControlError::Failed(
                "Could not determine Winderust's current Windows session.".to_owned(),
            )
        })?;
        if session_id != Some(current_session_id) {
            return Err(ProcessControlError::AccessDenied(
                "Processes in another Windows session cannot be modified.".to_owned(),
            ));
        }
    }

    let name = target
        .executable_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or(ProcessControlError::ProcessExited)?
        .to_ascii_lowercase();
    if !same_process_name(&name, &target.name) {
        return Err(ProcessControlError::ProcessExited);
    }
    let identity = ProcessIdentity::new(
        target.id,
        name,
        target.executable_path.clone(),
        creation_time,
        session_id,
    );
    Ok((identity, handle))
}

fn validate_identity_observation(
    target: &ProcessControlTarget,
    creation: Result<u64, u32>,
    path: impl FnOnce() -> Result<PathBuf, u32>,
) -> Result<u64, ProcessControlError> {
    let unavailable = |operation: &str, code| {
        ProcessControlError::Unavailable(format!(
            "{operation}({}) failed with error {code}.",
            target.id
        ))
    };
    let creation = creation.map_err(|code| unavailable("GetProcessTimes", code))?;
    if creation != target.creation_time {
        return Err(ProcessControlError::ProcessExited);
    }
    let path = path().map_err(|code| unavailable("QueryFullProcessImageNameW", code))?;
    if !same_executable_path(&path, &target.executable_path) {
        return Err(ProcessControlError::ProcessExited);
    }
    Ok(creation)
}

fn classify_identity_failure(
    error: ProcessControlError,
    exit_confirmed: Result<bool, ProcessOperationError>,
) -> ProcessControlError {
    if exit_confirmed == Ok(true) {
        ProcessControlError::ProcessExited
    } else {
        error
    }
}

fn open_process_error(process_id: u32, error: ProcessOpenError) -> ProcessControlError {
    match error {
        ProcessOpenError::AccessDenied => ProcessControlError::AccessDenied(format!(
            "Windows denied access during OpenProcess({process_id})."
        )),
        ProcessOpenError::ProcessExited => ProcessControlError::ProcessExited,
        ProcessOpenError::Failed { code } => ProcessControlError::Failed(format!(
            "OpenProcess({process_id}) failed with error {code}."
        )),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uncertain_rollback_retains_both_causes_and_reports_journal_failure() {
        struct Intent;
        impl ProcessRecoveryIntent for Intent {
            fn commit(self) -> Result<(), String> {
                panic!("unverified transition must not commit")
            }

            fn retain_pending(self, reason: &str) -> Result<(), String> {
                assert_eq!(reason, "access denied Compensation failed: restore failed.");
                Err("journal failed".into())
            }
        }

        let failure = apply_journaled_change(
            &mut (),
            Intent,
            |_| Err(ProcessControlError::AccessDenied("access denied".into())),
            |_| Err(ProcessControlError::Failed("restore failed".into())),
        )
        .unwrap_err();
        assert!(failure.uncertain);
        assert!(!failure.expected_preserved);
        assert_eq!(failure.error, ProcessControlError::Recovery("access denied Compensation failed: restore failed. Recovery journal update failed: journal failed.".into()));
    }

    use super::*;

    #[test]
    fn identity_query_failures_require_positive_exit_evidence_for_cleanup() {
        let unavailable =
            ProcessControlError::Unavailable("path query failed with error 31".into());
        assert_eq!(
            classify_identity_failure(unavailable.clone(), Ok(true)),
            ProcessControlError::ProcessExited
        );
        for observation in [
            Ok(false),
            Err(ProcessOperationError::AccessDenied {
                operation: "GetExitCodeProcess",
            }),
            Err(ProcessOperationError::Failed {
                operation: "GetExitCodeProcess",
                code: 31,
            }),
        ] {
            assert_eq!(
                classify_identity_failure(unavailable.clone(), observation),
                unavailable
            );
            assert_eq!(
                classify_identity_failure(ProcessControlError::ProcessExited, observation),
                ProcessControlError::ProcessExited
            );
        }
    }

    #[test]
    #[ignore = "opens and terminates its own disposable process; run in integration QA"]
    fn retained_exited_process_is_classified_for_cleanup() -> Result<(), String> {
        use std::{
            os::windows::process::CommandExt,
            process::{Child, Command, Stdio},
        };

        struct OwnedProcess(Child);
        impl Drop for OwnedProcess {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let executable = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot missing")?)
            .join(r"System32\PING.EXE");
        let mut child = OwnedProcess(
            Command::new(&executable)
                .args(["-t", "127.0.0.1"])
                .creation_flags(0x0800_0000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|error| error.to_string())?,
        );
        let target =
            crate::foreground::capture_process_action_target(child.0.id(), &executable, false)
                .map_err(|error| error.to_string())?;
        let target = ProcessControlTarget::from_action_target(&target);
        let (_, retained) =
            open_process_for_set_information(&target, false).map_err(|error| error.to_string())?;
        let (_, observed) =
            open_process_for_observation(&target, false).map_err(|error| error.to_string())?;
        assert_eq!(windows_process::exit_confirmed(&retained), Ok(false));
        assert_eq!(windows_process::poll_exit(&observed), Ok(false));
        let denied = ProcessControlError::AccessDenied("setter denied".into());
        assert_eq!(retained_process_error(&retained, denied.clone()), denied);
        child.0.kill().map_err(|error| error.to_string())?;
        child.0.wait().map_err(|error| error.to_string())?;
        assert_eq!(windows_process::exit_confirmed(&retained), Ok(true));
        assert_eq!(windows_process::poll_exit(&observed), Ok(true));
        assert_eq!(
            retained_process_error(&retained, denied),
            ProcessControlError::ProcessExited
        );
        assert!(matches!(
            open_process_for_set_information(&target, false),
            Err(ProcessControlError::ProcessExited)
        ));
        Ok(())
    }

    #[test]
    fn unavailable_identity_is_not_an_exit_but_verified_mismatch_is() {
        let target = ProcessControlTarget::automatic(
            42,
            "app.exe".into(),
            PathBuf::from(r"C:\Apps\app.exe"),
            7,
        );
        assert!(
            matches!(validate_identity_observation(&target, Err(5), || panic!("no path query after timing failure")), Err(ProcessControlError::Unavailable(message)) if message.contains("5"))
        );
        assert!(matches!(
            validate_identity_observation(&target, Ok(7), || Err(5)),
            Err(ProcessControlError::Unavailable(_))
        ));
        assert_eq!(
            validate_identity_observation(&target, Ok(8), || panic!("known replacement")),
            Err(ProcessControlError::ProcessExited)
        );
        assert_eq!(
            validate_identity_observation(&target, Ok(7), || Ok(PathBuf::from(r"C:\other.exe"))),
            Err(ProcessControlError::ProcessExited)
        );
        assert_eq!(
            validate_identity_observation(&target, Ok(7), || Ok(target.executable_path.clone())),
            Ok(7)
        );
    }

    #[test]
    fn process_identity_keys_include_the_instance_path_but_not_policy_metadata() {
        let target = ProcessControlTarget::automatic(
            42,
            "APP.EXE".to_owned(),
            PathBuf::from(r"C:\Apps\app.exe"),
            7,
        );
        let identity = ProcessIdentity::new(
            target.id,
            "app.exe".to_owned(),
            target.executable_path.clone(),
            7,
            Some(1),
        );

        assert_eq!(target.key(), identity.key());
        assert_eq!(
            target.key(),
            ProcessTargetKey::new(target.id, target.creation_time, &target.executable_path)
        );
        assert_eq!(identity.target().creation_time, 7);

        let metadata_drift = ProcessIdentity::new(
            target.id,
            "APP.EXE".to_owned(),
            PathBuf::from(r"c:/apps/APP.exe"),
            7,
            None,
        );
        assert_eq!(identity, metadata_drift);
        assert_eq!(identity.cmp(&metadata_drift), Ordering::Equal);
        assert_eq!(
            target.key(),
            ProcessTargetKey::new(42, 7, &metadata_drift.executable_path)
        );
        assert_ne!(
            target.key(),
            ProcessTargetKey::new(43, 7, &target.executable_path)
        );
        assert_ne!(
            target.key(),
            ProcessTargetKey::new(42, 7, Path::new(r"C:\Other\app.exe"))
        );

        let replacement = ProcessControlTarget::automatic(
            42,
            "app.exe".to_owned(),
            PathBuf::from(r"C:\Apps\app.exe"),
            8,
        );
        assert_ne!(target.key(), replacement.key());
    }

    #[test]
    fn managed_pid_range_separates_generations_and_normalized_paths() {
        let process = |id, created, path: &str| {
            ProcessIdentity::new(id, "app.exe".into(), path.into(), created, None)
        };
        for id in [0, 42, u32::MAX] {
            let current = process(id, u64::MAX, r"C:\Apps\app.exe");
            let old = process(id, 0, r"C:\Apps\app.exe");
            let other = process(id, u64::MAX, r"C:\Other\app.exe");
            let managed = BTreeMap::from([
                (process(id ^ 1, 0, r"C:\Apps\app.exe"), ()),
                (old.clone(), ()),
                (current.clone(), ()),
                (other.clone(), ()),
            ]);
            let alias = process(id, u64::MAX, "c:/apps/APP.exe");
            assert_eq!(alias.stale_identities(&managed), [old, other]);
            assert_eq!(alias.key().managed_identity(&managed), Some(&current));
            assert!(process(id, 1, "app.exe")
                .key()
                .managed_identity(&managed)
                .is_none());
        }
    }

    #[test]
    fn only_process_list_is_a_non_automatic_owner() {
        assert!(ControlOwner::DynamicPriorityBoost.is_automatic());
        assert!(ControlOwner::GpuPriority.is_automatic());
        assert!(ControlOwner::IoPriority.is_automatic());
        assert!(ControlOwner::ProcessPriority.is_automatic());
        assert!(ControlOwner::EfficiencyMode.is_automatic());
        assert!(ControlOwner::CpuSetsSoft.is_automatic());
        assert!(ControlOwner::InstanceBalancing.is_automatic());
        assert!(ControlOwner::ProcessorAffinityHard.is_automatic());
        assert!(ControlOwner::ThreadPriority.is_automatic());
        assert!(ControlOwner::AdaptiveEngine.is_automatic());
        assert!(!ControlOwner::ProcessList.is_automatic());
    }
}
