use super::*;
use crate::{
    config::InstanceLimitsRule,
    process_values::instance_limits::{CountObservation, PathCounts},
};
use std::cell::OnceCell;

thread_local! {
    static SCANS: OnceCell<Arc<AtomicU64>> = const { OnceCell::new() };
    static WAKES: OnceCell<Arc<AtomicU64>> = const { OnceCell::new() };
}

pub(in crate::runtime::automation) fn record_wake() {
    WAKES.with(|counter| {
        if let Some(counter) = counter.get() {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    });
}

pub(in crate::runtime::automation) fn record_scan(observed: &[PathCounts]) {
    SCANS.with(|counter| {
        if let Some(counter) = counter.get() {
            assert_eq!(observed.len(), 1);
            assert!(matches!(observed[0].absent, CountObservation::Complete(0)));
            assert!(observed[0].present.is_empty());
            counter.fetch_add(1, Ordering::Relaxed);
        }
    });
}

#[test]
#[ignore = "Measures idle automation admission with default settings"]
fn native_idle_automation_default() {
    measure("default", Settings::default());
}

#[test]
#[ignore = "Measures idle automation with one read-only Instance Limits rule"]
fn native_idle_automation_instance_limits() {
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
    measure("instance_limits", settings);
}

fn measure(case: &str, settings: Settings) {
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
    let passes = Arc::new(AtomicU64::new(0));
    let scans = Arc::new(AtomicU64::new(0));
    let wakes = Arc::new(AtomicU64::new(0));
    runtime
        .sync_worker_with_spawn(None, |shared| {
            let passes = Arc::clone(&passes);
            let scans = Arc::clone(&scans);
            let wakes = Arc::clone(&wakes);
            thread::Builder::new().spawn(move || {
                SCANS.with(|slot| slot.set(scans).unwrap());
                WAKES.with(|slot| slot.set(wakes).unwrap());
                run_background_automation(
                    shared,
                    || {
                        passes.fetch_add(1, Ordering::Relaxed);
                        Some(true)
                    },
                    || false,
                    RuntimeCore::run_bottleneck_classifier_update,
                )
            })
        })
        .unwrap();
    assert_eq!(lock_unpoisoned(&runtime.thread).is_some(), enabled);
    thread::sleep(Duration::from_millis(1200));
    let deadline = Instant::now() + Duration::from_secs(5);
    while enabled && scans.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let initial_passes = passes.load(Ordering::Relaxed);
    let initial_scans = scans.load(Ordering::Relaxed);
    let initial_wakes = wakes.load(Ordering::Relaxed);
    assert_eq!(initial_scans > 0, enabled);
    println!("\nidle_start case={case} duration_ms=5500");
    let start = Instant::now();
    thread::sleep(Duration::from_millis(5500));
    let elapsed_ms = start.elapsed().as_millis();
    let passes = passes.load(Ordering::Relaxed) - initial_passes;
    let scans = scans.load(Ordering::Relaxed) - initial_scans;
    let wakes = wakes.load(Ordering::Relaxed) - initial_wakes;
    println!(
        "idle_end case={case} elapsed_ms={elapsed_ms} passes={passes} wakes={wakes} scans={scans}"
    );
    // Let the external sampler read the process before cleanup.
    thread::sleep(Duration::from_millis(150));
    runtime.shutdown().unwrap();
    let state = runtime.shared.lock_state();
    assert_eq!(state.status.worker_error, None);
    assert!(state.idle_action_log.is_some());
    assert_eq!(passes > 0, enabled);
    assert_eq!(wakes > 0, enabled);
    assert_eq!(scans > 0, enabled);
}
