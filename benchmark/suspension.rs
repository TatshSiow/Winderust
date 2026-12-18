//! Synthetic catalog replay injected only into the exported manager module.
use super::{AppSuspensionManager, AppSuspensionSnapshot, AppSuspensionStatus};
use crate::{
    action_log::ActionLog,
    config::{AppSuspensionRule, AppSuspensionSettings, ExecutableSelector},
    control::suspension::SuspensionController,
    process_values::ProcessInfo,
    runtime::observations::{CycleObservations, ObservationSources},
};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    time::Instant,
};
use windows_sys::Win32::System::{
    Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
};

#[derive(Debug, Default, PartialEq)]
struct Reads {
    session: usize,
    windows: usize,
    catalog: usize,
    metadata: Vec<u32>,
    images: Vec<u32>,
}

thread_local! {
    static ROWS: RefCell<Vec<ProcessInfo>> = const { RefCell::new(Vec::new()) };
    static VISIBLE: Cell<Option<u32>> = const { Cell::new(None) };
    static READS: RefCell<Reads> = RefCell::new(Reads::default());
}

// Keep counting outside the timed run. Both versions supply the same observations.
fn input<const CHECK: bool>(rows: &[ProcessInfo], visible: Option<u32>) -> CycleObservations {
    ROWS.set(rows.to_vec());
    VISIBLE.set(visible);
    CycleObservations::with_sources(ObservationSources {
        process_entries: || {
            if CHECK {
                READS.with_borrow_mut(|r| r.catalog += 1);
            }
            Ok(ROWS.take())
        },
        process_metadata: |p, _| {
            if CHECK {
                READS.with_borrow_mut(|r| r.metadata.push(p.id));
            }
        },
        enrich_process_path: |p| {
            if CHECK {
                READS.with_borrow_mut(|r| r.images.push(p.id));
            }
        },
        visible_window_process_ids: || {
            if CHECK {
                READS.with_borrow_mut(|r| r.windows += 1);
            }
            VISIBLE.get().map(|id| [id].into())
        },
        current_session_id: || {
            if CHECK {
                READS.with_borrow_mut(|r| r.session += 1);
            }
            Some(1)
        },
        process_session_id: |_| Some(1),
        service_process_ids: || Ok(Default::default()),
        active_audio_process_ids: || panic!("audio disabled"),
        ..Default::default()
    })
}

fn catalog(count: usize) -> Vec<ProcessInfo> {
    (0..count)
        .map(|row| {
            let group = row / 2;
            let name = if group % 10 == 9 {
                "other.exe"
            } else {
                "probe.exe"
            };
            ProcessInfo {
                id: u32::MAX - row as u32,
                name: name.into(),
                image_path: Some(format!(r"C:\Study\{group:04}\{name}").into()),
                creation_time: Some(100_000 + row as u64),
                parent_id: None,
                session_id: Some(1),
                user_name: None,
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
            }
        })
        .collect()
}

fn setting(key: &str) -> usize {
    std::env::var(key).unwrap().parse().unwrap()
}

#[test]
fn suspension_update_cost() {
    let create = |name| std::io::BufWriter::new(std::fs::File::create(name).unwrap());
    let mut checks = create("checks.txt");
    let mut out = create("passes.csv");
    writeln!(
        out,
        "pass,ns,cycles,cpu_100ns,allocations,requested_bytes,peak_live_bytes,elapsed_ns"
    )
    .unwrap();
    let count = setting("STUDY_COUNT");
    let warm = setting("STUDY_WARM");
    let passes = setting("STUDY_PASSES");
    let rows = catalog(count);
    let pids: Vec<_> = rows
        .iter()
        .filter(|p| p.name == "probe.exe")
        .map(|p| p.id)
        .collect();
    let running: Vec<_> = (0..count / 2)
        .filter(|g| g % 10 != 9)
        .map(|g| format!(r"C:\Study\{g:04}\probe.exe"))
        .collect();
    let expected = [0, 1].map(|step| {
        let mut grace = running.clone();
        grace.drain(step * 2..step * 2 + 2);
        AppSuspensionSnapshot {
            enabled: true,
            grace_apps: grace.len(),
            background_grace_apps: grace,
            running_apps: running.clone(),
            observed_rule_paths: Some(["probe.exe".to_owned()].into()),
            status: AppSuspensionStatus::Active,
            ..Default::default()
        }
    });
    let unknown = AppSuspensionSnapshot {
        enabled: true,
        status_unknown: true,
        running_apps: running,
        status: AppSuspensionStatus::VisibleWindowsUnknown,
        ..Default::default()
    };
    let disabled = AppSuspensionSnapshot::default();
    let mut settings = AppSuspensionSettings {
        enabled: true,
        background_delay_seconds: 86_400,
        suspendable_apps: vec![AppSuspensionRule {
            enabled: true,
            selector: ExecutableSelector::from_name("probe.exe").unwrap(),
            window_policy: None,
            network_wake_enabled: false,
            audio_wake_enabled: false,
            network_download_threshold_bytes: 0,
            network_download_threshold_unit: Default::default(),
            network_upload_threshold_bytes: 0,
            network_upload_threshold_unit: Default::default(),
        }],
        ..Default::default()
    };
    let guard = Default::default();
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut log = ActionLog::default();
    let mut update =
        |settings: &AppSuspensionSettings, phase: usize, observations: &mut CycleObservations| {
            manager.update(
                &mut controller,
                settings,
                &guard,
                true,
                true,
                Some(rows[4 * phase].id),
                &[],
                observations,
                &mut log,
            )
        };
    // A visible sibling and a focused sibling both exempt their entire path groups.
    for (phase, visible, snapshot) in [
        (0, Some(rows[2].id), &expected[0]),
        (1, Some(rows[6].id), &expected[1]),
        (0, None, &unknown),
        (0, Some(rows[2].id), &expected[0]),
        (0, None, &disabled),
    ] {
        settings.enabled = snapshot.enabled;
        let mut observations = input::<true>(&rows, visible);
        let result = update(&settings, phase, &mut observations);
        assert_eq!(&result, snapshot);
        let reads = READS.take();
        let expected_reads = if settings.enabled {
            Reads {
                session: 1,
                windows: 1,
                catalog: 1,
                metadata: pids.clone(),
                images: pids.clone(),
            }
        } else {
            Reads::default()
        };
        assert_eq!(reads, expected_reads);
        writeln!(checks, "{reads:?} {result:?}").unwrap();
    }
    settings.enabled = true;
    let epoch = Instant::now();
    for i in 0..warm + passes {
        let phase = i % 2;
        let mut observations = input::<false>(&rows, Some(rows[4 * phase + 2].id));
        let cpu = process_cpu_100ns();
        let ticks = cycles();
        before();
        let start = Instant::now();
        let result = std::hint::black_box(update(&settings, phase, &mut observations));
        let ns = start.elapsed().as_nanos();
        let (allocs, bytes, peak) = after();
        let ticks = cycles() - ticks;
        let cpu = process_cpu_100ns() - cpu;
        assert_eq!(result, expected[phase]);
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
    assert!(log.entries().is_empty());
    out.flush().unwrap();
    checks.flush().unwrap();
}
