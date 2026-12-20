//! Keep recovery available until automation has stopped and released its claims.

use crate::runtime::automation::RuntimeHandle;

/// Host shares one idempotent finalizer between the exit worker and the fallback on return.
pub(crate) trait FinishRecovery: Send + Sync {
    fn finish(&self) -> Result<(), String>;
}

pub(crate) fn shutdown_runtime_and_recovery(
    runtime: &RuntimeHandle,
    recovery: Option<&dyn FinishRecovery>,
) -> Result<(), String> {
    shutdown_in_order(|| runtime.shutdown(), recovery)
}

fn shutdown_in_order(
    stop_runtime: impl FnOnce() -> Result<(), String>,
    recovery: Option<&dyn FinishRecovery>,
) -> Result<(), String> {
    let runtime = stop_runtime();
    // The helper can still restore journaled changes when local cleanup fails.
    let helper = recovery.map_or(Ok(()), FinishRecovery::finish);
    match (runtime, helper) {
        (Err(runtime), Err(helper)) => Err(format!("{runtime} {helper}")),
        (runtime, helper) => runtime.and(helper),
    }
}

#[cfg(test)]
mod tests {
    use super::{shutdown_in_order, FinishRecovery};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Helper {
        stopped: AtomicBool,
        finished: AtomicBool,
        result: Result<(), &'static str>,
    }

    impl FinishRecovery for Helper {
        fn finish(&self) -> Result<(), String> {
            assert!(
                self.stopped.load(Ordering::Relaxed),
                "recovery finished before runtime shutdown"
            );
            assert!(!self.finished.swap(true, Ordering::Relaxed));
            self.result.map_err(String::from)
        }
    }

    #[test]
    fn recovery_always_runs_after_runtime_and_reports_both_failures() {
        for (runtime, helper, expected) in [
            (Ok(()), Ok(()), Ok(())),
            (Err("runtime"), Ok(()), Err("runtime")),
            (Ok(()), Err("helper"), Err("helper")),
            (Err("runtime"), Err("helper"), Err("runtime helper")),
        ] {
            let helper = Helper {
                stopped: AtomicBool::new(false),
                finished: AtomicBool::new(false),
                result: helper,
            };
            let result = shutdown_in_order(
                || {
                    helper.stopped.store(true, Ordering::Relaxed);
                    runtime.map_err(String::from)
                },
                Some(&helper),
            );
            assert!(
                helper.finished.load(Ordering::Relaxed),
                "recovery was skipped"
            );
            assert_eq!(result, expected.map_err(String::from));
        }
    }

    #[test]
    fn shutdown_without_recovery_preserves_the_runtime_result() {
        let result = Err(String::from("runtime"));
        assert_eq!(shutdown_in_order(|| result.clone(), None), result);
    }
}
