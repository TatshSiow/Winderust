use std::{
    cell::{Cell, OnceCell, RefCell},
    sync::{Condvar, Mutex, OnceLock},
    time::Duration,
};

use super::*;

#[derive(Default)]
struct State {
    present: Vec<ProcessTargetKey>,
    held: bool,
    prepared: usize,
    committed: usize,
    disposed: usize,
    fail_cleanup: bool,
    incomplete_admission_scan: bool,
    scan_cost: u64,
    elapsed: u64,
    arrival_on_fresh_scan: Option<ProcessTargetKey>,
}
fn state() -> &'static (Mutex<State>, Condvar) {
    static STATE: OnceLock<(Mutex<State>, Condvar)> = OnceLock::new();
    STATE.get_or_init(|| (Mutex::new(State::default()), Condvar::new()))
}
fn edit(f: impl FnOnce(&mut State)) {
    let (lock, changed) = state();
    f(&mut lock.lock().unwrap());
    changed.notify_all();
}
fn wait_for(f: impl Fn(&State) -> bool) {
    let (lock, changed) = state();
    let guard = lock.lock().unwrap();
    let (guard, result) = changed
        .wait_timeout_while(guard, Duration::from_secs(5), |state| !f(state))
        .unwrap();
    assert!(!result.timed_out(), "fake worker did not finish");
    assert!(f(&guard));
}
fn key(id: u32, path: &str) -> ProcessTargetKey {
    crate::control::process::ProcessControlTarget::automatic(
        id,
        "app.exe".into(),
        path.into(),
        u64::from(id),
    )
    .key()
}
thread_local! {
    static IDENTITY_READS: Cell<&'static [(&'static str, Option<&'static str>)]> = const { Cell::new(&[]) };
    static CATALOG_CALLS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    static OBSERVED_MEMBERS: RefCell<Vec<(&'static str, ProcessTargetKey)>> = const { RefCell::new(Vec::new()) };
    static KEY_READS: Cell<usize> = const { Cell::new(0) };
    static ACTION_IDENTITIES: RefCell<Vec<(ProcessActionTarget, &'static str)>> = const { RefCell::new(Vec::new()) };
    static ACTION_READS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

struct Fake;
struct Launch {
    key: ProcessTargetKey,
    accepted: bool,
}
impl Platform for Fake {
    type Catalog = OnceCell<Vec<ProcessTargetKey>>;
    type Context = ();
    type Identity = String;
    type Member = ProcessTargetKey;
    type Launch = Launch;
    fn context() -> Result<(), Failure> {
        let (contexts, identities) = ACTION_READS.get();
        ACTION_READS.set((contexts + 1, identities));
        Ok(())
    }
    fn binding(_: &()) -> String {
        "desktop".into()
    }
    fn identity(rule: &KeepRunningRule, _: &ProcessGuardSettings) -> Result<String, Failure> {
        match IDENTITY_READS
            .get()
            .iter()
            .find(|(path, _)| *path == rule.launch_executable())
        {
            Some((_, Some(identity))) => Ok((*identity).to_owned()),
            Some((_, None)) => Err(Failure {
                message: "temporary identity read failure".into(),
                kind: FailureKind::Retryable,
            }),
            None => Ok(rule.launch_executable().to_owned()),
        }
    }
    fn action_identity(
        target: &ProcessActionTarget,
        _: &(),
        _: &ProcessGuardSettings,
    ) -> Result<String, Failure> {
        let (contexts, identities) = ACTION_READS.get();
        ACTION_READS.set((contexts, identities + 1));
        ACTION_IDENTITIES.with_borrow(|targets| {
            targets
                .iter()
                .find(|(verified, _)| verified == target)
                .map(|(_, identity)| (*identity).to_owned())
                .ok_or_else(|| Failure {
                    kind: FailureKind::UnsupportedContext,
                    message: "unverified action target".into(),
                })
        })
    }
    fn scan(
        rule: &KeepRunningRule,
        _: &(),
        exclude: Option<&ProcessTargetKey>,
        catalog: Option<&Self::Catalog>,
        _: &ProcessGuardSettings,
    ) -> Result<Vec<ProcessTargetKey>, Failure> {
        if let Some(member) = OBSERVED_MEMBERS.with_borrow(|rows| {
            rows.iter()
                .find(|(path, _)| *path == rule.launch_executable())
                .map(|(_, member)| member.clone())
        }) {
            return Ok(vec![member]);
        }
        let mut state = state().0.lock().unwrap();
        state.elapsed += state.scan_cost;
        let present = if let Some(catalog) = catalog {
            let (captures, scans) = CATALOG_CALLS.get();
            CATALOG_CALLS.set((captures + usize::from(catalog.get().is_none()), scans + 1));
            catalog.get_or_init(|| state.present.clone())
        } else {
            if let Some(member) = state.arrival_on_fresh_scan.take() {
                state.present.push(member);
            }
            &state.present
        };
        Ok(present
            .iter()
            .filter(|member| {
                Some(*member) != exclude && **member == key(member.id, rule.launch_executable())
            })
            .cloned()
            .collect())
    }
    fn scan_fresh(
        rule: &KeepRunningRule,
        context: &(),
        exclude: Option<&ProcessTargetKey>,
        guard: &ProcessGuardSettings,
    ) -> Result<Vec<ProcessTargetKey>, Failure> {
        if exclude.is_some() && state().0.lock().unwrap().incomplete_admission_scan {
            return Err(Failure {
                message: "incomplete admission scan".into(),
                kind: FailureKind::Retryable,
            });
        }
        Self::scan(rule, context, exclude, None, guard)
    }
    fn key(member: &ProcessTargetKey) -> ProcessTargetKey {
        KEY_READS.set(KEY_READS.get() + 1);
        member.clone()
    }
    fn exited(member: &ProcessTargetKey) -> Result<bool, Failure> {
        Ok(!state().0.lock().unwrap().present.contains(member))
    }
    fn prepare(
        rule: &KeepRunningRule,
        _: &str,
        _: &String,
        _: &ProcessGuardSettings,
    ) -> Result<Launch, PrepareFailure<Launch>> {
        let (lock, changed) = state();
        let mut state = lock.lock().unwrap();
        state.prepared += 1;
        changed.notify_all();
        while state.held {
            state = changed.wait(state).unwrap();
        }
        let key = key(100 + state.prepared as u32, rule.launch_executable());
        state.present.push(key.clone());
        Ok(Launch {
            key,
            accepted: false,
        })
    }
    fn launch_key(launch: &Launch) -> Option<ProcessTargetKey> {
        Some(launch.key.clone())
    }
    fn commit(launch: &mut Launch) -> Result<(), Failure> {
        launch.accepted = true;
        edit(|state| state.committed += 1);
        Ok(())
    }
    fn accepted(launch: &Launch) -> bool {
        launch.accepted
    }
    fn take_member(launch: &mut Launch) -> Result<Option<ProcessTargetKey>, Failure> {
        Ok(Some(launch.key.clone()))
    }
    fn dispose(launch: &mut Launch) -> Result<(), Failure> {
        assert!(!launch.accepted, "accepted child must survive");
        let mut result = Ok(());
        edit(|state| {
            if state.fail_cleanup {
                result = Err(Failure {
                    message: "cleanup unknown".into(),
                    kind: FailureKind::Retryable,
                });
            } else {
                state.present.retain(|key| key != &launch.key);
                state.disposed += 1;
            }
        });
        result
    }
}

fn tick(
    coordinator: &mut Coordinator<Fake>,
    settings: &KeepRunningSettings,
    now: Instant,
    clear: bool,
) -> KeepRunningSnapshot {
    coordinator.tick(
        settings,
        true,
        true,
        |_, manager, ticket, now, observation| {
            manager.try_reserve_commit(now, ticket, observation, clear)
        },
        &mut ActionLog::default(),
        || now + Duration::from_secs(state().0.lock().unwrap().elapsed),
    )
}
fn drain(
    coordinator: &mut Coordinator<Fake>,
    settings: &KeepRunningSettings,
    now: Instant,
    clear: bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while coordinator.has_pending() && Instant::now() < deadline {
        tick(coordinator, settings, now, clear);
        std::thread::yield_now();
    }
    assert!(
        !coordinator.has_pending(),
        "native ownership must be acknowledged"
    );
}

#[test]
fn saved_guard_disables_only_the_matching_launch_owner() {
    let path = r"C:\Apps\searchhost.exe";
    let settings = KeepRunningSettings {
        enabled: true,
        rules: vec![
            KeepRunningRule::new(path.into()),
            KeepRunningRule::new(r"C:\Apps\other.exe".into()),
        ],
    };
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    assert_eq!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Disabled
    );
    coordinator
        .process_guard
        .set_enabled("searchhost.exe", false);
    coordinator.sync_settings(&settings, true);
    assert_ne!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Disabled
    );
    coordinator.owners[1]
        .policy
        .pause(PauseReason::IntentionalStop);
    coordinator
        .process_guard
        .set_enabled("searchhost.exe", true);
    coordinator.sync_settings(&settings, true);
    assert_eq!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Disabled
    );
    assert_eq!(
        coordinator.owners[1].policy.state(),
        KeepRunningState::Paused(PauseReason::IntentionalStop)
    );
}

#[test]
fn terminal_launch_failure_is_logged_before_another_observation() {
    let path = r"C:\Apps\app.exe";
    let settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(path.into())],
    };
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let owner = &mut coordinator.owners[0];
    let context = DesktopBindingKey::new("desktop".into());
    let member = key(1, path);
    let start = Instant::now();
    owner.policy.observe(
        start,
        Observation::Complete {
            observed_at: start,
            context: &context,
            members: std::slice::from_ref(&member),
        },
    );
    owner.policy.exited(start, &member);
    let now = start + Duration::from_secs(1);
    let PrepareDisposition::Prepare(ticket) = owner.policy.try_prepare(
        now,
        Observation::Complete {
            observed_at: now,
            context: &context,
            members: &[],
        },
    ) else {
        panic!("expected a launch attempt");
    };

    let mut log = ActionLog::default();
    let message = "unsupported launch";
    owner.launch_failed(
        now,
        &ticket,
        Failure {
            message: message.into(),
            kind: FailureKind::UnsupportedContext,
        },
        &mut log,
    );
    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].reason, message);
    assert_eq!(entries[0].result, ActionLogResult::Failed);
    assert!(matches!(owner.last_error, Some(RuleError::Recorded(_))));
}

#[test]
fn bounded_worker_routes_late_results_and_never_disposes_accepted_children() {
    let mut settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(r"C:\Apps\app.exe".into())],
    };
    edit(|state| *state = State::default());
    let now = Instant::now();
    let mut coordinator = Coordinator::<Fake>::default();
    assert_eq!(
        tick(&mut coordinator, &settings, now, true).rules[0].state,
        KeepRunningState::WaitingForApp
    );
    assert_eq!(state().0.lock().unwrap().prepared, 0);

    // A retained positive exit, not initial absence, opens the first retry.
    edit(|state| {
        state
            .present
            .push(key(1, settings.rules[0].launch_executable()))
    });
    tick(&mut coordinator, &settings, now, true);
    edit(|state| {
        state.present.clear();
        state.held = true;
    });
    tick(&mut coordinator, &settings, now, true);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(1),
        true,
    );
    wait_for(|state| state.prepared == 1);
    assert!(coordinator.has_pending());

    // Timeouts retain the global slot even if another rule becomes eligible.
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(7),
        true,
    );
    assert_eq!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Paused(PauseReason::PreparationTimedOut)
    );
    settings
        .rules
        .push(KeepRunningRule::new(r"C:\Apps\second.exe".into()));
    edit(|state| {
        state
            .present
            .push(key(9, settings.rules[1].launch_executable()))
    });
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(7),
        true,
    );
    assert_eq!(
        coordinator.owners[1].policy.state(),
        KeepRunningState::Armed
    );
    edit(|state| state.present.retain(|key| key.id != 9));
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(8),
        true,
    );
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(20),
        true,
    );
    assert_eq!(state().0.lock().unwrap().prepared, 1);
    assert!(matches!(
        coordinator.owners[1].policy.state(),
        KeepRunningState::Retrying { .. }
    ));
    settings.rules[1].enabled = false;

    // Removal/re-addition cannot make the old ticket current or resume its late child.
    settings.rules.remove(0);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(20),
        true,
    );
    settings
        .rules
        .insert(0, KeepRunningRule::new(r"C:\Apps\app.exe".into()));
    edit(|state| state.held = false);
    drain(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(20),
        true,
    );
    assert_eq!(state().0.lock().unwrap().committed, 0);
    assert_eq!(state().0.lock().unwrap().disposed, 1);
    drop(coordinator);

    // A queued Stop wins before reservation; failed cleanup remains quarantined across disable.
    settings.rules.truncate(1);
    edit(|state| {
        *state = State {
            present: vec![key(2, settings.rules[0].launch_executable())],
            held: true,
            ..Default::default()
        }
    });
    let mut coordinator = Coordinator::<Fake>::default();
    tick(&mut coordinator, &settings, now, true);
    edit(|state| state.present.clear());
    tick(&mut coordinator, &settings, now, true);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(1),
        true,
    );
    wait_for(|state| state.prepared == 1);
    coordinator.pause_all(PauseReason::IntentionalStop);
    edit(|state| {
        state.fail_cleanup = true;
        state.held = false;
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while coordinator.owners[0].policy.state()
        != KeepRunningState::Paused(PauseReason::CleanupUnconfirmed)
        && Instant::now() < deadline
    {
        tick(
            &mut coordinator,
            &settings,
            now + Duration::from_secs(2),
            false,
        );
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Paused(PauseReason::CleanupUnconfirmed)
    );
    settings.rules[0].enabled = false;
    coordinator.invalidate_settings(&PendingResets {
        all: true,
        ..PendingResets::default()
    });
    coordinator.sync_settings(&settings, true);
    assert_eq!(
        coordinator.owners[0]
            .last_error
            .as_ref()
            .map(RuleError::message),
        Some("cleanup unknown")
    );
    assert!(coordinator.has_pending());
    settings.enabled = false;
    settings.rules[0].enabled = true;
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(3),
        false,
    );
    assert!(coordinator.has_pending());
    edit(|state| state.fail_cleanup = false);
    drain(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(3),
        false,
    );
    assert_eq!(state().0.lock().unwrap().committed, 0);
    drop(coordinator);

    // Fresh unknown observations block reservation. Later intents follow a committed launch.
    settings.enabled = true;
    edit(|state| {
        *state = State {
            present: vec![key(3, settings.rules[0].launch_executable())],
            held: true,
            ..Default::default()
        }
    });
    let mut coordinator = Coordinator::<Fake>::default();
    tick(&mut coordinator, &settings, now, true);
    edit(|state| state.present.clear());
    tick(&mut coordinator, &settings, now, true);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(1),
        true,
    );
    wait_for(|state| state.prepared == 1);
    edit(|state| {
        state.held = false;
        state.incomplete_admission_scan = true;
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let unavailable = loop {
        let snapshot = tick(
            &mut coordinator,
            &settings,
            now + Duration::from_secs(2),
            true,
        );
        if matches!(
            coordinator.flight.as_ref().map(|flight| &flight.phase),
            Some(Phase::Ready(_))
        ) {
            break snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "fake worker did not become ready"
        );
        std::thread::yield_now();
    };
    assert!(!unavailable.observation_known);
    assert_eq!(
        unavailable.last_error.as_deref(),
        Some("incomplete admission scan")
    );
    assert_eq!(state().0.lock().unwrap().committed, 0);
    edit(|state| state.incomplete_admission_scan = false);
    let recovered = tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        false,
    );
    assert!(recovered.observation_known);
    assert!(recovered.last_error.is_none());
    assert_eq!(state().0.lock().unwrap().committed, 0);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        true,
    );
    coordinator.pause_all(PauseReason::IntentionalStop);
    drain(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        true,
    );
    assert_eq!(state().0.lock().unwrap().committed, 1);
    assert_eq!(state().0.lock().unwrap().disposed, 0);
    coordinator.shutdown();
    assert_eq!(state().0.lock().unwrap().disposed, 0);
    drop(coordinator);

    // A slow final verification must use its completion time, not the cycle's old timestamp.
    edit(|state| {
        *state = State {
            present: vec![key(4, settings.rules[0].launch_executable())],
            held: true,
            ..Default::default()
        }
    });
    let mut coordinator = Coordinator::<Fake>::default();
    tick(&mut coordinator, &settings, now, true);
    edit(|state| state.present.clear());
    tick(&mut coordinator, &settings, now, true);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(1),
        true,
    );
    wait_for(|state| state.prepared == 1);
    edit(|state| state.held = false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(
        coordinator.flight.as_ref().map(|flight| &flight.phase),
        Some(Phase::Ready(_))
    ) && Instant::now() < deadline
    {
        tick(
            &mut coordinator,
            &settings,
            now + Duration::from_secs(2),
            false,
        );
        std::thread::yield_now();
    }
    edit(|state| state.scan_cost = 3);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        true,
    );
    edit(|state| state.scan_cost = 0);
    drain(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        true,
    );
    assert_eq!(state().0.lock().unwrap().committed, 0);
    assert_eq!(state().0.lock().unwrap().disposed, 1);
    drop(coordinator);

    // Ordinary rules share a catalog. A member appearing before reservation prevents a duplicate launch.
    settings
        .rules
        .push(KeepRunningRule::new(r"C:\Apps\second.exe".into()));
    let path = settings.rules[0].launch_executable();
    edit(|state| {
        *state = State {
            present: vec![key(5, path)],
            held: true,
            ..State::default()
        }
    });
    let mut coordinator = Coordinator::<Fake>::default();
    CATALOG_CALLS.set((0, 0));
    tick(&mut coordinator, &settings, now, true);
    assert_eq!(CATALOG_CALLS.get(), (1, 2));
    edit(|state| state.present.clear());
    tick(&mut coordinator, &settings, now, true);
    tick(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(1),
        true,
    );
    wait_for(|state| state.prepared == 1);
    let external = key(6, path);
    edit(|state| {
        state.held = false;
        state.arrival_on_fresh_scan = Some(external.clone());
    });
    drain(
        &mut coordinator,
        &settings,
        now + Duration::from_secs(2),
        true,
    );
    let state = state().0.lock().unwrap();
    assert_eq!((state.prepared, state.committed, state.disposed), (1, 0, 1));
    assert_eq!(state.present, [external]);
}

#[test]
fn disabled_rule_sync_releases_a_late_accepted_member() {
    let path = r"C:\Apps\app.exe";
    let mut settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(path.into())],
    };
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let owner_id = Arc::clone(&coordinator.owners[0].id);

    settings.rules[0].enabled = false;
    coordinator.sync_settings(&settings, true);
    let owner = &mut coordinator.owners[0];
    assert_eq!(owner.policy.state(), KeepRunningState::Disabled);
    // A native launch accepted before disable can deliver its member afterward.
    let member = key(1, path);
    owner.members.insert(member.clone(), member);

    coordinator.sync_settings(&settings, true);
    assert!(coordinator.owners[0].members.is_empty());
    settings.rules[0].enabled = true;
    coordinator.sync_settings(&settings, true);
    let owner = &coordinator.owners[0];
    assert!(Arc::ptr_eq(&owner_id, &owner.id));
    assert_eq!(owner.policy.state(), KeepRunningState::WaitingForApp);
}

#[test]
fn path_resets_preserve_the_other_rules_pending_retry() {
    let settings = KeepRunningSettings {
        enabled: true,
        rules: [r"C:\Apps\first.exe", r"C:\Apps\second.exe"]
            .map(|path| KeepRunningRule::new(path.into()))
            .into(),
    };
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let now = Instant::now();
    let context = DesktopBindingKey::new("desktop".into());
    for (index, owner) in coordinator.owners.iter_mut().enumerate() {
        let member = key(index as u32 + 1, owner.rule.launch_executable());
        owner.policy.observe(
            now,
            Observation::Complete {
                observed_at: now,
                context: &context,
                members: std::slice::from_ref(&member),
            },
        );
        owner.policy.exited(now, &member);
    }
    let second = coordinator.owners[1].policy.state();
    assert!(matches!(second, KeepRunningState::Retrying { .. }));
    coordinator.invalidate_settings(&PendingResets {
        paths: [settings.rules[0].launch_executable().to_owned()].into(),
        ..PendingResets::default()
    });
    coordinator.sync_settings(&settings, true);
    assert_eq!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::WaitingForApp
    );
    assert_eq!(coordinator.owners[1].policy.state(), second);
}

#[test]
fn notify_only_edit_preserves_retry_and_reserves_exhaustion_once() {
    fn check_payload(title: &str, body: &str, critical: bool) {
        assert_eq!(title, t!("keep_running.notification_title").as_ref());
        assert_eq!(
            body,
            t!("keep_running.notification_body", app = "app.exe").as_ref()
        );
        assert!(!critical);
    }

    check_retry_notification(|_, _, _| panic!("notification was not authorized"), None);
    check_retry_notification(
        |title, body, critical| {
            check_payload(title, body, critical);
            Ok(())
        },
        Some((
            ActionLogResult::Applied,
            t!("keep_running.notification_accepted").into_owned(),
        )),
    );
    check_retry_notification(
        |title, body, critical| {
            check_payload(title, body, critical);
            Err("fixture rejection".into())
        },
        Some((
            ActionLogResult::Failed,
            t!(
                "keep_running.notification_failed",
                error = "fixture rejection"
            )
            .into_owned(),
        )),
    );
}

fn check_retry_notification(
    notify: super::super::Notify,
    expected: Option<(ActionLogResult, String)>,
) {
    let path = r"C:\Apps\app.exe";
    let mut settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(path.into())],
    };
    assert!(!settings.notifications_required());
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let start = Instant::now();
    let context = DesktopBindingKey::new("desktop".into());
    let member = key(1, path);
    coordinator.owners[0].policy.observe(
        start,
        Observation::Complete {
            observed_at: start,
            context: &context,
            members: std::slice::from_ref(&member),
        },
    );
    coordinator.owners[0].policy.exited(start, &member);

    let mut log = ActionLog::default();
    for seconds in [1, 6, 36] {
        let now = start + Duration::from_secs(seconds);
        let owner = &mut coordinator.owners[0];
        let PrepareDisposition::Prepare(ticket) = owner.policy.try_prepare(
            now,
            Observation::Complete {
                observed_at: now,
                context: &context,
                members: &[],
            },
        ) else {
            panic!("expected a launch attempt");
        };
        owner.policy.failed(now, &ticket, FailureKind::Retryable);
        owner
            .policy
            .cleanup_ack(&ticket, CleanupOutcome::NoChildCreated);
        if seconds == 1 {
            let retry = owner.policy.state();
            settings.rules[0].notify = true;
            assert!(settings.notifications_required());
            coordinator.sync_settings(&settings, true);
            assert!(coordinator.owners[0].rule.notify);
            assert_eq!(coordinator.owners[0].policy.state(), retry);
            assert_eq!(coordinator.owners[0].policy.attempts(), 1);
        }
        if seconds < 36 {
            coordinator.notify_retry_exhaustion(
                |_, _, _| panic!("ordinary retries cannot send notifications"),
                |_| panic!("ordinary retries cannot request notifications"),
                &mut log,
            );
        }
    }
    let mut reservations = 0;
    for _ in 0..2 {
        coordinator.notify_retry_exhaustion(
            notify,
            |rule| {
                assert_eq!(rule, &settings.rules[0]);
                reservations += 1;
                expected.is_some()
            },
            &mut log,
        );
    }
    assert_eq!(reservations, 1);
    let entries = log.entries();
    if let Some((result, reason)) = expected {
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].feature, ActionLogFeature::KeepRunning);
        assert_eq!(entries[0].process_name, path);
        assert_eq!(entries[0].result, result);
        assert_eq!(entries[0].reason, reason);
    } else {
        assert!(entries.is_empty());
    }
}

#[test]
fn resource_thresholds_actions_pause_armed_keep_running_until_resume() {
    let path = r"C:\Apps\app.exe";
    let settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(path.into())],
    };
    let target = ProcessActionTarget {
        id: 20,
        name: "app.exe".into(),
        executable_path: path.into(),
        creation_time: 20,
        session_id: Some(1),
        is_service_account: Some(false),
    };
    let original = key(target.id, path);
    let replacement = key(21, path);
    let context = DesktopBindingKey::new("desktop".into());
    let start = Instant::now();
    let observation = |observed_at, members| Observation::Complete {
        observed_at,
        context: &context,
        members,
    };

    // Terminate leaves no process. Restart leaves one verified replacement.
    for remaining in [&[][..], std::slice::from_ref(&replacement)] {
        let mut coordinator = Coordinator::<Fake>::default();
        coordinator.sync_settings(&settings, true);
        let policy = &mut coordinator.owners[0].policy;
        policy.observe(start, observation(start, std::slice::from_ref(&original)));
        assert_eq!(policy.state(), KeepRunningState::Armed);

        coordinator.pause_targets(
            std::slice::from_ref(&target),
            PauseReason::ResourceThresholds,
            &Default::default(),
        );
        let policy = &mut coordinator.owners[0].policy;
        policy.exited(start, &original);
        let now = start + Duration::from_secs(60);
        assert!(matches!(
            policy.try_prepare(now, observation(now, remaining)),
            PrepareDisposition::Wait
        ));
        assert_eq!(
            policy.state(),
            KeepRunningState::Paused(PauseReason::ResourceThresholds)
        );

        coordinator.resume(path);
        let state = coordinator.owners[0].policy.state();
        if remaining.is_empty() {
            assert!(matches!(state, KeepRunningState::Retrying { .. }));
        } else {
            assert_eq!(state, KeepRunningState::Armed);
        }
    }
}

#[test]
fn stop_pauses_a_pinned_alias_only_from_verified_action_identity() {
    let original = r"C:\Apps\original.exe";
    let settings = KeepRunningSettings {
        enabled: true,
        rules: vec![KeepRunningRule::new(original.into())],
    };
    let target = |id, name: &str, path: &str| ProcessActionTarget {
        id,
        name: name.into(),
        executable_path: path.into(),
        creation_time: u64::from(id),
        session_id: Some(1),
        is_service_account: Some(false),
    };
    let literal = target(20, "original.exe", original);
    let alias = target(21, "alias.exe", r"C:\Links\alias.exe");
    let unrelated = target(22, "alias.exe", r"C:\Other\alias.exe");
    let stale = ProcessActionTarget {
        creation_time: alias.creation_time - 1,
        ..alias.clone()
    };
    let foreign = ProcessActionTarget {
        session_id: Some(2),
        ..alias.clone()
    };
    ACTION_IDENTITIES.set(vec![
        (alias.clone(), "shared-file-id"),
        (unrelated.clone(), "different-file-id"),
    ]);
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let owner = &mut coordinator.owners[0];
    owner.identity = Some("shared-file-id".to_owned());
    let now = Instant::now();
    let member = key(1, original);
    owner.policy.observe(
        now,
        Observation::Complete {
            observed_at: now,
            context: &DesktopBindingKey::new("desktop".into()),
            members: std::slice::from_ref(&member),
        },
    );
    owner.policy.exited(now, &member);

    let reason = PauseReason::IntentionalStop;
    let paused = KeepRunningState::Paused(reason);
    ACTION_READS.set((0, 0));
    coordinator.pause_targets(
        std::slice::from_ref(&alias),
        PauseReason::ResourceThresholds,
        &Default::default(),
    );
    assert_eq!(ACTION_READS.get(), (0, 0));
    assert!(matches!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Retrying { .. }
    ));
    coordinator.pause_targets(
        &[stale, foreign, unrelated.clone()],
        reason,
        &Default::default(),
    );
    assert_eq!(ACTION_READS.get(), (1, 3));
    assert!(matches!(
        coordinator.owners[0].policy.state(),
        KeepRunningState::Retrying { .. }
    ));

    ACTION_READS.set((0, 0));
    coordinator.pause_targets(&[alias.clone(), unrelated], reason, &Default::default());
    assert_eq!(coordinator.owners[0].policy.state(), paused);
    assert_eq!(ACTION_READS.get(), (1, 1));

    coordinator.resume(original);
    ACTION_READS.set((0, 0));
    coordinator.pause_targets(&[alias.clone(), literal], reason, &Default::default());
    assert_eq!(coordinator.owners[0].policy.state(), paused);
    assert_eq!(ACTION_READS.get(), (0, 0));

    coordinator.resume(original);
    let alias_key = key(alias.id, alias.executable_path.to_str().unwrap());
    coordinator.owners[0]
        .members
        .insert(alias_key.clone(), alias_key);
    ACTION_READS.set((0, 0));
    coordinator.pause_targets(&[alias], reason, &Default::default());
    assert_eq!(coordinator.owners[0].policy.state(), paused);
    assert_eq!(ACTION_READS.get(), (0, 0));
}

#[test]
fn overlapping_file_and_member_conflicts_pause_every_owner_in_either_order() {
    const FIRST: &str = r"C:\Watch\first.exe";
    const ALIAS: &str = r"C:\Watch\alias.exe";
    const OVERLAP: &str = r"C:\Watch\overlap.exe";
    const UNRELATED: &str = r"C:\Watch\unrelated.exe";
    let member = key(21, ALIAS);
    let reused_pid = crate::control::process::ProcessControlTarget::automatic(
        21,
        "alias.exe".into(),
        ALIAS.into(),
        99,
    )
    .key();
    IDENTITY_READS.set(&[(FIRST, Some("same-file")), (ALIAS, Some("same-file"))]);
    OBSERVED_MEMBERS.replace(vec![
        (FIRST, key(20, FIRST)),
        (ALIAS, member.clone()),
        (OVERLAP, member),
        (UNRELATED, reused_pid),
    ]);

    for paths in [
        [FIRST, ALIAS, OVERLAP, UNRELATED],
        [UNRELATED, OVERLAP, ALIAS, FIRST],
    ] {
        let settings = KeepRunningSettings {
            enabled: true,
            rules: paths.map(|path| KeepRunningRule::new(path.into())).into(),
        };
        let mut coordinator = Coordinator::<Fake>::default();
        let now = Instant::now();
        KEY_READS.set(0);
        let snapshot = coordinator.tick(
            &settings,
            true,
            true,
            |_, _, _, _, _| panic!("observing live members cannot authorize a launch"),
            &mut ActionLog::default(),
            || now,
        );
        assert!(snapshot.observation_known);
        assert_eq!(snapshot.rules.len(), paths.len());
        assert_eq!(KEY_READS.get(), paths.len());
        assert!(!coordinator.has_pending());
        for entry in &snapshot.rules {
            if entry.rule.launch_executable() == UNRELATED {
                assert_eq!(entry.state, KeepRunningState::Armed);
                assert!(entry.last_error.is_none());
            } else {
                assert_eq!(
                    entry.state,
                    KeepRunningState::Paused(PauseReason::UnsupportedContext)
                );
                assert_eq!(
                    entry.last_error.as_deref(),
                    Some(RuleError::AliasConflict.message())
                );
            }
        }
    }
    IDENTITY_READS.set(&[]);
    OBSERVED_MEMBERS.take();
}

#[test]
fn verified_alias_diagnostic_requires_a_complete_conflict_free_scan_to_clear() {
    const ORIGINAL: &str = r"C:\Keep Running Test\original.exe";
    const ALIAS: &str = r"C:\Keep Running Test\alias.exe";
    const CONFLICT: &str =
        "Keep Running rules refer to the same executable; remove the duplicate rule.";
    let mut settings = KeepRunningSettings {
        enabled: true,
        rules: [ORIGINAL, ALIAS]
            .map(|path| KeepRunningRule::new(path.into()))
            .into(),
    };
    let mut coordinator = Coordinator::<Fake>::default();
    coordinator.sync_settings(&settings, true);
    let now = Instant::now();
    let context = DesktopBindingKey::new("desktop".into());
    let member = key(31, ALIAS);
    coordinator.owners[1].policy.observe(
        now,
        Observation::Complete {
            observed_at: now,
            context: &context,
            members: std::slice::from_ref(&member),
        },
    );
    coordinator.owners[1].policy.exited(now, &member);
    let mut log = ActionLog::default();
    let observe = |coordinator: &mut Coordinator<Fake>,
                   settings: &KeepRunningSettings,
                   watcher_active,
                   log: &mut ActionLog| {
        coordinator.tick(
            settings,
            true,
            watcher_active,
            |_, _, _, _, _| CommitDisposition::Deferred,
            log,
            || now,
        )
    };
    IDENTITY_READS.set(&[(ORIGINAL, Some("original")), (ALIAS, Some("replacement"))]);
    observe(&mut coordinator, &settings, true, &mut log);
    IDENTITY_READS.set(&[
        (ORIGINAL, Some("replacement")),
        (ALIAS, Some("replacement")),
    ]);
    let paused = KeepRunningState::Paused(PauseReason::UnsupportedContext);
    assert!(observe(&mut coordinator, &settings, true, &mut log)
        .rules
        .iter()
        .all(|row| row.state == paused));
    IDENTITY_READS.set(&[(ORIGINAL, None), (ALIAS, Some("replacement"))]);
    coordinator.resume(ALIAS);
    assert!(matches!(
        coordinator.owners[1].policy.state(),
        KeepRunningState::Retrying { .. }
    ));
    let status = observe(&mut coordinator, &settings, true, &mut log);
    assert_eq!(status.rules[1].state, paused);
    assert_eq!(status.rules[1].last_error.as_deref(), Some(CONFLICT));
    assert_eq!(coordinator.owners[0].identity.as_deref(), Some("original"));

    settings.rules.remove(0);
    let unknown = observe(&mut coordinator, &settings, false, &mut log);
    assert!(!unknown.observation_known);
    assert_eq!(unknown.rules[0].last_error.as_deref(), Some(CONFLICT));

    let resolved = observe(&mut coordinator, &settings, true, &mut log);
    IDENTITY_READS.set(&[]);
    assert!(resolved.observation_known);
    assert_eq!(resolved.rules[0].state, paused);
    assert!(resolved.rules[0].last_error.is_none());
    assert!(resolved.last_error.is_none());
    assert!(!coordinator.has_pending());
    assert_eq!(
        log.entries()
            .iter()
            .filter(|entry| entry.reason == CONFLICT)
            .count(),
        1
    );
}
