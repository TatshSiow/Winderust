use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::{control::memory_trim::MemoryTrimPlatform, foreground::ProcessInfo};

use super::*;
use crate::features::watchdog::memory_trim::AUTOMATIC_TRIM_ATTEMPT_COOLDOWN;
use crate::features::watchdog::memory_trim::AUTOMATIC_TRIM_ATTEMPT_LIMIT;
const MB: u64 = 1_000_000;

fn tracked_process() -> TrackedProcess {
    TrackedProcess {
        executable_path: PathBuf::from(r"C:\Apps\app.exe"),
        creation_time: 1,
        previous_cpu_time: None,
        idle: IdleQualification::default(),
    }
}

fn cpu_sample(cpu_time_100ns: u64, sampled_at: Instant) -> ProcessCpuSample {
    ProcessCpuSample {
        cpu_time_100ns,
        sampled_at,
    }
}

struct BatchTestPlatform {
    sampled_at: Instant,
    fail_before_pid: u32,
    working_set_samples: VecDeque<Option<u64>>,
    verified_opens_remaining: Option<usize>,
    trim_calls: Rc<Cell<usize>>,
}

impl BatchTestPlatform {
    fn new(sampled_at: Instant, fail_before_pid: u32) -> Self {
        Self {
            sampled_at,
            fail_before_pid,
            working_set_samples: VecDeque::new(),
            verified_opens_remaining: None,
            trim_calls: Rc::default(),
        }
    }
}

impl MemoryTrimPlatform for BatchTestPlatform {
    type Process = u32;

    fn open(
        &mut self,
        target: &ProcessControlTarget,
        _allow_cross_session_process_control: bool,
    ) -> Result<Self::Process, ProcessControlError> {
        if let Some(remaining) = &mut self.verified_opens_remaining {
            if *remaining == 0 {
                return Err(ProcessControlError::IdentityUnavailable(
                    "identity check unavailable".into(),
                ));
            }
            *remaining -= 1;
        }
        Ok(target.id)
    }

    fn working_set_bytes(&mut self, _process: &Self::Process) -> Result<u64, ProcessControlError> {
        self.working_set_samples
            .pop_front()
            .unwrap_or(Some(MB))
            .ok_or_else(|| ProcessControlError::Failed("working-set readback unavailable".into()))
    }

    fn cpu_sample(
        &mut self,
        _process: &Self::Process,
    ) -> Result<ProcessCpuSample, ProcessControlError> {
        Ok(cpu_sample(0, self.sampled_at))
    }

    fn trim(&mut self, process: &Self::Process) -> Result<(), ProcessControlError> {
        self.trim_calls.set(self.trim_calls.get() + 1);
        if *process < self.fail_before_pid {
            return Err(ProcessControlError::Failed("trim failed".to_owned()));
        }
        Ok(())
    }
}

fn batch_processes(count: usize) -> Vec<ProcessInfo> {
    let current_process_id = std::process::id();
    (1..)
        .filter(|&id| id != current_process_id)
        .take(count)
        .map(|id| {
            let name = format!("worker{id}.exe");
            ProcessInfo {
                id,
                creation_time: Some(1),
                parent_id: None,
                session_id: Some(1),
                user_name: None,
                is_service_account: Some(false),
                is_critical: Some(false),
                can_set_information: true,
                image_path: Some(PathBuf::from(r"C:\Apps").join(&name)),
                name,
            }
        })
        .collect()
}

fn batch_observations(processes: &[ProcessInfo], foreground_path: &str) -> CycleObservations {
    let mut processes = processes.to_vec();
    processes.push(ProcessInfo {
        id: u32::MAX,
        creation_time: Some(1),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        image_path: Some(foreground_path.into()),
        name: "foreground.exe".to_owned(),
    });
    CycleObservations::with_processes(processes).with_foreground_source(|| Some(u32::MAX))
}

fn run_batch_pass(
    manager: &mut MemoryTrimManager,
    processes: &[ProcessInfo],
    mode: MemoryTrimMode,
    platform: BatchTestPlatform,
    memory_load_percent: u8,
) -> MemoryTrimSnapshot {
    run_observed_batch_pass(
        manager,
        &mut batch_observations(processes, r"C:\Foreground\foreground.exe"),
        false,
        mode,
        platform,
        memory_load_percent,
    )
}

fn run_observed_batch_pass(
    manager: &mut MemoryTrimManager,
    observations: &mut CycleObservations,
    exclude_visible_windows: bool,
    mode: MemoryTrimMode,
    platform: BatchTestPlatform,
    memory_load_percent: u8,
) -> MemoryTrimSnapshot {
    manager.update_with_mode(
        &mut MemoryTrimController::with_platform(platform),
        &MemoryTrimSettings {
            enabled: true,
            exclude_visible_windows,
            system_memory_load_threshold_percent: 80,
            process_working_set_threshold_mb: 1,
            process_idle_seconds: 0,
            ..Default::default()
        },
        &Default::default(),
        true,
        true,
        mode,
        observations,
        &mut ActionLog::new(16),
        || Ok(memory_load_percent),
    )
}

impl MemoryTrimManager {
    pub(crate) fn test_background_targets(observations: &mut CycleObservations) -> BTreeSet<u32> {
        let mut manager = Self::default();
        let snapshot = run_observed_batch_pass(
            &mut manager,
            observations,
            true,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(Instant::now(), 0),
            90,
        );
        assert_eq!(snapshot.status, MemoryTrimStatus::Active);
        assert_eq!(snapshot.failed_processes, 0);
        // Only eligible targets receive an initial idle sample.
        manager.tracked.into_keys().collect()
    }
}

#[test]
fn manual_trim_runs_with_both_switches_off_and_honors_exclusions() {
    let mut processes = batch_processes(2);
    processes[1].name = "audiodg.exe".into();
    processes[1].image_path = Some(r"C:\Apps\audiodg.exe".into());
    let settings = MemoryTrimSettings {
        enabled: false,
        process_working_set_threshold_mb: 1,
        exclusions: vec![crate::config::ProcessExclusionRule {
            selector: crate::config::ExecutableSelector::ExactName {
                executable_name: processes[0].name.clone(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut manager = MemoryTrimManager::default();
    let mut controller =
        MemoryTrimController::with_platform(BatchTestPlatform::new(Instant::now(), 0));
    let mut log = ActionLog::new(16);
    let mut guard = ProcessGuardSettings::default();
    let mut run = |mode, guard: &ProcessGuardSettings| {
        manager.update_with_mode(
            &mut controller,
            &settings,
            guard,
            false,
            false,
            mode,
            &mut batch_observations(&processes, r"C:\Foreground\foreground.exe"),
            &mut log,
            || Ok(0),
        )
    };

    let automatic = run(MemoryTrimMode::Automatic, &guard);
    assert_eq!(automatic.status, MemoryTrimStatus::AutomationDisabled);
    assert_eq!(automatic.trimmed_processes, 0);

    assert_eq!(run(MemoryTrimMode::Manual, &guard).trimmed_processes, 0);
    guard.set_enabled("audiodg.exe", false);
    let manual = run(MemoryTrimMode::Manual, &guard);
    assert_eq!(manual.status, MemoryTrimStatus::ManualCompleted);
    assert!(!manual.enabled);
    assert_eq!(manual.trimmed_processes, 1);
    assert_eq!(log.entries().len(), 1);
    assert_eq!(log.entries()[0].process_id, Some(processes[1].id));
    assert_eq!(log.entries()[0].result, ActionLogResult::Applied);
}

#[test]
fn trim_now_readback_keeps_zero_and_missing_samples_distinct() {
    let cases = [
        (vec![Some(0)], 1, 0, None),
        (vec![Some(MB), Some(MB), None], 1, 1, None),
        (
            vec![Some(MB), Some(MB), Some(MB)],
            1,
            1,
            Some(MemoryTrimReadback {
                processes: 1,
                reduction_bytes: 0,
            }),
        ),
        (
            [
                [Some(3 * MB), Some(3 * MB), Some(MB)],
                [Some(MB), Some(MB), None],
                [Some(MB), Some(MB), Some(MB)],
            ]
            .concat(),
            3,
            3,
            Some(MemoryTrimReadback {
                processes: 2,
                reduction_bytes: 2 * MB,
            }),
        ),
    ];
    for (samples, processes, trimmed, readback) in cases {
        let result = run_batch_pass(
            &mut MemoryTrimManager::default(),
            &batch_processes(processes),
            MemoryTrimMode::Manual,
            BatchTestPlatform {
                working_set_samples: samples.into(),
                ..BatchTestPlatform::new(Instant::now(), 0)
            },
            90,
        );
        assert_eq!(result.status, MemoryTrimStatus::ManualCompleted);
        assert_eq!(result.trimmed_processes, trimmed);
        assert_eq!(result.readback, readback);
    }
}

#[test]
fn automatic_trim_preserves_native_path_and_restarts_on_identity_change() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let native_path = |unit| {
        let mut path = r"C:\Apps\directory-".encode_utf16().collect::<Vec<_>>();
        path.push(unit);
        path.extend(r"\worker.exe".encode_utf16());
        PathBuf::from(OsString::from_wide(&path))
    };
    let start = Instant::now();
    let mut manager = MemoryTrimManager::default();
    let mut processes = batch_processes(1);
    processes[0].name = "worker.exe".to_owned();
    let mut run = |processes: &[ProcessInfo], elapsed_seconds| {
        run_batch_pass(
            &mut manager,
            processes,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(start + Duration::from_secs(elapsed_seconds), 0),
            90,
        )
        .trimmed_processes
    };

    processes[0].image_path = Some(native_path(0xd800));
    let initial = [run(&processes, 0), run(&processes, 1), run(&processes, 2)];
    processes[0].image_path = Some(native_path(0xd801));
    let changed_path = [run(&processes, 3), run(&processes, 4), run(&processes, 5)];
    processes[0].creation_time = Some(2);
    let new_generation = [run(&processes, 6), run(&processes, 7), run(&processes, 8)];

    assert_eq!([initial, changed_path, new_generation], [[0, 1, 0]; 3]);
}

#[test]
fn unavailable_foreground_image_pauses_trim_and_breaks_idle_qualification() {
    let mut manager = MemoryTrimManager::default();
    let mut processes = batch_processes(1);
    let background = r"C:\Apps\worker.exe";
    let distinct_foreground = r"C:\Other\worker.exe";
    processes[0].image_path = Some(background.into());
    let start = Instant::now();
    let mut run = |focus: Option<&str>, mode, seconds| {
        let mut observations = focus.map_or_else(
            || {
                CycleObservations::with_processes(processes.clone())
                    .with_foreground_source(|| Some(u32::MAX))
            },
            |path| batch_observations(&processes, path),
        );
        run_observed_batch_pass(
            &mut manager,
            &mut observations,
            false,
            mode,
            BatchTestPlatform::new(start + Duration::from_secs(seconds), 0),
            90,
        )
    };

    let auto = MemoryTrimMode::Automatic;
    let manual = MemoryTrimMode::Manual;
    assert_eq!(run(Some(distinct_foreground), auto, 0).trimmed_processes, 0);

    for (mode, seconds) in [(auto, 1), (manual, 2)] {
        let paused = run(None, mode, seconds);
        assert_eq!(paused.status, MemoryTrimStatus::ForegroundUnknown);
        assert_eq!(paused.memory_load_percent, Some(90));
        assert_eq!(paused.trimmed_processes, 0);
    }

    assert_eq!(run(Some(distinct_foreground), auto, 3).trimmed_processes, 0);
    assert_eq!(run(Some(distinct_foreground), auto, 4).trimmed_processes, 1);
    let same_image = run(Some(r"c:\apps\WORKER.EXE"), manual, 5);
    assert_eq!(same_image.status, MemoryTrimStatus::ManualCompleted);
    assert_eq!(same_image.scanned_processes, 2);
    assert_eq!(same_image.candidate_processes, 0);
}

#[test]
fn focus_and_visible_window_exclusions_apply_to_both_bulk_trim_modes() {
    let mut processes = batch_processes(5);
    let focus_path = r"C:\Foreground\foreground.exe";
    processes[0].image_path = Some(focus_path.into());
    processes[1].image_path = Some(r"C:\Visible\app.exe".into());
    processes[2].image_path = Some(r"c:\visible\APP.EXE".into());
    processes[3].image_path = Some(r"C:\Background\app.exe".into());
    let mut settings = MemoryTrimSettings {
        enabled: true,
        system_memory_load_threshold_percent: 80,
        process_working_set_threshold_mb: 1,
        process_idle_seconds: 0,
        ..Default::default()
    };
    for mode in [MemoryTrimMode::Automatic, MemoryTrimMode::Manual] {
        settings.enabled = mode == MemoryTrimMode::Automatic;
        for (exclude_foreground, exclude_visible_windows, expected) in [
            (true, true, 2),
            (true, false, 4),
            (false, true, 4),
            (false, false, 6),
        ] {
            settings.exclude_foreground = exclude_foreground;
            settings.exclude_visible_windows = exclude_visible_windows;
            let mut manager = MemoryTrimManager::default();
            let start = Instant::now();
            let mut run = |seconds| {
                let mut observations = batch_observations(&processes, focus_path)
                    .with_visible_windows(BTreeSet::from([processes[1].id]));
                manager.update_with_mode(
                    &mut MemoryTrimController::with_platform(BatchTestPlatform::new(
                        start + Duration::from_secs(seconds),
                        0,
                    )),
                    &settings,
                    &Default::default(),
                    true,
                    true,
                    mode,
                    &mut observations,
                    &mut ActionLog::new(16),
                    || Ok(90),
                )
            };
            let actual = if mode == MemoryTrimMode::Automatic {
                assert_eq!(run(0).trimmed_processes, 0);
                run(1).trimmed_processes + run(2).trimmed_processes
            } else {
                run(0).trimmed_processes
            };
            assert_eq!(actual, expected, "{mode:?}, {settings:?}");
        }
    }
}

#[test]
fn bulk_trim_protects_services_and_checks_children_individually() {
    const SERVICE_PID: u32 = u32::MAX - 1;
    let mut processes = batch_processes(6);
    processes[0].id = SERVICE_PID;
    processes[1].session_id = Some(0);
    processes[1].parent_id = Some(SERVICE_PID);
    processes[2].is_service_account = Some(true);
    processes[3].session_id = None;
    processes[4].is_service_account = None;
    processes[5].parent_id = Some(SERVICE_PID);
    let interactive_child_pid = processes[5].id;

    let start = Instant::now();
    for mode in [MemoryTrimMode::Automatic, MemoryTrimMode::Manual] {
        let mut manager = MemoryTrimManager::default();
        let mut run = |seconds| {
            let mut observations = batch_observations(&processes, r"C:\Foreground\foreground.exe");
            observations.set_service_process_ids_source(|| Ok(BTreeSet::from([SERVICE_PID])));
            run_observed_batch_pass(
                &mut manager,
                &mut observations,
                false,
                mode,
                BatchTestPlatform::new(start + Duration::from_secs(seconds), interactive_child_pid),
                90,
            )
        };
        let snapshot = if mode == MemoryTrimMode::Automatic {
            assert_eq!(run(0).trimmed_processes, 0);
            run(1)
        } else {
            run(0)
        };
        assert_eq!(snapshot.candidate_processes, 1, "{mode:?}");
        assert_eq!(snapshot.trimmed_processes, 1, "{mode:?}");
        assert_eq!(snapshot.failed_processes, 0, "{mode:?}");
    }
}

#[test]
fn manual_trim_keeps_the_configured_enabled_state_when_services_are_unavailable() {
    let processes = batch_processes(1);
    for (automation, feature) in [(false, true), (true, false), (true, true)] {
        let mut observations = batch_observations(&processes, r"C:\Foreground\foreground.exe");
        observations.set_service_process_ids_source(|| Err("service inventory unavailable".into()));
        let mut log = ActionLog::new(16);
        let result = MemoryTrimManager::default().update_with_mode(
            &mut MemoryTrimController::with_platform(BatchTestPlatform::new(Instant::now(), 0)),
            &MemoryTrimSettings {
                enabled: feature,
                process_working_set_threshold_mb: 1,
                ..Default::default()
            },
            &Default::default(),
            automation,
            false,
            MemoryTrimMode::Manual,
            &mut observations,
            &mut log,
            || Ok(90),
        );
        assert_eq!(result.enabled, automation && feature);
        assert_eq!(
            result.status,
            MemoryTrimStatus::Error("service inventory unavailable".into())
        );
        assert_eq!(
            result.last_error.as_deref(),
            Some("service inventory unavailable")
        );
        assert_eq!(result.trimmed_processes, 0);
        assert!(log.entries().is_empty());
    }
}

#[test]
fn unavailable_services_pause_bulk_trim_and_break_automatic_idle_sampling() {
    let processes = batch_processes(1);
    let mut manager = MemoryTrimManager::default();
    let start = Instant::now();
    let mut run = |mode, seconds, load, service_source| {
        let mut observations = batch_observations(&processes, r"C:\Foreground\foreground.exe");
        observations.set_service_process_ids_source(service_source);
        run_observed_batch_pass(
            &mut manager,
            &mut observations,
            false,
            mode,
            BatchTestPlatform::new(start + Duration::from_secs(seconds), 0),
            load,
        )
    };
    let auto = MemoryTrimMode::Automatic;
    let available = || Ok(BTreeSet::new());
    let unavailable = || Err("service inventory unavailable".to_owned());
    let low_pressure = run(auto, 0, 79, || {
        panic!("service inventory should be deferred")
    });
    assert!(matches!(
        low_pressure.status,
        MemoryTrimStatus::WaitingForMemoryLoad { .. }
    ));
    assert_eq!(run(auto, 1, 90, available).trimmed_processes, 0);
    for (mode, seconds) in [(auto, 2), (MemoryTrimMode::Manual, 3)] {
        let result = run(mode, seconds, 90, unavailable);
        assert_eq!(
            result.status,
            MemoryTrimStatus::Error("service inventory unavailable".into())
        );
        assert_eq!(result.trimmed_processes, 0);
    }
    assert_eq!(run(auto, 4, 90, available).trimmed_processes, 0);
    assert_eq!(run(auto, 5, 90, available).trimmed_processes, 1);
}

#[test]
fn missing_visible_windows_pause_trim_only_when_exclusion_is_enabled() {
    let processes = batch_processes(1);
    let mut manager = MemoryTrimManager::default();
    let settings = MemoryTrimSettings {
        enabled: true,
        exclude_foreground: false,
        process_working_set_threshold_mb: 1,
        ..Default::default()
    };
    let mut run = |settings: &MemoryTrimSettings, window_source| {
        manager.update_with_mode(
            &mut MemoryTrimController::with_platform(BatchTestPlatform::new(Instant::now(), 0)),
            settings,
            &Default::default(),
            true,
            true,
            MemoryTrimMode::Manual,
            &mut CycleObservations::with_processes(processes.clone())
                .with_foreground_source(|| panic!("focus exclusion is disabled"))
                .with_visible_window_source(window_source),
            &mut ActionLog::new(16),
            || Ok(90),
        )
    };
    let paused = run(
        &MemoryTrimSettings {
            exclude_visible_windows: true,
            ..settings.clone()
        },
        || None,
    );
    assert_eq!(paused.status, MemoryTrimStatus::VisibleWindowsUnknown);
    assert_eq!(paused.trimmed_processes, 0);
    assert_eq!(
        run(&settings, || panic!("visible-window exclusion is disabled")).trimmed_processes,
        1
    );
}

#[test]
fn window_exclusion_preserves_trim_failures_but_a_saved_exclusion_retires_them() {
    let processes = batch_processes(1);
    let process = &processes[0];
    let path = process.image_path.as_deref().unwrap();
    let key = executable_grouping_key(path);
    let mut manager = MemoryTrimManager::default();
    manager.failure_suppression.suppress_key_failure(&*key);
    let settings = MemoryTrimSettings {
        enabled: true,
        exclude_visible_windows: true,
        process_working_set_threshold_mb: 1,
        ..Default::default()
    };
    let mut run = |settings: &MemoryTrimSettings, owners| {
        manager.update_with_mode(
            &mut MemoryTrimController::with_platform(BatchTestPlatform::new(Instant::now(), 0)),
            settings,
            &Default::default(),
            true,
            true,
            MemoryTrimMode::Manual,
            &mut batch_observations(&processes, r"C:\Foreground\foreground.exe")
                .with_visible_windows(owners),
            &mut ActionLog::new(16),
            || Ok(90),
        )
    };
    let visible = BTreeSet::from([process.id]);
    assert_eq!(run(&settings, visible.clone()).trimmed_processes, 0);
    let hidden = run(&settings, BTreeSet::new());
    assert_eq!(hidden.skipped_processes, 1);
    assert_eq!(hidden.trimmed_processes, 0);

    let excluded = MemoryTrimSettings {
        exclusions: vec![crate::config::ProcessExclusionRule {
            selector: path.to_str().unwrap().into(),
            ..Default::default()
        }],
        ..settings.clone()
    };
    assert_eq!(run(&excluded, visible).trimmed_processes, 0);
    assert_eq!(run(&settings, BTreeSet::new()).trimmed_processes, 1);
}

#[test]
fn low_pressure_during_manual_trim_restarts_automatic_idle_sampling() {
    let mut manager = MemoryTrimManager::default();
    let processes = batch_processes(1);
    let start = Instant::now();
    let mut run = |mode, elapsed_seconds, load| {
        run_batch_pass(
            &mut manager,
            &processes,
            mode,
            BatchTestPlatform::new(start + Duration::from_secs(elapsed_seconds), 0),
            load,
        )
    };

    assert_eq!(run(MemoryTrimMode::Automatic, 0, 90).trimmed_processes, 0);
    let manual = run(MemoryTrimMode::Manual, 1, 79);
    assert_eq!(manual.status, MemoryTrimStatus::ManualCompleted);
    assert_eq!(manual.trimmed_processes, 1);
    assert_eq!(run(MemoryTrimMode::Automatic, 2, 90).trimmed_processes, 0);
    assert_eq!(run(MemoryTrimMode::Automatic, 3, 90).trimmed_processes, 1);
}

#[test]
fn automatic_trim_defers_after_failed_attempts_and_rechecks_pressure() {
    let mut manager = MemoryTrimManager::default();
    let limit = AUTOMATIC_TRIM_ATTEMPT_LIMIT;
    let processes = batch_processes(2 * limit + 1);
    let start = Instant::now();
    let run = |manager: &mut MemoryTrimManager, elapsed_seconds, pressure| {
        run_batch_pass(
            manager,
            &processes,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(
                start + Duration::from_secs(elapsed_seconds),
                processes[limit].id,
            ),
            pressure,
        )
    };

    run(&mut manager, 0, 90);
    let first = run(&mut manager, 1, 90);
    assert_eq!(first.failed_processes, limit);
    assert_eq!(first.trimmed_processes, 0);
    assert!(first.has_deferred_candidates);

    let second = run(&mut manager, 2, 90);
    assert_eq!(second.failed_processes, 0);
    assert_eq!(second.trimmed_processes, limit);
    assert!(second.has_deferred_candidates);

    let low_pressure = run(&mut manager, 3, 70);
    assert_eq!(
        low_pressure.status,
        MemoryTrimStatus::WaitingForMemoryLoad {
            threshold_percent: 80
        }
    );
    assert_eq!(low_pressure.trimmed_processes, 0);
    assert!(!low_pressure.has_deferred_candidates);

    let pressure_returned = run(&mut manager, 4, 90);
    assert_eq!(pressure_returned.trimmed_processes, 0);
    assert_eq!(pressure_returned.failed_processes, 0);
}

#[test]
fn uncertain_trim_identity_never_auto_excludes_a_continuously_eligible_process() {
    let processes = batch_processes(1);
    let start = Instant::now();
    for mode in [MemoryTrimMode::Automatic, MemoryTrimMode::Manual] {
        let mut manager = MemoryTrimManager::default();
        let calls = Rc::new(Cell::new(0));
        let run = |manager: &mut MemoryTrimManager, elapsed, verified_opens_remaining| {
            let platform = BatchTestPlatform {
                verified_opens_remaining,
                trim_calls: Rc::clone(&calls),
                ..BatchTestPlatform::new(start + elapsed, 0)
            };
            run_batch_pass(manager, &processes, mode, platform, 90)
        };
        let mut elapsed = Duration::ZERO;
        for _ in 0..=execution_failure_suppression_threshold() {
            for successful_opens in [0, 1] {
                if successful_opens == 1 && mode == MemoryTrimMode::Automatic {
                    // Losing the sample interrupts idle qualification. Supply a fresh baseline.
                    let baseline = run(&mut manager, elapsed, None);
                    assert_eq!(baseline.trimmed_processes, 0);
                    elapsed += Duration::from_secs(1);
                }
                let failed = run(&mut manager, elapsed, Some(successful_opens));
                assert_eq!(failed.failed_processes, 1);
                assert!(failed
                    .last_error
                    .unwrap()
                    .contains("identity check unavailable"));
                assert!(failed.auto_excluded_processes.is_empty());
                assert!(manager.failure_suppression.is_empty());
                assert_eq!(calls.get(), 0);
                elapsed += AUTOMATIC_TRIM_ATTEMPT_COOLDOWN;
            }
        }
        if mode == MemoryTrimMode::Automatic {
            let cooling = run(&mut manager, elapsed - Duration::from_secs(1), None);
            assert_eq!(cooling.trimmed_processes, 0);
            assert_eq!(calls.get(), 0);
        }
        let restored = run(&mut manager, elapsed, None);
        assert_eq!(restored.failed_processes, 0);
        assert!(restored.auto_excluded_processes.is_empty());
        assert_eq!(restored.trimmed_processes, 1);
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn sibling_success_and_pressure_gaps_preserve_trim_failures() {
    let mut manager = MemoryTrimManager::default();
    let mut processes = batch_processes(2);
    processes[0].image_path = Some(r"C:\Apps\worker.exe".into());
    processes[1].image_path = Some("C:/Apps/worker.exe".into());
    let key = OsStr::new(r"C:\Apps\worker.exe");
    let start = Instant::now();
    let run = |manager: &mut MemoryTrimManager, process_count, elapsed_seconds, pressure| {
        run_batch_pass(
            manager,
            &processes[..process_count],
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(
                start + Duration::from_secs(elapsed_seconds),
                processes[1].id,
            ),
            pressure,
        )
    };

    run(&mut manager, 1, 0, 90);
    let first = run(&mut manager, 1, 1, 90);
    assert_eq!(first.failed_processes, 1);
    assert_eq!(first.trimmed_processes, 0);
    run(&mut manager, 2, 2, 70);
    let sample_only = run(&mut manager, 2, 3, 90);
    assert_eq!(sample_only.failed_processes, 0);
    assert_eq!(sample_only.trimmed_processes, 0);

    let sibling_trimmed = run(&mut manager, 2, 4, 90);
    assert_eq!(sibling_trimmed.failed_processes, 0);
    assert_eq!(sibling_trimmed.trimmed_processes, 1);
    assert!(!sibling_trimmed.has_deferred_candidates);
    assert!(manager.failure_suppression.has_key_failure(key));

    let cooldown_seconds = AUTOMATIC_TRIM_ATTEMPT_COOLDOWN.as_secs();
    let cooling_down = run(&mut manager, 2, cooldown_seconds, 90);
    assert_eq!(cooling_down.failed_processes, 0);
    assert_eq!(cooling_down.trimmed_processes, 0);
    assert!(!cooling_down.has_deferred_candidates);

    let limit = u64::from(execution_failure_suppression_threshold());
    for attempt in 1..limit {
        let retry = run(&mut manager, 2, 1 + attempt * cooldown_seconds, 90);
        assert_eq!(retry.failed_processes, 1);
    }
    let after_last_attempt = 2 + (limit - 1) * cooldown_seconds;
    let suppressed = run(&mut manager, 2, after_last_attempt, 90);
    assert_eq!(suppressed.failed_processes, 0);
    assert_eq!(suppressed.skipped_processes, 2);
    assert_eq!(suppressed.auto_excluded_processes.len(), 1);
    assert_eq!(
        &*executable_grouping_key(Path::new(&suppressed.auto_excluded_processes[0])),
        OsStr::new(r"C:\Apps\worker.exe")
    );
    assert!(run(&mut manager, 2, after_last_attempt + 1, 90)
        .auto_excluded_processes
        .is_empty());
}

#[test]
fn temporary_loss_of_process_metadata_does_not_rearm_memory_trim() {
    let mut manager = MemoryTrimManager::default();
    let mut processes = batch_processes(1);
    let process_id = processes[0].id;
    let start = Instant::now();
    let run = |manager: &mut MemoryTrimManager, processes: &[ProcessInfo], elapsed_seconds| {
        run_batch_pass(
            manager,
            processes,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(start + Duration::from_secs(elapsed_seconds), 0),
            90,
        )
    };

    assert_eq!(run(&mut manager, &processes, 0).trimmed_processes, 0);
    assert_eq!(run(&mut manager, &processes, 1).trimmed_processes, 1);

    processes[0].creation_time = None;
    processes[0].is_critical = None;
    assert_eq!(run(&mut manager, &processes, 2).candidate_processes, 0);
    let tracked = &manager.tracked[&process_id];
    assert!(tracked.idle.is_trimmed());
    assert!(tracked.previous_cpu_time.is_none());
    assert!(!tracked.idle.is_qualifying());

    processes[0].creation_time = Some(1);
    processes[0].is_critical = Some(false);
    assert_eq!(run(&mut manager, &processes, 3).trimmed_processes, 0);
    assert_eq!(run(&mut manager, &processes, 4).trimmed_processes, 0);

    processes[0].creation_time = Some(2);
    assert_eq!(run(&mut manager, &processes, 5).trimmed_processes, 0);
    assert_eq!(run(&mut manager, &processes, 6).trimmed_processes, 1);

    run(&mut manager, &[], 7);
    assert!(manager.tracked.is_empty());
}

#[test]
fn exact_automatic_budget_does_not_defer_and_manual_trim_is_uncapped() {
    let mut manager = MemoryTrimManager::default();
    let limit = AUTOMATIC_TRIM_ATTEMPT_LIMIT;
    let processes = batch_processes(limit + 1);
    let start = Instant::now();
    for (elapsed_seconds, expected_trimmed) in [(0, 0), (1, limit)] {
        let snapshot = run_batch_pass(
            &mut manager,
            &processes[..limit],
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(start + Duration::from_secs(elapsed_seconds), 0),
            90,
        );
        assert_eq!(snapshot.trimmed_processes, expected_trimmed);
        assert!(!snapshot.has_deferred_candidates);
    }

    let manual = run_batch_pass(
        &mut manager,
        &processes,
        MemoryTrimMode::Manual,
        BatchTestPlatform::new(start, 0),
        70,
    );
    assert_eq!(manual.trimmed_processes, limit + 1);
    assert!(!manual.has_deferred_candidates);
}

#[test]
fn both_trim_modes_wait_after_working_set_falls_below_minimum() {
    let processes = batch_processes(1);
    let process_id = processes[0].id;
    let start = Instant::now();
    let attempted_at = start + Duration::from_secs(1);
    for mode in [MemoryTrimMode::Automatic, MemoryTrimMode::Manual] {
        let mut manager = MemoryTrimManager::default();
        run_batch_pass(
            &mut manager,
            &processes,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(start, 0),
            90,
        );
        let snapshot = run_batch_pass(
            &mut manager,
            &processes,
            mode,
            BatchTestPlatform {
                working_set_samples: VecDeque::from([Some(MB), Some(MB - 1)]),
                ..BatchTestPlatform::new(attempted_at, u32::MAX)
            },
            90,
        );

        assert_eq!(snapshot.candidate_processes, 0);
        assert_eq!(snapshot.trimmed_processes, 0);
        assert_eq!(snapshot.failed_processes, 0);
        let tracked = &manager.tracked[&process_id];
        assert!(tracked.previous_cpu_time.is_none());
        assert!(!tracked.idle.is_qualifying());
        assert!(!tracked.idle.is_trimmed());
        assert_eq!(
            tracked.idle.last_attempt(),
            (mode == MemoryTrimMode::Automatic).then_some(attempted_at)
        );
    }
}

#[test]
fn trim_failure_suppression_preserves_native_executable_paths() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let mut native = r"C:\Apps\directory-".encode_utf16().collect::<Vec<_>>();
    native.push(0xd800);
    native.extend(r"\worker.exe".encode_utf16());
    let native = PathBuf::from(OsString::from_wide(&native));
    let replacement = r"C:\Apps\directory-�\worker.exe";
    let normal = r"C:\Apps\worker.exe";
    assert!(native.to_str().is_none());
    assert_eq!(native.to_string_lossy(), replacement);
    let mut processes = batch_processes(5);
    for (process, path) in processes.iter_mut().zip([
        native.clone(),
        replacement.into(),
        native,
        normal.into(),
        "C:/Apps/worker.exe".into(),
    ]) {
        process.name = "worker.exe".into();
        process.image_path = Some(path);
    }

    let settings = MemoryTrimSettings {
        enabled: true,
        process_working_set_threshold_mb: 1,
        ..Default::default()
    };
    let run = |manager: &mut MemoryTrimManager,
               settings: &MemoryTrimSettings,
               processes: &[ProcessInfo],
               fail_before_pid| {
        let mut log = ActionLog::new(16);
        let snapshot = manager.update_with_mode(
            &mut MemoryTrimController::with_platform(BatchTestPlatform::new(
                Instant::now(),
                fail_before_pid,
            )),
            settings,
            &Default::default(),
            true,
            false,
            MemoryTrimMode::Manual,
            &mut batch_observations(processes, r"C:\Foreground\foreground.exe"),
            &mut log,
            || Ok(90),
        );
        (snapshot, log)
    };

    let mut manager = MemoryTrimManager::default();
    let threshold = execution_failure_suppression_threshold();
    for _ in 0..threshold {
        let (failed, _) = run(
            &mut manager,
            &settings,
            &processes[..1],
            processes[0].id + 1,
        );
        assert_eq!(failed.failed_processes, 1);
    }
    let (mixed, log) = run(&mut manager, &settings, &processes[..3], 0);
    let (_, repeated_log) = run(&mut manager, &settings, &processes[..3], 0);
    let outcomes = |log: &ActionLog| {
        log.entries()
            .iter()
            .map(|entry| (entry.process_id, entry.result))
            .collect::<Vec<_>>()
    };

    // Even a matching text basename cannot stand in for an unrepresentable path.
    for selector in [
        replacement.to_owned().into(),
        crate::config::ExecutableSelector::ExactName {
            executable_name: "worker.exe".into(),
        },
    ] {
        let configured = MemoryTrimSettings {
            exclusions: vec![crate::config::ProcessExclusionRule {
                selector,
                ..Default::default()
            }],
            ..settings
        };
        let (snapshot, log) = run(
            &mut MemoryTrimManager::default(),
            &configured,
            &processes[..2],
            0,
        );
        assert_eq!(snapshot.trimmed_processes, 1);
        assert_eq!(
            outcomes(&log),
            [(Some(processes[0].id), ActionLogResult::Applied)]
        );
    }

    for _ in 0..threshold {
        let (failed, _) = run(
            &mut manager,
            &settings,
            &processes[3..4],
            processes[3].id + 1,
        );
        assert_eq!(failed.failed_processes, 1);
    }
    let (valid, valid_log) = run(&mut manager, &settings, &processes[3..], 0);
    assert_eq!((mixed.trimmed_processes, mixed.skipped_processes), (1, 2));
    assert!(mixed.auto_excluded_processes.is_empty());
    assert_eq!(
        outcomes(&log),
        [
            (Some(processes[0].id), ActionLogResult::Skipped),
            (Some(processes[1].id), ActionLogResult::Applied),
        ]
    );
    assert_eq!(
        outcomes(&repeated_log),
        [(Some(processes[1].id), ActionLogResult::Applied)]
    );
    assert_eq!(valid.skipped_processes, 2);
    assert_eq!(valid.auto_excluded_processes, [normal]);
    assert_eq!(
        outcomes(&valid_log),
        [(Some(processes[3].id), ActionLogResult::Skipped)]
    );
}

#[test]
fn successful_trim_clears_failures_after_deferred_sibling_is_attempted() {
    let mut manager = MemoryTrimManager::default();
    let limit = AUTOMATIC_TRIM_ATTEMPT_LIMIT;
    let mut processes = batch_processes(limit + 1);
    processes[0].image_path = Some(r"C:\Apps\worker.exe".into());
    processes[limit].image_path = Some("C:/Apps/worker.exe".into());
    let key = OsStr::new(r"C:\Apps\worker.exe");
    let start = Instant::now();

    let failed = run_batch_pass(
        &mut manager,
        &processes[limit..],
        MemoryTrimMode::Manual,
        BatchTestPlatform::new(start, processes[limit].id + 1),
        70,
    );
    assert_eq!(failed.failed_processes, 1);
    assert!(manager.failure_suppression.has_key_failure(key));

    let run = |manager: &mut MemoryTrimManager, elapsed_seconds| {
        run_batch_pass(
            manager,
            &processes,
            MemoryTrimMode::Automatic,
            BatchTestPlatform::new(start + Duration::from_secs(elapsed_seconds), 0),
            90,
        )
    };

    run(&mut manager, 1);
    let deferred = run(&mut manager, 2);
    assert_eq!(deferred.trimmed_processes, limit);
    assert!(deferred.has_deferred_candidates);
    assert!(manager.failure_suppression.has_key_failure(key));

    let recovered = run(&mut manager, 3);
    assert_eq!(recovered.trimmed_processes, 1);
    assert!(!recovered.has_deferred_candidates);
    assert!(!manager.failure_suppression.has_key_failure(key));
}

#[test]
fn missing_cpu_observation_requires_a_fresh_full_idle_interval() {
    let start = Instant::now();
    let idle_duration = Duration::from_secs(300);
    let mut process = tracked_process();
    assert!(!process.observe_cpu(cpu_sample(0, start), idle_duration, start));
    let first_idle = start + Duration::from_secs(1);
    assert!(!process.observe_cpu(cpu_sample(0, first_idle), idle_duration, first_idle));

    process.break_idle_interval();
    assert!(process.previous_cpu_time.is_none());
    assert!(!process.idle.is_qualifying());
    let resumed = start + Duration::from_secs(600);
    assert!(!process.observe_cpu(cpu_sample(0, resumed), idle_duration, resumed));
    let fresh_idle = resumed + Duration::from_secs(1);
    assert!(!process.observe_cpu(cpu_sample(0, fresh_idle), idle_duration, fresh_idle));
    let before_deadline = fresh_idle + idle_duration - Duration::from_secs(1);
    assert!(!process.observe_cpu(
        cpu_sample(0, before_deadline),
        idle_duration,
        before_deadline,
    ));
    let deadline = fresh_idle + idle_duration;
    assert!(process.observe_cpu(cpu_sample(0, deadline), idle_duration, deadline));
}

#[test]
fn missing_cpu_observation_cannot_rearm_a_trimmed_idle_process() {
    let start = Instant::now();
    let idle_duration = Duration::from_secs(300);
    let mut process = tracked_process();
    process.idle.record_trim();
    process.break_idle_interval();
    assert!(process.idle.is_trimmed());
    assert!(!process.observe_cpu(cpu_sample(0, start), idle_duration, start));
    let later = start + idle_duration;
    assert!(!process.observe_cpu(cpu_sample(0, later), idle_duration, later));
    assert!(process.idle.is_trimmed());

    let active = later + Duration::from_secs(1);
    let active_cpu_time = u64::MAX / 2;
    assert!(!process.observe_cpu(cpu_sample(active_cpu_time, active), idle_duration, active));
    assert!(!process.idle.is_trimmed());
    let fresh_idle = active + Duration::from_secs(1);
    assert!(!process.observe_cpu(
        cpu_sample(active_cpu_time, fresh_idle),
        idle_duration,
        fresh_idle,
    ));
    let deadline = fresh_idle + idle_duration;
    assert!(process.observe_cpu(
        cpu_sample(active_cpu_time, deadline),
        idle_duration,
        deadline,
    ));
}

#[test]
fn global_observation_gaps_preserve_identities_and_trimmed_episodes() {
    let start = Instant::now();
    let idle_duration = Duration::from_secs(300);
    let mut manager = MemoryTrimManager::default();
    for (id, trimmed) in [(42, false), (43, true)] {
        let mut process = tracked_process();
        process.creation_time = u64::from(id);
        process.previous_cpu_time = Some(cpu_sample(0, start));
        assert!(process.idle.ready_to_trim(0.0, Duration::ZERO, start));
        if trimmed {
            process.idle.record_trim();
        }
        manager.tracked.insert(id, process);
    }

    manager.break_idle_intervals();

    assert_eq!(manager.tracked.len(), 2);
    for (id, trimmed) in [(42, false), (43, true)] {
        let process = manager.tracked.get_mut(&id).unwrap();
        assert_eq!(process.creation_time, u64::from(id));
        assert_eq!(process.executable_path, Path::new(r"C:\Apps\app.exe"));
        assert!(process.previous_cpu_time.is_none());
        assert!(!process.idle.is_qualifying());
        assert_eq!(process.idle.is_trimmed(), trimmed);
        let resumed = start + idle_duration;
        assert!(!process.observe_cpu(cpu_sample(0, resumed), idle_duration, resumed));
        let fresh_idle = resumed + Duration::from_secs(1);
        assert!(!process.observe_cpu(cpu_sample(0, fresh_idle), idle_duration, fresh_idle));
        let deadline = fresh_idle + idle_duration;
        assert_eq!(
            process.observe_cpu(cpu_sample(0, deadline), idle_duration, deadline),
            !trimmed,
        );
    }
}

#[test]
fn idle_working_set_refill_cannot_rearm_a_trimmed_process() {
    let start = Instant::now();
    let idle_duration = Duration::from_secs(300);
    for cpu_available in [false, true] {
        let mut process = tracked_process();
        process.previous_cpu_time = Some(cpu_sample(0, start));
        assert!(process.idle.ready_to_trim(0.0, Duration::ZERO, start));
        process.idle.record_trim();
        let below_threshold = start + Duration::from_secs(1);

        process.observe_below_working_set_threshold(
            cpu_available.then(|| cpu_sample(0, below_threshold)),
        );

        assert!(process.idle.is_trimmed());
        assert!(!process.idle.is_qualifying());
        let refilled = below_threshold + idle_duration;
        assert!(!process.observe_cpu(cpu_sample(0, refilled), idle_duration, refilled));
        let still_idle = refilled + idle_duration;
        assert!(!process.observe_cpu(cpu_sample(0, still_idle), idle_duration, still_idle));
        assert!(process.idle.is_trimmed());
    }
}

#[test]
fn activity_below_size_rearms_but_requires_full_idle_above_size() {
    let start = Instant::now();
    let idle_duration = Duration::from_secs(300);
    let mut process = tracked_process();
    process.previous_cpu_time = Some(cpu_sample(0, start));
    assert!(process.idle.ready_to_trim(0.0, Duration::ZERO, start));
    process.idle.record_trim();
    let active = start + Duration::from_secs(1);
    let active_cpu_time = u64::MAX / 2;

    process.observe_below_working_set_threshold(Some(cpu_sample(active_cpu_time, active)));

    assert!(!process.idle.is_trimmed());
    assert!(!process.idle.is_qualifying());
    let idle_below_threshold = active + idle_duration;
    process.observe_below_working_set_threshold(Some(cpu_sample(
        active_cpu_time,
        idle_below_threshold,
    )));
    assert!(!process.idle.is_qualifying());
    let above_threshold = idle_below_threshold + Duration::from_secs(1);
    assert!(!process.observe_cpu(
        cpu_sample(active_cpu_time, above_threshold),
        idle_duration,
        above_threshold,
    ));
    let before_deadline = above_threshold + idle_duration - Duration::from_secs(1);
    assert!(!process.observe_cpu(
        cpu_sample(active_cpu_time, before_deadline),
        idle_duration,
        before_deadline,
    ));
    let deadline = above_threshold + idle_duration;
    assert!(process.observe_cpu(
        cpu_sample(active_cpu_time, deadline),
        idle_duration,
        deadline,
    ));
}

#[test]
fn invalid_cpu_deltas_break_idleness_without_rearming() {
    let start = Instant::now();
    for current in [
        cpu_sample(100, start),
        cpu_sample(99, start + Duration::from_secs(1)),
    ] {
        for trimmed in [false, true] {
            let mut process = tracked_process();
            process.previous_cpu_time = Some(cpu_sample(100, start));
            assert!(process.idle.ready_to_trim(0.0, Duration::ZERO, start));
            if trimmed {
                process.idle.record_trim();
            }
            assert!(!process.observe_cpu(current, Duration::ZERO, current.sampled_at));
            assert!(process.previous_cpu_time.is_none());
            assert!(!process.idle.is_qualifying());
            assert_eq!(process.idle.is_trimmed(), trimmed);
        }
    }
}

#[test]
fn trim_reason_reports_working_set_reduction_without_claiming_reclaimed_ram() {
    for mode in [MemoryTrimMode::Automatic, MemoryTrimMode::Manual] {
        assert!(trim_reason(mode, Some(MB)).ends_with("working-set reduction 976.6 KiB."));
        assert!(trim_reason(mode, None).ends_with("working-set reduction unavailable."));
    }
}

#[test]
fn process_cpu_usage_percent_scales_by_processor_count() {
    let now = Instant::now();
    let previous = ProcessCpuSample {
        cpu_time_100ns: 0,
        sampled_at: now,
    };
    let current = ProcessCpuSample {
        cpu_time_100ns: 10_000_000,
        sampled_at: now + Duration::from_secs(1),
    };

    let usage = process_cpu_usage_percent(previous, current).unwrap();

    let processors = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    assert!((usage - 100.0 / processors as f32).abs() < 0.0001);
}
