//! This test runs only in the disposable export created by catalog.py.
use super::RuntimeCore;
use crate::{
    config::{
        CpuLimiterRule, ExecutableSelector, ProcessExclusionRule, ProcessRuleMode,
        ProcessThreadPrioritySetting, Settings,
    },
    process_values::ProcessInfo,
    runtime::observations::{CycleObservations, ObservationSources},
};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
};

thread_local! {
    pub(crate) static CALLS: Cell<usize> = const { Cell::new(0) };
    pub(crate) static RECONCILE: Cell<bool> = const { Cell::new(false) };
    static ROWS: RefCell<Vec<ProcessInfo>> = const { RefCell::new(Vec::new()) };
    static FOCUS: Cell<u32> = const { Cell::new(0) };
}

fn samples(pass: usize, rows: &mut [ProcessInfo]) -> CycleObservations {
    // Replace one generation every third pass, outside timing. Keep the catalog size fixed.
    if RECONCILE.get() && pass % 3 == 2 {
        let last = rows.last_mut().unwrap();
        last.creation_time = Some(last.creation_time.unwrap() + 1);
    }
    FOCUS.set(rows[pass % 2].id);
    ROWS.set(rows.to_vec());
    CycleObservations::with_sources(ObservationSources {
        process_entries: || Ok(ROWS.take()),
        process_metadata: |_, _| {},
        enrich_process_path: |_| {},
        foreground_process_id: || Some(FOCUS.get()),
        visible_window_process_ids: || Some(Default::default()),
        current_session_id: || Some(1),
        process_session_id: |_| Some(1),
        service_process_ids: || Ok(Default::default()),
        priority_path_match: |a, b| (a == b, true),
        ..Default::default()
    })
}

fn configure(rules: usize, mode: &str) -> Settings {
    RECONCILE.set(mode == "limiter-success");
    let duty = matches!(mode, "limiter" | "limiter-success");
    let mut s = Settings::default();
    s.general.enabled = true;
    s.general.allow_cross_session_process_control = true;
    let t = &mut s.thread_priority;
    t.enabled = !duty;
    t.foreground_detection_enabled = true;
    t.visible_window_detection_enabled = false;
    t.child_protection.focused_app_children = false;
    t.foreground_priority = ProcessThreadPrioritySetting::Normal;
    t.background_priority = ProcessThreadPrioritySetting::Lowest;
    t.exclusions.clear();
    s.cpu_limiter.enabled = duty;
    s.cpu_limiter.rules.clear();
    for i in 0..rules {
        let name = if duty && i + 1 == rules {
            "probe*.exe".into()
        } else {
            format!("absent{i}.exe")
        };
        let selector = ExecutableSelector::from_name(&name).unwrap();
        if duty {
            s.cpu_limiter.rules.push(CpuLimiterRule {
                enabled: true,
                selector,
                affinity_limit: None,
                focus_mode: ProcessRuleMode::Enabled,
                visible_window_mode: ProcessRuleMode::Enabled,
                background_mode: ProcessRuleMode::Enabled,
                focus_allowed_cpu_time_percent: 50,
                visible_window_allowed_cpu_time_percent: 50,
                background_allowed_cpu_time_percent: 50,
            });
        } else {
            t.exclusions.push(ProcessExclusionRule {
                selector,
                ..Default::default()
            });
        }
    }
    s
}

fn catalog_rows(n: usize) -> Vec<ProcessInfo> {
    (0..n)
        .map(|i| {
            let id = u32::MAX - 4 * i as u32;
            let name = format!("probe{i:04}.exe");
            ProcessInfo {
                creation_time: Some(1000 + i as u64),
                image_path: Some(format!(r"C:\Catalog\Applications\組件\{name}").into()),
                session_id: Some(1),
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
                ..ProcessInfo::from_entry(id, 0, name)
            }
        })
        .collect()
}

#[inline(always)]
fn dispatch(
    runner: &mut RuntimeCore,
    settings: &Settings,
    obs: &mut CycleObservations,
    start: Instant,
    i: usize,
    reuse: bool,
) -> usize {
    if settings.cpu_limiter.enabled {
        let status = runner.run_cpu_limiter_update(settings, false, obs);
        if RECONCILE.get() {
            assert_eq!(status.last_error, None);
            assert!(!status.observation_paused && status.failed_processes == 0);
            assert_eq!(status.limited_processes, status.tracked_processes);
        } else {
            assert_eq!(status.last_error.as_deref(), Some("benchmark stop"));
        }
        status.tracked_processes
    } else {
        let (status, _) = runner.run_thread_priority_update(
            settings,
            false,
            obs,
            start + Duration::from_micros(i as u64),
            reuse && i > 0,
        );
        assert!(!status.observation_paused && status.failed_processes == 0);
        CALLS.take()
    }
}

fn cycles() -> u64 {
    let mut value = 0;
    // SAFETY: The current thread pseudo-handle is valid and value is writable.
    let ok = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut value) };
    assert_ne!(ok, 0);
    value
}

fn process_cpu_100ns() -> u64 {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let empty = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut start, mut end, mut kernel, mut user) = (empty, empty, empty, empty);
    // SAFETY: The process pseudo-handle is valid and all four outputs are distinct.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(ok, 0);
    let ticks = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) + u64::from(f.dwLowDateTime);
    ticks(kernel) + ticks(user)
}

fn setting(key: &str) -> usize {
    std::env::var(key).unwrap().parse().unwrap()
}

fn boundary(
    stream: &mut Option<std::io::BufWriter<std::fs::File>>,
    case: &str,
    completed: usize,
    epoch: Instant,
) {
    if let Some(out) = stream {
        write!(out, "{case},{completed},{}", epoch.elapsed().as_nanos()).unwrap();
        telemetry::capture(out);
        writeln!(out).unwrap();
    }
}

#[test]
fn catalog_cost() {
    let create = |name| std::io::BufWriter::new(std::fs::File::create(name).unwrap());
    let mut out = create("passes.csv");
    writeln!(out, "mode,processes,rules,pass,dispatched,ns,cycles,cpu_100ns,allocations,requested_bytes,peak_live_bytes,elapsed_ns").unwrap();
    let mut profiles = PROFILE_SELECTION.then(|| create("stages.csv"));
    if let Some(stream) = &mut profiles {
        writeln!(
            stream,
            "mode,processes,rules,pass,stage,allocations,requested_bytes"
        )
        .unwrap();
    }
    let mut telemetry = (setting("CATALOG_TELEMETRY") != 0).then(|| create("boundaries.csv"));
    if let Some(stream) = &mut telemetry {
        writeln!(
            stream,
            "mode,processes,rules,completed,elapsed_ns{}",
            telemetry::header()
        )
        .unwrap();
    }
    let repeats = setting("CATALOG_PASSES");
    let warmups = setting("CATALOG_WARMUPS");
    let window = setting("CATALOG_WINDOW");
    let pause = Duration::from_millis(setting("CATALOG_PAUSE_MS") as u64);
    let order = std::env::var("CATALOG_CASES").unwrap();
    let epoch = Instant::now();
    for case in order.split(';') {
        let mut parts = case.split(',');
        let mode = parts.next().unwrap();
        let n: usize = parts.next().unwrap().parse().unwrap();
        let rules: usize = parts.next().unwrap().parse().unwrap();
        let reuse = mode == "focus";
        // A focus-only pass requires one previous full selection even in cold mode.
        let prime = warmups.max(usize::from(reuse));
        let mut rows = catalog_rows(n);
        let s = configure(rules, mode);
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        for i in 0..repeats + prime {
            if i == prime {
                boundary(&mut telemetry, case, 0, epoch);
            }
            let mut obs = samples(i, &mut rows);
            obs.set_reuse_priority_checks(reuse && i > 0);
            let cpu = process_cpu_100ns();
            profile_reset();
            before();
            let c = cycles();
            let clock = Instant::now();
            let count = dispatch(&mut runner, &s, &mut obs, start, i, reuse);
            let elapsed = clock.elapsed().as_nanos();
            let used = cycles() - c;
            let (alloc, bytes, peak) = after();
            let cpu = process_cpu_100ns() - cpu;
            assert_eq!(
                count,
                if reuse && i > 0 { 2 } else { rows.len() },
                "{mode} {n} {i}"
            );
            assert!(ROWS.with_borrow(Vec::is_empty));
            if i >= prime {
                let pass = i - prime;
                if let Some(stream) = &mut profiles {
                    profile_write(stream, mode, n, rules, pass);
                }
                writeln!(
                    out,
                    "{case},{pass},{count},{elapsed},{used},{cpu},{alloc},{bytes},{peak},{}",
                    epoch.elapsed().as_nanos()
                )
                .unwrap();
                if (pass + 1) % window == 0 || pass + 1 == repeats {
                    boundary(&mut telemetry, case, pass + 1, epoch);
                    if pass + 1 < repeats && !pause.is_zero() {
                        std::thread::sleep(pause);
                    }
                }
            }
        }
    }
    out.flush().unwrap();
    for mut stream in [profiles, telemetry].into_iter().flatten() {
        stream.flush().unwrap();
    }
}
