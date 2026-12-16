//! Control's only entry into the verified Windows process opener.
use super::verified_process::{open_for_action, VerificationError};
use crate::{
    control::process::ProcessCommand, foreground::ProcessActionTarget, win_util::WinHandle,
};

pub(crate) fn open(
    command: ProcessCommand<'_>,
) -> Result<(ProcessActionTarget, WinHandle), VerificationError> {
    let target = command.target;
    open_for_action(
        ProcessActionTarget {
            id: target.id,
            name: target.name.clone(),
            executable_path: target.executable_path.clone(),
            creation_time: target.creation_time,
            session_id: None,
            is_service_account: None,
        },
        command.allow_cross_session,
        command.action(),
        target.guard_disabled(),
    )
}
