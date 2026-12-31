use crate::process_values::cpu_limiter::CpuLimiterActivation;
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    control::{
        process::{ProcessControlError, ProcessTargetKey},
        suspension::{SuspensionController, SuspensionError, SuspensionTarget},
    },
    foreground::ProcessInfo,
    platform::windows::{
        cpu_limiter::{CommandEvent, HighResolutionTimer},
        thread_suspension::{self, ThreadSuspensionError},
    },
};

mod thread_fallback;

const CYCLE: Duration = Duration::from_millis(100);

fn phase_lengths(allowed_cpu_time_percent: u8) -> Option<(Duration, Duration)> {
    (1..=99).contains(&allowed_cpu_time_percent).then(|| {
        let awake = Duration::from_millis(u64::from(allowed_cpu_time_percent));
        (awake, CYCLE - awake)
    })
}

struct DutySchedule {
    cycle_started: Instant,
    awake: Duration,
    frozen: bool,
    next_deadline: Instant,
}

#[derive(Clone)]
pub(crate) struct CpuLimiterTarget {
    pub(crate) suspension_target: SuspensionTarget,
    pub(crate) allowed_cpu_time_percent: u8,
    pub(crate) allow_cross_session_process_control: bool,
    pub(crate) ancestor_process_ids: Vec<u32>,
}

#[derive(Debug)]
pub(crate) struct CpuLimiterFailure {
    pub(crate) suspension_target: SuspensionTarget,
    pub(crate) error: CpuLimiterTargetError,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CpuLimiterTargetError {
    #[error("{0}")]
    Job(SuspensionError),
    #[error("{0}")]
    Process(ProcessControlError),
    #[error("{0:?}")]
    Thread(ThreadSuspensionError),
    #[error("{0}")]
    Recovery(String),
    #[error("{cause} Rollback failed: {rollback}")]
    Rollback {
        cause: Box<CpuLimiterTargetError>,
        rollback: Box<CpuLimiterTargetError>,
    },
}

impl CpuLimiterTargetError {
    pub(crate) fn is_target_failure(&self) -> bool {
        match self {
            Self::Job(SuspensionError::Recovery(_) | SuspensionError::IdentityUnavailable(_))
            | Self::Recovery(_) => false,
            Self::Process(cause) if !cause.is_target_failure() => false,
            Self::Rollback { cause, rollback } => {
                cause.is_target_failure() || rollback.is_target_failure()
            }
            _ => self.should_report(),
        }
    }

    pub(crate) fn is_access_denied(&self) -> bool {
        match self {
            Self::Job(SuspensionError::AccessDenied)
            | Self::Process(ProcessControlError::AccessDenied(_))
            | Self::Thread(ThreadSuspensionError::AccessDenied { .. }) => true,
            Self::Rollback { cause, rollback } => {
                cause.is_access_denied() || rollback.is_access_denied()
            }
            _ => false,
        }
    }

    pub(crate) fn should_report(&self) -> bool {
        match self {
            Self::Job(error) => error.should_report(),
            Self::Process(ProcessControlError::ProcessExited)
            | Self::Thread(ThreadSuspensionError::ProcessExited)
            | Self::Thread(ThreadSuspensionError::ThreadExited { .. }) => false,
            Self::Rollback { cause, rollback } => cause.should_report() || rollback.should_report(),
            _ => true,
        }
    }
}

impl From<SuspensionError> for CpuLimiterTargetError {
    fn from(error: SuspensionError) -> Self {
        Self::Job(error)
    }
}

impl From<ProcessControlError> for CpuLimiterTargetError {
    fn from(error: ProcessControlError) -> Self {
        Self::Process(error)
    }
}

impl From<ThreadSuspensionError> for CpuLimiterTargetError {
    fn from(error: ThreadSuspensionError) -> Self {
        Self::Thread(error)
    }
}

enum CpuLimiterBackend {
    Job,
    Thread(thread_fallback::ThreadFallbackTarget),
}

impl CpuLimiterBackend {
    fn is_job(&self) -> bool {
        matches!(self, Self::Job)
    }
}

pub(crate) enum CpuLimiterTargetObservation {
    Active(CpuLimiterActivation),
    ReleasePending,
}

struct WorkerTarget {
    target: CpuLimiterTarget,
    backend: CpuLimiterBackend,
    schedule: DutySchedule,
    applied_frozen: bool,
    retiring: bool,
}

#[derive(Default)]
struct WorkerState {
    targets: BTreeMap<ProcessTargetKey, WorkerTarget>,
    covered_targets: BTreeMap<ProcessTargetKey, ProcessTargetKey>,
    failures: Vec<CpuLimiterFailure>,
    fatal_error: Option<String>,
    shutdown: bool,
}

impl WorkerState {
    fn prune_covered_targets(
        &mut self,
        observed_processes: Option<&BTreeMap<u32, &ProcessInfo>>,
    ) -> Vec<ProcessTargetKey> {
        let mut expired = Vec::new();
        self.covered_targets.retain(|child, owner| {
            if !self
                .targets
                .get(owner)
                .is_some_and(|target| target.backend.is_job())
            {
                return false;
            }
            let possibly_live = observed_processes.is_none_or(|processes| {
                processes.get(&child.id).is_some_and(|process| {
                    process
                        .creation_time
                        .is_none_or(|time| time == child.creation_time)
                })
            });
            if !possibly_live && !self.targets.contains_key(child) {
                expired.push(child.clone());
            }
            possibly_live
        });
        expired
    }
}

fn should_use_thread_fallback(error: &SuspensionError) -> bool {
    matches!(error, SuspensionError::NotSupported)
}

fn release_worker_target<P>(
    target: &mut WorkerTarget,
    suspension: &mut SuspensionController<P>,
    force: bool,
) -> Result<bool, CpuLimiterTargetError>
where
    P: crate::control::suspension::SuspensionPlatform,
{
    match &mut target.backend {
        CpuLimiterBackend::Job => suspension
            .release_cpu_limiter_target(&target.target.suspension_target, force)
            .map(|_| true)
            .map_err(Into::into),
        CpuLimiterBackend::Thread(target) => target.release(),
    }
}

fn can_retain_target(current: &WorkerTarget, requested: &CpuLimiterTarget) -> bool {
    !current.retiring
        && current.target.allowed_cpu_time_percent == requested.allowed_cpu_time_percent
        && current.target.allow_cross_session_process_control
            == requested.allow_cross_session_process_control
}

pub(crate) struct CpuLimiterController {
    suspension: Arc<Mutex<SuspensionController>>,
    state: Arc<Mutex<WorkerState>>,
    command_event: CommandEvent,
    worker: Option<JoinHandle<()>>,
}

impl CpuLimiterController {
    #[cfg(test)]
    pub(crate) fn idle_without_worker(suspension: Arc<Mutex<SuspensionController>>) -> Self {
        Self {
            suspension,
            state: Arc::default(),
            command_event: CommandEvent::new().unwrap(),
            worker: None,
        }
    }

    pub(crate) fn new(suspension: Arc<Mutex<SuspensionController>>) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(WorkerState::default()));
        let command_event = CommandEvent::new()?;
        let worker_state = Arc::clone(&state);
        let worker_suspension = Arc::clone(&suspension);
        let worker_event = command_event.clone();
        let run_state = Arc::clone(&worker_state);
        let run_suspension = Arc::clone(&worker_suspension);
        let worker = thread::Builder::new()
            .name("winderust-cpu-limiter".to_owned())
            .spawn(move || {
                run_worker_with_cleanup(worker_state, worker_suspension, move || {
                    run_worker(run_state, run_suspension, worker_event);
                });
            })
            .map_err(|error| format!("Failed to start CPU Limiter worker: {error}"))?;
        Ok(Self {
            suspension,
            state,
            command_event,
            worker: Some(worker),
        })
    }

    pub(crate) fn replace_targets(&mut self, targets: Vec<CpuLimiterTarget>) -> Result<(), String> {
        self.replace_targets_with_inventory(targets, None)
            .map(|_| ())
    }

    pub(crate) fn replace_targets_with_inventory(
        &mut self,
        targets: Vec<CpuLimiterTarget>,
        observed_processes: Option<&BTreeMap<u32, &ProcessInfo>>,
    ) -> Result<Vec<ProcessTargetKey>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())?;
        let fatal_error = state.fatal_error.clone();
        if targets.is_empty() && state.targets.is_empty() {
            return match fatal_error {
                Some(error) => Err(error),
                None => Ok(state.prune_covered_targets(observed_processes)),
            };
        }

        let now = Instant::now();
        let requested_keys = targets
            .iter()
            .map(|target| target.suspension_target.key())
            .collect::<BTreeSet<_>>();
        let removed_keys = state
            .targets
            .keys()
            .filter(|key| !requested_keys.contains(*key))
            .cloned()
            .collect::<Vec<_>>();
        let mut suspension = self
            .suspension
            .lock()
            .map_err(|_| "CPU Limiter suspension state is unavailable.".to_owned())?;
        if let Some(error) = fatal_error {
            let keys = state.targets.keys().cloned().collect::<Vec<_>>();
            for key in keys {
                let released = state.targets.get_mut(&key).is_some_and(|target| {
                    target.retiring = true;
                    release_worker_target(target, &mut suspension, true) == Ok(true)
                });
                if released {
                    state.targets.remove(&key);
                }
            }
            return Err(error);
        }
        for key in removed_keys {
            let Some((suspension_target, result)) = state.targets.get_mut(&key).map(|target| {
                target.retiring = true;
                let suspension_target = target.target.suspension_target.clone();
                let result = release_worker_target(target, &mut suspension, true);
                (suspension_target, result)
            }) else {
                continue;
            };
            match result {
                Ok(true) => {
                    state.targets.remove(&key);
                }
                Ok(false) => {}
                Err(error) => {
                    state.failures.push(CpuLimiterFailure {
                        suspension_target,
                        error,
                    });
                }
            }
        }
        let expired = state.prune_covered_targets(observed_processes);
        for target in targets {
            let key = target.suspension_target.key();
            if retained_covered_owner(&state, &key).is_some() {
                continue;
            }
            match target_is_covered_by_ancestor(&state, &mut suspension, &target) {
                Ok(Some(owner)) => {
                    state.covered_targets.insert(key, owner);
                    continue;
                }
                Ok(None) => {
                    state.covered_targets.remove(&key);
                }
                Err(error) => {
                    state.failures.push(CpuLimiterFailure {
                        suspension_target: target.suspension_target,
                        error: error.into(),
                    });
                    continue;
                }
            }
            if let Some(current) = state.targets.get_mut(&key) {
                if can_retain_target(current, &target) {
                    continue;
                }
                current.retiring = true;
                match release_worker_target(current, &mut suspension, true) {
                    Ok(true) => {
                        state.targets.remove(&key);
                    }
                    Ok(false) => continue,
                    Err(error) => {
                        let suspension_target = current.target.suspension_target.clone();
                        state.failures.push(CpuLimiterFailure {
                            suspension_target,
                            error,
                        });
                        continue;
                    }
                }
            }
            let Some(schedule) = DutySchedule::new(now, target.allowed_cpu_time_percent) else {
                state.failures.push(CpuLimiterFailure {
                    suspension_target: target.suspension_target,
                    error: SuspensionError::Failed(
                        "Allowed CPU Time must be from 1% to 99%.".to_owned(),
                    )
                    .into(),
                });
                continue;
            };
            let backend = match suspension.set_cpu_limiter_phase(
                &target.suspension_target,
                false,
                target.allow_cross_session_process_control,
            ) {
                Ok(()) => CpuLimiterBackend::Job,
                Err(error) if should_use_thread_fallback(&error) => {
                    match thread_fallback::ThreadFallbackTarget::prepare(target.clone()) {
                        Ok(target) => CpuLimiterBackend::Thread(target),
                        Err(error) => {
                            state.failures.push(CpuLimiterFailure {
                                suspension_target: target.suspension_target,
                                error,
                            });
                            continue;
                        }
                    }
                }
                Err(error) => {
                    state.failures.push(CpuLimiterFailure {
                        suspension_target: target.suspension_target,
                        error: error.into(),
                    });
                    continue;
                }
            };
            state.targets.insert(
                key,
                WorkerTarget {
                    target,
                    backend,
                    schedule,
                    applied_frozen: false,
                    retiring: false,
                },
            );
        }
        drop(suspension);
        drop(state);
        self.command_event.signal()?;
        Ok(expired)
    }

    pub(crate) fn drain_failures(&mut self) -> Result<Vec<CpuLimiterFailure>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())?;
        if let Some(error) = &state.fatal_error {
            return Err(error.clone());
        }
        Ok(std::mem::take(&mut state.failures))
    }

    pub(crate) fn managed_target_keys(&self) -> Result<BTreeSet<ProcessTargetKey>, String> {
        self.state
            .lock()
            .map(|state| effective_managed_target_keys(&state))
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())
    }

    pub(crate) fn covers_target(
        &self,
        target: &SuspensionTarget,
        allow_cross_session_process_control: bool,
    ) -> Result<bool, String> {
        let state = self
            .state
            .lock()
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())?;
        let mut jobs = state
            .targets
            .values()
            .filter(|owner| owner.backend.is_job())
            .peekable();
        if jobs.peek().is_none() {
            return Ok(false);
        }
        let mut suspension = self
            .suspension
            .lock()
            .map_err(|_| "CPU Limiter suspension state is unavailable.".to_owned())?;
        for owner in jobs {
            if suspension
                .cpu_limiter_job_contains(
                    &owner.target.suspension_target,
                    target,
                    allow_cross_session_process_control,
                )
                .map_err(|error| error.to_string())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn target_observations(
        &self,
    ) -> Result<BTreeMap<ProcessTargetKey, CpuLimiterTargetObservation>, String> {
        self.state
            .lock()
            .map(|state| {
                let mut observations = BTreeMap::new();
                // A retained ancestor takes precedence over a direct target for the same key.
                for (key, target, covered) in worker_managed_targets(&state) {
                    observations.insert(key.clone(), observe_worker_target(target, covered));
                }
                observations
            })
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())
    }

    #[cfg(any(test, feature = "runtime-benchmark"))]
    pub(crate) fn target_activation(
        &self,
        key: &ProcessTargetKey,
    ) -> Result<Option<CpuLimiterActivation>, String> {
        self.state
            .lock()
            .map(|state| {
                let covered_owner = retained_covered_owner(&state, key);
                let target = state.targets.get(covered_owner.unwrap_or(key))?;
                match observe_worker_target(target, covered_owner.is_some()) {
                    CpuLimiterTargetObservation::Active(activation) => Some(activation),
                    CpuLimiterTargetObservation::ReleasePending => None,
                }
            })
            .map_err(|_| "CPU Limiter worker state is unavailable.".to_owned())
    }

    pub(crate) fn has_managed_state(&self) -> bool {
        self.state
            .lock()
            .map_or(true, |state| !state.targets.is_empty())
    }

    /// A retained worker can be idle. A contended or failed worker cannot confirm that.
    pub(crate) fn targets_busy_or_unknown(&self) -> bool {
        self.state.try_lock().map_or(true, |state| {
            state.shutdown || state.fatal_error.is_some() || !state.targets.is_empty()
        })
    }

    pub(crate) fn release_in_progress(&self) -> bool {
        self.state.lock().is_ok_and(|state| {
            state.fatal_error.is_none()
                && !state.targets.is_empty()
                && state.targets.values().all(|target| target.retiring)
        })
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        if let Ok(mut state) = self.state.lock() {
            if !state.shutdown {
                if let Some(error) = &state.fatal_error {
                    errors.push(error.clone());
                }
                if let Ok(mut suspension) = self.suspension.lock() {
                    let keys = state.targets.keys().cloned().collect::<Vec<_>>();
                    for key in keys {
                        let Some(result) = state.targets.get_mut(&key).map(|target| {
                            target.retiring = true;
                            release_worker_target(target, &mut suspension, true)
                        }) else {
                            continue;
                        };
                        match result {
                            Ok(true) => {
                                state.targets.remove(&key);
                            }
                            // Failed Job releases stay with the shared SuspensionController.
                            Ok(false) | Err(CpuLimiterTargetError::Job(_)) => {}
                            Err(error) => errors.push(error.to_string()),
                        }
                    }
                } else {
                    errors.push("CPU Limiter suspension state is unavailable.".to_owned());
                }
                state.shutdown = true;
            }
        } else {
            errors.push("CPU Limiter worker state is unavailable.".to_owned());
        }
        if let Err(error) = self.command_event.signal() {
            errors.push(error);
        }
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                errors.push("CPU Limiter worker panicked.".to_owned());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(" "))
        }
    }
}

fn target_is_covered_by_ancestor<P>(
    state: &WorkerState,
    suspension: &mut SuspensionController<P>,
    target: &CpuLimiterTarget,
) -> Result<Option<ProcessTargetKey>, SuspensionError>
where
    P: crate::control::suspension::SuspensionPlatform,
{
    for ancestor in state.targets.values().filter(|ancestor| {
        !ancestor.retiring
            && ancestor.backend.is_job()
            && target
                .ancestor_process_ids
                .contains(&ancestor.target.suspension_target.process.id)
    }) {
        if suspension.cpu_limiter_job_contains(
            &ancestor.target.suspension_target,
            &target.suspension_target,
            target.allow_cross_session_process_control,
        )? {
            return Ok(Some(ancestor.target.suspension_target.key()));
        }
    }
    Ok(None)
}

fn effective_managed_target_keys(state: &WorkerState) -> BTreeSet<ProcessTargetKey> {
    worker_managed_targets(state)
        .map(|(key, _, _)| key.clone())
        .collect()
}

fn worker_managed_targets(
    state: &WorkerState,
) -> impl Iterator<Item = (&ProcessTargetKey, &WorkerTarget, bool)> {
    state
        .targets
        .iter()
        .map(|(key, target)| (key, target, false))
        .chain(state.covered_targets.iter().filter_map(|(key, owner)| {
            let target = state.targets.get(owner)?;
            target.backend.is_job().then_some((key, target, true))
        }))
}

fn retained_covered_owner<'a>(
    state: &'a WorkerState,
    target: &ProcessTargetKey,
) -> Option<&'a ProcessTargetKey> {
    state.covered_targets.get(target).filter(|owner| {
        state
            .targets
            .get(*owner)
            .is_some_and(|target| target.backend.is_job())
    })
}

fn observe_worker_target(target: &WorkerTarget, covered: bool) -> CpuLimiterTargetObservation {
    if target.retiring {
        return CpuLimiterTargetObservation::ReleasePending;
    }
    let percent = target.target.allowed_cpu_time_percent;
    let activation = match (&target.backend, covered) {
        (CpuLimiterBackend::Job, true) => CpuLimiterActivation::AncestorJob(percent),
        (CpuLimiterBackend::Job, false) => CpuLimiterActivation::Job(percent),
        (CpuLimiterBackend::Thread(_), _) => CpuLimiterActivation::ThreadFallback(percent),
    };
    CpuLimiterTargetObservation::Active(activation)
}

impl Drop for CpuLimiterController {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

fn run_worker(
    state: Arc<Mutex<WorkerState>>,
    suspension: Arc<Mutex<SuspensionController>>,
    command_event: CommandEvent,
) {
    let timer = match HighResolutionTimer::new() {
        Ok(timer) => timer,
        Err(error) => {
            fail_worker(&state, &suspension, error);
            return;
        }
    };
    let mut timer_armed = false;
    loop {
        let next_deadline = {
            let mut worker_state = state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if worker_state.shutdown {
                return;
            }
            let now = Instant::now();
            let mut failed = Vec::new();
            let mut released = Vec::new();
            let mut fallback_freezes = Vec::new();
            let mut suspension = suspension
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (key, target) in &mut worker_state.targets {
                if now < target.schedule.next_deadline {
                    continue;
                }
                if target.retiring {
                    match release_worker_target(target, &mut suspension, false) {
                        Ok(true) => released.push(key.clone()),
                        Ok(false) | Err(_) => target.schedule.defer(now),
                    }
                    continue;
                }
                let frozen = target.schedule.advance(now);
                if frozen == target.applied_frozen {
                    continue;
                }
                let process_id = target.target.suspension_target.process.id;
                match (&mut target.backend, frozen) {
                    (CpuLimiterBackend::Job, _) => match suspension.set_cpu_limiter_phase(
                        &target.target.suspension_target,
                        frozen,
                        target.target.allow_cross_session_process_control,
                    ) {
                        Ok(()) => target.applied_frozen = frozen,
                        Err(error) => failed.push((key.clone(), error.into())),
                    },
                    (CpuLimiterBackend::Thread(target), true) => {
                        match target.freeze_known_threads() {
                            Ok(()) => fallback_freezes.push((key.clone(), process_id)),
                            Err(error) => failed.push((key.clone(), error)),
                        }
                    }
                    (CpuLimiterBackend::Thread(fallback), false) => match fallback.thaw() {
                        Ok(()) => target.applied_frozen = false,
                        Err(error) => failed.push((key.clone(), error)),
                    },
                }
            }
            if !fallback_freezes.is_empty() {
                let process_ids = fallback_freezes
                    .iter()
                    .map(|(_key, process_id)| *process_id)
                    .collect::<BTreeSet<_>>();
                match thread_suspension::thread_ids_by_process(&process_ids) {
                    Ok(inventory) => {
                        let empty_thread_ids = BTreeSet::new();
                        for (key, process_id) in fallback_freezes {
                            let Some(target) = worker_state.targets.get_mut(&key) else {
                                continue;
                            };
                            let CpuLimiterBackend::Thread(fallback) = &mut target.backend else {
                                continue;
                            };
                            let thread_ids =
                                inventory.get(&process_id).unwrap_or(&empty_thread_ids);
                            match fallback.adopt_new_threads(thread_ids) {
                                Ok(()) => target.applied_frozen = true,
                                Err(error) => failed.push((key, error)),
                            }
                        }
                    }
                    Err(error) => failed.extend(
                        fallback_freezes
                            .into_iter()
                            .map(|(key, _process_id)| (key, error.clone().into())),
                    ),
                }
            }
            for key in released {
                worker_state.targets.remove(&key);
            }
            for (key, cause) in failed {
                let Some((suspension_target, release_result)) =
                    worker_state.targets.get_mut(&key).map(|target| {
                        target.retiring = true;
                        let suspension_target = target.target.suspension_target.clone();
                        let result = release_worker_target(target, &mut suspension, true);
                        (suspension_target, result)
                    })
                else {
                    continue;
                };
                let error = match release_result {
                    Ok(true) => {
                        worker_state.targets.remove(&key);
                        cause
                    }
                    Ok(false) => {
                        if let Some(target) = worker_state.targets.get_mut(&key) {
                            target.schedule.defer(now);
                        }
                        cause
                    }
                    Err(rollback) => {
                        if let Some(target) = worker_state.targets.get_mut(&key) {
                            target.schedule.defer(now);
                        }
                        CpuLimiterTargetError::Rollback {
                            cause: Box::new(cause),
                            rollback: Box::new(rollback),
                        }
                    }
                };
                worker_state.failures.push(CpuLimiterFailure {
                    suspension_target,
                    error,
                });
            }
            worker_state
                .targets
                .values()
                .map(|target| target.schedule.next_deadline)
                .min()
        };

        if let Some(deadline) = next_deadline {
            if let Err(error) = timer.arm(deadline.saturating_duration_since(Instant::now())) {
                fail_worker(&state, &suspension, error);
                return;
            }
            timer_armed = true;
        } else if timer_armed {
            if let Err(error) = timer.cancel() {
                fail_worker(&state, &suspension, error);
                return;
            }
            timer_armed = false;
        }

        if let Err(error) = timer.wait(&command_event) {
            fail_worker(&state, &suspension, error);
            return;
        }
    }
}

fn run_worker_with_cleanup<F>(
    state: Arc<Mutex<WorkerState>>,
    suspension: Arc<Mutex<SuspensionController>>,
    worker: F,
) where
    F: FnOnce(),
{
    if catch_unwind(AssertUnwindSafe(worker)).is_err() {
        fail_worker(
            &state,
            &suspension,
            "CPU Limiter worker panicked.".to_owned(),
        );
    }
}

fn fail_worker(
    state: &Arc<Mutex<WorkerState>>,
    suspension: &Arc<Mutex<SuspensionController>>,
    message: String,
) {
    {
        let mut worker_state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut suspension_state = suspension
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let keys = worker_state.targets.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            let released = worker_state.targets.get_mut(&key).is_some_and(|target| {
                target.retiring = true;
                release_worker_target(target, &mut suspension_state, true) == Ok(true)
            });
            if released {
                worker_state.targets.remove(&key);
            }
        }
        worker_state.fatal_error = Some(message);
    }
    state.clear_poison();
    suspension.clear_poison();
}

impl DutySchedule {
    fn new(now: Instant, allowed_cpu_time_percent: u8) -> Option<Self> {
        let (awake, _frozen) = phase_lengths(allowed_cpu_time_percent)?;
        Some(Self {
            cycle_started: now,
            awake,
            frozen: false,
            next_deadline: now + awake,
        })
    }

    fn advance(&mut self, now: Instant) -> bool {
        if now < self.next_deadline {
            return self.frozen;
        }
        if self.frozen {
            self.cycle_started += CYCLE;
        }
        let mut elapsed = now.duration_since(self.cycle_started);
        if elapsed >= CYCLE {
            // Skip whole missed cycles while preserving the original phase boundaries.
            let offset_nanos = elapsed.as_nanos() % CYCLE.as_nanos();
            elapsed = Duration::from_nanos(offset_nanos as u64);
            self.cycle_started = now - elapsed;
        }
        self.frozen = elapsed >= self.awake;
        self.next_deadline = self.cycle_started + if self.frozen { CYCLE } else { self.awake };
        self.frozen
    }

    fn defer(&mut self, now: Instant) {
        self.next_deadline = now + CYCLE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{process::ProcessIdentity, suspension::SuspensionPlatform};

    #[derive(Clone, Copy)]
    struct CoveragePlatform;

    impl SuspensionPlatform for CoveragePlatform {
        type Handle = u32;
        type Intent = ();

        fn assign(
            &mut self,
            target: &SuspensionTarget,
            _allow_cross_session_process_control: bool,
        ) -> Result<(ProcessIdentity, Self::Handle), SuspensionError> {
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
            target: &SuspensionTarget,
            _allow_cross_session_process_control: bool,
        ) -> Result<bool, SuspensionError> {
            Ok(target.process.id == 2)
        }

        fn job_has_no_active_processes(&self, _handle: &Self::Handle) -> bool {
            false
        }

        fn begin_freeze(
            &mut self,
            _identity: &ProcessIdentity,
            _handle: &Self::Handle,
        ) -> Result<Self::Intent, SuspensionError> {
            Ok(())
        }

        fn set_frozen(
            &mut self,
            _handle: &Self::Handle,
            _frozen: bool,
        ) -> Result<(), SuspensionError> {
            Ok(())
        }

        fn commit_freeze(&mut self, _intent: Self::Intent) -> Result<(), SuspensionError> {
            Ok(())
        }

        fn forget(&mut self, _handle: &Self::Handle) -> Result<(), SuspensionError> {
            Ok(())
        }
    }

    fn target(process_id: u32, ancestor_process_ids: Vec<u32>) -> CpuLimiterTarget {
        CpuLimiterTarget {
            suspension_target: SuspensionTarget::automatic(
                process_id,
                format!("process-{process_id}.exe"),
                format!(r"C:\Apps\process-{process_id}.exe").into(),
                u64::from(process_id),
                Some(false),
            ),
            allowed_cpu_time_percent: 50,
            allow_cross_session_process_control: true,
            ancestor_process_ids,
        }
    }

    #[test]
    fn empty_refresh_prunes_orphaned_coverage_without_accessing_suspension() {
        let owner = target(1, Vec::new()).suspension_target.key();
        let child = target(2, vec![1]).suspension_target.key();
        let mut controller = CpuLimiterController::idle_without_worker(Arc::default());
        controller
            .state
            .lock()
            .unwrap()
            .covered_targets
            .insert(child, owner);
        assert!(catch_unwind(AssertUnwindSafe(|| {
            let _guard = controller.suspension.lock().unwrap();
            panic!("test suspension lock poison");
        }))
        .is_err());

        assert_eq!(controller.replace_targets(Vec::new()), Ok(()));
        assert!(!controller.targets_busy_or_unknown());
        {
            let mut state = controller.state.lock().unwrap();
            assert!(controller.targets_busy_or_unknown());
            assert!(state.covered_targets.is_empty());
            state.fatal_error = Some("worker failed".to_owned());
        }
        assert!(controller.targets_busy_or_unknown());
        assert_eq!(
            controller.replace_targets(Vec::new()),
            Err("worker failed".to_owned())
        );
    }

    #[test]
    fn allowed_cpu_time_maps_to_a_fixed_hundred_millisecond_cycle() {
        assert_eq!(
            phase_lengths(1),
            Some((Duration::from_millis(1), Duration::from_millis(99)))
        );
        assert_eq!(
            phase_lengths(50),
            Some((Duration::from_millis(50), Duration::from_millis(50)))
        );
        assert_eq!(
            phase_lengths(99),
            Some((Duration::from_millis(99), Duration::from_millis(1)))
        );
        assert_eq!(phase_lengths(0), None);
        assert_eq!(phase_lengths(100), None);
    }

    #[test]
    fn late_wakes_advance_from_the_original_cycle_boundary() {
        let start = Instant::now();
        let mut schedule = DutySchedule::new(start, 25).unwrap();

        assert_eq!(schedule.next_deadline, start + Duration::from_millis(25));
        assert!(schedule.advance(start + Duration::from_millis(26)));
        assert_eq!(schedule.next_deadline, start + Duration::from_millis(100));

        assert!(schedule.advance(start + Duration::from_millis(225)));
        assert_eq!(schedule.next_deadline, start + Duration::from_millis(300));
    }

    #[test]
    fn phase_jumps_match_stepwise_deadlines_at_boundaries() {
        let start = Instant::now();
        let tick = Duration::from_nanos(1);
        for percent in 1..=99 {
            let mut schedule = DutySchedule::new(start, percent).unwrap();
            let mut reference = DutySchedule::new(start, percent).unwrap();
            let awake = schedule.awake;
            for offset in [
                Duration::ZERO,
                awake - tick,
                awake,
                awake + tick,
                CYCLE - tick,
                CYCLE,
                CYCLE * 3 + awake - tick,
                CYCLE * 3 + awake,
                CYCLE * 3 + awake + tick,
                CYCLE * 4,
            ] {
                let now = start + offset;
                while now >= reference.next_deadline {
                    if reference.frozen {
                        reference.frozen = false;
                        reference.cycle_started += CYCLE;
                        reference.next_deadline = reference.cycle_started + reference.awake;
                    } else {
                        reference.frozen = true;
                        reference.next_deadline = reference.cycle_started + CYCLE;
                    }
                }
                assert_eq!(
                    (
                        schedule.advance(now),
                        schedule.cycle_started,
                        schedule.next_deadline
                    ),
                    (
                        reference.frozen,
                        reference.cycle_started,
                        reference.next_deadline
                    ),
                    "{percent}% CPU time at {offset:?}",
                );
            }
        }
    }

    #[test]
    fn an_eight_hour_gap_preserves_phase_and_deadline() {
        let start = Instant::now();
        let later_cycle = start + Duration::from_secs(8 * 60 * 60);
        let tick = Duration::from_nanos(1);
        for percent in 1..=99 {
            for initially_frozen in [false, true] {
                let mut schedule = DutySchedule::new(start, percent).unwrap();
                let awake = schedule.awake;
                if initially_frozen {
                    assert!(schedule.advance(start + awake));
                }

                let freeze_at = later_cycle + awake;
                assert!(!schedule.advance(freeze_at - tick));
                assert_eq!(schedule.next_deadline, freeze_at);
                assert!(schedule.advance(freeze_at));
                assert!(schedule.advance(freeze_at + tick));
                assert_eq!(schedule.next_deadline, later_cycle + CYCLE);
                assert!(!schedule.advance(later_cycle + CYCLE));
                assert_eq!(schedule.next_deadline, later_cycle + CYCLE + awake);
            }
        }
    }

    #[test]
    fn inherited_child_does_not_get_a_second_limiter_job() {
        let owner = target(1, Vec::new());
        let owner_key = owner.suspension_target.key();
        let child = target(2, vec![1]);
        let mut suspension = SuspensionController::new(CoveragePlatform);
        suspension
            .set_cpu_limiter_phase(&owner.suspension_target, false, true)
            .unwrap();
        let mut state = WorkerState::default();
        state.targets.insert(
            owner_key.clone(),
            WorkerTarget {
                target: owner,
                backend: CpuLimiterBackend::Job,
                schedule: DutySchedule::new(Instant::now(), 50).unwrap(),
                applied_frozen: false,
                retiring: false,
            },
        );

        assert_eq!(
            target_is_covered_by_ancestor(&state, &mut suspension, &child).unwrap(),
            Some(owner_key)
        );
    }

    #[test]
    fn worker_panic_releases_targets_and_marks_the_worker_failed() {
        let target = target(42, Vec::new());
        let key = target.suspension_target.key();
        let state = Arc::new(Mutex::new(WorkerState {
            targets: BTreeMap::from([(
                key,
                WorkerTarget {
                    target,
                    backend: CpuLimiterBackend::Job,
                    schedule: DutySchedule::new(Instant::now(), 50).unwrap(),
                    applied_frozen: false,
                    retiring: false,
                },
            )]),
            ..Default::default()
        }));
        let suspension = Arc::new(Mutex::new(SuspensionController::default()));
        let panic_state = Arc::clone(&state);
        let panic_suspension = Arc::clone(&suspension);

        run_worker_with_cleanup(Arc::clone(&state), Arc::clone(&suspension), move || {
            let _state = panic_state.lock().unwrap();
            let _suspension = panic_suspension.lock().unwrap();
            panic!("boom");
        });

        assert!(!state.is_poisoned());
        assert!(!suspension.is_poisoned());
        let state = state.lock().unwrap();
        assert!(state.targets.is_empty());
        assert_eq!(
            state.fatal_error.as_deref(),
            Some("CPU Limiter worker panicked.")
        );
    }

    #[test]
    fn covered_child_remains_managed_while_ancestor_release_is_pending() {
        let owner = target(1, Vec::new());
        let owner_key = owner.suspension_target.key();
        let child_key = target(2, vec![1]).suspension_target.key();
        let mut state = WorkerState {
            targets: BTreeMap::from([(
                owner_key.clone(),
                WorkerTarget {
                    target: owner,
                    backend: CpuLimiterBackend::Job,
                    schedule: DutySchedule::new(Instant::now(), 50).unwrap(),
                    applied_frozen: true,
                    retiring: true,
                },
            )]),
            covered_targets: BTreeMap::from([(child_key.clone(), owner_key.clone())]),
            ..Default::default()
        };

        assert_eq!(
            effective_managed_target_keys(&state),
            BTreeSet::from([owner_key.clone(), child_key.clone()])
        );
        assert_eq!(retained_covered_owner(&state, &child_key), Some(&owner_key));
        let pending_keys = worker_managed_targets(&state)
            .filter(|(_, target, covered)| {
                matches!(
                    observe_worker_target(target, *covered),
                    CpuLimiterTargetObservation::ReleasePending
                )
            })
            .map(|(key, _, _)| key.clone())
            .collect::<BTreeSet<_>>();
        assert!(state.prune_covered_targets(None).is_empty());
        assert_eq!(
            pending_keys,
            BTreeSet::from([owner_key.clone(), child_key.clone()])
        );
        assert_eq!(retained_covered_owner(&state, &child_key), Some(&owner_key));
        assert_eq!(
            state
                .prune_covered_targets(Some(&BTreeMap::new()))
                .as_slice(),
            std::slice::from_ref(&child_key)
        );
        assert!(retained_covered_owner(&state, &child_key).is_none());
        let controller = CpuLimiterController::idle_without_worker(Arc::default());
        *controller.state.lock().unwrap() = state;
        assert!(controller.targets_busy_or_unknown());
        controller.state.lock().unwrap().targets.clear();
        assert!(!controller.targets_busy_or_unknown());
    }

    #[test]
    fn only_incompatible_job_assignment_selects_thread_fallback() {
        assert!(should_use_thread_fallback(&SuspensionError::NotSupported));
        assert!(!should_use_thread_fallback(&SuspensionError::AccessDenied));
        assert!(!should_use_thread_fallback(&SuspensionError::ProcessExited));
        assert!(!should_use_thread_fallback(&SuspensionError::Unsupported));
        assert!(!should_use_thread_fallback(&SuspensionError::Failed(
            "job failure".to_owned()
        )));
    }

    #[test]
    fn retiring_target_is_released_instead_of_reactivated() {
        let requested = target(42, Vec::new());
        let mut current = WorkerTarget {
            target: requested.clone(),
            backend: CpuLimiterBackend::Job,
            schedule: DutySchedule::new(Instant::now(), 50).unwrap(),
            applied_frozen: false,
            retiring: false,
        };

        assert!(can_retain_target(&current, &requested));
        current.retiring = true;
        assert!(!can_retain_target(&current, &requested));
    }

    #[test]
    #[ignore = "suspends and restores only an owned disposable process; run in Windows integration QA"]
    fn named_job_mismatch_uses_thread_fallback_and_restores() -> Result<(), String> {
        use std::{
            os::windows::process::CommandExt,
            path::PathBuf,
            process::{Child, Command, Stdio},
        };

        use crate::{
            backend::crash_recovery::suspension_job_name,
            foreground::capture_process_action_target,
            platform::windows::{job, thread_suspension},
        };

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        struct DisposableProcess(Child);

        impl Drop for DisposableProcess {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let executable_path = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?
            .join(r"System32\PING.EXE");
        let child = Command::new(&executable_path)
            .args(["-n", "15", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|error| format!("Could not start the disposable process: {error}"))?;
        let child = DisposableProcess(child);
        let deadline = Instant::now() + Duration::from_secs(2);
        let action_target = loop {
            match capture_process_action_target(child.0.id(), &executable_path, true) {
                Ok(target) => break target,
                Err(_) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        let suspension_target = SuspensionTarget::automatic(
            action_target.id,
            action_target.name,
            action_target.executable_path,
            action_target.creation_time,
            action_target.is_service_account,
        );
        let limiter_target = CpuLimiterTarget {
            suspension_target: suspension_target.clone(),
            allowed_cpu_time_percent: 1,
            allow_cross_session_process_control: true,
            ancestor_process_ids: Vec::new(),
        };
        let (identity, process) = crate::control::process::open_process_for_thread_snapshot(
            &suspension_target.process,
            true,
        )
        .map_err(|error| error.to_string())?;
        // Keep the exact suspension job name occupied by an empty job for this test.
        let name = suspension_job_name(identity.id, identity.creation_time);
        let reserved_job = job::create_job(&name).map_err(|error| format!("{error:?}"))?;
        if reserved_job.already_existed
            || job::process_is_in_job(&process, Some(&reserved_job.handle)) != Some(false)
        {
            return Err("Could not reserve an empty suspension job for the test.".to_owned());
        }

        let baseline = thread_suspension::capture_threads(process.raw())
            .map_err(|error| format!("{error:?}"))?
            .into_iter()
            .map(|thread| ((thread.id, thread.creation_time), thread.suspend_count))
            .collect::<BTreeMap<_, _>>();
        if baseline.is_empty() {
            return Err("The disposable process exposed no threads.".to_owned());
        }

        let suspension = Arc::new(Mutex::new(SuspensionController::default()));
        assert_eq!(
            suspension
                .lock()
                .map_err(|_| "Suspension state is unavailable.".to_owned())?
                .set_cpu_limiter_phase(&suspension_target, false, true),
            Err(SuspensionError::NotSupported)
        );

        let mut controller = CpuLimiterController::new(Arc::clone(&suspension))?;
        controller.replace_targets(vec![limiter_target])?;
        assert!(matches!(
            controller.target_activation(&suspension_target.key())?,
            Some(CpuLimiterActivation::ThreadFallback(1))
        ));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed_frozen = false;
        while Instant::now() < deadline {
            let current = thread_suspension::capture_threads(process.raw())
                .map_err(|error| format!("{error:?}"))?
                .into_iter()
                .map(|thread| ((thread.id, thread.creation_time), thread.suspend_count))
                .collect::<BTreeMap<_, _>>();
            observed_frozen = baseline.iter().any(|(key, baseline_count)| {
                baseline_count
                    .checked_add(1)
                    .is_some_and(|expected| current.get(key) == Some(&expected))
            });
            if observed_frozen {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        if !observed_frozen {
            return Err("The 1% thread fallback never entered its frozen phase.".to_owned());
        }

        controller.replace_targets(Vec::new())?;
        assert!(controller.managed_target_keys()?.is_empty());
        let restored = thread_suspension::capture_threads(process.raw())
            .map_err(|error| format!("{error:?}"))?
            .into_iter()
            .map(|thread| ((thread.id, thread.creation_time), thread.suspend_count))
            .collect::<BTreeMap<_, _>>();
        for (key, baseline_count) in baseline {
            assert_eq!(restored.get(&key), Some(&baseline_count));
        }
        controller.shutdown()
    }
}
