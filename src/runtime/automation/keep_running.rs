use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    time::Instant,
};

use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    backend::tray,
    config::{KeepRunningRule, KeepRunningSettings, ProcessGuardSettings},
    control::process::ProcessTargetKey,
    features::watchdog::keep_running::{
        CleanupAcknowledgment, CleanupOutcome, CommitDisposition, DesktopBindingKey, FailureKind,
        KeepRunningManager, KeepRunningRuleSnapshot, KeepRunningSnapshot, KeepRunningState,
        LaunchTicket, Observation, PauseReason, PrepareDisposition, PreparedDisposition,
    },
    foreground::{same_executable_path, ProcessActionTarget},
};
use rust_i18n::t;

use super::{AutomationWorkerState, Settings};

#[derive(Default)]
pub(super) struct PendingResets {
    all: bool,
    paths: BTreeSet<String>,
}

impl PendingResets {
    pub(super) fn is_empty(&self) -> bool {
        !self.all && self.paths.is_empty()
    }

    pub(super) fn affects(&self, path: &str) -> bool {
        self.all || self.paths.contains(path)
    }
}

pub(super) fn record_settings_changes(state: &mut AutomationWorkerState, settings: &Settings) {
    let previous = &state.settings;
    let pending = &mut state.pending_keep_running_resets;
    pending.all |= previous.general.enabled != settings.general.enabled
        || previous.keep_running.enabled != settings.keep_running.enabled;
    if !pending.all {
        // Only a previously saved rule can own state that must be invalidated.
        pending.paths.extend(
            previous
                .keep_running
                .rules
                .iter()
                .filter(|rule| {
                    settings
                        .advanced
                        .process_guard
                        .changed_for_selector(&previous.advanced.process_guard, &rule.selector)
                        || !settings
                            .keep_running
                            .rules
                            .iter()
                            .any(|current| current.same_policy(rule))
                })
                .map(|rule| rule.launch_executable().to_owned()),
        );
    }
}

pub(super) struct Failure {
    message: String,
    kind: FailureKind,
}

pub(super) struct PrepareFailure<L> {
    error: Failure,
    cleanup: Option<L>,
}

// This seam exercises real ownership/routing with a held fake native operation in tests.
pub(super) trait Platform: Send + 'static {
    type Catalog: Default;
    type Context;
    type Identity: Clone + Eq + Send;
    type Member;
    type Launch: Send;
    fn context() -> Result<Self::Context, Failure>;
    fn binding(context: &Self::Context) -> String;
    fn identity(
        rule: &KeepRunningRule,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Identity, Failure>;
    fn action_identity(
        target: &ProcessActionTarget,
        context: &Self::Context,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Identity, Failure>;
    fn scan(
        rule: &KeepRunningRule,
        context: &Self::Context,
        exclude: Option<&ProcessTargetKey>,
        catalog: Option<&Self::Catalog>,
        guard: &ProcessGuardSettings,
    ) -> Result<Vec<Self::Member>, Failure>;
    fn scan_fresh(
        rule: &KeepRunningRule,
        context: &Self::Context,
        exclude: Option<&ProcessTargetKey>,
        guard: &ProcessGuardSettings,
    ) -> Result<Vec<Self::Member>, Failure> {
        Self::scan(rule, context, exclude, None, guard)
    }
    fn key(member: &Self::Member) -> ProcessTargetKey;
    fn exited(member: &Self::Member) -> Result<bool, Failure>;
    fn prepare(
        rule: &KeepRunningRule,
        binding: &str,
        identity: &Self::Identity,
        guard: &ProcessGuardSettings,
    ) -> Result<Self::Launch, PrepareFailure<Self::Launch>>;
    fn launch_key(launch: &Self::Launch) -> Option<ProcessTargetKey>;
    fn commit(launch: &mut Self::Launch) -> Result<(), Failure>;
    fn accepted(launch: &Self::Launch) -> bool;
    fn take_member(launch: &mut Self::Launch) -> Result<Option<Self::Member>, Failure>;
    fn dispose(launch: &mut Self::Launch) -> Result<(), Failure>;
}

enum Work<P: Platform> {
    Prepare(KeepRunningRule, String, P::Identity, ProcessGuardSettings),
    Commit(P::Launch),
    Dispose(P::Launch),
}
enum Completion<P: Platform> {
    Prepared(Result<P::Launch, PrepareFailure<P::Launch>>),
    Committed(P::Launch, Result<(), Failure>),
    Disposed(P::Launch, Result<(), Failure>),
}

struct Worker<P: Platform> {
    work: SyncSender<Work<P>>,
    completions: Receiver<Completion<P>>,
}

impl<P: Platform> Worker<P> {
    fn start() -> Result<Self, String> {
        let (work, incoming) = mpsc::sync_channel(1);
        let (outgoing, completions) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("Keep Running".into())
            .spawn(move || {
                while let Ok(work) = incoming.recv() {
                    let completion = match work {
                        Work::Prepare(rule, binding, identity, guard) => {
                            Completion::Prepared(P::prepare(&rule, &binding, &identity, &guard))
                        }
                        Work::Commit(mut launch) => {
                            let result = P::commit(&mut launch);
                            Completion::Committed(launch, result)
                        }
                        Work::Dispose(mut launch) => {
                            let result = P::dispose(&mut launch);
                            Completion::Disposed(launch, result)
                        }
                    };
                    // Receiver loss drops only this worker's provisional job; accepted roots survive.
                    if let Err(error) = outgoing.send(completion) {
                        let launch = match error.0 {
                            Completion::Prepared(Ok(launch))
                            | Completion::Committed(launch, _)
                            | Completion::Disposed(launch, _) => Some(launch),
                            Completion::Prepared(Err(failure)) => failure.cleanup,
                        };
                        if let Some(mut launch) = launch {
                            while !P::accepted(&launch) && P::dispose(&mut launch).is_err() {
                                std::thread::sleep(std::time::Duration::from_secs(1));
                            }
                        }
                        break;
                    }
                }
            })
            .map_err(|error| format!("Keep Running worker could not start: {error}"))?;
        Ok(Self { work, completions })
    }
}

#[derive(Clone, PartialEq, Eq)]
enum RuleError {
    Pending(String),
    Recorded(String),
    AliasConflict,
}

impl RuleError {
    fn message(&self) -> &str {
        match self {
            Self::Pending(message) | Self::Recorded(message) => message,
            Self::AliasConflict => {
                "Keep Running rules refer to the same executable; remove the duplicate rule."
            }
        }
    }
}

struct Owner<P: Platform> {
    id: Arc<()>,
    rule: Arc<KeepRunningRule>,
    active: bool,
    policy: KeepRunningManager,
    identity: Option<P::Identity>,
    replacement_identity: Option<P::Identity>,
    members: BTreeMap<ProcessTargetKey, P::Member>,
    last_error: Option<RuleError>,
    retry_error: Option<String>,
    published: Option<(KeepRunningState, Option<RuleError>)>,
}

impl<P: Platform> Owner<P> {
    fn launch_failed(
        &mut self,
        now: Instant,
        ticket: &LaunchTicket,
        failure: Failure,
        log: &mut ActionLog,
    ) {
        let was_starting = self.policy.state() == KeepRunningState::Starting;
        self.policy.failed(now, ticket, failure.kind);
        log.record(
            ActionLogFeature::KeepRunning,
            None,
            self.rule.launch_executable(),
            ActionLogResult::Failed,
            &failure.message,
        );
        if was_starting && matches!(self.policy.state(), KeepRunningState::Retrying { .. }) {
            self.retry_error = Some(failure.message);
        } else {
            self.last_error = Some(RuleError::Recorded(failure.message));
        }
    }
}

enum Phase<L> {
    Preparing,
    Ready(L),
    Committing,
    Cleaning,
    CleanupRetry(L),
    Accepted(L),
    Quarantined,
}
struct InFlight<L> {
    owner: Arc<()>,
    ticket: LaunchTicket,
    phase: Phase<L>,
}

pub(super) type KeepRunningCoordinator = Coordinator<Windows>;

fn lexical_path_bytes(path: &str) -> impl Iterator<Item = u8> + '_ {
    path.trim().bytes().map(|byte| match byte {
        b'/' => std::path::MAIN_SEPARATOR as u8,
        _ => byte.to_ascii_lowercase(),
    })
}

pub(super) struct Coordinator<P: Platform> {
    pub(super) process_guard: ProcessGuardSettings,
    owners: Vec<Owner<P>>,
    worker: Option<Worker<P>>,
    flight: Option<InFlight<P::Launch>>,
}

impl<P: Platform> Default for Coordinator<P> {
    fn default() -> Self {
        Self {
            process_guard: ProcessGuardSettings::default(),
            owners: Vec::new(),
            worker: None,
            flight: None,
        }
    }
}

impl<P: Platform> Coordinator<P> {
    pub(super) fn sync_settings(&mut self, settings: &KeepRunningSettings, general_enabled: bool) {
        let enabled = general_enabled && settings.enabled;
        let flight_owner = self.flight.as_ref().map(|flight| &flight.owner);
        if self.owners.len() == settings.rules.len()
            && self
                .owners
                .iter()
                .zip(&settings.rules)
                .all(|(owner, rule)| {
                    owner.active
                        && owner.rule.as_ref() == rule
                        && if enabled
                            && rule.enabled
                            && !self.process_guard.excludes(rule.launch_executable())
                        {
                            owner.policy.state() != KeepRunningState::Disabled
                        } else {
                            // Accepted launches can still publish a member after disable.
                            owner.policy.state() == KeepRunningState::Disabled
                                && owner.members.is_empty()
                                && flight_owner.is_none_or(|id| !Arc::ptr_eq(id, &owner.id))
                        }
                })
        {
            return;
        }

        for owner in &mut self.owners {
            owner.active = false;
        }
        for rule in &settings.rules {
            let index = self.owners.iter().position(|owner| {
                lexical_path_bytes(owner.rule.launch_executable())
                    .eq(lexical_path_bytes(rule.launch_executable()))
            });
            let owner = if let Some(index) = index {
                &mut self.owners[index]
            } else {
                self.owners.push(Owner {
                    id: Arc::new(()),
                    rule: Arc::new(rule.clone()),
                    active: true,
                    policy: KeepRunningManager::default(),
                    identity: None,
                    replacement_identity: None,
                    members: BTreeMap::new(),
                    last_error: None,
                    retry_error: None,
                    published: None,
                });
                let Some(owner) = self.owners.last_mut() else {
                    unreachable!("just inserted Keep Running owner")
                };
                owner
            };
            owner.active = true;
            if !owner.rule.same_policy(rule) {
                let only_enabled_changed = owner.rule.same_launch_command(rule);
                let owns_flight = flight_owner.is_some_and(|id| Arc::ptr_eq(id, &owner.id));
                owner.last_error = if only_enabled_changed && owns_flight {
                    // This diagnostic was already recorded when the previous snapshot published.
                    owner
                        .last_error
                        .as_ref()
                        .map(|error| error.message().to_owned())
                        .or_else(|| owner.retry_error.take())
                        .map(RuleError::Recorded)
                } else {
                    None
                };
                owner.policy.launch_settings_changed();
                owner.members.clear();
                owner.identity = None;
                owner.replacement_identity = None;
                owner.retry_error = None;
            }
            if owner.rule.as_ref() != rule {
                owner.rule = Arc::new(rule.clone());
            }
            if enabled && rule.enabled && !self.process_guard.excludes(rule.launch_executable()) {
                owner.policy.enable();
            } else {
                owner.policy.disable();
                owner.members.clear();
            }
        }
        for owner in &mut self.owners {
            if !owner.active {
                owner.policy.disable();
                owner.members.clear();
            }
        }
        self.owners.retain(|owner| {
            owner.active || flight_owner.is_some_and(|id| Arc::ptr_eq(id, &owner.id))
        });
    }

    pub(super) fn has_pending(&self) -> bool {
        self.flight.is_some()
    }

    pub(super) fn invalidate_settings(&mut self, resets: &PendingResets) {
        if resets.is_empty() {
            return;
        }
        let flight_owner = self.flight.as_ref().map(|flight| &flight.owner);
        for owner in &mut self.owners {
            if !resets.affects(owner.rule.launch_executable()) {
                continue;
            }
            owner.policy.launch_settings_changed();
            owner.members.clear();
            owner.identity = None;
            owner.replacement_identity = None;
            // Retain an owned diagnostic until sync_settings can check the exact edit.
            if !flight_owner.is_some_and(|id| Arc::ptr_eq(id, &owner.id)) {
                owner.retry_error = None;
            }
        }
    }

    pub(super) fn pause_targets(
        &mut self,
        targets: &[ProcessActionTarget],
        reason: PauseReason,
        guard: &ProcessGuardSettings,
    ) {
        let targets = targets.iter().filter(|target| {
            !guard.excludes(&target.name)
                && target
                    .executable_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_none_or(|name| !guard.excludes(name))
        });
        if targets.clone().next().is_none() {
            return;
        }
        let mut unmatched = Vec::new();
        for owner in &mut self.owners {
            if targets.clone().any(|target| {
                owner.members.contains_key(&ProcessTargetKey::new(
                    target.id,
                    target.creation_time,
                    &target.executable_path,
                )) || owner.rule.selector.matches_path(&target.executable_path)
            }) {
                owner.policy.pause(reason);
            } else if let Some(identity) = owner.identity.as_ref().filter(|_| {
                reason == PauseReason::IntentionalStop
                    && owner.active
                    && !matches!(
                        owner.policy.state(),
                        KeepRunningState::Disabled | KeepRunningState::Paused(_)
                    )
            }) {
                unmatched.push((identity, &mut owner.policy));
            }
        }
        if unmatched.is_empty() {
            return;
        }
        let Ok(context) = P::context() else {
            return;
        };
        for target in targets {
            let Ok(identity) = P::action_identity(target, &context, guard) else {
                continue;
            };
            unmatched.retain_mut(|(pinned, policy)| {
                if *pinned == &identity {
                    policy.pause(reason);
                    false
                } else {
                    true
                }
            });
            if unmatched.is_empty() {
                break;
            }
        }
    }

    pub(super) fn pause_all(&mut self, reason: PauseReason) {
        for owner in &mut self.owners {
            owner.policy.pause(reason);
        }
    }

    pub(super) fn resume(&mut self, path: &str) {
        let binding = P::context()
            .ok()
            .map(|context| DesktopBindingKey::new(P::binding(&context)));
        for owner in &mut self.owners {
            if owner.active
                && same_executable_path(
                    std::path::Path::new(path),
                    std::path::Path::new(owner.rule.launch_executable()),
                )
            {
                owner.last_error = None;
                owner.retry_error = None;
                owner.policy.resume(Instant::now(), binding.as_ref());
            }
        }
    }

    fn send(&mut self, work: Work<P>) -> Result<(), (String, Box<Work<P>>)> {
        if self.worker.is_none() {
            match Worker::start() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => return Err((error, Box::new(work))),
            }
        }
        let Some(worker) = self.worker.as_ref() else {
            unreachable!("worker initialized")
        };
        // Only the sole occupied slot may submit its next operation; never block RuntimeCore.
        worker.work.try_send(work).map_err(|error| {
            let work = match error {
                mpsc::TrySendError::Full(work) | mpsc::TrySendError::Disconnected(work) => work,
            };
            (
                "Keep Running worker ownership is unavailable; launches are paused.".into(),
                Box::new(work),
            )
        })
    }

    fn completion(&mut self, now: Instant, log: &mut ActionLog) {
        let Some(mut flight) = self.flight.take() else {
            return;
        };
        let Some(index) = self
            .owners
            .iter()
            .position(|owner| Arc::ptr_eq(&owner.id, &flight.owner))
        else {
            self.flight = Some(InFlight {
                phase: Phase::Quarantined,
                ..flight
            });
            return;
        };
        self.owners[index].policy.timeout(now, &flight.ticket);
        if self.owners[index].policy.disposal_required(&flight.ticket) {
            if let Phase::Ready(launch) = flight.phase {
                flight.phase = Phase::CleanupRetry(launch);
            }
        }
        let completion = self
            .worker
            .as_ref()
            .map(|worker| worker.completions.try_recv());
        let mut released = false;
        if let Some(Ok(completion)) = completion {
            let owner = &mut self.owners[index];
            match completion {
                Completion::Prepared(Ok(launch)) => {
                    flight.phase = match owner.policy.prepared(now, &flight.ticket) {
                        PreparedDisposition::Ready => Phase::Ready(launch),
                        PreparedDisposition::DisposeProvisional | PreparedDisposition::Ignore => {
                            Phase::CleanupRetry(launch)
                        }
                    };
                }
                Completion::Prepared(Err(failure)) => {
                    owner.launch_failed(now, &flight.ticket, failure.error, log);
                    if let Some(launch) = failure.cleanup {
                        flight.phase = Phase::CleanupRetry(launch);
                    } else {
                        released = owner
                            .policy
                            .cleanup_ack(&flight.ticket, CleanupOutcome::NoChildCreated)
                            == CleanupAcknowledgment::Released;
                    }
                }
                Completion::Committed(launch, result) => {
                    if P::accepted(&launch) {
                        if let Some(key) = P::launch_key(&launch) {
                            let process_id = key.id;
                            owner.policy.accepted(&flight.ticket, key);
                            let (result, reason) = match result {
                                Ok(()) => (
                                    ActionLogResult::Applied,
                                    rust_i18n::t!("keep_running.relaunched").to_string(),
                                ),
                                Err(error) => {
                                    owner.last_error =
                                        Some(RuleError::Recorded(error.message.clone()));
                                    (ActionLogResult::Failed, error.message)
                                }
                            };
                            log.record(
                                ActionLogFeature::KeepRunning,
                                Some(process_id),
                                owner.rule.launch_executable(),
                                result,
                                reason,
                            );
                            flight.phase = Phase::Accepted(launch);
                        } else {
                            owner.last_error = Some(RuleError::Pending(
                                "Accepted Keep Running process identity is unavailable.".into(),
                            ));
                            owner.policy.pause(PauseReason::CleanupUnconfirmed);
                            // Retain the accepted handle; it must never enter provisional disposal.
                            flight.phase = Phase::Accepted(launch);
                        }
                    } else {
                        let error = result.err().unwrap_or(Failure {
                            kind: FailureKind::Retryable,
                            message: "Keep Running launch was not accepted.".into(),
                        });
                        owner.launch_failed(now, &flight.ticket, error, log);
                        flight.phase = Phase::CleanupRetry(launch);
                    }
                }
                Completion::Disposed(launch, result) => match result {
                    Ok(()) => {
                        released = owner
                            .policy
                            .cleanup_ack(&flight.ticket, CleanupOutcome::Disposed)
                            == CleanupAcknowledgment::Released;
                    }
                    Err(error) => {
                        owner.last_error = Some(RuleError::Pending(error.message));
                        owner
                            .policy
                            .cleanup_ack(&flight.ticket, CleanupOutcome::Unknown);
                        flight.phase = Phase::CleanupRetry(launch);
                    }
                },
            }
        } else if matches!(completion, Some(Err(mpsc::TryRecvError::Disconnected))) {
            self.owners[index].last_error = Some(RuleError::Pending(
                "Keep Running worker disconnected; restart Winderust to recover.".into(),
            ));
            self.owners[index]
                .policy
                .pause(PauseReason::CleanupUnconfirmed);
            flight.phase = Phase::Quarantined;
        }
        if !released {
            flight.phase = match flight.phase {
                Phase::CleanupRetry(launch) => match self.send(Work::Dispose(launch)) {
                    Ok(()) => Phase::Cleaning,
                    Err((error, work)) => {
                        self.owners[index].last_error = Some(RuleError::Pending(error));
                        let Work::Dispose(launch) = *work else {
                            unreachable!("dispose submission returns its own command")
                        };
                        Phase::CleanupRetry(launch)
                    }
                },
                Phase::Accepted(mut launch) => match P::take_member(&mut launch) {
                    Ok(Some(member)) => {
                        self.owners[index].members.insert(P::key(&member), member);
                        released = true;
                        Phase::Quarantined
                    }
                    Ok(None) => {
                        self.owners[index].last_error = Some(RuleError::Pending(
                            "Keep Running accepted process handle is unavailable.".into(),
                        ));
                        Phase::Accepted(launch)
                    }
                    Err(error) => {
                        self.owners[index].last_error = Some(RuleError::Pending(error.message));
                        Phase::Accepted(launch)
                    }
                },
                other => other,
            };
            if !released {
                self.flight = Some(flight);
            }
        }
    }

    pub(super) fn update(
        &mut self,
        settings: &KeepRunningSettings,
        general_enabled: bool,
        watcher_active: bool,
        mut reserve: impl FnMut(
            &KeepRunningRule,
            &mut KeepRunningManager,
            &LaunchTicket,
            Instant,
            Observation<'_>,
        ) -> CommitDisposition,
        log: &mut ActionLog,
    ) -> KeepRunningSnapshot {
        self.tick(
            settings,
            general_enabled,
            watcher_active,
            &mut reserve,
            log,
            Instant::now,
        )
    }

    pub(super) fn notify_retry_exhaustion(
        &mut self,
        mut reserve: impl FnMut(&KeepRunningRule) -> bool,
        log: &mut ActionLog,
    ) {
        for owner in &mut self.owners {
            if !owner.policy.take_retry_exhaustion()
                || !owner.active
                || !owner.rule.enabled
                || !owner.rule.notify
                || !reserve(&owner.rule)
            {
                continue;
            }
            let path = owner.rule.launch_executable();
            let app = std::path::Path::new(path)
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or(path);
            let (result, reason) = match tray::show_notification(
                &t!("keep_running.notification_title"),
                &t!("keep_running.notification_body", app = app),
                false,
            ) {
                Ok(()) => (
                    ActionLogResult::Applied,
                    t!("keep_running.notification_accepted").to_string(),
                ),
                Err(error) => (
                    ActionLogResult::Failed,
                    t!(
                        "keep_running.notification_failed",
                        error = error.localized()
                    )
                    .to_string(),
                ),
            };
            log.record(ActionLogFeature::KeepRunning, None, path, result, reason);
        }
    }

    fn tick(
        &mut self,
        settings: &KeepRunningSettings,
        general_enabled: bool,
        watcher_active: bool,
        mut reserve: impl FnMut(
            &KeepRunningRule,
            &mut KeepRunningManager,
            &LaunchTicket,
            Instant,
            Observation<'_>,
        ) -> CommitDisposition,
        log: &mut ActionLog,
        clock: impl Fn() -> Instant,
    ) -> KeepRunningSnapshot {
        let now = clock();
        self.sync_settings(settings, general_enabled);
        self.completion(now, log);
        let enabled = general_enabled && settings.enabled;
        let context = if watcher_active {
            Some(P::context())
        } else {
            self.pause_all(PauseReason::UnsupportedContext);
            None
        };
        let mut known = matches!(&context, Some(Ok(_)));
        let mut evidence = BTreeMap::new();
        if let Some(Ok(context)) = context {
            let binding = DesktopBindingKey::new(P::binding(&context));
            let catalog = settings
                .rules
                .iter()
                .filter(|rule| rule.enabled)
                .nth(1)
                .map(|_| P::Catalog::default());
            for (index, owner) in self
                .owners
                .iter_mut()
                .enumerate()
                .filter(|(_, owner)| owner.active)
            {
                if owner.policy.state() == KeepRunningState::Disabled {
                    continue;
                }
                let mut exits_known = true;
                owner.members.retain(|key, member| match P::exited(member) {
                    Ok(true) => {
                        owner.policy.exited(now, key);
                        false
                    }
                    Ok(false) => true,
                    Err(error) => {
                        owner.last_error = Some(RuleError::Pending(error.message));
                        exits_known = false;
                        true
                    }
                });
                if self.flight.as_ref().is_some_and(|flight| {
                    Arc::ptr_eq(&flight.owner, &owner.id)
                        && !matches!(flight.phase, Phase::Ready(_))
                }) {
                    owner.policy.observe(now, Observation::Partial);
                    known = false;
                    continue;
                }
                match P::identity(&owner.rule, &self.process_guard) {
                    Ok(identity) if owner.identity.as_ref().is_none_or(|old| old == &identity) => {
                        owner.identity.get_or_insert(identity);
                        owner.replacement_identity = None;
                    }
                    Ok(identity) => {
                        // Use the current file for conflicts while keeping the launch identity pinned.
                        owner.replacement_identity = Some(identity);
                        owner.policy.pause(PauseReason::UnsupportedContext);
                        owner.last_error = Some(RuleError::Pending(
                            "The Keep Running executable changed; edit the rule before resuming."
                                .into(),
                        ));
                        exits_known = false;
                    }
                    Err(error) => {
                        if matches!(error.kind, FailureKind::UnsupportedContext) {
                            owner.policy.pause(PauseReason::UnsupportedContext);
                        }
                        owner.last_error = Some(RuleError::Pending(error.message));
                        exits_known = false;
                    }
                }
                let exclude = self
                    .flight
                    .as_ref()
                    .filter(|flight| Arc::ptr_eq(&flight.owner, &owner.id))
                    .and_then(|flight| match &flight.phase {
                        Phase::Ready(launch) => P::launch_key(launch),
                        _ => None,
                    });
                let scan = P::scan(
                    &owner.rule,
                    &context,
                    exclude.as_ref(),
                    catalog.as_ref(),
                    &self.process_guard,
                );
                let now = clock();
                match scan {
                    Ok(members) if exits_known => {
                        if !matches!(owner.policy.state(), KeepRunningState::Paused(_)) {
                            owner.last_error = None;
                        }
                        let keys: Vec<_> = members.iter().map(P::key).collect();
                        owner.policy.observe(
                            now,
                            Observation::Complete {
                                observed_at: now,
                                context: &binding,
                                members: &keys,
                            },
                        );
                        for member in members {
                            owner.members.entry(P::key(&member)).or_insert(member);
                        }
                        evidence.insert(index, keys);
                    }
                    Ok(_) => {
                        known = false;
                        owner.policy.observe(now, Observation::Partial);
                    }
                    Err(error) => {
                        known = false;
                        if matches!(error.kind, FailureKind::UnsupportedContext) {
                            owner.policy.pause(PauseReason::UnsupportedContext);
                        }
                        owner.last_error = Some(RuleError::Pending(error.message));
                        owner.policy.observe(now, Observation::Unavailable);
                    }
                }
            }
            drop(catalog);
            // File identities catch hard links and reparse aliases; no rule wins by list order.
            let mut conflicts = BTreeSet::new();
            for i in 0..self.owners.len() {
                for j in i + 1..self.owners.len() {
                    let overlapping_members = evidence
                        .get(&i)
                        .zip(evidence.get(&j))
                        .is_some_and(|(a, b)| a.iter().any(|key| b.contains(key)));
                    let left = &self.owners[i];
                    let right = &self.owners[j];
                    let left_identity = left
                        .replacement_identity
                        .as_ref()
                        .or(left.identity.as_ref());
                    let right_identity = right
                        .replacement_identity
                        .as_ref()
                        .or(right.identity.as_ref());
                    if left.active
                        && right.active
                        && left.rule.enabled
                        && right.rule.enabled
                        && ((left_identity.is_some() && left_identity == right_identity)
                            || overlapping_members)
                    {
                        for index in [i, j] {
                            let owner = &mut self.owners[index];
                            owner.policy.pause(PauseReason::UnsupportedContext);
                            if owner.replacement_identity.is_none() {
                                owner.last_error = Some(RuleError::AliasConflict);
                            }
                            conflicts.insert(index);
                        }
                    }
                }
            }
            for index in conflicts {
                evidence.remove(&index);
            }
            if let Some(mut flight) = self.flight.take() {
                if let Some(index) = self
                    .owners
                    .iter()
                    .position(|owner| Arc::ptr_eq(&owner.id, &flight.owner))
                {
                    if let Phase::Ready(launch) = flight.phase {
                        // Re-enumerate immediately before the shared intake reservation, never use the cycle cache.
                        let owner = &mut self.owners[index];
                        let exclude = P::launch_key(&launch);
                        let fresh = P::scan_fresh(
                            &owner.rule,
                            &context,
                            exclude.as_ref(),
                            &self.process_guard,
                        );
                        let now = clock();
                        let disposition = match fresh {
                            Ok(members) => {
                                let keys: Vec<_> = members.iter().map(P::key).collect();
                                let observation = Observation::Complete {
                                    observed_at: now,
                                    context: &binding,
                                    members: &keys,
                                };
                                let disposition = reserve(
                                    &owner.rule,
                                    &mut owner.policy,
                                    &flight.ticket,
                                    now,
                                    observation,
                                );
                                for member in members {
                                    owner.members.entry(P::key(&member)).or_insert(member);
                                }
                                disposition
                            }
                            Err(error) => {
                                known = false;
                                owner.last_error = Some(RuleError::Pending(error.message));
                                if matches!(error.kind, FailureKind::UnsupportedContext) {
                                    owner.policy.pause(PauseReason::UnsupportedContext);
                                }
                                owner.policy.timeout(now, &flight.ticket);
                                if owner.policy.disposal_required(&flight.ticket) {
                                    CommitDisposition::DisposeProvisional
                                } else {
                                    CommitDisposition::Deferred
                                }
                            }
                        };
                        flight.phase = match disposition {
                            CommitDisposition::Reserved => match self.send(Work::Commit(launch)) {
                                Ok(()) => Phase::Committing,
                                Err((error, work)) => {
                                    let Work::Commit(launch) = *work else {
                                        unreachable!("commit submission returns its own command")
                                    };
                                    self.owners[index].launch_failed(
                                        now,
                                        &flight.ticket,
                                        Failure {
                                            message: error,
                                            kind: FailureKind::Retryable,
                                        },
                                        log,
                                    );
                                    Phase::CleanupRetry(launch)
                                }
                            },
                            CommitDisposition::DisposeProvisional | CommitDisposition::Ignore => {
                                Phase::CleanupRetry(launch)
                            }
                            CommitDisposition::Deferred => Phase::Ready(launch),
                        };
                    }
                }
                self.flight = Some(flight);
            } else if enabled {
                for index in evidence.keys().copied() {
                    let now = clock();
                    if !matches!(self.owners[index].policy.state(), KeepRunningState::Retrying { next_attempt } if now >= next_attempt)
                    {
                        continue;
                    }
                    let members = match P::scan_fresh(
                        &self.owners[index].rule,
                        &context,
                        None,
                        &self.process_guard,
                    ) {
                        Ok(members) => members,
                        Err(error) => {
                            let owner = &mut self.owners[index];
                            if matches!(error.kind, FailureKind::UnsupportedContext) {
                                owner.policy.pause(PauseReason::UnsupportedContext);
                            }
                            owner.last_error = Some(RuleError::Pending(error.message));
                            owner.policy.observe(clock(), Observation::Unavailable);
                            known = false;
                            continue;
                        }
                    };
                    let keys: Vec<_> = members.iter().map(P::key).collect();
                    for member in members {
                        self.owners[index]
                            .members
                            .entry(P::key(&member))
                            .or_insert(member);
                    }
                    let now = clock();
                    if let PrepareDisposition::Prepare(ticket) =
                        self.owners[index].policy.try_prepare(
                            now,
                            Observation::Complete {
                                observed_at: now,
                                context: &binding,
                                members: &keys,
                            },
                        )
                    {
                        let rule = self.owners[index].rule.as_ref().clone();
                        let owner = self.owners[index].id.clone();
                        let Some(identity) = self.owners[index].identity.clone() else {
                            self.owners[index].policy.failed(
                                now,
                                &ticket,
                                FailureKind::UnsupportedContext,
                            );
                            self.owners[index]
                                .policy
                                .cleanup_ack(&ticket, CleanupOutcome::NoChildCreated);
                            continue;
                        };
                        let phase = match self.send(Work::Prepare(
                            rule,
                            P::binding(&context),
                            identity,
                            self.process_guard.clone(),
                        )) {
                            Ok(()) => Phase::Preparing,
                            Err((error, _)) => {
                                self.owners[index].launch_failed(
                                    now,
                                    &ticket,
                                    Failure {
                                        message: error,
                                        kind: FailureKind::Retryable,
                                    },
                                    log,
                                );
                                self.owners[index]
                                    .policy
                                    .cleanup_ack(&ticket, CleanupOutcome::NoChildCreated);
                                continue;
                            }
                        };
                        self.flight = Some(InFlight {
                            owner,
                            ticket,
                            phase,
                        });
                        break;
                    }
                }
            }
            // An incomplete scan cannot rule out overlapping live members.
            if known {
                for &index in evidence.keys() {
                    let error = &mut self.owners[index].last_error;
                    if matches!(error, Some(RuleError::AliasConflict)) {
                        *error = None;
                    }
                }
            }
        } else if let Some(Err(error)) = context {
            if enabled {
                self.pause_all(PauseReason::UnsupportedContext);
                for owner in self
                    .owners
                    .iter_mut()
                    .filter(|owner| owner.active && owner.rule.enabled)
                {
                    owner.last_error = Some(RuleError::Pending(error.message.clone()));
                }
            }
        }
        let now = clock();
        let mut snapshot = KeepRunningSnapshot {
            enabled,
            observation_known: known,
            ..Default::default()
        };
        let flight_owner = self.flight.as_ref().map(|flight| &flight.owner);
        for owner in self.owners.iter_mut().filter(|owner| {
            owner.active || flight_owner.is_some_and(|id| Arc::ptr_eq(id, &owner.id))
        }) {
            let state = owner.policy.state();
            if state == KeepRunningState::Disabled
                && !flight_owner.is_some_and(|id| Arc::ptr_eq(id, &owner.id))
            {
                owner.last_error = None;
            }
            if !matches!(state, KeepRunningState::Retrying { .. }) {
                owner.retry_error = None;
            }
            let published = (state, owner.last_error.clone());
            if owner.published.as_ref() != Some(&published) {
                if let Some(error) = owner
                    .last_error
                    .as_ref()
                    .filter(|error| !matches!(error, RuleError::Recorded(_)))
                {
                    log.record(
                        ActionLogFeature::KeepRunning,
                        None,
                        owner.rule.launch_executable(),
                        ActionLogResult::Failed,
                        error.message(),
                    );
                }
                owner.published = Some(published);
            }
            let last_error = owner
                .last_error
                .as_ref()
                .map(RuleError::message)
                .or(owner.retry_error.as_deref());
            if snapshot.last_error.is_none() {
                snapshot.last_error = last_error.map(str::to_owned);
            }
            if !owner.active {
                continue;
            }
            snapshot.rules.push(KeepRunningRuleSnapshot {
                rule: Arc::clone(&owner.rule),
                state,
                attempts: owner.policy.attempts(),
                next_retry_seconds: if let KeepRunningState::Retrying { next_attempt } = state {
                    Some(next_attempt.saturating_duration_since(now).as_secs())
                } else {
                    None
                },
                last_error: last_error.map(str::to_owned),
            });
        }
        snapshot
    }

    pub(super) fn shutdown(&mut self) {
        for owner in &mut self.owners {
            owner.policy.disable();
        }
        if let Some(flight) = self.flight.take() {
            if let Phase::Ready(launch) | Phase::CleanupRetry(launch) = flight.phase {
                let _ = self.send(Work::Dispose(launch));
            }
        }
        // Never join a potentially blocked Win32 call. Its owned job survives until worker cleanup/process exit.
        self.worker = None;
    }
}

impl<P: Platform> Drop for Coordinator<P> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(super) struct Windows;

mod native;

#[cfg(test)]
mod tests;
