//! Archive-only selection replay. The runner replaces all five controller entry points.
use super::RuntimeCore;
use crate::{
    config::{
        ExecutableSelector, ProcessDynamicPriorityBoostSetting as Boost, ProcessExclusionRule,
        ProcessGpuPrioritySetting as Gpu, ProcessIoPrioritySetting as Io,
        ProcessMemoryPrioritySetting as Memory, ProcessThreadPrioritySetting as Thread, Settings,
    },
    process_values::{ProcessControlError as Error, ProcessInfo},
    rules::{execution_failure_suppression_threshold, set_execution_failure_suppression_threshold},
    runtime::observations::{CycleObservations, ObservationSources},
};
use std::{
    cell::RefCell,
    fmt::Write,
    time::{Duration, Instant},
};

thread_local! {
    static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static FAILURE: RefCell<Option<Error>> = const { RefCell::new(None) };
}

pub(crate) fn dispatch(claim: &impl std::fmt::Debug, cross_session: bool) -> Result<(), Error> {
    CALLS.with_borrow_mut(|calls| calls.push(format!("{claim:?} cross={cross_session}")));
    FAILURE.with_borrow(|error| error.clone().map_or(Ok(()), Err))
}

const A: u32 = u32::MAX;
const B: u32 = A - 2;
const C: u32 = A - 4;

fn observations(case: &str) -> CycleObservations {
    let mut sources = ObservationSources {
        process_entries: || {
            let row = |id, name: &str, parent| ProcessInfo {
                creation_time: Some(u64::MAX - u64::from(id)),
                image_path: Some(format!(r"C:\Replay\{name}").into()),
                session_id: Some(1),
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
                ..ProcessInfo::from_entry(id, parent, name.into())
            };
            Ok(vec![
                row(A, "first.exe", 0),
                row(B, "second.exe", 0),
                row(C, "third.exe", 0),
                row(A - 6, "child.exe", A),
                row(A - 8, "first.exe", 0),
                ProcessInfo {
                    can_set_information: false,
                    ..row(A - 10, "thread.exe", 0)
                },
                ProcessInfo {
                    creation_time: None,
                    ..row(A - 12, "unknown.exe", 0)
                },
                row(A - 14, "winlogon.exe", 0),
                row(0, "zero.exe", 0),
            ])
        },
        process_metadata: |_, _| {},
        enrich_process_path: |_| {},
        foreground_process_id: || Some(A),
        visible_window_process_ids: || Some([B].into()),
        current_session_id: || Some(1),
        process_session_id: |_| None,
        service_process_ids: || Ok(Default::default()),
        priority_path_match: |a, b| (a == b, true),
        ..Default::default()
    };
    match case {
        "second" => sources.foreground_process_id = || Some(B),
        "override" | "services" => sources.foreground_process_id = || Some(C),
        "no-focus" | "same" | "late-rule" | "late-preserve" => {
            sources.foreground_process_id = || None
        }
        "unverified" => sources.foreground_process_id = || Some(A - 12),
        "session" => sources.current_session_id = || None,
        "catalog" => sources.process_entries = || Err("catalog unavailable".into()),
        "windows" => sources.visible_window_process_ids = || None,
        "hidden" => sources.visible_window_process_ids = || Some(Default::default()),
        _ => {}
    }
    if case == "services" {
        sources.service_process_ids = || Err("services unavailable".into());
    }
    CycleObservations::with_sources(sources)
}

fn settings(case: &str) -> Settings {
    let mut s = Settings::default();
    s.general.enabled = case != "master-off";
    s.general.allow_cross_session_process_control = !matches!(case, "local-only" | "session");
    let same = matches!(case, "same" | "late-rule" | "late-preserve");
    let mut rules = Vec::new();
    if matches!(case, "excluded" | "override" | "late-rule" | "services") {
        let mut rule = ProcessExclusionRule {
            selector: ExecutableSelector::from_name("third.exe").unwrap(),
            ..Default::default()
        };
        if case != "excluded" {
            rule.dynamic_priority_boost_foreground = Some(Boost::Enabled);
            rule.io_foreground_priority = Some(Io::Low);
            rule.gpu_foreground_priority = Some(Gpu::BelowNormal);
            rule.memory_foreground_priority = Some(Memory::Medium);
            rule.thread_foreground_priority = Some(Thread::AboveNormal);
        }
        rules.push(rule);
    }
    macro_rules! configure {
        ($policy:expr) => {{
            let p = &mut $policy;
            p.enabled = case != "off";
            p.foreground_detection_enabled = case != "background";
            p.visible_window_detection_enabled = case != "background" && !same;
            p.child_protection.focused_app_children = !same;
            p.exclusions = rules.clone();
            p
        }};
        ($field:ident, $kind:ident, $visible:ident, $background:ident) => {{
            let p = configure!(s.$field);
            p.background_priority = $kind::$background;
            p.foreground_priority = if same {
                p.background_priority
            } else {
                $kind::Normal
            };
            p.visible_window_priority = $kind::$visible;
            p.preserve_foreground_priority = !same;
            p.preserve_visible_window_priority = false;
            p.preserve_background_priority = !same || case == "late-preserve";
        }};
    }
    configure!(io_priority, Io, Low, VeryLow);
    configure!(gpu_priority, Gpu, BelowNormal, Idle);
    configure!(thread_priority, Thread, BelowNormal, Lowest);
    configure!(memory_priority, Memory, Medium, Low);
    let p = configure!(s.dynamic_priority_boost);
    p.foreground_boost = if same {
        Boost::Disabled
    } else {
        Boost::Enabled
    };
    p.visible_window_boost = Boost::Enabled;
    p.background_boost = Boost::Disabled;
    s
}

#[test]
fn compare_priority_selection() {
    let mut out = String::from("case\tlimit\tstep\tinput\tfailure\tboost\tio\tgpu\tthread\tmemory\tverify_ms\treused\tclaims\n");
    let start = Instant::now();
    let prior = execution_failure_suppression_threshold();
    let mut replay = |label: &str, limit: u8, passes: Vec<(&str, Option<Error>)>| {
        let mut runner = RuntimeCore::default();
        set_execution_failure_suppression_threshold(limit);
        let mut initial_claims = None;
        for (step, (case, error)) in passes.into_iter().enumerate() {
            let s = settings(case);
            let wait = case == "power";
            let focus_only = label == "focus" && step > 0;
            let mut obs = observations(case);
            obs.set_reuse_priority_checks(focus_only);
            FAILURE.set(error.clone());
            let boost = runner.run_dynamic_priority_boost_update(&s, wait, &mut obs);
            let io = runner.run_io_priority_update(&s, wait, &mut obs);
            let gpu = runner.run_gpu_priority_update(&s, wait, &mut obs);
            let (thread, due) = runner.run_thread_priority_update(
                &s,
                wait,
                &mut obs,
                start + Duration::from_millis(50 * step as u64),
                focus_only,
            );
            let memory = runner.run_memory_priority_update(&s, wait, &mut obs);
            let verify = due.map(|at| at.duration_since(start).as_millis());
            let reused = obs.priority_check_reused();
            let calls = CALLS.take();
            if case == "tiers" && step == 0 {
                for name in [
                    "DynamicPriorityBoost",
                    "IoPriority",
                    "GpuPriority",
                    "ThreadPriority",
                    "MemoryPriority",
                ] {
                    assert!(
                        calls.iter().any(|c| c.starts_with(name)),
                        "No {name} dispatch"
                    );
                }
            }
            if matches!(label, "identity" | "recovery") {
                assert_eq!(initial_claims.get_or_insert_with(|| calls.clone()), &calls);
                assert!(boost.auto_excluded_processes.is_empty());
                assert!(io.auto_excluded_processes.is_empty());
                assert!(gpu.auto_excluded_processes.is_empty());
                assert!(memory.auto_excluded_processes.is_empty());
                assert!(thread.auto_excluded_processes.is_empty());
            }
            if matches!(
                case,
                "power"
                    | "master-off"
                    | "off"
                    | "no-focus"
                    | "unverified"
                    | "session"
                    | "catalog"
                    | "windows"
                    | "late-rule"
            ) {
                assert!(calls.is_empty(), "{case}: {calls:?}");
            }
            writeln!(out,"{label}\t{limit}\t{step}\t{case}\t{error:?}\t{boost:?}\t{io:?}\t{gpu:?}\t{thread:?}\t{memory:?}\t{verify:?}\t{reused}\t{}",calls.join(" | ")).unwrap();
        }
    };
    for case in [
        "tiers",
        "off",
        "master-off",
        "power",
        "background",
        "hidden",
        "local-only",
        "no-focus",
        "unverified",
        "session",
        "catalog",
        "windows",
        "services",
        "same",
        "late-rule",
        "late-preserve",
        "excluded",
        "override",
    ] {
        replay(case, 3, vec![(case, None)]);
    }
    replay(
        "focus",
        3,
        vec![
            ("tiers", None),
            ("second", None),
            ("tiers", None),
            ("tiers", None),
        ],
    );
    for limit in [1, 3] {
        for (label, failure) in [
            ("failed", Error::Failed("write".into())),
            ("denied", Error::AccessDenied("access".into())),
            ("identity", Error::IdentityUnavailable("unknown".into())),
            ("recovery", Error::Recovery("journal".into())),
            ("unsupported", Error::Unavailable("operation".into())),
            ("exited", Error::ProcessExited),
        ] {
            let mut passes = vec![("tiers", Some(failure)); usize::from(limit) + 1];
            passes.push(("tiers", None));
            replay(label, limit, passes);
        }
    }
    set_execution_failure_suppression_threshold(prior);
    std::fs::write("priority-selection.tsv", out).unwrap();
}
