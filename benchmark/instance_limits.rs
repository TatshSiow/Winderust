//! Injected into an export only. No process lookup, mutation or notification.
use crate::{
    config::{
        ExecutableSelector, InstanceLimitsRule, InstanceLimitsSettings, ProcessGuardSettings,
    },
    control::instance_limits::{Member, MembershipObservation},
    features::watchdog::instance_limits::InstanceLimitsEvent,
    win_util::WinHandle,
};
use std::{
    cell::RefCell,
    fs::File,
    io::Write,
    os::windows::{fs::OpenOptionsExt, io::IntoRawHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    Threading::{GetCurrentProcess, GetCurrentThread, GetProcessHandleCount},
    WindowsProgramming::QueryThreadCycleTime,
};

thread_local! {
    static BATCH: RefCell<Option<Vec<MembershipObservation>>> = const { RefCell::new(None) };
}

pub(crate) fn take_batch() -> Vec<MembershipObservation> {
    BATCH.take().expect("expected exactly one count catalog")
}

fn handles() -> u32 {
    let mut n = 0;
    // SAFETY: the current-process pseudo-handle is borrowed and n is writable.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    assert_ne!(ok, 0);
    n
}

const EXACT: &str = r"C:\Game\game.exe";
fn batch(file: &File, n: usize) -> Vec<MembershipObservation> {
    let member = |row: usize, path: String| Member {
        id: 900_000 + row as u32,
        creation_time: 5000 + row as u64,
        path,
        // A duplicated read-only file stands in for each retained observation handle.
        process: WinHandle::new(file.try_clone().unwrap().into_raw_handle()),
    };
    let split = n / 2;
    vec![
        MembershipObservation::Complete((0..split).map(|i| member(i, EXACT.into())).collect()),
        MembershipObservation::Complete(
            (split..n)
                .map(|i| member(i, format!(r"C:\Program{}\worker.exe", i % 4)))
                .collect(),
        ),
    ]
}

fn setting(key: &str) -> usize {
    std::env::var(key).unwrap().parse().unwrap()
}

#[test]
fn instance_limits_update_cost() {
    use MembershipObservation::{Complete, Conflict, Incomplete, Unavailable};
    let count = setting("STUDY_COUNT");
    let warm = setting("STUDY_WARM");
    let passes = setting("STUDY_PASSES");
    let file = File::open(std::env::current_exe().unwrap()).unwrap();
    let mut checks = std::io::BufWriter::new(File::create("checks.txt").unwrap());
    let mut out = std::io::BufWriter::new(File::create("passes.csv").unwrap());
    writeln!(
        out,
        "pass,ns,cycles,cpu_100ns,allocations,requested_bytes,peak_live_bytes,elapsed_ns"
    )
    .unwrap();
    let settings = InstanceLimitsSettings {
        enabled: true,
        notify: true,
        rules: vec![
            InstanceLimitsRule::new(EXACT.into()),
            InstanceLimitsRule::with_selector(ExecutableSelector::ExactName {
                executable_name: "worker.exe".into(),
            }),
        ],
    };
    let guard = ProcessGuardSettings::default();
    let selectors: Vec<_> = settings.rules.iter().map(|rule| &rule.selector).collect();
    let mut policy = StudyPolicy::default();
    policy.sync(&settings, true);
    let epoch = Instant::now();
    let mut update = |second: u64| {
        let counts = collect_selectors(&selectors, &guard);
        let events = observe(&mut policy, &counts, epoch + Duration::from_secs(second));
        (counts, events)
    };
    // A process-wide total can change when Windows initializes unrelated handles.
    // An exclusive file remains locked until every duplicate from this batch closes.
    let mut exclusive = File::options();
    exclusive.read(true).share_mode(0);
    let sentinel = "batch.lock";
    File::create_new(sentinel).unwrap();
    let mut trend = std::io::BufWriter::new(File::create("handles.csv").unwrap());
    writeln!(trend, "phase,pass,handles").unwrap();
    for second in 0..10 {
        let file = exclusive.open(sentinel).unwrap();
        let rows = match second {
            1 | 7 => {
                let mut rows = batch(&file, count);
                let index = usize::from(second == 7);
                let Complete(mut members) = rows.remove(index) else {
                    unreachable!()
                };
                if second == 7 {
                    // An unreadable installation must stay uncertain even with no observed rows.
                    members.retain(|member| member.path != r"C:\Program3\worker.exe");
                }
                rows.insert(
                    index,
                    Incomplete {
                        members,
                        reason: "partial".into(),
                    },
                );
                rows
            }
            2 => vec![
                Unavailable {
                    reason: "missing".into(),
                },
                Conflict,
            ],
            3 | 4 => vec![Complete(Vec::new()), Complete(Vec::new())],
            _ => batch(&file, count),
        };
        drop(file);
        if !matches!(second, 2..=4) {
            assert_eq!(
                exclusive.open(sentinel).unwrap_err().raw_os_error(),
                Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32),
                "expected sharing violation while duplicates are held"
            );
        }
        BATCH.set(Some(rows));
        let (counts, events) = update(second);
        assert!(BATCH.with_borrow(Option::is_none));
        drop(
            exclusive
                .open(sentinel)
                .expect("observation handle retained after projection"),
        );
        writeln!(trend, "check,{second},{}", handles()).unwrap();
        assert_eq!(counts.len(), 2);
        for values in counts {
            writeln!(checks, "{second} {:?} {:?}", values.present, values.absent).unwrap();
        }
        for event in &events {
            writeln!(
                checks,
                "{second} {:?} {} {}",
                event.event, event.path, event.count
            )
            .unwrap();
        }
        let total = |predicate: fn(&InstanceLimitsEvent) -> bool| {
            events.iter().filter(|e| predicate(&e.event)).count()
        };
        assert_eq!(
            total(|e| matches!(e, InstanceLimitsEvent::Error(0, _))),
            usize::from(matches!(second, 1 | 2))
        );
        assert_eq!(
            total(|e| matches!(e, InstanceLimitsEvent::Error(1, _))),
            if matches!(second, 2 | 7) { 4 } else { 0 }
        );
        if second == 7 {
            for installation in 0..4 {
                let path = format!(r"C:\Program{installation}\worker.exe");
                let lower_bound = if installation == 3 {
                    0
                } else {
                    (count / 2..count)
                        .filter(|row| row % 4 == installation)
                        .count() as u32
                };
                assert!(events.iter().any(|entry| {
                    entry.path == path
                        && entry.count == lower_bound
                        && matches!(&entry.event, InstanceLimitsEvent::Error(1, reason) if reason == "partial")
                }));
            }
        }
        let fired = if matches!(second, 1 | 6) { 5 } else { 0 };
        assert_eq!(
            total(|e| matches!(e, InstanceLimitsEvent::Excess(_))),
            fired
        );
        assert_eq!(
            total(|e| matches!(e, InstanceLimitsEvent::Notify(_))),
            fired
        );
        assert_eq!(
            total(|e| matches!(e, InstanceLimitsEvent::Recovered(_))),
            if second == 4 { 5 } else { 0 }
        );
    }
    checks.flush().unwrap();

    let epoch = Instant::now();
    for i in 0..warm + passes {
        BATCH.set(Some(batch(&file, count)));
        let cpu = process_cpu_100ns();
        let ticks = cycles();
        before();
        let start = Instant::now();
        let (counts, events) = std::hint::black_box(update(10 + i as u64));
        let ns = start.elapsed().as_nanos();
        let (allocs, bytes, peak) = after();
        let ticks = cycles() - ticks;
        let cpu = process_cpu_100ns() - cpu;
        assert!(BATCH.with_borrow(Option::is_none));
        writeln!(trend, "steady,{i},{}", handles()).unwrap();
        assert!(events.is_empty());
        assert_eq!(counts[0].present.len(), 1);
        assert_eq!(counts[1].present.len(), 4);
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
    trend.flush().unwrap();
    out.flush().unwrap();
}
