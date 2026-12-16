//! Verify the process object on the handle used for each read or action.
use std::path::PathBuf;

use super::{
    process::{self as windows_process, ProcessAccess, ProcessOpenError},
    ProcessOperationError,
};
use crate::{
    backend::{crash_recovery::is_watchdog_process, interrupt_timing::is_worker_process},
    config::{ExecutableIdentity, ProcessGuardSettings},
    foreground::{
        ensure_process_action_target_access_on_handle, process_session_id,
        query_process_image_path, same_process_name, ProcessActionAccess, ProcessActionTarget,
        ProcessActionTargetError,
    },
    win_util::WinHandle,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum VerificationError {
    #[error("{0}")]
    AccessDenied(String),
    #[error("Process exited.")]
    ProcessExited,
    #[error("{0}")]
    IdentityUnavailable(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
}

impl From<ProcessOperationError> for VerificationError {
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

pub(crate) fn is_helper_process(id: u32) -> bool {
    is_watchdog_process(id) || is_worker_process(id)
}

pub(super) fn open_property_query(
    target: &ProcessActionTarget,
    allow_cross_session: bool,
) -> Result<WinHandle, VerificationError> {
    open_identified_process(
        target.clone(),
        allow_cross_session,
        ProcessAccess::SafetyOnly,
    )
    .map(|(_, handle)| handle)
}

// Native tests inspect the original power mask independently of the display value.
#[cfg(test)]
pub(crate) fn open_process_for_property_query(
    target: &ProcessActionTarget,
    allow_cross_session: bool,
) -> Result<WinHandle, VerificationError> {
    open_property_query(target, allow_cross_session)
}

pub(super) fn open_gpu_query(
    target: &ProcessActionTarget,
    allow_cross_session: bool,
    guard: &ProcessGuardSettings,
) -> Result<WinHandle, VerificationError> {
    // The WDDM read requires set-information rights. Use the full action checks.
    if guard.excludes(&target.name) {
        return Err(VerificationError::AccessDenied(
            ProcessActionTargetError::ProtectedProcess.to_string(),
        ));
    }
    open_for_action(
        target.clone(),
        allow_cross_session,
        ProcessAction::SetInformation,
        guard.allows_listed_path(&target.executable_path),
    )
    .map(|(_, handle)| handle)
}

/// Each action pairs its native handle rights with the required access check.
#[derive(Clone, Copy)]
pub(crate) enum ProcessAction {
    SetInformation,
    ThreadControl,
    Observation,
    ThreadSnapshot,
    WorkingSetTrim,
    Termination,
    Restart,
    JobAssignment,
}

impl ProcessAction {
    fn access(self) -> (ProcessAccess, ProcessActionAccess) {
        use ProcessAccess as Native;
        use ProcessActionAccess as Check;

        match self {
            Self::SetInformation => (Native::SetInformation, Check::SetInformation),
            Self::ThreadControl => (Native::SafetyOnly, Check::SafetyOnly),
            Self::Observation => (Native::Observation, Check::SafetyOnly),
            Self::ThreadSnapshot => (Native::ThreadSnapshot, Check::SafetyOnly),
            Self::WorkingSetTrim => (Native::WorkingSetTrim, Check::TrimWorkingSet),
            Self::Termination => (Native::Termination, Check::Terminate),
            Self::Restart => (Native::Restart, Check::Terminate),
            Self::JobAssignment => (Native::JobAssignment, Check::AssignToJob),
        }
    }
}

pub(super) fn open_for_action(
    target: ProcessActionTarget,
    allow_cross_session: bool,
    action: ProcessAction,
    guard_disabled: bool,
) -> Result<(ProcessActionTarget, WinHandle), VerificationError> {
    let (access, action_access) = action.access();
    let (target, handle) = open_identified_process(target, allow_cross_session, access)?;
    ensure_process_action_target_access_on_handle(&target, action_access, &handle, guard_disabled)
        .map_err(VerificationError::AccessDenied)?;
    Ok((target, handle))
}

pub(crate) fn require_same_session(
    target: Option<u32>,
    current: Option<u32>,
) -> Result<(), VerificationError> {
    match (target, current) {
        (Some(a), Some(b)) if a == b => Ok(()),
        (Some(_), Some(_)) => Err(VerificationError::AccessDenied(
            "Processes in another Windows session cannot be modified.".to_owned(),
        )),
        _ => Err(VerificationError::IdentityUnavailable(
            "Could not verify that both processes are in the same Windows session.".to_owned(),
        )),
    }
}

fn open_identified_process(
    mut target: ProcessActionTarget,
    allow_cross_session_process_control: bool,
    access: ProcessAccess,
) -> Result<(ProcessActionTarget, WinHandle), VerificationError> {
    let current_process_id = std::process::id();
    if target.id == 0 || target.id == current_process_id || is_helper_process(target.id) {
        return Err(VerificationError::AccessDenied(
            "Winderust cannot modify this process.".to_owned(),
        ));
    }
    if !target.executable_path.is_absolute() {
        return Err(VerificationError::ProcessExited);
    }

    let handle = windows_process::open(target.id, access)
        .map_err(|error| open_process_error(target.id, error))?;
    let creation_time = validate_identity_observation(
        &target,
        handle.process_times().map(|(creation, _)| creation),
        || query_process_image_path(&handle),
    )
    .map_err(|error| classify_identity_failure(error, windows_process::exit_confirmed(&handle)))?;

    let session_id = process_session_id(target.id);
    if !allow_cross_session_process_control {
        require_same_session(session_id, process_session_id(current_process_id))?;
    }

    let name = target
        .executable_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or(VerificationError::ProcessExited)?
        .to_ascii_lowercase();
    if !same_process_name(&name, &target.name) {
        return Err(VerificationError::ProcessExited);
    }
    target.name = name;
    target.creation_time = creation_time;
    target.session_id = session_id;
    target.is_service_account = None;
    Ok((target, handle))
}

// The live regression may withhold positive evidence for its own child on the
// current test thread. It cannot turn a mismatch or a failed lookup into success.
#[cfg(test)]
thread_local! {
    static UNVERIFIED_CHILD: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_unavailable_identity<R>(id: u32, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            UNVERIFIED_CHILD.set(self.0);
        }
    }
    let _reset = Reset(UNVERIFIED_CHILD.replace(Some(id)));
    f()
}

fn validate_identity_observation(
    target: &ProcessActionTarget,
    creation: Result<u64, u32>,
    path: impl FnOnce() -> Result<PathBuf, u32>,
) -> Result<u64, VerificationError> {
    let unavailable = |operation: &str, code| {
        VerificationError::IdentityUnavailable(format!(
            "{operation}({}) failed with error {code}.",
            target.id
        ))
    };
    let creation = creation.map_err(|code| unavailable("GetProcessTimes", code))?;
    if creation != target.creation_time {
        return Err(VerificationError::ProcessExited);
    }
    let path = path().map_err(|code| unavailable("QueryFullProcessImageNameW", code))?;
    let same =
        super::executable_identity::WindowsIdentity.try_same_path(&path, &target.executable_path);
    #[cfg(test)]
    let same = same.filter(|matched| !matched || UNVERIFIED_CHILD.get() != Some(target.id));
    verified_generation(target.id, creation, same)
}

fn verified_generation(
    id: u32,
    creation: u64,
    same_path: Option<bool>,
) -> Result<u64, VerificationError> {
    match same_path {
        Some(true) => Ok(creation),
        Some(false) => Err(VerificationError::ProcessExited),
        None => Err(VerificationError::IdentityUnavailable(format!(
            "Could not compare executable paths for process {id}."
        ))),
    }
}

pub(super) fn retained_process_error(
    process: &WinHandle,
    error: VerificationError,
) -> VerificationError {
    if error == VerificationError::ProcessExited {
        return error;
    }
    classify_identity_failure(error, windows_process::exit_confirmed(process))
}

pub(crate) fn classify_identity_failure<E: From<VerificationError>>(
    error: E,
    exit_confirmed: Result<bool, ProcessOperationError>,
) -> E {
    if exit_confirmed == Ok(true) {
        VerificationError::ProcessExited.into()
    } else {
        error
    }
}

fn open_process_error(process_id: u32, error: ProcessOpenError) -> VerificationError {
    match error {
        ProcessOpenError::AccessDenied => VerificationError::AccessDenied(format!(
            "Windows denied access during OpenProcess({process_id})."
        )),
        ProcessOpenError::ProcessExited => VerificationError::ProcessExited,
        ProcessOpenError::Failed { code } => VerificationError::Failed(format!(
            "OpenProcess({process_id}) failed with error {code}."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_access_distinguishes_missing_session_evidence_from_a_denial() {
        for (target, current) in [(None, None), (Some(1), None), (None, Some(1))] {
            assert!(matches!(
                require_same_session(target, current),
                Err(VerificationError::IdentityUnavailable(_))
            ));
        }
        assert!(matches!(
            require_same_session(Some(2), Some(1)),
            Err(VerificationError::AccessDenied(_))
        ));
        assert_eq!(require_same_session(Some(1), Some(1)), Ok(()));
    }

    #[test]
    fn commands_keep_their_exact_rights_and_access_checks() {
        use ProcessAccess as Native;
        use ProcessAction as Action;
        use ProcessActionAccess as Check;

        for (action, rights, check) in [
            (
                Action::SetInformation,
                Native::SetInformation,
                Check::SetInformation,
            ),
            (Action::ThreadControl, Native::SafetyOnly, Check::SafetyOnly),
            (Action::Observation, Native::Observation, Check::SafetyOnly),
            (
                Action::ThreadSnapshot,
                Native::ThreadSnapshot,
                Check::SafetyOnly,
            ),
            (
                Action::WorkingSetTrim,
                Native::WorkingSetTrim,
                Check::TrimWorkingSet,
            ),
            (Action::Termination, Native::Termination, Check::Terminate),
            (Action::Restart, Native::Restart, Check::Terminate),
            (
                Action::JobAssignment,
                Native::JobAssignment,
                Check::AssignToJob,
            ),
        ] {
            assert_eq!(action.access(), (rights, check));
        }
    }

    #[test]
    fn uncertain_path_preserves_the_claim_unless_the_handle_confirms_exit() {
        let unavailable = verified_generation(42, 7, None).unwrap_err();
        assert!(matches!(
            unavailable,
            VerificationError::IdentityUnavailable(_)
        ));
        assert_eq!(
            classify_identity_failure(unavailable.clone(), Ok(false)),
            unavailable
        );
        assert_eq!(
            classify_identity_failure(unavailable, Ok(true)),
            VerificationError::ProcessExited
        );
        assert_eq!(verified_generation(42, 7, Some(true)), Ok(7));
    }

    #[test]
    fn unavailable_identity_is_not_an_exit_but_verified_mismatch_is() {
        let target = ProcessActionTarget {
            id: 42,
            name: "app.exe".into(),
            executable_path: PathBuf::from(r"C:\Apps\app.exe"),
            creation_time: 7,
            session_id: None,
            is_service_account: None,
        };
        assert!(
            matches!(validate_identity_observation(&target, Err(5), || panic!("no path query after timing failure")), Err(VerificationError::IdentityUnavailable(message)) if message.contains("5"))
        );
        assert!(matches!(
            validate_identity_observation(&target, Ok(7), || Err(5)),
            Err(VerificationError::IdentityUnavailable(_))
        ));
        assert_eq!(
            validate_identity_observation(&target, Ok(8), || panic!("known replacement")),
            Err(VerificationError::ProcessExited)
        );
        assert_eq!(
            validate_identity_observation(&target, Ok(7), || Ok(PathBuf::from(r"C:\other.exe"))),
            Err(VerificationError::ProcessExited)
        );
        assert_eq!(
            validate_identity_observation(&target, Ok(7), || Ok(target.executable_path.clone())),
            Ok(7)
        );
    }
}
