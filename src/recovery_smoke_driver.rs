//! Opt-in recovery-smoke mode dispatch. Never enter application startup or plan cleanup.
use std::time::Duration;

use crate::{
    application::{
        settings::{RuntimeSettingsSnapshot, SettingsRevision},
        shutdown::shutdown_runtime_and_recovery,
    },
    backend::crash_recovery::{
        self,
        smoke::{self, CleanExit, Request},
    },
    config::{ProcessPrioritySetting, Settings},
    runtime::automation::{RuntimeHandle, RuntimeStartup},
};

pub(crate) fn run_if_requested() -> bool {
    match run_requested() {
        Ok(handled) => handled,
        Err(error) => {
            eprintln!("Recovery smoke fixture failed: {error}");
            std::process::exit(2);
        }
    }
}

fn run_requested() -> Result<bool, String> {
    let Some(request) = smoke::requested_fixture()? else {
        return Ok(false);
    };
    match request {
        Request::Unsupported => {}
        Request::Helper(helper) => helper.run()?,
        Request::Journal(journal) => journal.run()?,
        Request::Placement(placement) => placement.run()?,
        Request::CleanExit(fixture) => run_clean_exit_parent(fixture)?,
    }
    Ok(true)
}

fn run_clean_exit_parent(fixture: CleanExit) -> Result<(), String> {
    let mut settings = Settings::default();
    settings.general.enabled = false;
    settings.general.allow_cross_session_process_control = false;
    let runtime = RuntimeHandle::start(RuntimeStartup {
        report_active_plan_read_error: crate::report_active_plan_read_error,
        report_suspension_cleanup_error: crate::report_suspension_cleanup_error,
        settings: &RuntimeSettingsSnapshot {
            runtime_revision: SettingsRevision::initial(),
            persisted_revision: SettingsRevision::initial(),
            value: std::sync::Arc::new(settings),
        },
    });
    let action = fixture.action();
    let result = (|| {
        let receiver = runtime
            .request_process_priority_action(vec![Ok(action.clone())], ProcessPrioritySetting::Idle)
            .map_err(|error| error.to_string())?;
        receiver
            .recv_timeout(Duration::from_secs(2))
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?
            .into_process_list_result()?;
        fixture.wait_for_exit_request()?;
        if crash_recovery::recovery_helper_has_exited() {
            let result = runtime
                .request_process_priority_action(
                    vec![Ok(action)],
                    ProcessPrioritySetting::BelowNormal,
                )
                .map_err(|error| error.to_string())?
                .recv_timeout(Duration::from_secs(2))
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
                .into_process_list_result();
            fixture.verify_blocked(result.is_ok())?;
        }
        Ok(())
    })();
    let shutdown = shutdown_runtime_and_recovery(&runtime, Some(fixture.recovery()));
    result.and(shutdown)
}
