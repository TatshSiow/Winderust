use super::*;
use crate::{
    config::InstanceLimitsRule,
    platform::windows::native_demand::NativeDemand,
    process_values::instance_limits::{CountObservation, PathCounts},
    runtime::scheduler::ALL_REFRESH_DOMAINS,
};
use std::cell::{Cell, OnceCell};

#[derive(Clone, Copy)]
pub(in crate::runtime::automation) enum PassTrigger {
    Start,
    Changed(usize),
    Deadline,
    Immediate,
}

impl PassTrigger {
    pub(in crate::runtime::automation) fn record(self) {
        NEXT_PASS.set(self);
    }
}

#[derive(Debug, Default)]
struct PassCounts {
    passes: u64,
    scans: u64,
    native: NativeDemand,
    due: [u64; ALL_REFRESH_DOMAINS.len()],
    starts: u64,
    changes: u64,
    deadlines: u64,
    immediate: u64,
    max_queued_at_change: usize,
}

impl PassCounts {
    fn record(&mut self, mut due: u32, scans: u64) {
        self.passes += 1;
        self.scans += scans;
        // A worker can abandon retirement and start the next pass without waiting.
        match NEXT_PASS.replace(PassTrigger::Immediate) {
            PassTrigger::Start => self.starts += 1,
            PassTrigger::Changed(queued) => {
                self.changes += 1;
                self.max_queued_at_change = self.max_queued_at_change.max(queued);
            }
            PassTrigger::Deadline => self.deadlines += 1,
            PassTrigger::Immediate => self.immediate += 1,
        }
        while due != 0 {
            self.due[due.trailing_zeros() as usize] += 1;
            due &= due - 1;
        }
    }
}

thread_local! {
    static NEXT_PASS: Cell<PassTrigger> = const { Cell::new(PassTrigger::Start) };
    static TOTALS: OnceCell<Arc<Mutex<PassCounts>>> = const { OnceCell::new() };
    static PASS_SCANS: Cell<u64> = const { Cell::new(0) };
    static WAKES: OnceCell<Arc<AtomicU64>> = const { OnceCell::new() };
}

#[test]
fn pass_trigger_counts_generation_before_expired_deadline_without_sleeping() {
    let shared = shared_automation_state(Settings::default());
    let mut totals = PassCounts::default();
    PassTrigger::Start.record();
    totals.record(0, 0);
    totals.record(0, 0);
    assert!(!wait_for_wake(&shared, Some(Duration::ZERO), 0));
    totals.record(0, 0);
    {
        let mut state = shared.lock_state();
        state.change_generation += 1;
        state
            .process_control_commands
            .push_back(ProcessControlCommand::StopTreeIntent { roots: Vec::new() });
    }
    assert!(!wait_for_wake(&shared, Some(Duration::ZERO), 0));
    totals.record(0, 0);
    assert_eq!(totals.passes, 4);
    assert_eq!(totals.starts, 1);
    assert_eq!(totals.immediate, 1);
    assert_eq!(totals.deadlines, 1);
    assert_eq!(totals.changes, 1);
    assert_eq!(totals.max_queued_at_change, 1);
}

pub(in crate::runtime::automation) fn record_pass(due: u32) {
    TOTALS.with(|slot| {
        if let Some(totals) = slot.get() {
            // Publish the scan and its deadline together, even across a sampling boundary.
            let mut totals = lock_unpoisoned(totals);
            totals.record(due, PASS_SCANS.take());
            totals.native.collect_pass();
        }
    });
}

pub(in crate::runtime::automation) fn record_wake() {
    WAKES.with(|counter| {
        if let Some(counter) = counter.get() {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    });
}

pub(in crate::runtime::automation) fn record_scan(observed: &[PathCounts]) {
    TOTALS.with(|slot| {
        if slot.get().is_some() {
            assert_eq!(observed.len(), 1);
            assert!(matches!(observed[0].absent, CountObservation::Complete(0)));
            assert!(observed[0].present.is_empty());
            PASS_SCANS.set(PASS_SCANS.get() + 1);
        }
    });
}

#[test]
fn due_checks_count_each_requested_domain_once_per_pass() {
    let now = Instant::now();
    let mut scheduler = RefreshScheduler::new(now);
    let mut schedule = RefreshSchedule::default();
    let mut totals = PassCounts::default();
    for domain in ALL_REFRESH_DOMAINS {
        assert!(!schedule.is_due(&scheduler, domain, now));
        schedule.set_required(domain, true);
        scheduler.wait_for_event(domain);
        assert!(!schedule.is_due(&scheduler, domain, now));
        assert_eq!(scheduler.take_due_checks(), 0);

        scheduler.schedule_now(domain, now);
        assert!(schedule.is_due(&scheduler, domain, now));
        assert!(scheduler.is_due(domain, now));
        scheduler.schedule_after(domain, now, Duration::from_secs(1));
        assert!(!scheduler.is_due(domain, now));
        let due = scheduler.take_due_checks();
        assert_eq!(due, 1 << domain as usize);
        totals.record(due, 0);
        assert_eq!(scheduler.take_due_checks(), 0);
    }
    assert_eq!(totals.due, [1; ALL_REFRESH_DOMAINS.len()]);
    scheduler.invalidate(SchedulerEvent::SettingsChanged, now);
    for domain in ALL_REFRESH_DOMAINS {
        assert!(schedule.is_due(&scheduler, domain, now));
    }
    totals.record(scheduler.take_due_checks(), 1);
    assert_eq!(totals.passes, ALL_REFRESH_DOMAINS.len() as u64 + 1);
    assert_eq!(totals.scans, 1);
    assert_eq!(totals.due, [2; ALL_REFRESH_DOMAINS.len()]);
}

#[test]
#[ignore = "Measures idle automation admission with default settings"]
fn native_idle_automation_default() {
    measure("default", Settings::default(), false);
}

#[test]
#[ignore = "Measures idle automation with one read-only Instance Limits rule"]
fn native_idle_automation_instance_limits() {
    measure("instance_limits", instance_limits_settings(), false);
}

#[test]
#[ignore = "Injects one session event into the read-only Instance Limits fixture"]
fn native_idle_session_change() {
    measure("session_change", instance_limits_settings(), true);
}

fn instance_limits_settings() -> Settings {
    let mut settings = Settings::default();
    assert!(!automation_worker_required(&settings));
    settings.general.windows_notifications = false;
    settings.instance_limits.enabled = true;
    settings.instance_limits.notify = false;
    let name = format!("winderust-idle-absent-{}.exe", std::process::id());
    settings
        .instance_limits
        .rules
        .push(InstanceLimitsRule::with_selector(
            ExecutableSelector::from_name(&name).unwrap(),
        ));
    settings
}

fn measure(case: &str, settings: Settings, inject_session_change: bool) {
    let enabled = settings.instance_limits.enabled;
    assert_eq!(automation_worker_required(&settings), enabled);
    // The fixture supplies stable watcher coverage, AC power and visibility without starting hooks.
    let runtime = RuntimeHandle {
        shared: Arc::new(shared_automation_state(settings)),
        lifecycle: Mutex::default(),
        shutdown_result: Mutex::default(),
        thread: Mutex::default(),
        event_watcher: Mutex::default(),
        input_hook: Mutex::default(),
        self_power: Mutex::default(),
        tray_visibility_watcher: Mutex::default(),
        is_hidden: || false,
    };
    let totals = Arc::new(Mutex::new(PassCounts::default()));
    let wakes = Arc::new(AtomicU64::new(0));
    runtime
        .sync_worker_with_spawn(None, |shared| {
            let totals = Arc::clone(&totals);
            let wakes = Arc::clone(&wakes);
            thread::Builder::new().spawn(move || {
                NativeDemand::start();
                TOTALS.with(|slot| slot.set(totals).unwrap());
                WAKES.with(|slot| slot.set(wakes).unwrap());
                run_background_automation(
                    shared,
                    || Some(true),
                    || false,
                    RuntimeCore::run_bottleneck_classifier_update,
                )
            })
        })
        .unwrap();
    assert_eq!(lock_unpoisoned(&runtime.thread).is_some(), enabled);
    thread::sleep(Duration::from_millis(1200));
    let deadline = Instant::now() + Duration::from_secs(5);
    while enabled && lock_unpoisoned(&totals).scans == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let warmup = std::mem::take(&mut *lock_unpoisoned(&totals));
    let initial_wakes = wakes.load(Ordering::Relaxed);
    assert_eq!(warmup.scans > 0, enabled);
    println!("\nidle_start case={case} duration_ms=5500");
    let start = Instant::now();
    if inject_session_change {
        notify_windows_event(&runtime.shared, WindowsAutomationEvent::SessionChanged);
    }
    thread::sleep(Duration::from_millis(5500));
    let elapsed_ms = start.elapsed().as_millis();
    let PassCounts {
        passes,
        scans,
        native,
        due,
        starts,
        changes,
        deadlines,
        immediate,
        max_queued_at_change,
    } = std::mem::take(&mut *lock_unpoisoned(&totals));
    let wakes = wakes.load(Ordering::Relaxed) - initial_wakes;
    println!(
        "idle_end case={case} elapsed_ms={elapsed_ms} passes={passes} wakes={wakes} scans={scans}"
    );
    println!(
        "idle_trigger case={case} start={starts} changed={changes} deadline={deadlines} immediate={immediate} max_queued_at_change={max_queued_at_change}"
    );
    println!(
        "idle_native case={case} basic_queries={} toolhelp_snapshots={} toolhelp_first={} toolhelp_next={} open_attempts={} opens={}",
        native.basic_queries, native.toolhelp_snapshots, native.toolhelp_first, native.toolhelp_next,
        native.open_attempts, native.opens
    );
    for domain in ALL_REFRESH_DOMAINS {
        println!(
            "idle_due case={case} domain={domain:?} passes={}",
            due[domain as usize]
        );
    }
    // Let the external sampler read the process before cleanup.
    thread::sleep(Duration::from_millis(150));
    runtime.shutdown().unwrap();
    let state = runtime.shared.lock_state();
    assert_eq!(state.status.worker_error, None);
    assert!(state.idle_action_log.is_some());
    assert_eq!(warmup.starts, u64::from(enabled));
    assert_eq!(passes, starts + changes + deadlines + immediate);
    assert_eq!(changes, u64::from(inject_session_change));
    assert_eq!(deadlines + changes, passes);
    assert_eq!(deadlines > 0, enabled);
    assert!(native.basic_queries + native.toolhelp_snapshots >= scans);
    assert_eq!(native.toolhelp_first, native.toolhelp_snapshots);
    assert!(native.opens <= native.open_attempts);
    if !enabled {
        assert_eq!(native, NativeDemand::default());
    }
    assert_eq!(max_queued_at_change, 0);
    assert_eq!(passes > 0, enabled);
    assert_eq!(wakes > 0, enabled);
    assert_eq!(scans > 0, enabled);
    for domain in ALL_REFRESH_DOMAINS {
        let expected = match domain {
            RefreshDomain::InstanceLimits => scans,
            // Session invalidation schedules one release check even when balancing is
            // disabled. The disabled branch returns before collecting membership.
            RefreshDomain::InstanceBalancing if inject_session_change => 1,
            _ => 0,
        };
        assert_eq!(due[domain as usize], expected, "{domain:?}");
    }
}
