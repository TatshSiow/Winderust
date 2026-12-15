use crate::runtime::observations::ExecutableObservations;
use std::path::Path;

use crate::control::keep_running as control;

use super::*;

fn failure(error: control::KeepRunningError) -> Failure {
    Failure {
        kind: if error.kind() == control::ErrorKind::Unsupported {
            FailureKind::UnsupportedContext
        } else {
            FailureKind::Retryable
        },
        message: error.to_string(),
    }
}

fn spec(
    rule: &KeepRunningRule,
    guard: &ProcessGuardSettings,
) -> Result<control::LaunchSpec, Failure> {
    rule.validate(&ExecutableObservations)
        .map_err(|message| Failure {
            message,
            kind: FailureKind::UnsupportedContext,
        })?;
    let spec = control::LaunchSpec::new(Path::new(rule.launch_executable()), &rule.arguments)
        .map_err(failure)?;
    if spec
        .executable()
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| guard.excludes(name))
    {
        return Err(Failure {
            message: "Process Guard excludes the resolved Keep Running executable.".into(),
            kind: FailureKind::UnsupportedContext,
        });
    }
    if rule.selector.exact_path().is_none()
        && !rule
            .selector
            .matches_path(spec.executable(), &ExecutableObservations)
    {
        return Err(Failure {
            message:
                "The resolved Keep Running launch path does not match the executable name rule."
                    .into(),
            kind: FailureKind::UnsupportedContext,
        });
    }
    Ok(spec)
}

impl Platform for Windows {
    type Catalog = control::ProcessCatalog;
    type Context = control::DesktopContext;
    type Identity = control::ExecutableIdentity;
    type Member = control::Member;
    type Launch = control::PreparedLaunch;

    fn context() -> Result<Self::Context, Failure> {
        control::DesktopContext::capture().map_err(failure)
    }
    fn binding(context: &Self::Context) -> String {
        context.binding_key()
    }
    fn identity(
        rule: &KeepRunningRule,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Identity, Failure> {
        spec(rule, guard)?.identity().map_err(failure)
    }
    fn action_identity(
        target: &ProcessActionTarget,
        context: &Self::Context,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Identity, Failure> {
        let target = crate::control::process::ProcessControlTarget::from_action_target(target)
            .with_process_guard(guard);
        control::retain_member(&target, context)
            .map(|member| member.executable_identity().clone())
            .map_err(failure)
    }
    fn scan(
        rule: &KeepRunningRule,
        context: &Self::Context,
        exclude: Option<&ProcessTargetKey>,
        catalog: Option<&Self::Catalog>,
        guard: &ProcessGuardSettings,
    ) -> Result<Vec<Self::Member>, Failure> {
        if rule.selector.exact_path().is_some() {
            control::scan_members(&spec(rule, guard)?, context, exclude, catalog, guard)
                .map_err(failure)
        } else {
            control::scan_named_members(&rule.selector, context, exclude, catalog, guard)
                .map_err(failure)
        }
    }
    fn key(member: &Self::Member) -> ProcessTargetKey {
        member.key()
    }
    fn exited(member: &Self::Member) -> Result<bool, Failure> {
        member.exit_confirmed().map_err(failure)
    }
    fn prepare(
        rule: &KeepRunningRule,
        binding: &str,
        identity: &Self::Identity,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Launch, PrepareFailure<Self::Launch>> {
        let spec = spec(rule, guard).map_err(|error| PrepareFailure {
            error,
            cleanup: None,
        })?;
        if spec.identity().map_err(|error| PrepareFailure {
            error: failure(error),
            cleanup: None,
        })? != *identity
        {
            return Err(PrepareFailure {
                error: Failure {
                    kind: FailureKind::UnsupportedContext,
                    message: "Keep Running executable changed before preparation.".into(),
                },
                cleanup: None,
            });
        }
        control::prepare(&spec, binding).map_err(|error| PrepareFailure {
            error: failure(error.error),
            cleanup: error.cleanup,
        })
    }
    fn launch_key(launch: &Self::Launch) -> Option<ProcessTargetKey> {
        launch.key()
    }
    fn commit(launch: &mut Self::Launch) -> Result<(), Failure> {
        launch.resume_accept().map_err(failure)
    }
    fn accepted(launch: &Self::Launch) -> bool {
        launch.is_accepted()
    }
    fn take_member(launch: &mut Self::Launch) -> Result<Option<Self::Member>, Failure> {
        launch.take_member().map_err(failure)
    }
    fn dispose(launch: &mut Self::Launch) -> Result<(), Failure> {
        match launch.dispose().map_err(failure)? {
            control::DisposeOutcome::Disposed => Ok(()),
            control::DisposeOutcome::AlreadyAccepted => Err(Failure {
                kind: FailureKind::UnsupportedContext,
                message: "Keep Running will not dispose an accepted app.".into(),
            }),
        }
    }
}
