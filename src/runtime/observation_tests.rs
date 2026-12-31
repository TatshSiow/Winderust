//! Cross-feature, native and profiling checks for one runtime observation pass.
use std::{collections::BTreeSet, path::PathBuf, sync::Arc, time::Instant};

use super::observations::{
    tests::{enrich_path, processes, TEST_LOCK},
    CycleObservations, ObservationAvailability, ObservationSources, ProtectedProcesses,
};
use crate::{
    action_log::ActionLog,
    config::{AppSuspensionRule, AppSuspensionSettings},
    control::suspension::SuspensionController,
    foreground::process_list::{observe_policy_process_metadata, verified_process_executable_path},
    process_values::{ProcessCpuSample, ProcessInfo},
    runtime::automation::app_suspension::AppSuspensionManager,
};

#[test]
fn power_only_reads_exact_native_cpu_counters_without_the_control_catalogue() {
    let mut observations = CycleObservations::with_sources(ObservationSources {
        foreground_process_id: || Some(std::process::id()),
        ..ObservationSources::default()
    });
    let pid = std::process::id();
    let processes = observations.foreground_process_ancestry(pid).unwrap();
    let root = processes.iter().find(|process| process.id == pid).unwrap();
    assert!(root.creation_time.is_some());
    assert!(!root.can_set_information);
    assert!(root.is_critical.is_none());
    let workload = observations.adaptive_workload(&processes);
    assert_eq!(workload.get(&pid).copied(), root.creation_time);
    let sample = observations.adaptive_cpu_sample(&workload).unwrap();
    assert_eq!(observations.adaptive_cpu_sample(&workload), Some(sample));
    assert_eq!(
        observations.catalog_availability(),
        ObservationAvailability::NotRequested
    );
}

#[test]
fn ancestry_and_catalog_demand_tracks_order_failure_and_generation() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    let _guard = TEST_LOCK.lock().unwrap();
    static ANCESTRY: AtomicUsize = AtomicUsize::new(0);
    static CATALOG: AtomicUsize = AtomicUsize::new(0);
    let sources = ObservationSources {
        process_ancestry: |root| {
            assert_eq!(root, 42);
            ANCESTRY.fetch_add(1, Relaxed);
            processes()
        },
        process_entries: || {
            let mut rows = processes()?;
            rows[0].creation_time = match CATALOG.fetch_add(1, Relaxed) {
                0 => None,
                1 => return Err("catalog unavailable".into()),
                _ => Some(2),
            };
            Ok(rows)
        },
        ..ObservationSources::counted_catalog()
    };
    let reads = || (ANCESTRY.load(Relaxed), CATALOG.load(Relaxed));

    // A scoped ancestry read cannot certify the full catalog or fill missing generations.
    let mut pass = CycleObservations::with_sources(sources);
    let ancestry = pass.foreground_process_ancestry(42).unwrap();
    assert_eq!(ancestry[0].creation_time, Some(1));
    assert!(Arc::ptr_eq(
        &ancestry,
        &pass.foreground_process_ancestry(42).unwrap()
    ));
    assert_eq!(reads(), (1, 0));
    let catalog = pass.processes().unwrap();
    assert_eq!(pass.process_generation_lost((42, 1)), None);
    assert!(Arc::ptr_eq(
        &catalog,
        &pass.foreground_process_ancestry(42).unwrap()
    ));
    assert_eq!(reads(), (1, 1));

    // A failed catalog also settles subsequent requests for this pass.
    let mut failed = CycleObservations::with_sources(sources);
    assert_eq!(failed.processes().unwrap_err(), "catalog unavailable");
    assert_eq!(
        failed.foreground_process_ancestry(42).unwrap_err(),
        "catalog unavailable"
    );
    assert_eq!(failed.process_generation_lost((42, 1)), None);
    assert_eq!(reads(), (1, 2));

    let mut recovered = CycleObservations::with_sources(sources);
    let catalog = recovered.processes().unwrap();
    assert!(Arc::ptr_eq(
        &catalog,
        &recovered.foreground_process_ancestry(42).unwrap()
    ));
    assert_eq!(recovered.process_generation_lost((42, 1)), Some(true));
    assert_eq!(recovered.process_generation_lost((42, 2)), Some(false));
    assert_eq!(reads(), (1, 3));
}

#[test]
fn adaptive_engine_requests_the_process_list_only_after_foreground_pressure() {
    use crate::{
        config::AdaptiveEngineProcessSettings,
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };
    use std::time::Duration;

    let _guard = TEST_LOCK.lock().unwrap();
    let foreground = Arc::from(processes().unwrap());
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 50,
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = Default::default();
    let mut priority = Default::default();
    let mut log = ActionLog::default();
    let start = Instant::now();
    for (seconds, ticks, pressured) in [(0, 0, false), (1, 0, false), (2, u64::MAX, true)] {
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: || Err("background list requested".into()),
            ..ObservationSources::default()
        })
        .with_ancestry(Ok(Arc::clone(&foreground)))
        .with_foreground_sample(
            42,
            Some(ProcessCpuSample {
                cpu_time_100ns: ticks,
                sampled_at: start + Duration::from_secs(seconds),
            }),
        );
        let status = manager.update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: Some(0.0),
                user_idle_for: None,
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut allocation,
            &mut priority,
            &mut log,
        );
        let status = status.unwrap();
        assert!(status.enabled);
        assert_eq!(status.observation_paused, pressured);
        if pressured {
            assert_eq!(
                status.last_error.as_deref(),
                Some("background list requested")
            );
        } else {
            assert_eq!(status.scanned_processes, 0);
            assert_eq!(
                status.foreground_cpu_usage_tenths,
                (seconds > 0).then_some(0)
            );
            assert_eq!(
                observations.catalog_availability(),
                ObservationAvailability::NotRequested
            );
        }
    }
}

#[test]
fn adaptive_engine_skips_foreground_reads_only_during_known_quiet_system_pressure() {
    use crate::{
        config::{
            AdaptiveEngineProcessSettings,
            AdaptivePressureSource::{Either, System},
        },
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };

    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = Default::default();
    let mut priority = Default::default();
    let mut log = ActionLog::default();
    let ancestry_error = "foreground ancestry requested";
    let catalog_error = "process list requested";
    for (source, system_cpu, zones_enabled, expected_error) in [
        (System, Some(74.0), false, None),
        (System, Some(75.0), false, Some(catalog_error)),
        (System, None, false, Some(ancestry_error)),
        (Either, Some(74.0), false, Some(ancestry_error)),
        (System, Some(74.0), true, Some(ancestry_error)),
    ] {
        let settings = AdaptiveEngineProcessSettings {
            limit_background_processors_enabled: true,
            dynamic_resource_zones_enabled: zones_enabled,
            pressure_source: source,
            foreground_or_system_cpu_threshold_percent: 75,
            ..Default::default()
        };
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: || Err("process list requested".into()),
            ..ObservationSources::default()
        })
        .with_ancestry(Err(ancestry_error));
        let status = manager.update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: system_cpu,
                user_idle_for: None,
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut allocation,
            &mut priority,
            &mut log,
        );
        let status = status.unwrap();
        assert!(status.enabled);
        assert_eq!(
            status.last_error.as_deref(),
            expected_error,
            "{source:?} with load {system_cpu:?} and zones {zones_enabled}"
        );
        assert_eq!(status.observation_paused, expected_error.is_some());
        if expected_error.is_none() {
            assert_eq!(status.scanned_processes, 0);
            assert!(!observations.adaptive_workload_requested());
            assert!(!observations.adaptive_sample_requested());
            assert_eq!(
                observations.catalog_availability(),
                ObservationAvailability::NotRequested
            );
        }
    }
}

#[test]
fn adaptive_engine_reuses_the_catalogue_only_for_known_system_pressure() {
    use crate::{
        config::{AdaptiveEngineProcessSettings, AdaptivePressureSource},
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };

    #[derive(PartialEq, Eq)]
    enum ExpectedPass {
        Quiet,
        SystemPressure,
        ChangedAncestry,
    }
    use ExpectedPass::{ChangedAncestry, Quiet, SystemPressure};

    fn catalogue_with_child() -> Result<Vec<ProcessInfo>, String> {
        let mut rows = processes()?;
        rows[0].can_set_information = false;
        rows.push(ProcessInfo {
            id: 101,
            parent_id: Some(42),
            creation_time: Some(2),
            ..rows[0].clone()
        });
        Ok(rows)
    }

    let _guard = TEST_LOCK.lock().unwrap();
    let foreground = Arc::from(processes().unwrap());
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = Default::default();
    let mut priority = Default::default();
    let mut log = ActionLog::default();
    for (case, threshold, system_cpu, expected) in [
        ("fresh recovery band", 75, Some(72.0), Quiet),
        ("entry", 75, Some(80.0), SystemPressure),
        ("held recovery band", 75, Some(72.0), SystemPressure),
        ("below recovery", 75, Some(69.0), Quiet),
        ("re-entry", 75, Some(80.0), SystemPressure),
        ("threshold changed", 76, Some(73.0), Quiet),
        ("entry with new threshold", 76, Some(80.0), SystemPressure),
        ("both signals unknown", 76, None, ChangedAncestry),
    ] {
        let settings = AdaptiveEngineProcessSettings {
            dynamic_resource_zones_enabled: true,
            pressure_source: AdaptivePressureSource::Either,
            foreground_or_system_cpu_threshold_percent: threshold,
            custom_rules: vec![crate::config::AdaptiveEngineExclusionRule::exact_name(
                "test.exe",
            )],
            ..Default::default()
        };
        let ancestry = if expected == SystemPressure {
            Err("unexpected standalone ancestry read")
        } else {
            Ok(Arc::clone(&foreground))
        };
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: catalogue_with_child,
            process_metadata: |_, _| {},
            visible_window_process_ids: || Some(BTreeSet::new()),
            ..ObservationSources::default()
        })
        .with_ancestry(ancestry)
        .with_foreground_sample(42, None);
        let status = manager.update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: system_cpu,
                user_idle_for: None,
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut allocation,
            &mut priority,
            &mut log,
        );
        let status = status.unwrap();
        assert_eq!(
            status.observation_paused,
            expected == ChangedAncestry,
            "{case}"
        );
        assert_eq!(
            status.scanned_processes,
            if expected == SystemPressure { 2 } else { 0 },
            "{case}"
        );
        assert_eq!(
            observations.catalog_availability(),
            if expected == Quiet {
                ObservationAvailability::NotRequested
            } else {
                ObservationAvailability::Available
            },
            "{case}"
        );
    }
}

#[test]
fn adaptive_engine_only_enriches_catalogue_for_an_enabled_path_exclusion() {
    use crate::{
        config::{
            AdaptiveEngineExclusionRule, AdaptiveEngineProcessSettings, AdaptivePressureSource,
        },
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };

    let name = AdaptiveEngineExclusionRule::exact_name("test.exe");
    let pattern = toml::from_str("executable_name_pattern = 'test*.exe'").unwrap();
    let path = AdaptiveEngineExclusionRule::exact_path(r"C:\Apps\test.exe");
    let disabled_path = AdaptiveEngineExclusionRule {
        enabled: false,
        ..path.clone()
    };
    let _guard = TEST_LOCK.lock().unwrap();
    for (custom_rules, expected_enrichment) in [
        (vec![name.clone(), disabled_path], false),
        (vec![pattern], false),
        (vec![name, path], true),
    ] {
        let settings = AdaptiveEngineProcessSettings {
            limit_background_processors_enabled: true,
            pressure_source: AdaptivePressureSource::System,
            custom_rules,
            ..Default::default()
        };
        let mut observations = CycleObservations::with_placement_catalog(processes().unwrap(), 42);
        let status = AdaptiveEngineProcessManager::default().update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: Some(90.0),
                user_idle_for: None,
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut Default::default(),
            &mut Default::default(),
            &mut ActionLog::default(),
        );
        let status = status.unwrap();
        assert!(!status.observation_paused);
        assert_eq!(status.scanned_processes, 1);
        assert_eq!(observations.paths_enriched(), expected_enrichment);
        assert!(!observations.adaptive_sample_requested());
    }
}

#[test]
fn adaptive_service_protection_reads_only_during_pressure_and_pauses_on_failure() {
    use crate::{
        config::{AdaptiveEngineProcessSettings, AdaptivePressureSource},
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };

    let _guard = TEST_LOCK.lock().unwrap();
    for (exclude, system_cpu, expected_pause) in [
        (true, 20.0, false),
        (false, 90.0, false),
        (true, 90.0, true),
    ] {
        let settings = AdaptiveEngineProcessSettings {
            limit_background_processors_enabled: true,
            pressure_source: AdaptivePressureSource::System,
            exclude_service_hosts: exclude,
            ..Default::default()
        };
        let mut observations = CycleObservations::with_placement_catalog(processes().unwrap(), 42)
            .with_foreground_sample(42, None);
        observations.set_service_process_ids_source(if expected_pause {
            || Err("Services database unavailable in test".into())
        } else {
            || panic!("service-host guard must not query the database for this pass")
        });
        let status = AdaptiveEngineProcessManager::default().update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: Some(system_cpu),
                user_idle_for: None,
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut Default::default(),
            &mut Default::default(),
            &mut ActionLog::default(),
        );
        let status = status.unwrap();
        assert_eq!(status.observation_paused, expected_pause);
        if expected_pause {
            assert_eq!(
                status.last_error.as_deref(),
                Some("Services database unavailable in test")
            );
        }
    }
}

#[test]
fn idle_restraint_still_scans_for_independently_enabled_placement() {
    use crate::{
        config::AdaptiveEngineProcessSettings,
        features::cpu_control::adaptive_engine_process::RestraintIdlePause,
        runtime::automation::adaptive_engine::{
            AdaptiveEngineProcessManager, AdaptiveEngineProcessUpdate,
        },
    };
    use std::time::Duration;

    for placement_enabled in [false, true] {
        let settings = AdaptiveEngineProcessSettings {
            cpu_pressure_restraint_enabled: true,
            pause_restraint_when_idle: true,
            limit_background_processors_enabled: placement_enabled,
            ..Default::default()
        };
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: || Err("background list requested".into()),
            ..ObservationSources::default()
        });
        let snapshot = AdaptiveEngineProcessManager::default().update(
            AdaptiveEngineProcessUpdate {
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: true,
                foreground_process_id: Some(42),
                total_cpu_usage_percent: Some(100.0),
                user_idle_for: Some(Duration::from_secs(settings.restraint_idle_timeout_seconds)),
                running_app: None,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut Default::default(),
            &mut Default::default(),
            &mut ActionLog::default(),
        );
        let snapshot = snapshot.unwrap();
        assert!(snapshot.enabled);
        assert!(!snapshot.cpu_pressure_restraint_active);
        assert_eq!(
            snapshot.restraint_idle_pause,
            Some(RestraintIdlePause::Idle)
        );
        if placement_enabled {
            assert_eq!(
                snapshot.last_error.as_deref(),
                Some("background list requested")
            );
        } else {
            assert_eq!(
                observations.catalog_availability(),
                ObservationAvailability::NotRequested
            );
        }
    }
}

#[test]
fn enrichment_defers_new_generations_without_changing_cached_workload() {
    let _guard = TEST_LOCK.lock().unwrap();
    fn initial() -> Result<Vec<ProcessInfo>, String> {
        let root = processes()?.remove(0);
        Ok(vec![
            root.clone(),
            ProcessInfo {
                id: 101,
                parent_id: Some(42),
                creation_time: None,
                ..root.clone()
            },
            ProcessInfo {
                id: 102,
                parent_id: Some(42),
                creation_time: Some(2),
                ..root
            },
        ])
    }
    fn enrich(record: &mut ProcessInfo) {
        enrich_path(record);
        record.creation_time = match record.id {
            101 => Some(3),
            102 => Some(4),
            _ => record.creation_time,
        };
    }
    let mut observations = CycleObservations::with_sources(ObservationSources {
        process_entries: initial,
        enrich_process_path: enrich,
        ..ObservationSources::counted_catalog()
    });
    let before = observations.processes().unwrap();
    let workload = observations.adaptive_workload(&before);
    assert_eq!(
        *workload,
        std::collections::BTreeMap::from([(42, 1), (102, 2)])
    );
    let selected = observations
        .processes_for_path_matching(|process| process.id == 102)
        .unwrap();
    assert_eq!((selected.len(), selected[0].id), (1, 102));
    assert_eq!(selected[0].creation_time, Some(2));
    assert!(selected[0].image_path.is_none());
    assert!(Arc::ptr_eq(&before, &observations.processes().unwrap()));
    let after = observations.processes_with_paths().unwrap();
    let reused = observations
        .processes_for_path_matching(|_| panic!("full enrichment already available"))
        .unwrap();
    assert!(std::ptr::eq(reused.as_ref(), after.as_ref()));
    assert_eq!(after[1].creation_time, None);
    assert_eq!(after[2].creation_time, Some(2));
    assert_eq!(observations.adaptive_workload(&after), workload);
    assert!(before[2].image_path.is_some());
    for record in &after[1..] {
        assert!(record.image_path.is_none());
        assert_eq!(record.is_critical, None);
        assert!(!record.can_set_information);
    }
    // The actual Thread Priority consumer must skip deferred targets before opening them.
    let mut manager = crate::runtime::automation::thread_priority::ThreadPriorityManager::default();
    let result = manager.update(
        &mut crate::control::thread_priority::ThreadPriorityController::default(),
        &crate::config::ThreadPrioritySettings {
            enabled: true,
            foreground_detection_enabled: true,
            foreground_priority: crate::config::ProcessThreadPrioritySetting::Default,
            background_priority: crate::config::ProcessThreadPrioritySetting::Idle,
            ..Default::default()
        },
        &Default::default(),
        true,
        true,
        Some(42),
        &mut observations,
        &mut ActionLog::default(),
        false,
    );
    assert_eq!(result.failed_processes, 0);
    assert_eq!(result.adjusted_processes, 0);
}

#[test]
fn app_suspension_reports_a_running_app_after_process_enrichment() {
    let _guard = TEST_LOCK.lock().unwrap();

    fn raw_processes() -> Result<Vec<ProcessInfo>, String> {
        let background = ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "test.exe".to_owned(),
            image_path: None,
        };
        let foreground = ProcessInfo {
            id: 7,
            name: "foreground.exe".to_owned(),
            ..background.clone()
        };
        Ok(vec![background, foreground])
    }

    fn app_path(process: &mut ProcessInfo) {
        enrich_path(process);
        if process.id == 7 {
            process.image_path = Some(PathBuf::from(r"C:\Apps\foreground.exe"));
        }
    }

    let path = r"C:\Apps\test.exe";
    let mut observations = CycleObservations::with_sources(ObservationSources {
        process_entries: raw_processes,
        process_metadata: |process, with_path| {
            if with_path {
                app_path(process);
            }
        },
        enrich_process_path: app_path,
        foreground_process_id: || Some(7),
        ..ObservationSources::counted_catalog()
    });
    let settings = AppSuspensionSettings {
        enabled: true,
        background_delay_seconds: 60,
        suspendable_apps: vec![AppSuspensionRule {
            enabled: true,
            selector: path.to_owned().into(),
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
    let mut manager = AppSuspensionManager::default();
    let mut controller = SuspensionController::default();
    let mut action_log = ActionLog::new(8);

    let snapshot = manager.update(
        &mut controller,
        &settings,
        &Default::default(),
        true,
        true,
        Some(7),
        &[],
        &mut observations,
        &mut action_log,
    );

    assert_eq!(snapshot.running_apps, vec![path.to_owned()]);
}

#[test]
#[ignore = "profiles live Windows observations; run alone with --nocapture"]
fn profile_live_observation_costs() {
    use std::time::{Duration, Instant};
    let mut classifier = super::bottleneck::BottleneckSampler::default();
    let mut cpu = crate::cpu::CpuUsageMonitor::default();
    for sample in 0..12 {
        let mut observations = CycleObservations::default();
        let start = Instant::now();
        let processes = observations.processes().expect("process observation");
        let process_time = start.elapsed();
        let start = Instant::now();
        let visible = observations
            .visible_window_process_ids()
            .expect("visible windows");
        let _ = observations.adaptive_workload(&processes);
        let window_time = start.elapsed();
        let protected = ProtectedProcesses::capture(
            &processes,
            None,
            visible,
            None,
            None,
            verified_process_executable_path,
        );
        let mut groups = Vec::new();
        for prefilter in [false, true] {
            let start = Instant::now();
            let group: BTreeSet<_> = processes
                .iter()
                .filter(|process| !prefilter || protected.may_contain(process))
                .filter(|process| {
                    crate::foreground::process_executable_path(process)
                        .is_some_and(|path| protected.contains(process.id, &path))
                })
                .map(|process| process.id)
                .collect();
            eprintln!(
                "sample={sample} prefilter={prefilter} grouping_us={}",
                start.elapsed().as_micros()
            );
            groups.push(group);
        }
        assert_eq!(
            groups[0], groups[1],
            "visible process membership changed during the probe"
        );
        let start = Instant::now();
        let total_cpu = cpu.sample_usage();
        let cpu_time = start.elapsed();
        let start = Instant::now();
        let status = classifier.sample(total_cpu.percent);
        assert!(status.last_error.is_none(), "{:?}", status.last_error);
        eprintln!(
            "sample={sample} processes={:?} windows={:?} cpu={:?} bottleneck={:?}",
            process_time,
            window_time,
            cpu_time,
            start.elapsed()
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

#[test]
fn native_catalog_keeps_toolhelp_identity_and_policy_metadata() {
    let pid = std::process::id();
    let mut expected = crate::foreground::process_list::list_process_entries()
        .expect("Toolhelp snapshot")
        .into_iter()
        .find(|row| row.id == pid)
        .expect("test process in Toolhelp snapshot");
    observe_policy_process_metadata(&mut expected, true);
    assert!(expected.creation_time.is_some());
    assert!(expected.image_path.is_some());

    let rows = CycleObservations::default()
        .processes_with_paths()
        .expect("automation catalog");
    let observed = rows
        .iter()
        .find(|row| row.id == pid)
        .expect("test process in automation catalog");
    assert_eq!(observed, &expected);
}
