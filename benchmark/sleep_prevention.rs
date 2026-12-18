//! Injected only in the exported manager. All requests use a fake platform.
use super::{SleepPreventionEnvironment, SleepPreventionManager, SleepPreventionSnapshot};
use crate::{
    action_log::ActionLog,
    config::{ExecutableSelector, Settings, SleepPreventionRule},
    control::sleep_prevention::SleepPreventionController,
    platform::windows::sleep_prevention::{
        RequestKind, SleepPreventionError, SleepPreventionPlatform,
    },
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
    catalog: usize,
    session: usize,
    metadata: Vec<u32>,
    images: Vec<u32>,
}

#[derive(Debug, Copy, Clone, PartialEq)]
enum Request {
    Create,
    Set(RequestKind),
    Clear(RequestKind),
    Close,
}

thread_local! {
    static ROWS: RefCell<Option<Vec<ProcessInfo>>> = const { RefCell::new(None) };
    static CHECK: Cell<bool> = const { Cell::new(false) };
    static READS: RefCell<Reads> = RefCell::new(Reads::default());
    static REQUESTS: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn unexpected_handle() -> windows_sys::Win32::Foundation::HANDLE {
    panic!("unexpected native handle acquisition")
}

pub(crate) fn session() -> Option<u32> {
    if CHECK.get() {
        READS.with_borrow_mut(|r| r.session += 1);
    }
    Some(1)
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
        current_session_id: session,
        process_session_id: |_| session(),
        is_helper_process: crate::backend::is_helper_process,
        process_ancestry: |_| panic!("unexpected ancestry"),
        verified_path: |_| panic!("unexpected path query"),
        observed_process_executable_path: |_| panic!("unexpected executable query"),
        priority_path_match: |_, _| panic!("unexpected priority match"),
        process_cpu_times: |_| panic!("unexpected CPU query"),
        logical_processor_count: || panic!("unexpected processor query"),
        foreground_process_id: || panic!("unexpected focus query"),
        process_from_id: |_| panic!("unexpected PID query"),
        visible_window_process_ids: || panic!("unexpected window query"),
        top_level_window_process_ids: || panic!("unexpected window query"),
        cpu_topology: || panic!("unexpected topology query"),
        service_process_ids: || panic!("unexpected service query"),
        active_audio_process_ids: || panic!("unexpected audio query"),
    })
}

struct Platform;
struct Handle;

impl Drop for Handle {
    fn drop(&mut self) {
        REQUESTS.with_borrow_mut(|r| r.push(Request::Close));
    }
}

impl SleepPreventionPlatform for Platform {
    type Handle = Handle;

    fn create(&self, _: &str) -> Result<Handle, SleepPreventionError> {
        REQUESTS.with_borrow_mut(|r| r.push(Request::Create));
        Ok(Handle)
    }

    fn set(&self, _: &Handle, kind: RequestKind) -> Result<(), SleepPreventionError> {
        REQUESTS.with_borrow_mut(|r| r.push(Request::Set(kind)));
        Ok(())
    }

    fn clear(&self, _: &Handle, kind: RequestKind) -> Result<(), SleepPreventionError> {
        REQUESTS.with_borrow_mut(|r| r.push(Request::Clear(kind)));
        Ok(())
    }
}

fn catalog(count: usize) -> Vec<ProcessInfo> {
    (0..count)
        .map(|row| {
            let group = row / 2;
            let name = match group % 10 {
                _ if group == 0 => "video.exe",
                9 => "other.exe",
                _ => "probe.exe",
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
fn sleep_prevention_update_cost() {
    use Request::{Clear, Close, Create, Set};
    use RequestKind::{Display, System};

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
    let generation = |n: usize| (rows[n].id, rows[n].creation_time.unwrap());
    let (a, b, worker) = (generation(0), generation(1), generation(2));
    let stale = (b.0, b.1 - 1);
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.general.allow_cross_session_process_control = false;
    settings.sleep_prevention.rules = vec![
        SleepPreventionRule {
            enabled: true,
            selector: ExecutableSelector::from_name("probe.exe").unwrap(),
            keep_display_on: false,
        },
        SleepPreventionRule {
            enabled: true,
            selector: r"C:\Study\0000\video.exe".into(),
            keep_display_on: true,
        },
    ];
    let mut manager = SleepPreventionManager::default();
    let mut controller = SleepPreventionController::new(Platform);
    let mut log = ActionLog::default();
    let mut update =
        |settings: &Settings, watcher, frozen: &[(u32, u64)], obs: &mut CycleObservations| {
            manager.update(
                &mut controller,
                settings,
                SleepPreventionEnvironment {
                    windows_event_watcher_active: watcher,
                    suspended_instances: frozen,
                },
                obs,
                &mut log,
            )
        };

    // Assert each outcome independently, then compare ordered transcripts across builds.
    let mut verify = |data: Option<&[ProcessInfo]>,
                      enabled: bool,
                      watcher: bool,
                      frozen: &[(u32, u64)],
                      matched: usize,
                      active: (bool, bool),
                      requests: &[Request]| {
        settings.sleep_prevention.enabled = enabled;
        let result = update(&settings, watcher, frozen, &mut input::<true>(data));
        let reads = READS.take();
        let effects = REQUESTS.take();
        let scan = enabled && watcher;
        let pids: Vec<_> = data
            .unwrap_or_default()
            .iter()
            .filter(|p| scan && p.name != "other.exe")
            .map(|p| p.id)
            .collect();
        assert_eq!(
            reads,
            Reads {
                catalog: usize::from(scan),
                session: usize::from(!pids.is_empty()),
                metadata: pids.clone(),
                images: pids,
            }
        );
        assert_eq!(effects, requests);
        let known = !enabled || (watcher && data.is_some());
        assert_eq!(
            result,
            SleepPreventionSnapshot {
                enabled,
                observation_known: known,
                matched_rules: if matched == 0 { 0 } else { 2 },
                matched_processes: matched,
                system_requested: active.0,
                display_requested: active.1,
                failed_actions: usize::from(!known),
                last_error: (!known).then(|| result.last_error.clone().unwrap()),
                ..Default::default()
            }
        );
        writeln!(checks, "{frozen:?} {reads:?} {effects:?} {result:?}").unwrap();
        result
    };
    let off = (false, false);
    let system = (true, false);
    let both = (true, true);
    let start = &[Create, Set(System), Set(Display)];
    let stop = &[Clear(Display), Clear(System), Close];
    let small = Some(&rows[..3]);
    verify(small, false, true, &[], 0, off, &[]);
    verify(Some(&rows[18..20]), true, true, &[], 0, off, &[]);
    verify(None, true, true, &[], 0, off, &[]);
    verify(small, true, true, &[], 3, both, start);
    verify(small, true, true, &[a, stale], 3, both, &[]);
    verify(small, true, true, &[a, b], 3, system, &[Clear(Display)]);
    verify(None, true, true, &[], 3, system, &[]);
    verify(small, true, true, &[], 3, both, &[Set(Display)]);
    verify(small, true, true, &[a, b, worker], 3, off, stop);
    verify(None, true, true, &[], 3, off, &[]);
    verify(small, true, true, &[], 3, both, start);
    verify(small, true, false, &[], 3, off, stop);
    verify(small, true, true, &[], 3, off, &[]);
    let mut reused = rows[..3].to_vec();
    reused[0].creation_time = Some(a.1 + 1);
    verify(Some(&reused), true, true, &[a], 3, both, start);
    verify(small, false, true, &[], 0, off, stop);
    let eligible = count * 9 / 10;
    let expected = verify(Some(&rows), true, true, &[a], eligible, both, start);
    verify(Some(&rows), true, true, &[b], eligible, both, &[]);
    checks.flush().unwrap();

    // Alternate the frozen sibling. Each pass still needs both accepted counts.
    let epoch = Instant::now();
    for i in 0..warm + passes {
        let mut observations = input::<false>(Some(&rows));
        let frozen = [[a], [b]][i % 2];
        let cpu = process_cpu_100ns();
        let ticks = cycles();
        before();
        let start = Instant::now();
        let result = std::hint::black_box(update(&settings, true, &frozen, &mut observations));
        let ns = start.elapsed().as_nanos();
        let (allocs, bytes, peak) = after();
        let ticks = cycles() - ticks;
        let cpu = process_cpu_100ns() - cpu;
        assert_eq!(result, expected);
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
    assert!(REQUESTS.take().is_empty());
    controller.shutdown().unwrap();
    assert_eq!(REQUESTS.take(), stop.as_slice());
    out.flush().unwrap();
}
