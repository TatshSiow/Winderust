use crate::config::ExecutableIdentity;
use crate::foreground::process_list::{
    verified_process_executable_path, VERIFIED_PROCESS_PATH_LOOKUP,
};
use crate::platform::windows::executable_identity::WindowsIdentity;
use std::{
    hint::black_box,
    path::{Path, PathBuf},
};

#[derive(Copy, Clone, Debug)]
pub(crate) enum Metric {
    Catalog,
    Selection,
    Sampling,
    Evaluation,
    Grouping,
    Aggregation,
    Sample,
    Verification,
    Fallback,
    Equal,
    Different,
    Uncertain,
    Resolve,
    ForcedFailure,
    Ordinal,
    Delta,
    Count,
}
pub(crate) use Metric::*;
const WIDTH: usize = Count as usize;

#[derive(Copy, Clone, Debug, PartialEq)]
enum Case {
    Cached,
    FallbackOk,
    FallbackMissing,
    FallbackDifferent,
    Changed,
    CachedDifferent,
    Alias,
    OneSided,
    NoGeneration,
}

thread_local! {
    static TOTAL: RefCell<[u64;WIDTH]> = const { RefCell::new([0; WIDTH]) };
    static CENSUS: Cell<bool> = const { Cell::new(false) };
    static TIMERS: Cell<bool> = const { Cell::new(false) };
    static CASE: Cell<Case> = const { Cell::new(Case::Cached) };
    static SEEN: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn count(metric: Metric) {
    if CENSUS.get() {
        TOTAL.with_borrow_mut(|a| a[metric as usize] += 1);
    }
}

pub(crate) struct Span(Metric, Option<Instant>);

pub(crate) fn phase(metric: Metric) -> Span {
    count(metric);
    Span(metric, TIMERS.get().then(Instant::now))
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            let ns = start.elapsed().as_nanos() as u64;
            TOTAL.with_borrow_mut(|a| a[self.0 as usize] += ns);
        }
    }
}

pub(crate) fn comparison(result: (Option<bool>, bool)) -> (Option<bool>, bool) {
    count(match result.0 {
        Some(true) => Equal,
        Some(false) => Different,
        None => Uncertain,
    });
    result
}

pub(crate) fn resolve(path: &Path) -> std::io::Result<PathBuf> {
    count(Resolve);
    if CASE.get() == Case::OneSided && path.file_name().unwrap() == "PROBE.EXE" {
        count(ForcedFailure);
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    std::fs::canonicalize(path)
}

fn fallback(row: &ProcessInfo) -> Option<PathBuf> {
    count(Fallback);
    match CASE.get() {
        Case::FallbackOk => Some(PATH.into()),
        Case::FallbackMissing => None,
        Case::FallbackDifferent => Some(r"C:\Other\probe.exe".into()),
        Case::Changed => SEEN.with_borrow_mut(|seen| {
            let i = (row.id - 900_000) as usize;
            (!std::mem::replace(&mut seen[i], true)).then(|| PATH.into())
        }),
        _ => panic!("unexpected verified image fallback"),
    }
}

// Bundled calls avoid per-operation clock reads and keep the controls outside manager timing.
fn bulk<T>(n: usize, mut f: impl FnMut() -> T) -> f64 {
    for _ in 0..16 {
        black_box(f());
    }
    let start = Instant::now();
    for _ in 0..n {
        black_box(f());
    }
    start.elapsed().as_nanos() as f64 / n as f64
}

fn provider_controls(out: &mut impl Write, path: &Path, rows: &[ProcessInfo], trial: usize) {
    let alias = path.with_file_name("PROBE.EXE");
    let different = Path::new(r"C:\Other\probe.exe");
    let known = Path::new(PATH);
    for (case, left, right, expected, n) in [
        (Case::Cached, known, known, Some(true), 4096),
        (Case::CachedDifferent, known, different, Some(false), 4096),
        (Case::Alias, path, &alias, Some(true), 64),
        (Case::OneSided, path, &alias, None, 64),
    ] {
        CASE.set(case);
        let compare = || WindowsIdentity.try_same_path(black_box(left), black_box(right));
        assert_eq!(compare(), expected);
        writeln!(out, "{trial},path_{case:?},{n},{}", bulk(n, compare)).unwrap();
    }
    let mut row = rows[0].clone();
    for case in [Case::Cached, Case::FallbackOk, Case::FallbackMissing] {
        CASE.set(case);
        if case != Case::Cached {
            row.image_path = None;
        }
        let verify = || verified_process_executable_path(black_box(&row));
        assert_eq!(verify().is_some(), case != Case::FallbackMissing);
        writeln!(out, "{trial},image_{case:?},4096,{}", bulk(4096, verify)).unwrap();
    }
    let now = Instant::now();
    let a = ProcessCpuSample {
        sampled_at: now,
        cpu_time_100ns: 10,
    };
    let b = ProcessCpuSample {
        sampled_at: now + Duration::from_secs(1),
        cpu_time_100ns: 1_000,
    };
    let mut cpu = crate::cpu::process_cpu_usage_batch();
    let delta = || cpu(black_box(a), black_box(b));
    writeln!(out, "{trial},cpu_delta,4096,{}", bulk(4096, delta)).unwrap();
}

#[test]
fn resource_thresholds_update_cost() {
    use Case::*;
    let create = |name| std::io::BufWriter::new(std::fs::File::create(name).unwrap());
    let mut out = create("phases.csv");
    let mut controls = create("controls.csv");
    writeln!(out, "case,mode,trial,monitored,skipped,catalog,selection,sampling,evaluation,grouping,aggregation,sample,verification,fallback,equal,different,uncertain,resolve,forced_failure,ordinal,delta").unwrap();
    writeln!(controls, "trial,operation,repeats,ns_per_call").unwrap();
    let size = setting("STUDY_COUNT");
    let passes = setting("STUDY_PASSES");
    let local = PathBuf::from(std::env::var_os("STUDY_FILE").unwrap());
    let saved = VERIFIED_PROCESS_PATH_LOOKUP.replace(fallback);
    let guard = ProcessGuardSettings::default();
    let mut cases = [
        Cached,
        FallbackOk,
        FallbackMissing,
        FallbackDifferent,
        Changed,
        CachedDifferent,
        Alias,
        OneSided,
        NoGeneration,
    ];
    if setting("STUDY_REVERSE") == 1 {
        cases.reverse();
    }
    for case in cases {
        CASE.set(case);
        let mut rows = catalog(size);
        for row in rows.iter_mut().filter(|p| p.name == "probe.exe") {
            match case {
                FallbackOk | FallbackMissing | FallbackDifferent | Changed => row.image_path = None,
                CachedDifferent => row.image_path = Some(r"C:\Other\probe.exe".into()),
                Alias | OneSided => row.image_path = Some(local.with_file_name("PROBE.EXE")),
                NoGeneration => row.creation_time = None,
                Cached => {}
            }
        }
        let selected = if matches!(case, Alias | OneSided) {
            local.to_str().unwrap()
        } else {
            PATH
        };
        let mut settings = ResourceThresholdsSettings {
            enabled: true,
            sustained_seconds: 1,
            notify: true,
            rules: vec![
                ResourceThresholdsRule::new(selected.into()),
                ResourceThresholdsRule::with_selector(ResourceThresholdsSelector::ExactName {
                    executable_name: "probe.exe".into(),
                }),
            ],
        };
        for rule in &mut settings.rules {
            rule.memory.enabled = true;
        }
        let mut manager = ResourceThresholdsManager::default();
        let start = Instant::now();
        SEEN.set(vec![false; size]);
        let mut steady = None;
        for i in 0..3 + passes {
            let mut observations = input::<false>(Some(&rows));
            let tick = i as u64 + 1;
            FRAME.set(Some((start + Duration::from_secs(tick), tick, Load::Low)));
            SEEN.with_borrow_mut(|seen| seen.fill(false));
            CENSUS.set(i == 2);
            TIMERS.set(i > 2);
            TOTAL.set([0; WIDTH]);
            let (snapshot, events) =
                black_box(manager.update(&settings, &guard, true, &mut observations));
            CENSUS.set(false);
            TIMERS.set(false);
            assert!(events.is_empty() && snapshot.observation_known);
            if i == 1 {
                steady = Some(snapshot.clone());
            }
            if i < 2 {
                continue;
            }
            assert_eq!(Some(&snapshot), steady.as_ref());
            let mode = if i == 2 { "calls" } else { "ns" };
            write!(
                out,
                "{case:?},{mode},{},{},{}",
                i - 2,
                snapshot.monitored_processes,
                snapshot.skipped_processes
            )
            .unwrap();
            for value in TOTAL.take() {
                write!(out, ",{value}").unwrap();
            }
            writeln!(out).unwrap();
        }
    }
    let rows = catalog(size);
    for trial in 0..passes {
        provider_controls(&mut controls, &local, &rows, trial);
    }
    VERIFIED_PROCESS_PATH_LOOKUP.set(saved);
    out.flush().unwrap();
    controls.flush().unwrap();
}
