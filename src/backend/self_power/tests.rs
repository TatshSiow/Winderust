use super::*;
use crate::platform::windows::priority_efficiency::{
    POWER_IGNORE_TIMER_RESOLUTION, PRIORITY_ABOVE_NORMAL, PRIORITY_NORMAL,
};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};

impl SelfPowerRequest {
    pub(crate) fn without_worker() -> Self {
        Self {
            mailbox: Arc::new(SelfPowerMailbox {
                wake: Mutex::new(SelfPowerWakeState {
                    policy: SelfPowerPolicy::default(),
                    stopped: false,
                }),
                changed: Condvar::new(),
            }),
        }
    }

    pub(crate) fn hidden_for_test(&self) -> bool {
        lock_unpoisoned(&self.mailbox.wake).policy.hidden
    }
}

#[cfg(not(miri))]
pub(crate) struct TrayPolicyProbe {
    request: SelfPowerRequest,
    platform: SharedPlatform,
    reports: Receiver<Result<(), String>>,
}

#[cfg(not(miri))]
impl TrayPolicyProbe {
    pub(crate) fn wait_for_update(&self) -> bool {
        matches!(
            self.reports.recv_timeout(Duration::from_secs(5)),
            Ok(Ok(()))
        )
    }

    pub(crate) fn policy_and_writes(&self) -> (bool, usize, usize) {
        let preserve = lock_unpoisoned(&self.request.mailbox.wake)
            .policy
            .preserve_priority_in_tray;
        let state = lock_unpoisoned(&self.platform.platform);
        (preserve, state.power_writes, state.priority_writes)
    }
}

#[cfg(not(miri))]
impl SelfPowerRetryWatcher {
    pub(crate) fn for_settings_test() -> (Self, TrayPolicyProbe) {
        let platform = SharedPlatform::new();
        let (watcher, reports) = retry_watcher(
            platform.clone(),
            Duration::from_secs(5),
            Duration::from_secs(2),
        );
        let probe = TrayPolicyProbe {
            request: watcher.request(),
            platform,
            reports,
        };
        (watcher, probe)
    }
}

struct StalledQuery {
    entered: Sender<()>,
    release: Receiver<()>,
}

#[derive(Clone)]
struct SharedPlatform {
    platform: Arc<Mutex<FakePlatform>>,
    block_query: Arc<Mutex<Option<StalledQuery>>>,
}

impl SharedPlatform {
    fn new() -> Self {
        Self {
            platform: Arc::new(Mutex::new(FakePlatform::new())),
            block_query: Arc::new(Mutex::new(None)),
        }
    }

    fn stall_query(&self) -> (Receiver<()>, Sender<()>) {
        let (entered, waiting) = channel();
        let (resume, release) = channel();
        *lock_unpoisoned(&self.block_query) = Some(StalledQuery { entered, release });
        (waiting, resume)
    }
}

impl SelfPowerPlatform for SharedPlatform {
    fn query(&mut self) -> Result<SelfPowerState, String> {
        let gate = lock_unpoisoned(&self.block_query).take();
        if let Some(gate) = gate {
            gate.entered.send(()).unwrap();
            gate.release.recv().unwrap();
        }
        lock_unpoisoned(&self.platform).query()
    }

    fn set_power_throttling(&mut self, state: PowerThrottlingState) -> Result<(), String> {
        lock_unpoisoned(&self.platform).set_power_throttling(state)
    }

    fn set_priority_class(&mut self, priority_class: u32) -> Result<(), String> {
        lock_unpoisoned(&self.platform).set_priority_class(priority_class)
    }
}

fn retry_watcher(
    platform: SharedPlatform,
    retry_interval: Duration,
    shutdown_timeout: Duration,
) -> (SelfPowerRetryWatcher, Receiver<Result<(), String>>) {
    let (reported, reports) = channel();
    let mut controller = SelfPowerController::with_platform(platform);
    controller.retry_interval = retry_interval;
    let watcher = SelfPowerRetryWatcher::with_controller(
        controller,
        Arc::new(move |result| {
            let _ = reported.send(result);
        }),
        shutdown_timeout,
    )
    .unwrap();
    (watcher, reports)
}

fn next_report(reports: &Receiver<Result<(), String>>) -> Result<(), String> {
    reports
        .recv_timeout(Duration::from_secs(1))
        .map_err(|error| format!("Self-power worker did not report its result: {error}"))?
}

#[test]
fn tray_priority_tracks_saved_policy_without_reapplying_eco_qos() {
    let platform = SharedPlatform::new();
    let baseline = {
        let mut state = lock_unpoisoned(&platform.platform);
        state.snapshot.priority_class = PRIORITY_ABOVE_NORMAL;
        state.snapshot
    };
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    );
    let request = watcher.request();
    request.set_preserve_priority_in_tray(true);
    next_report(&reports).unwrap();
    request.set_hidden_mode(true);
    next_report(&reports).unwrap();
    let tray_power = {
        let state = lock_unpoisoned(&platform.platform);
        assert_eq!(state.priority_writes, 0);
        assert_ne!(
            state.snapshot.power_throttling.state_mask & POWER_EXECUTION_SPEED,
            0
        );
        state.snapshot.power_throttling
    };

    request.set_preserve_priority_in_tray(false);
    next_report(&reports).unwrap();
    assert_eq!(
        lock_unpoisoned(&platform.platform).snapshot.priority_class,
        PRIORITY_IDLE
    );
    request.set_preserve_priority_in_tray(true);
    next_report(&reports).unwrap();
    {
        let state = lock_unpoisoned(&platform.platform);
        assert_eq!(state.snapshot.priority_class, baseline.priority_class);
        assert_eq!(state.snapshot.power_throttling, tray_power);
        assert_eq!(state.power_writes, 1);
    }

    request.set_hidden_mode(false);
    next_report(&reports).unwrap();
    assert_eq!(lock_unpoisoned(&platform.platform).snapshot, baseline);
    watcher.shutdown().unwrap();
}

#[test]
fn tray_policy_restores_priority_and_eco_qos_after_external_timer_change() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());
    let baseline = controller.platform.snapshot;
    controller.set_hidden_mode(true).unwrap();
    let mut external_power = controller.platform.snapshot.power_throttling;
    external_power.control_mask |= POWER_IGNORE_TIMER_RESOLUTION;
    external_power.state_mask |= POWER_IGNORE_TIMER_RESOLUTION;
    controller.platform.snapshot.power_throttling = external_power;

    controller.policy.preserve_priority_in_tray = true;
    controller.reconcile().unwrap();
    assert_eq!(
        controller.platform.snapshot,
        SelfPowerState {
            power_throttling: external_power,
            ..baseline
        },
    );
    controller.shutdown().unwrap();
    assert_eq!(
        controller.platform.snapshot,
        SelfPowerState {
            power_throttling: PowerThrottlingState {
                control_mask: baseline.power_throttling.control_mask
                    | POWER_IGNORE_TIMER_RESOLUTION,
                state_mask: baseline.power_throttling.state_mask | POWER_IGNORE_TIMER_RESOLUTION,
                ..baseline.power_throttling
            },
            ..baseline
        },
    );
}

#[test]
fn showing_window_preserves_external_execution_speed_change() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());
    let baseline = controller.platform.snapshot;
    controller.set_hidden_mode(true).unwrap();
    let external_power = PowerThrottlingState {
        control_mask: 0,
        state_mask: 0,
        ..baseline.power_throttling
    };
    controller.platform.snapshot.power_throttling = external_power;

    controller.reconcile().unwrap();
    assert_eq!(
        controller.platform.snapshot.power_throttling,
        power_throttling_enabled_state(external_power),
    );
    controller.set_hidden_mode(false).unwrap();
    assert_eq!(
        controller.platform.snapshot,
        SelfPowerState {
            power_throttling: external_power,
            ..baseline
        },
    );
}

#[test]
#[ignore = "requires an isolated Windows test process because priority and EcoQoS are process-wide"]
fn native_tray_priority_policy_restores_captured_state() -> Result<(), String> {
    let mut platform = WindowsSelfPowerPlatform;
    let baseline = platform.query()?;
    let (reported, reports) = channel();
    let mut watcher = SelfPowerRetryWatcher::start(
        true,
        Arc::new(move |result| {
            let _ = reported.send(result);
        }),
    )?;
    let request = watcher.request();

    request.set_hidden_mode(true);
    next_report(&reports)?;
    let hidden_with_policy = platform.query()?;
    request.set_preserve_priority_in_tray(false);
    next_report(&reports)?;
    let hidden_without_policy = platform.query()?;
    watcher.shutdown()?;
    let restored = platform.query()?;

    assert_eq!(hidden_with_policy.priority_class, baseline.priority_class);
    assert!(same_power_state(
        hidden_with_policy.power_throttling,
        power_throttling_enabled_state(baseline.power_throttling),
    ));
    assert_eq!(hidden_without_policy.priority_class, PRIORITY_IDLE);
    assert!(same_power_state(
        hidden_without_policy.power_throttling,
        hidden_with_policy.power_throttling,
    ));
    assert!(same_snapshot(restored, baseline));
    Ok(())
}

#[test]
fn visible_restore_retries_without_visibility_settings_or_automation_work() {
    let platform = SharedPlatform::new();
    let baseline = {
        let mut state = lock_unpoisoned(&platform.platform);
        state.snapshot.power_throttling.control_mask |= POWER_IGNORE_TIMER_RESOLUTION;
        state.snapshot.power_throttling.state_mask |= POWER_IGNORE_TIMER_RESOLUTION;
        state.snapshot
    };
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_millis(30),
        Duration::from_secs(1),
    );
    let request = watcher.request();
    request.set_hidden_mode(true);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_ok());
    lock_unpoisoned(&platform.platform).priority_error = true;

    request.set_hidden_mode(false);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_err());
    assert_eq!(
        lock_unpoisoned(&platform.platform).snapshot.priority_class,
        PRIORITY_IDLE
    );

    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_ok());
    assert!(same_snapshot(
        lock_unpoisoned(&platform.platform).snapshot,
        baseline
    ));
    let query_count = lock_unpoisoned(&platform.platform).query_count;
    assert_eq!(
        reports.recv_timeout(Duration::from_millis(90)),
        Err(RecvTimeoutError::Timeout)
    );
    assert_eq!(lock_unpoisoned(&platform.platform).query_count, query_count);
    watcher.shutdown().unwrap();
}

#[test]
fn repeated_restore_failures_wait_for_retry_cadence_and_preserve_baseline() {
    let platform = SharedPlatform::new();
    let baseline = lock_unpoisoned(&platform.platform).snapshot;
    let retry_interval = Duration::from_millis(100);
    let (mut watcher, reports) =
        retry_watcher(platform.clone(), retry_interval, Duration::from_secs(1));
    let request = watcher.request();
    request.set_hidden_mode(true);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_ok());
    lock_unpoisoned(&platform.platform).query_error = true;
    request.set_hidden_mode(false);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_err());

    for _ in 0..2 {
        assert!(reports
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .is_err());
    }
    {
        let mut observed = lock_unpoisoned(&platform.platform);
        assert!(observed.failed_queries.len() >= 3);
        assert!(observed
            .failed_queries
            .windows(2)
            .all(|attempts| attempts[1] - attempts[0] >= retry_interval));
        observed.query_error = false;
    }
    while reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_err()
    {}
    assert!(same_snapshot(
        lock_unpoisoned(&platform.platform).snapshot,
        baseline
    ));
    watcher.shutdown().unwrap();
}

#[test]
fn retry_shutdown_restores_once_and_rejects_late_visibility_requests() {
    let platform = SharedPlatform::new();
    let baseline = lock_unpoisoned(&platform.platform).snapshot;
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    );
    let request = watcher.request();
    request.set_hidden_mode(true);
    next_report(&reports).unwrap();
    watcher.shutdown().unwrap();
    watcher.shutdown().unwrap();
    let writes = lock_unpoisoned(&platform.platform).priority_writes;
    request.set_hidden_mode(true);
    assert!(same_snapshot(
        lock_unpoisoned(&platform.platform).snapshot,
        baseline
    ));
    assert_eq!(lock_unpoisoned(&platform.platform).priority_writes, writes);
    assert!(watcher.thread.is_none());
}

#[test]
fn publishing_visibility_and_settings_never_waits_for_a_stalled_native_query() {
    let platform = SharedPlatform::new();
    let baseline = lock_unpoisoned(&platform.platform).snapshot;
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    );
    let (entered, release) = platform.stall_query();
    let initial_request = watcher.request();
    let initializer = thread::spawn(move || initial_request.set_hidden_mode(true));
    entered.recv_timeout(Duration::from_secs(1)).unwrap();

    let request = watcher.request();
    let (published, publication) = channel();
    let publisher = thread::spawn(move || {
        request.set_hidden_mode(false);
        request.set_preserve_priority_in_tray(true);
        request.set_hidden_mode(true);
        published.send(()).unwrap();
    });
    let published_while_stalled = publication.recv_timeout(Duration::from_secs(1));
    release.send(()).unwrap();
    initializer.join().unwrap();
    publisher.join().unwrap();
    assert_eq!(published_while_stalled, Ok(()));

    next_report(&reports).unwrap();
    next_report(&reports).unwrap();
    assert_eq!(
        lock_unpoisoned(&platform.platform).snapshot,
        SelfPowerState {
            power_throttling: power_throttling_enabled_state(baseline.power_throttling),
            ..baseline
        }
    );
    watcher.shutdown().unwrap();
    assert_eq!(lock_unpoisoned(&platform.platform).snapshot, baseline);
}

#[test]
fn retry_shutdown_reports_restore_failure_and_compensates() {
    let platform = SharedPlatform::new();
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_secs(5),
        Duration::from_secs(1),
    );
    watcher.request().set_hidden_mode(true);
    next_report(&reports).unwrap();
    let hidden = lock_unpoisoned(&platform.platform).snapshot;
    lock_unpoisoned(&platform.platform).priority_error = true;
    assert!(watcher
        .shutdown()
        .unwrap_err()
        .contains("injected priority failure"));
    assert_eq!(lock_unpoisoned(&platform.platform).snapshot, hidden);
}

#[test]
fn retry_shutdown_requires_thread_exit_after_restoration_result() {
    for failed in [false, true] {
        let (completed, completion) = channel();
        let (release, blocked) = channel();
        let (finished, done) = channel();
        let (sent, ready) = channel();
        let worker = thread::spawn(move || {
            let restoration = if failed {
                Err("fixture restoration failed".to_owned())
            } else {
                Ok(())
            };
            completed.send(restoration).unwrap();
            sent.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            finished.send(()).unwrap();
        });
        let mut watcher = SelfPowerRetryWatcher {
            request: SelfPowerRequest::without_worker(),
            thread: Some(worker),
            completion,
            shutdown_timeout: Duration::ZERO,
            shutdown_result: None,
        };

        // Completion is queued, but the worker has not returned before the join deadline.
        ready.recv_timeout(Duration::from_secs(1)).unwrap();
        let result = watcher.shutdown();
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(watcher.shutdown(), result);
        let error = result.unwrap_err();
        assert!(error.contains("timed out") && error.contains("thread"));
        assert_eq!(error.contains("fixture restoration failed"), failed);
    }
}

#[test]
fn retry_shutdown_does_not_wait_forever_for_an_inflight_platform_call() {
    let platform = SharedPlatform::new();
    let baseline = lock_unpoisoned(&platform.platform).snapshot;
    let (mut watcher, reports) = retry_watcher(
        platform.clone(),
        Duration::from_millis(20),
        Duration::from_millis(40),
    );
    let request = watcher.request();
    request.set_hidden_mode(true);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_ok());
    lock_unpoisoned(&platform.platform).query_error = true;
    request.set_hidden_mode(false);
    assert!(reports
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .is_err());
    let (entered, release) = platform.stall_query();
    entered.recv_timeout(Duration::from_secs(1)).unwrap();
    request.set_hidden_mode(true);

    let started = Instant::now();
    assert!(watcher.shutdown().unwrap_err().contains("timed out"));
    assert!(started.elapsed() < Duration::from_millis(250));
    request.set_preserve_priority_in_tray(true);
    lock_unpoisoned(&platform.platform).query_error = false;
    release.send(()).unwrap();
    next_report(&reports).unwrap();
    next_report(&reports).unwrap();
    let observed = lock_unpoisoned(&platform.platform);
    assert_eq!(observed.snapshot, baseline);
    assert_eq!(observed.priority_writes, 2);
}

struct FakePlatform {
    snapshot: SelfPowerState,
    query_error: bool,
    query_error_at: Option<usize>,
    query_count: usize,
    failed_queries: Vec<Instant>,
    priority_error: bool,
    power_writes: usize,
    priority_writes: usize,
}

impl FakePlatform {
    fn new() -> Self {
        Self {
            snapshot: SelfPowerState {
                power_throttling: power_throttling_disabled_state(),
                priority_class: PRIORITY_NORMAL,
            },
            query_error: false,
            query_error_at: None,
            query_count: 0,
            failed_queries: Vec::new(),
            priority_error: false,
            power_writes: 0,
            priority_writes: 0,
        }
    }
}

impl SelfPowerPlatform for FakePlatform {
    fn query(&mut self) -> Result<SelfPowerState, String> {
        self.query_count += 1;
        if self.query_error || self.query_error_at == Some(self.query_count) {
            self.failed_queries.push(Instant::now());
            Err("injected baseline read failure".to_owned())
        } else {
            Ok(self.snapshot)
        }
    }

    fn set_power_throttling(&mut self, state: PowerThrottlingState) -> Result<(), String> {
        self.power_writes += 1;
        self.snapshot.power_throttling = state;
        Ok(())
    }

    fn set_priority_class(&mut self, priority_class: u32) -> Result<(), String> {
        self.priority_writes += 1;
        if self.priority_error {
            self.priority_error = false;
            Err("injected priority failure".to_owned())
        } else {
            self.snapshot.priority_class = priority_class;
            Ok(())
        }
    }
}

#[test]
fn visible_window_leaves_process_power_state_untouched() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());
    let baseline = controller.platform.snapshot;
    controller.set_hidden_mode(false).unwrap();
    assert!(same_snapshot(controller.platform.snapshot, baseline));
    assert_eq!(controller.platform.power_writes, 0);
    assert_eq!(controller.platform.priority_writes, 0);
    assert!(controller.state.is_none());
}

#[test]
fn baseline_read_failure_blocks_every_mutation() {
    let mut platform = FakePlatform::new();
    platform.query_error = true;
    let mut controller = SelfPowerController::with_platform(platform);

    assert!(controller.set_hidden_mode(true).is_err());
    assert_eq!(controller.platform.power_writes, 0);
    assert_eq!(controller.platform.priority_writes, 0);
}

#[test]
fn showing_window_restores_priority_and_throttling_without_changing_timer_resolution() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());
    let baseline = controller.platform.snapshot;

    controller.set_hidden_mode(true).unwrap();
    assert_eq!(controller.platform.snapshot.priority_class, PRIORITY_IDLE);
    assert_ne!(
        controller.platform.snapshot.power_throttling.state_mask & POWER_EXECUTION_SPEED,
        0
    );

    assert_eq!(
        controller.platform.snapshot.power_throttling.state_mask & POWER_IGNORE_TIMER_RESOLUTION,
        0
    );
    controller.set_hidden_mode(false).unwrap();
    assert_eq!(
        controller.platform.snapshot.priority_class,
        baseline.priority_class
    );

    assert!(same_snapshot(controller.platform.snapshot, baseline));
    assert!(controller.state.is_none());
}

#[test]
fn hidden_startup_applies_one_verified_transition() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());

    controller.set_hidden_mode(true).unwrap();

    assert_eq!(controller.platform.power_writes, 1);
    assert_eq!(controller.platform.priority_writes, 1);
    assert_eq!(controller.platform.snapshot.priority_class, PRIORITY_IDLE);
    assert_eq!(
        controller.platform.snapshot.power_throttling.state_mask & POWER_IGNORE_TIMER_RESOLUTION,
        0
    );
}

#[test]
fn failed_second_step_compensates_power_throttling() {
    let mut platform = FakePlatform::new();
    let baseline = platform.snapshot;
    platform.priority_error = true;
    let mut controller = SelfPowerController::with_platform(platform);

    assert!(controller.set_hidden_mode(true).is_err());
    assert!(same_snapshot(controller.platform.snapshot, baseline));
}

#[test]
fn verification_query_failure_compensates_every_completed_write() {
    let mut platform = FakePlatform::new();
    let baseline = platform.snapshot;
    platform.query_error_at = Some(2);
    let mut controller = SelfPowerController::with_platform(platform);

    assert!(controller.set_hidden_mode(true).is_err());

    assert!(same_snapshot(controller.platform.snapshot, baseline));
}

#[test]
fn shutdown_releases_process_lifetime_state_once() {
    let mut controller = SelfPowerController::with_platform(FakePlatform::new());
    let baseline = controller.platform.snapshot;
    controller.set_hidden_mode(true).unwrap();

    controller.shutdown().unwrap();
    controller.shutdown().unwrap();

    assert!(same_snapshot(controller.platform.snapshot, baseline));
    assert!(controller.shutdown);
}
