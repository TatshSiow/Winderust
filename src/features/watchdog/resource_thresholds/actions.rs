//! Per-incident decisions. The worker supplies observations and reports controller outcomes.
use crate::{
    config::{ExecutableIdentity, MemoryTrimSettings, ResourceThresholdsAction, Settings},
    features::watchdog::memory_trim::eligible_executable,
    process_values::{ForegroundProcess, ProcessActionTarget},
};
use std::{
    collections::{
        btree_map::{Entry, VacantEntry},
        BTreeMap, BTreeSet,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const RESTART_COOLDOWN: Duration = Duration::from_secs(60);
pub(crate) const TRIM_COOLDOWN: Duration = Duration::from_secs(60);

/// Prepare replacements before termination and leave trim until all stops are known.
pub(crate) fn dispatch_order(action: ResourceThresholdsAction) -> u8 {
    match action {
        ResourceThresholdsAction::Restart => 0,
        ResourceThresholdsAction::TrimMemory => 2,
        _ => 1,
    }
}

pub(crate) fn settings_allow(
    current: &Settings,
    expected: &Settings,
    pending_guarded: &BTreeSet<&str>,
    notification_rule: Option<usize>,
    app: &str,
) -> bool {
    let thresholds = &current.resource_thresholds;
    current.general.enabled
        && thresholds.enabled
        && thresholds.same_monitoring_policy(&expected.resource_thresholds)
        && !current.advanced.process_guard.excludes(app)
        && crate::config::builtin_process_name(app)
            .is_none_or(|name| !pending_guarded.contains(name))
        && current.general.allow_cross_session_process_control
            == expected.general.allow_cross_session_process_control
        && notification_rule.is_none_or(|index| {
            current.general.windows_notifications
                && thresholds.notify
                && thresholds.rules.get(index).is_some_and(|rule| rule.notify)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceThresholdsRestartOutcome {
    Applied,
    Cancelled,
    AlreadyRestarted,
    CoolingDown,
    BlockedByAppSuspension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminationSkip {
    Restarted,
    Handled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrimSkip {
    NoTargets,
    Excluded,
    ForegroundUnknown,
    Foreground,
    CoolingDown,
}

type Generation = (u32, u64);
type RestartResult = Result<ResourceThresholdsRestartOutcome, String>;

#[derive(Default)]
pub(crate) struct ActionCycle {
    termination_handled: BTreeSet<Generation>,
    restarts: BTreeMap<Vec<Generation>, RestartResult>,
}

fn batch_key(targets: &[ProcessActionTarget]) -> Vec<Generation> {
    let mut key: Vec<_> = targets
        .iter()
        .map(|target| (target.id, target.creation_time))
        .collect();
    key.sort_unstable();
    key
}

fn cooling_down(
    cooldowns: &mut Vec<(PathBuf, Instant)>,
    path: Option<&Path>,
    now: Instant,
    identity: &impl ExecutableIdentity,
) -> bool {
    cooldowns.retain(|(_, deadline)| now < *deadline);
    path.is_some_and(|path| {
        cooldowns
            .iter()
            .any(|(active_path, _)| identity.same_path(active_path, path))
    })
}

pub(crate) enum RestartPlan<'a> {
    Resolved(RestartResult),
    Attempt(RestartAttempt<'a>),
}

/// Retain the one vacant batch entry across the verified restart. Its result
/// also belongs to other monitors that fire on exactly the same instances.
pub(crate) struct RestartAttempt<'a> {
    entry: VacantEntry<'a, Vec<Generation>, RestartResult>,
    handled: &'a mut BTreeSet<Generation>,
    cooldowns: &'a mut Vec<(PathBuf, Instant)>,
    path: Option<&'a PathBuf>,
    started: Instant,
}

impl RestartAttempt<'_> {
    pub(crate) fn complete(self, result: RestartResult, handled: Vec<Generation>) -> RestartResult {
        if let Some(path) = self
            .path
            .filter(|_| result != Ok(ResourceThresholdsRestartOutcome::Cancelled))
        {
            self.cooldowns
                .push((path.clone(), self.started + RESTART_COOLDOWN));
        }
        self.handled.extend(handled);
        self.entry.insert(result).clone()
    }
}

impl ActionCycle {
    pub(crate) fn note_termination(&mut self, id: u32, creation_time: u64) {
        self.termination_handled.insert((id, creation_time));
    }

    pub(crate) fn remaining<'a>(
        &'a self,
        targets: &'a [ProcessActionTarget],
    ) -> impl Iterator<Item = &'a ProcessActionTarget> {
        targets.iter().filter(|target| {
            !self
                .termination_handled
                .contains(&(target.id, target.creation_time))
        })
    }

    pub(crate) fn skipped_termination_reason(
        &self,
        targets: &[ProcessActionTarget],
    ) -> Option<TerminationSkip> {
        if targets.is_empty() || self.remaining(targets).next().is_some() {
            return None;
        }
        Some(match self.restarts.get(&batch_key(targets)) {
            Some(Ok(ResourceThresholdsRestartOutcome::Applied)) => TerminationSkip::Restarted,
            _ => TerminationSkip::Handled,
        })
    }

    pub(crate) fn plan_restart<'a>(
        &'a mut self,
        targets: &'a [ProcessActionTarget],
        cooldowns: &'a mut Vec<(PathBuf, Instant)>,
        now: Instant,
        identity: &impl ExecutableIdentity,
        blocked_by_app_suspension: impl FnOnce() -> Result<bool, String>,
    ) -> RestartPlan<'a> {
        use ResourceThresholdsRestartOutcome::*;
        let entry = match self.restarts.entry(batch_key(targets)) {
            Entry::Occupied(entry) => {
                return RestartPlan::Resolved(match entry.get() {
                    Ok(Applied) => Ok(AlreadyRestarted),
                    outcome => outcome.clone(),
                });
            }
            Entry::Vacant(entry) => entry,
        };
        let path = targets.first().map(|target| &target.executable_path);
        let outcome = if cooling_down(cooldowns, path.map(PathBuf::as_path), now, identity) {
            Ok(CoolingDown)
        } else {
            match blocked_by_app_suspension() {
                Ok(true) => Ok(BlockedByAppSuspension),
                Err(error) => Err(error),
                Ok(false) => {
                    return RestartPlan::Attempt(RestartAttempt {
                        entry,
                        handled: &mut self.termination_handled,
                        cooldowns,
                        path,
                        started: now,
                    });
                }
            }
        };
        RestartPlan::Resolved(entry.insert(outcome).clone())
    }

    pub(crate) fn reserve_trim<'a>(
        &'a self,
        targets: &'a [ProcessActionTarget],
        settings: &MemoryTrimSettings,
        identity: &impl ExecutableIdentity,
        foreground: impl FnOnce() -> Option<ForegroundProcess>,
        cooldowns: &mut Vec<(PathBuf, Instant)>,
        clock: impl FnOnce() -> Instant,
    ) -> Result<impl Iterator<Item = &'a ProcessActionTarget>, TrimSkip> {
        let mut remaining = self.remaining(targets);
        let first = remaining.next().ok_or(TrimSkip::NoTargets)?;
        let path = &first.executable_path;
        if !eligible_executable(settings.exclusion_match(path, identity)) {
            return Err(TrimSkip::Excluded);
        }
        let focused = foreground()
            .filter(|process| process.executable_path.is_absolute())
            .ok_or(TrimSkip::ForegroundUnknown)?;
        if identity.same_path(path, &focused.executable_path) {
            return Err(TrimSkip::Foreground);
        }
        let now = clock();
        if cooling_down(cooldowns, Some(path), now, identity) {
            return Err(TrimSkip::CoolingDown);
        }
        cooldowns.push((path.clone(), now + TRIM_COOLDOWN));
        Ok(std::iter::once(first).chain(remaining))
    }
}
