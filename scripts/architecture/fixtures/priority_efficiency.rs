//! Offline coordinated manager comparison in disposable archives only.
use super::*;
use crate::{
    action_log::ActionLog,
    config::{
        EfficiencyModeSettings, ProcessGuardSettings, ProcessPrioritySetting,
        ProcessPrioritySettings,
    },
    process_values::ProcessInfo,
    runtime::observations::CycleObservations,
};
use std::io::{BufWriter, Write};
include!("revision.rs");

type Controller = PriorityEfficiencyController<FakePlatform>;

const TRANSITIONS: [&str; 22] = [
    "background",
    "focus",
    "visible",
    "no_priority",
    "no_efficiency",
    "both_off",
    "automation_off",
    "no_focus",
    "no_session",
    "no_windows",
    "no_services",
    "no_audio",
    "playing_audio",
    "no_generation",
    "no_path",
    "no_access",
    "absent",
    "conflicting_path",
    "reused_pid",
    "replacement",
    "external_priority",
    "external_power",
];
const FAULTS: [&str; 14] = [
    "ok",
    "denied",
    "priority_read",
    "power_read",
    "priority_begin",
    "power_begin",
    "priority_apply",
    "power_apply",
    "priority_commit",
    "power_commit",
    "priority_forget",
    "power_forget",
    "exit",
    "helper_exit",
];

fn row(id: u32, creation_time: u64) -> ProcessInfo {
    let image = identity(id, creation_time);
    ProcessInfo {
        id,
        name: image.name,
        creation_time: Some(creation_time),
        image_path: Some(image.executable_path),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: id == 7,
    }
}

fn inputs(scene: &str) -> (Option<u32>, CycleObservations) {
    // PID 11 supplies a known, unrelated focused image, never a mutation target.
    let mut target = row(7, 1);
    match scene {
        "no_generation" => target.creation_time = None,
        "no_path" => target.image_path = None,
        "no_access" => target.can_set_information = false,
        "conflicting_path" => target.image_path = Some(r"C:\Other\app7.exe".into()),
        "replacement" => target.creation_time = Some(2),
        _ => {}
    }
    let mut rows = vec![row(11, 1)];
    if scene != "absent" {
        rows.push(target);
    }
    let mut obs = CycleObservations::with_processes(rows)
        .with_session_source(|| Some(1))
        .with_audio_source(|| Ok(BTreeSet::new()));
    obs = match scene {
        "no_session" => obs.with_session_source(|| None),
        "no_audio" => obs.with_audio_source(|| Err("audio unavailable".into())),
        "playing_audio" => obs.with_audio_source(|| Ok(BTreeSet::from([7]))),
        "no_services" => {
            obs.set_service_process_ids_source(|| Err("services unavailable".into()));
            obs
        }
        _ => obs,
    };
    obs = match scene {
        "no_windows" => obs.with_visible_window_source(|| None),
        "visible" => obs.with_visible_windows(BTreeSet::from([7])),
        _ => obs.with_visible_windows(BTreeSet::new()),
    };
    let focus = match scene {
        "focus" => Some(7),
        "no_focus" => None,
        _ => Some(11),
    };
    (focus, obs)
}

fn inject(c: &mut Controller, scene: &str, fault: &str) {
    let p = &mut c.platform;
    match scene {
        "reused_pid" | "replacement" => {
            p.processes = platform_with(7, 2, HIGH_PRIORITY_CLASS).processes;
        }
        "external_priority" => p.processes.get_mut(&7).unwrap().priority = HIGH_PRIORITY_CLASS,
        "external_power" => p.processes.get_mut(&7).unwrap().power = baseline_power(),
        _ => {}
    }
    p.deny_open = fault == "denied";
    p.power_unavailable = fault == "power_read";
    p.priority_query_failures = if fault == "priority_read" {
        VecDeque::from([true])
    } else {
        VecDeque::new()
    };
    p.fail_next_priority_begin = fault == "priority_begin";
    p.fail_next_power_begin = fault == "power_begin";
    p.fail_next_priority_apply = fault == "priority_apply";
    p.fail_next_power_apply = fault == "power_apply";
    p.fail_next_priority_commit = fault == "priority_commit";
    p.fail_next_power_commit = fault == "power_commit";
    p.fail_priority_relinquish = fault == "priority_forget";
    p.fail_power_relinquish = fault == "power_forget";
    p.exit_on_apply = fault == "exit";
    p.recovery_helper_exited = fault == "helper_exit";
}

#[derive(Default)]
struct Managers {
    priority: ProcessPriorityManager,
    efficiency: EfficiencyModeManager,
    log: ActionLog,
}

impl Managers {
    fn cycle(&mut self, controller: &mut Controller, scene: &str, enabled: u8) -> String {
        let (focus, mut observations) = inputs(scene);
        let guard = ProcessGuardSettings::default();
        let automatic = scene != "automation_off";
        let priority = ProcessPrioritySettings {
            enabled: enabled & 1 != 0 && !matches!(scene, "no_priority" | "both_off"),
            foreground_detection_enabled: true,
            foreground_priority: ProcessPrioritySetting::AboveNormal,
            visible_window_detection_enabled: true,
            visible_window_priority: ProcessPrioritySetting::High,
            preserve_background_priority: false,
            preserve_foreground_priority: false,
            preserve_visible_window_priority: false,
            ..Default::default()
        };
        let efficiency = EfficiencyModeSettings {
            enabled: enabled & 2 != 0 && !matches!(scene, "no_efficiency" | "both_off"),
            visible_window_detection_enabled: true,
            ..Default::default()
        };
        // Keep the live session lookup disabled. Acquisition itself is always FakePlatform::open.
        let plan = ProcessPriorityManager::plan(
            &priority,
            &guard,
            automatic,
            true,
            focus,
            &mut observations,
        );
        let mut results = ProcessPriorityResults::new();
        self.log.begin_batch();
        let e = self.efficiency.update_with_process_priority(
            controller,
            &efficiency,
            &guard,
            automatic,
            true,
            focus,
            &mut observations,
            &mut self.log,
            Some(ManagerHandoff {
                manager: &self.priority,
                plan: &plan,
                results: &mut results,
            }),
        );
        let handoff = format!("{results:?}");
        let p = self
            .priority
            .apply_plan(controller, plan, &guard, true, &mut self.log, results);
        format!("{e:?}\t{p:?}\t{handoff}")
    }
}

fn managed<T: Debug>(values: &BTreeMap<ProcessIdentity, ManagedValue<T>>) -> String {
    let rows = values
        .iter()
        .map(|(id, v)| {
            let ownership = match v.ownership {
                PropertyOwnership::Verified => "verified",
                PropertyOwnership::Unconfirmed => "unconfirmed",
                PropertyOwnership::RelinquishPending => "relinquishing",
                PropertyOwnership::AwaitingReadback => "readback",
            };
            (
                id.key(),
                &v.baseline,
                &v.expected,
                v.owner,
                v.process_list_efficiency,
                v.apply_sequence,
                ownership,
            )
        })
        .collect::<Vec<_>>();
    format!("{rows:?}")
}

fn pending(values: &BTreeMap<ProcessTargetKey, PendingRelease>) -> String {
    let rows = values
        .iter()
        .map(|(key, v)| (key, v.owner, &v.failure))
        .collect::<Vec<_>>();
    format!("{rows:?}")
}

fn trace(
    out: &mut impl Write,
    case: &str,
    step: &str,
    c: &mut Controller,
    m: &Managers,
    summary: String,
) {
    let p = &mut c.platform;
    let actual = p
        .processes
        .values()
        .map(|process| (process.identity.key(), process.priority, process.power))
        .collect::<Vec<_>>();
    let events = std::mem::take(&mut p.events);
    let opens = std::mem::take(&mut p.open_sessions);
    let counters = (
        p.priority_begins,
        p.retained_intents.get(),
        p.relinquished_intents.get(),
    );
    let mut log = m.log.entries();
    for event in &mut log {
        event.timestamp_epoch_ms = 0;
    }
    writeln!(out,
        "{case}\t{step}\t{summary}\t{actual:?}\t{events:?}\t{opens:?}\t{counters:?}\t{:?}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{log:?}",
        c.priority_claims, c.power_claims, managed(&c.managed_priorities), managed(&c.managed_power),
        pending(&c.pending_priority_releases), pending(&c.pending_power_releases), c.release_retry_at.is_some(),
    ).unwrap();
}

fn retry(c: &mut Controller) -> String {
    let Some(due) = c.release_retry_at else {
        return "no-retry".into();
    };
    let result = c.retry_pending_releases(due);
    format!(
        "{:?}",
        (
            result.process_priority_restored,
            result.efficiency_mode,
            result.other,
            result.adaptive_restraint_power
        )
    )
}

#[test]
fn compare_priority_efficiency() {
    // A missing image is injected evidence. Never look up a synthetic PID on the host.
    crate::foreground::process_list::VERIFIED_PROCESS_PATH_LOOKUP.set(|_| None);
    assert_eq!(
        std::env::current_dir().unwrap(),
        Path::new(env!("CARGO_MANIFEST_DIR"))
    );
    let mut out = BufWriter::new(std::fs::File::create_new("priority-efficiency.tsv").unwrap());
    let mut retried = 0;
    for seed in 0..4 {
        for scene in TRANSITIONS {
            for fault in FAULTS {
                let case = format!("{seed}\t{scene}\t{fault}");
                let mut c = Controller::with_platform(platform_with(7, 1, NORMAL_PRIORITY_CLASS));
                let mut m = Managers::default();
                let initial = m.cycle(&mut c, "background", seed);
                if seed == 3 {
                    assert_eq!(c.platform.processes[&7].priority, IDLE_PRIORITY_CLASS);
                    assert!(c.priority_claims[&ControlOwner::ProcessPriority]
                        .contains_key(&target(7, 1).key()));
                }
                trace(&mut out, &case, "seed", &mut c, &m, initial);
                inject(&mut c, scene, fault);
                let changed = m.cycle(&mut c, scene, 3);
                if seed == 3 && scene == "focus" && fault == "ok" {
                    assert_eq!(
                        c.platform.processes[&7].priority,
                        ABOVE_NORMAL_PRIORITY_CLASS
                    );
                    assert!(!changed.ends_with("{}"));
                }
                trace(&mut out, &case, "transition", &mut c, &m, changed);
                inject(&mut c, "", "ok");
                let retried_state = retry(&mut c);
                retried += usize::from(retried_state != "no-retry");
                trace(&mut out, &case, "retry", &mut c, &m, retried_state);
                let repeated = m.cycle(&mut c, scene, 3);
                trace(&mut out, &case, "repeat", &mut c, &m, repeated);
                let withdrawn = m.cycle(&mut c, "both_off", 0);
                trace(&mut out, &case, "withdraw", &mut c, &m, withdrawn);
                let restored = retry(&mut c);
                trace(&mut out, &case, "restore", &mut c, &m, restored);
                if scene == "focus" && fault == "ok" {
                    assert_eq!(c.platform.processes[&7].priority, NORMAL_PRIORITY_CLASS);
                    assert_eq!(c.platform.processes[&7].power, baseline_power());
                }
            }
        }
    }
    assert!(retried > 0);
    out.flush().unwrap();
}
