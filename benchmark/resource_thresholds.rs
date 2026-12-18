//! Injected only in a Git export. The manager returns intents, never dispatched here.
use super::ResourceThresholdsManager;
use crate::{
    config::{
        ProcessGuardSettings, ResourceThresholdsAction, ResourceThresholdsMetric,
        ResourceThresholdsRule, ResourceThresholdsSelector, ResourceThresholdsSettings,
    },
    foreground::ProcessResourceSampling,
    metric_values::MemoryUsageSnapshot,
    process_values::{ProcessCpuSample, ProcessInfo, ProcessResourceSample},
    runtime::observations::{CycleObservations, ObservationSources},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io::Write,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
};

#[derive(Debug, Default, PartialEq)]
struct Reads {
    catalog: usize,
    metadata: Vec<u32>,
    images: Vec<u32>,
    batches: Vec<bool>,
    sampled: Vec<u32>,
    memory: usize,
    processors: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Load {
    Low,
    High,
    Stale,
    Missing,
}

thread_local! {
    static ROWS: RefCell<Option<Vec<ProcessInfo>>> = const { RefCell::new(None) };
    static CHECK: Cell<bool> = const { Cell::new(false) };
    static READS: RefCell<Reads> = RefCell::new(Reads::default());
    static FRAME: Cell<Option<(Instant, u64, Load)>> = const { Cell::new(None) };
}

pub(crate) fn unexpected_handle() -> windows_sys::Win32::Foundation::HANDLE {
    panic!("unexpected native handle acquisition")
}

pub(crate) fn now() -> Instant {
    FRAME.get().unwrap().0
}

pub(crate) fn processors() -> usize {
    if CHECK.get() {
        READS.with_borrow_mut(|r| r.processors += 1);
    }
    8
}

pub(crate) fn memory() -> MemoryUsageSnapshot {
    if CHECK.get() {
        READS.with_borrow_mut(|r| r.memory += 1);
    }
    MemoryUsageSnapshot {
        total_physical_bytes: Some(1_000_000_000),
        ..Default::default()
    }
}

pub(crate) fn samples<'a>(
    rows: impl IntoIterator<Item = &'a ProcessInfo>,
    sampling: ProcessResourceSampling,
) -> BTreeMap<u32, ProcessResourceSample> {
    let (sampled_at, tick, load) = FRAME.get().unwrap();
    let with_memory = match sampling {
        ProcessResourceSampling::CpuOnly => false,
        ProcessResourceSampling::CpuAndMemory => true,
        ProcessResourceSampling::WithEfficiencyMode => panic!("unexpected efficiency query"),
    };
    let check = CHECK.get();
    if check {
        READS.with_borrow_mut(|r| r.batches.push(with_memory));
    }
    rows.into_iter()
        .enumerate()
        .filter_map(|(i, row)| {
            if check {
                READS.with_borrow_mut(|r| r.sampled.push(row.id));
            }
            if i == 0 && load == Load::Missing {
                return None;
            }
            let creation_time = row.creation_time? + u64::from(i == 0 && load == Load::Stale);
            Some((
                row.id,
                ProcessResourceSample {
                    creation_time,
                    cpu: ProcessCpuSample {
                        cpu_time_100ns: tick,
                        sampled_at,
                    },
                    working_set_bytes: with_memory.then_some(if load == Load::Low {
                        1_000
                    } else {
                        400_000_000
                    }),
                    private_commit_bytes: None,
                    efficiency_mode: None,
                },
            ))
        })
        .collect()
}

fn input<const VERIFY: bool>(rows: Option<&[ProcessInfo]>) -> CycleObservations {
    ROWS.set(rows.map(<[_]>::to_vec));
    CHECK.set(VERIFY);
    CycleObservations::with_sources(ObservationSources {
        process_entries: || {
            if VERIFY {
                READS.with_borrow_mut(|r| r.catalog += 1);
            }
            ROWS.take().ok_or_else(|| "catalog unavailable".into())
        },
        process_metadata: |p, _| {
            if VERIFY {
                READS.with_borrow_mut(|r| r.metadata.push(p.id));
            }
        },
        enrich_process_path: |p| {
            if VERIFY {
                READS.with_borrow_mut(|r| r.images.push(p.id));
            }
        },
        current_process_id: std::process::id,
        current_session_id: || panic!("unexpected session"),
        process_session_id: |_| panic!("unexpected session"),
        is_helper_process: crate::backend::is_helper_process,
        process_ancestry: |_| panic!("unexpected ancestry"),
        verified_path: |_| panic!("unexpected path query"),
        observed_process_executable_path: |_| panic!("unexpected executable query"),
        priority_path_match: |_, _| panic!("unexpected priority match"),
        process_cpu_times: |_| panic!("unexpected CPU query"),
        logical_processor_count: processors,
        foreground_process_id: || panic!("unexpected focus query"),
        process_from_id: |_| panic!("unexpected PID query"),
        visible_window_process_ids: || panic!("unexpected window query"),
        top_level_window_process_ids: || panic!("unexpected window query"),
        cpu_topology: || panic!("unexpected topology query"),
        service_process_ids: || panic!("unexpected service query"),
        active_audio_process_ids: || panic!("unexpected audio query"),
    })
}

const PATH: &str = r"C:\Study\probe.exe";

fn catalog(count: usize) -> Vec<ProcessInfo> {
    (0..count)
        .map(|row| {
            let name = if row % 10 == 9 {
                "other.exe"
            } else {
                "probe.exe"
            };
            ProcessInfo {
                id: 900_000 + row as u32,
                name: name.into(),
                image_path: Some(format!(r"C:\Study\{name}").into()),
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
fn resource_thresholds_update_cost() {
    use Load::*;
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
    let guard = ProcessGuardSettings::default();
    let mut settings = ResourceThresholdsSettings {
        enabled: true,
        sustained_seconds: 1,
        notify: true,
        rules: vec![
            ResourceThresholdsRule::new(PATH.into()),
            ResourceThresholdsRule::with_selector(ResourceThresholdsSelector::ExactName {
                executable_name: "probe.exe".into(),
            }),
        ],
    };
    for rule in &mut settings.rules {
        rule.memory.enabled = true;
        rule.memory.warning.action = ResourceThresholdsAction::TrimMemory;
    }
    let mut cpu = settings.clone();
    for rule in &mut cpu.rules {
        rule.memory.enabled = false;
    }
    let mut manager = ResourceThresholdsManager::default();
    let start = Instant::now();
    let mut tick = 0;
    let mut verify = |data: Option<&[ProcessInfo]>,
                      enabled: bool,
                      memory: bool,
                      load: Load,
                      processors,
                      fired| {
        tick += 1;
        FRAME.set(Some((start + Duration::from_secs(tick), tick, load)));
        let (snapshot, events) = manager.update(
            if memory { &settings } else { &cpu },
            &guard,
            enabled,
            &mut input::<true>(data),
        );
        let reads = READS.take();
        let candidates: Vec<_> = data
            .unwrap_or_default()
            .iter()
            .filter(|p| enabled && p.name == "probe.exe")
            .collect();
        let ids: Vec<_> = candidates.iter().map(|p| p.id).collect();
        assert_eq!(
            reads,
            Reads {
                catalog: usize::from(enabled),
                metadata: ids.clone(),
                images: ids.clone(),
                batches: if enabled && data.is_some() {
                    vec![memory]
                } else {
                    vec![]
                },
                sampled: ids,
                memory: usize::from(memory && !candidates.is_empty()),
                processors,
            }
        );
        assert_eq!(snapshot.observation_known, enabled && data.is_some());
        assert_eq!(snapshot.last_error.is_some(), enabled && data.is_none());
        let incomplete = matches!(load, Stale | Missing);
        assert_eq!(
            snapshot.monitored_processes,
            if incomplete { 0 } else { candidates.len() }
        );
        if incomplete {
            assert_eq!(snapshot.skipped_processes, candidates.len());
        }
        assert_eq!(events.len(), if fired { 2 } else { 0 });
        writeln!(checks, "{load:?} {reads:?} {snapshot:?}").unwrap();
        for (index, event) in events.into_iter().enumerate() {
            assert_eq!(event.rule_index, index);
            assert_eq!(event.name, if index == 0 { "probe.exe" } else { PATH });
            assert_eq!(event.metric, ResourceThresholdsMetric::MemoryPercent);
            assert_eq!(event.value, 80.0);
            assert!(!event.critical && event.notify && event.process_id.is_none());
            assert_eq!(event.response, settings.rules[index].memory.warning);
            assert_eq!(event.process_count, candidates.len());
            assert_eq!(event.targets.len(), candidates.len());
            for (target, expected) in event.targets.iter().zip(&candidates) {
                assert_eq!(target.id, expected.id);
                assert_eq!(Some(target.creation_time), expected.creation_time);
                assert_eq!(Some(&target.executable_path), expected.image_path.as_ref());
                assert_eq!(target.name, expected.name);
                assert_eq!(target.session_id, expected.session_id);
                assert_eq!(target.is_service_account, expected.is_service_account);
            }
            writeln!(checks, "{index} {:?} {:?}", event.response, event.targets).unwrap();
        }
        snapshot
    };
    let pair = Some(&rows[..2]);
    verify(pair, false, true, Low, 0, false);
    verify(None, true, true, Low, 0, false);
    verify(Some(&rows[9..10]), true, true, Low, 0, false);
    verify(pair, true, false, Low, 0, false);
    verify(pair, true, false, Low, 1, false);
    verify(pair, true, true, High, 0, false);
    verify(pair, true, true, Stale, 0, false);
    verify(pair, true, true, High, 0, false);
    verify(pair, true, true, Missing, 0, false);
    verify(pair, true, true, High, 0, false);
    verify(pair, true, true, High, 1, true);
    verify(pair, true, true, High, 1, false);
    verify(pair, false, true, Low, 0, false);
    verify(Some(&rows), true, true, Low, 0, false);
    let expected = verify(Some(&rows), true, true, Low, 1, false);
    assert_eq!(expected.alerting_processes + expected.skipped_processes, 0);
    checks.flush().unwrap();

    let epoch = Instant::now();
    for i in 0..warm + passes {
        let mut observations = input::<false>(Some(&rows));
        tick += 1;
        FRAME.set(Some((start + Duration::from_secs(tick), tick, Low)));
        let cpu = process_cpu_100ns();
        let ticks = cycles();
        before();
        let start = Instant::now();
        let (actual, events) =
            std::hint::black_box(manager.update(&settings, &guard, true, &mut observations));
        let ns = start.elapsed().as_nanos();
        let (allocs, bytes, peak) = after();
        let ticks = cycles() - ticks;
        let cpu = process_cpu_100ns() - cpu;
        assert_eq!(actual, expected);
        assert!(events.is_empty());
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
}
