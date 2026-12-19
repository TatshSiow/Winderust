//! Injected into a disposable export only. All timer requests use simulated bounds.
use super::{
    ActionLog, TimerResolutionController, TimerResolutionManager, TimerResolutionSnapshot,
};
use crate::{
    action_log::ActionLogResult::{Applied, Restored},
    config::{
        executable_identity::ComparisonFixture, ExecutableSelector, ProcessGuardSettings,
        TestIdentity, TimerResolutionRule, TimerResolutionSettings,
    },
};
use std::{
    fs::File,
    hint::black_box,
    io::{BufWriter, Write},
    time::Instant,
};
use windows_sys::Win32::System::{
    Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
};

const IMAGE: &str = r"C:\Apps\editor.exe";

fn setting(key: &str) -> usize {
    std::env::var(key).unwrap().parse().unwrap()
}

fn rule(selector: ExecutableSelector, desired_100ns: u32) -> TimerResolutionRule {
    TimerResolutionRule {
        enabled: true,
        selector,
        desired_100ns,
    }
}

#[test]
fn timer_resolution_update_cost() {
    let count = setting("STUDY_COUNT");
    let warm = setting("STUDY_WARM");
    let passes = setting("STUDY_PASSES");
    let mut checks = File::create("checks.txt").unwrap();
    let mut out = BufWriter::new(File::create("passes.csv").unwrap());
    writeln!(
        out,
        "pass,ns,cycles,cpu_100ns,allocations,requested_bytes,peak_live_bytes,elapsed_ns"
    )
    .unwrap();

    let mut manager = TimerResolutionManager::default();
    let mut controller = TimerResolutionController::simulated();
    let mut log = ActionLog::default();
    let guard = ProcessGuardSettings::default();
    let mut settings = TimerResolutionSettings {
        enabled: true,
        rules: vec![
            rule(ExecutableSelector::from_name("editor.exe").unwrap(), 30_000),
            rule(r"C:\APPS\EDITOR.EXE".into(), 10_000),
        ],
        ..Default::default()
    };
    let expected = TimerResolutionSnapshot {
        enabled: true,
        minimum_100ns: Some(10_000),
        maximum_100ns: Some(160_000),
        requested_100ns: Some(10_000),
        ..Default::default()
    };

    // The unresolved exact rule must withdraw the request and block name fallback.
    for (path, request) in [
        (Some(false), Some(30_000)),
        (Some(true), Some(10_000)),
        (None, None),
        (Some(true), Some(10_000)),
    ] {
        let identity = ComparisonFixture {
            name: Some(true),
            path,
        };
        let status = manager.update(
            &mut controller,
            &settings,
            &guard,
            true,
            Some((IMAGE, &identity)),
            &mut log,
        );
        assert_eq!(
            status,
            TimerResolutionSnapshot {
                requested_100ns: request,
                observation_paused: path.is_none(),
                ..expected.clone()
            }
        );
        assert_eq!(controller.active_request_100ns(), request);
        writeln!(checks, "{path:?} {status:?}").unwrap();
    }
    let paused = manager.pause_for_power_source(&mut controller, &mut log);
    assert_eq!(
        paused,
        TimerResolutionSnapshot {
            enabled: true,
            observation_paused: true,
            waiting_for_power_source: true,
            ..Default::default()
        }
    );
    assert_eq!(controller.active_request_100ns(), None);
    writeln!(checks, "power {paused:?}").unwrap();

    // Backslashes and deterministic path comparisons keep filesystem work out of timing.
    settings.rules = (1..count)
        .map(|i| rule(format!(r"C:\Apps\other{i}.exe").into(), 20_000))
        .chain([rule(IMAGE.into(), 10_000)])
        .collect();
    let mut update = |enabled| {
        manager.update(
            &mut controller,
            black_box(&settings),
            &guard,
            enabled,
            Some((IMAGE, &TestIdentity)),
            &mut log,
        )
    };
    assert_eq!(update(true), expected);
    let epoch = Instant::now();
    for i in 0..warm + passes {
        let cpu = process_cpu_100ns();
        let ticks = cycles();
        before();
        let start = Instant::now();
        let status = black_box(update(true));
        let ns = start.elapsed().as_nanos();
        let (allocs, bytes, peak) = after();
        let ticks = cycles() - ticks;
        let cpu = process_cpu_100ns() - cpu;
        assert_eq!(status, expected);
        if i >= warm {
            writeln!(
                out,
                "{},{ns},{ticks},{cpu},{allocs},{bytes},{peak},{}",
                i - warm,
                epoch.elapsed().as_nanos()
            )
            .unwrap();
        }
    }
    out.flush().unwrap();
    let disabled = update(false);
    assert_eq!(
        disabled,
        TimerResolutionSnapshot {
            enabled: false,
            requested_100ns: None,
            ..expected
        }
    );
    assert_eq!(controller.active_request_100ns(), None);
    writeln!(checks, "{count} disabled {disabled:?}").unwrap();
    let actions = log.entries();
    assert_eq!(
        actions.iter().map(|a| a.result).collect::<Vec<_>>(),
        [Applied, Restored, Applied, Restored, Applied, Restored, Applied, Restored]
    );
    for action in actions {
        writeln!(checks, "{:?} {}", action.result, action.process_name).unwrap();
    }
}
