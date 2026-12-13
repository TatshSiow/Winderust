//! Keep recovery available until automation has stopped and released its claims.

use std::sync::{Mutex, PoisonError};

use crate::{backend::crash_recovery::RecoveryClient, runtime::automation::RuntimeHandle};

pub(crate) fn shutdown_runtime_and_recovery(
    runtime: &RuntimeHandle,
    recovery: Option<&Mutex<RecoveryClient>>,
) -> Result<(), String> {
    shutdown_in_order(
        || runtime.shutdown(),
        || {
            recovery.map_or(Ok(()), |client| {
                client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .finish()
            })
        },
    )
}

fn shutdown_in_order(
    stop_runtime: impl FnOnce() -> Result<(), String>,
    finish_recovery: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let runtime = stop_runtime();
    // The helper can still restore journaled changes when local cleanup fails.
    let helper = finish_recovery();
    match (runtime, helper) {
        (Err(runtime), Err(helper)) => Err(format!("{runtime} {helper}")),
        (runtime, helper) => runtime.and(helper),
    }
}

#[cfg(test)]
mod tests {
    use super::shutdown_in_order;
    use std::cell::Cell;

    #[test]
    fn recovery_always_runs_after_runtime_and_reports_both_failures() {
        for (runtime, helper, expected) in [
            (Ok(()), Ok(()), Ok(())),
            (Err("runtime"), Ok(()), Err("runtime")),
            (Ok(()), Err("helper"), Err("helper")),
            (Err("runtime"), Err("helper"), Err("runtime helper")),
        ] {
            let stopped = Cell::new(false);
            let finished = Cell::new(false);
            let result = shutdown_in_order(
                || {
                    stopped.set(true);
                    runtime.map_err(String::from)
                },
                || {
                    assert!(stopped.get(), "recovery finished before runtime shutdown");
                    finished.set(true);
                    helper.map_err(String::from)
                },
            );
            assert!(finished.get(), "recovery was skipped");
            assert_eq!(result, expected.map_err(String::from));
        }
    }
}
