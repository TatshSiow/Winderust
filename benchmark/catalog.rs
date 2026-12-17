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
    static ROWS: RefCell<Vec<ProcessInfo>> = const { RefCell::new(Vec::new()) };
    static FOCUS: Cell<u32> = const { Cell::new(0) };
}

fn samples(focus: u32, rows: &[ProcessInfo]) -> CycleObservations {
    FOCUS.set(focus);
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

fn configure(rules: usize, duty: bool) -> Settings {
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

#[test]
fn catalog_cost() {
    let mut out = std::io::BufWriter::new(std::fs::File::create("passes.csv").unwrap());
    writeln!(out, "mode,processes,rules,pass,dispatched,ns,cycles,cpu_100ns,allocations,requested_bytes,peak_live_bytes").unwrap();
    let repeats: usize = std::env::var("CATALOG_PASSES").unwrap().parse().unwrap();
    for n in [100, 500, 1000] {
        let rows = (0..n)
            .map(|i| {
                let id = u32::MAX - 4 * i;
                let name = format!("probe{i:04}.exe");
                ProcessInfo {
                    creation_time: Some(1000 + u64::from(i)),
                    image_path: Some(format!(r"C:\Catalog\Applications\組件\{name}").into()),
                    session_id: Some(1),
                    is_service_account: Some(false),
                    is_critical: Some(false),
                    can_set_information: true,
                    ..ProcessInfo::from_entry(id, 0, name)
                }
            })
            .collect::<Vec<_>>();
        for mode in ["thread", "focus", "limiter"] {
            let duty = mode == "limiter";
            let reuse = mode == "focus";
            for rules in if duty { [1, 16] } else { [0, 16] } {
                let s = configure(rules, duty);
                let mut runner = RuntimeCore::default();
                let start = Instant::now();
                // One warm full pass and nine additional passes prime each case.
                for i in 0..repeats + 10 {
                    let mut obs = samples(rows[i % 2].id, &rows);
                    obs.set_reuse_priority_checks(reuse && i > 0);
                    let cpu = process_cpu_100ns();
                    before();
                    let c = cycles();
                    let clock = Instant::now();
                    let count = if duty {
                        let status = runner.run_cpu_limiter_update(&s, false, &mut obs);
                        assert_eq!(status.last_error.as_deref(), Some("benchmark stop"));
                        status.tracked_processes
                    } else {
                        let (status, _) = runner.run_thread_priority_update(
                            &s,
                            false,
                            &mut obs,
                            start + Duration::from_micros(i as u64),
                            reuse && i > 0,
                        );
                        assert!(!status.observation_paused && status.failed_processes == 0);
                        CALLS.take()
                    };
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
                    if i >= 10 {
                        writeln!(out,"{mode},{n},{rules},{},{count},{elapsed},{used},{cpu},{alloc},{bytes},{peak}",i-10).unwrap();
                    }
                }
            }
        }
    }
    out.flush().unwrap();
}
