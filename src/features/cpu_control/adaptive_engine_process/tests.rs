use super::*;
use crate::config::AdaptiveEngineProcessSettings;

fn observed_process(id: u32) -> ProcessInfo {
    ProcessInfo {
        id,
        creation_time: Some(u64::from(id)),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: format!("{id}.exe"),
        image_path: Some(PathBuf::from(format!(r"C:\Apps\{id}.exe"))),
    }
}

#[test]
fn foreground_zone_members_match_catalog_order_and_generation() {
    let catalog = [
        observed_process(20),
        observed_process(80),
        observed_process(10),
        ProcessInfo {
            creation_time: Some(99),
            ..observed_process(20)
        },
    ];
    let group = BTreeSet::from([10, 20, 30]);
    let members = foreground_zone_processes(&catalog, &group);
    assert_eq!(
        members
            .iter()
            .map(|p| (p.id, p.creation_time))
            .collect::<Vec<_>>(),
        [(10, Some(10)), (20, Some(99))]
    );
    assert!(foreground_zone_processes(&catalog, &BTreeSet::new()).is_empty());
    assert!(foreground_zone_processes(&[], &group).is_empty());
}

#[test]
fn restraint_catalog_keeps_role_protections_and_service_guards_independent() {
    use AdaptiveEngineProcessTier::{Background, Focused, VisibleWindow};
    let settings = AdaptiveEngineProcessSettings {
        protect_focused_app: false,
        protect_focused_children: true,
        ..Default::default()
    };
    let catalog = [
        observed_process(41),
        observed_process(43),
        observed_process(45),
        observed_process(47),
        observed_process(49),
        observed_process(51),
        observed_process(53),
        ProcessInfo {
            session_id: None,
            ..observed_process(55)
        },
        ProcessInfo {
            session_id: Some(0),
            ..observed_process(57)
        },
        ProcessInfo {
            is_service_account: Some(true),
            ..observed_process(59)
        },
        ProcessInfo {
            is_critical: None,
            ..observed_process(61)
        },
        ProcessInfo {
            can_set_information: false,
            ..observed_process(63)
        },
    ];
    let services = BTreeSet::from([53]);
    let mut eligibility = ProcessEligibility {
        process_guard: &ProcessGuardSettings::default(),
        current_process_id: 49,
        current_session_id: 1,
        running_app: &RunningAppSelection::Selected {
            id: 51,
            creation_time: 51,
            path: PathBuf::from(r"C:\Apps\51.exe"),
            unresolved: Vec::new(),
        },
        allow_cross_session_process_control: true,
        explicit_cpu_allocation_rules: &[],
        exclusions: &ProcessExclusions::new(&settings),
        service_process_ids: Some(&services),
    };
    let tiers = |rules: &ProcessEligibility<'_>, pressure| {
        rules
            .restraint_catalog(
                &catalog,
                41,
                &BTreeSet::from([41, 43]),
                &BTreeSet::from([41, 45]),
                pressure,
            )
            .into_iter()
            .map(|(id, (_, tier))| (id, tier))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tiers(&eligibility, true),
        [(41, Focused), (45, VisibleWindow), (47, Background)]
    );
    assert_eq!(
        tiers(&eligibility, false),
        [(45, VisibleWindow), (47, Background)]
    );
    let mut replacement = observed_process(51);
    replacement.creation_time = Some(52);
    assert!(eligibility
        .restraint_catalog(&[replacement], 41, &BTreeSet::new(), &BTreeSet::new(), true)
        .contains_key(&51));
    eligibility.service_process_ids = None;
    assert_eq!(
        tiers(&eligibility, false),
        [
            (45, VisibleWindow),
            (47, Background),
            (53, Background),
            (55, Background),
            (57, Background),
            (59, Background),
        ]
    );
}

#[test]
fn missing_placement_selection_cancels_the_hold_before_preflight() {
    let mut samples = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        restraint_priority: AdaptiveRestraintPriority::ProcessorPlacementOnly,
        maximum_restrained_apps: 2,
        ..Default::default()
    });
    assert!(samples.sample(0, 0).is_none());
    samples
        .manager
        .tracked_processes
        .get_mut(&42)
        .unwrap()
        .pressure_restraint = PressureRestraintEpisode {
        hot_since: Some(samples.started_at),
        selected_since: Some(samples.started_at),
        below_since: None,
    };
    let candidate = ProcessControlTarget::automatic(
        42,
        "worker.exe".to_owned(),
        PathBuf::from(samples.path),
        samples.creation_time,
    );
    let mut failures = PriorityFailures::default();
    let result = samples.manager.reconcile_restraint(
        RestraintPass {
            settings: &samples.settings,
            explicit_cpu_allocation_rules: &[],
            allow_cross_session_process_control: false,
            restraint_idle_pause: None,
            priority_efficiency_controller: &mut PriorityEfficiencyController::default(),
            cpu_allocation_coordinator: &mut CpuAllocationCoordinator::default(),
            action_log: &mut ActionLog::default(),
            failures: &mut failures,
        },
        vec![(500, samples.started_at, candidate)],
        None,
        vec![],
    );
    assert_eq!(result.placement_limit, Some(2));
    assert!(result.placement_attempts.is_empty() && result.cpu_allocation_targets.is_empty());
    assert_eq!(result.skipped_processes, 0);
    assert_eq!(failures.count, 0);
    let episode = &samples.manager.tracked_processes[&42].pressure_restraint;
    assert!(episode.hot_since.is_none() && episode.selected_since.is_none());
}

#[test]
fn zone_status_distinguishes_fallback_from_failed_restoration() {
    let mut generation = cpu_allocation::CpuAllocationGeneration {
        snapshot: Default::default(),
        zone_counts: None,
        fallback_count: 3,
        zone_failure: cpu_allocation::ZoneAllocationFailure::Overridden,
    };
    let mut zones = DynamicResourceZoneSnapshot {
        foreground_processors: 4,
        background_processors: 2,
        ..Default::default()
    };
    zones.record_allocation(&generation, true, true);
    assert_eq!(zones.status, ZoneStatus::Overridden);
    assert_eq!(zones.reason, "zone_foreground_unavailable");
    assert_eq!(zones.background_limit_targets, 3);
    assert_eq!(
        (zones.foreground_processors, zones.background_processors),
        (0, 0)
    );
    generation.snapshot.failed_processes = 1;
    zones.record_allocation(&generation, true, true);
    assert_eq!(zones.status, ZoneStatus::Degraded);
    assert_eq!(zones.reason, "zone_retry");
}

#[test]
fn quiet_pressure_skips_foreground_and_hot_pressure_requires_visibility() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pressure_source: AdaptivePressureSource::System,
        dynamic_resource_zones_enabled: false,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };
    let exclusions = ProcessExclusions::new(&settings);
    let mut manager = AdaptiveEngineProcessManager::default();
    let coordinator = CpuAllocationCoordinator::default();
    let mut quiet = CycleObservations::with_processes(Vec::new())
        .with_foreground_source(|| panic!("quiet pass should not request a foreground sample"))
        .with_visible_window_source(|| panic!("quiet pass should not request visibility"));
    let observed = manager
        .observe_pressure(&exclusions, 42, Some(10.0), &coordinator, &mut quiet)
        .unwrap();
    assert!(observed.background_catalog.is_none());
    assert!(observed.foreground_group.is_empty());

    let mut hot = CycleObservations::with_processes(vec![observed_process(42)])
        .with_foreground_source(|| Some(42))
        .with_visible_window_source(|| None);
    assert!(matches!(
        manager.observe_pressure(&exclusions, 42, Some(95.0), &coordinator, &mut hot),
        Err(("visible windows are unavailable", None))
    ));
}

#[test]
fn sampling_forgets_excluded_visible_and_reused_processes() {
    use AdaptiveEngineProcessTier::{Background, VisibleWindow};
    let mut manager = AdaptiveEngineProcessManager::default();
    let priority = PriorityEfficiencyController::default();
    let allocation = CpuAllocationCoordinator::default();
    let mut settings = AdaptiveEngineProcessSettings::default();
    let catalog = [
        observed_process(41),
        observed_process(42),
        observed_process(43),
        observed_process(44),
    ];
    let mut pass = |settings: &AdaptiveEngineProcessSettings,
                    entries: &[(usize, AdaptiveEngineProcessTier)],
                    reused_pid: Option<u32>| {
        let mut processes = entries
            .iter()
            .map(|&(index, tier)| {
                let process = &catalog[index];
                (process.id, (process, tier))
            })
            .collect::<BTreeMap<_, _>>();
        let mut reads = Vec::new();
        manager.sample_candidates(
            CandidateRules {
                settings,
                process_guard: &ProcessGuardSettings::default(),
                explicit_cpu_allocation_rules: &[],
                exact_paths_required: !settings.custom_rules.is_empty(),
                independent_placement_applies: true,
                audio_process_ids: None,
            },
            &mut processes,
            &mut BTreeMap::new(),
            &priority,
            &allocation,
            |id| {
                reads.push(id);
                let generation = if Some(id) == reused_pid {
                    91
                } else {
                    u64::from(id)
                };
                Some((
                    ProcessCpuSample {
                        sampled_at: Instant::now(),
                        cpu_time_100ns: 1,
                    },
                    generation,
                ))
            },
        );
        (
            reads,
            manager
                .tracked_processes
                .keys()
                .copied()
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(
        pass(
            &settings,
            &[(2, Background), (0, Background), (1, Background)],
            None
        ),
        (vec![41, 42, 43], vec![41, 42, 43])
    );
    settings
        .custom_rules
        .push(crate::config::AdaptiveEngineExclusionRule::exact_path(
            r"C:\Apps\43.exe",
        ));
    assert_eq!(
        pass(
            &settings,
            &[
                (1, VisibleWindow),
                (0, Background),
                (3, Background),
                (2, Background)
            ],
            Some(41)
        ),
        (vec![41, 44], vec![44])
    );
}

#[test]
fn placement_skips_unused_load_and_reports_missing_zone_topology() {
    let mut settings = AdaptiveEngineProcessSettings {
        cpu_allocation_method: CpuAllocationMethod::ReduceAffinity,
        background_processor_selection: BackgroundProcessorSelection::LeastUsed,
        ..Default::default()
    };
    let limit_only = PlacementPolicies {
        limit: true,
        zones: false,
    };
    assert!(!limit_only.needs_load(&settings));
    settings.cpu_allocation_method = CpuAllocationMethod::CpuSetsSoft;
    assert!(limit_only.needs_load(&settings));
    settings
        .dynamic_resource_zone_settings
        .background_processor_selection = BackgroundProcessorSelection::AllCoresNoSmt;
    let zones_only = PlacementPolicies {
        limit: false,
        zones: true,
    };
    assert!(!zones_only.needs_load(&settings));
    let mut status = DynamicResourceZoneSnapshot::default();
    let selections = AdaptiveEngineProcessManager::default().placement_selections(
        &settings,
        Some(Err("topology missing")),
        zones_only,
        false,
        &mut status,
    );
    assert!(selections.limit.is_none() && selections.zones.is_none());
    assert_eq!(selections.error.as_deref(), Some("topology missing"));
    assert_eq!(status.status, ZoneStatus::Unavailable);
}

#[test]
fn repeated_failures_suppress_future_adaptive_engine_process_attempts_once() {
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut log = ActionLog::new(8);
    let executable_path = r"C:\Apps\app.exe";

    manager.record_process_failure(executable_path);
    manager.record_process_failure(r"C:/Apps/app.exe");
    assert!(!manager.is_process_suppressed(42, executable_path, &mut log, &mut BTreeSet::new()));
    assert!(log.entries().is_empty());

    manager.record_process_failure(executable_path);
    assert!(manager.is_process_suppressed(42, executable_path, &mut log, &mut BTreeSet::new()));
    assert!(manager.is_process_suppressed(43, r"C:/Apps/app.exe", &mut log, &mut BTreeSet::new()));

    let entries = log.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].process_name, executable_path);
    assert_eq!(entries[0].result, ActionLogResult::Skipped);
}

#[test]
fn focus_and_launch_profile_window_includes_new_processes_only() {
    assert!(process_age_in_focus_and_launch_window(
        Duration::from_secs(2),
        FOCUS_AND_LAUNCH_PROFILE_WINDOW,
    ));
    assert!(process_age_in_focus_and_launch_window(
        FOCUS_AND_LAUNCH_PROFILE_WINDOW,
        FOCUS_AND_LAUNCH_PROFILE_WINDOW,
    ));
    assert!(!process_age_in_focus_and_launch_window(
        FOCUS_AND_LAUNCH_PROFILE_WINDOW + Duration::from_millis(1),
        FOCUS_AND_LAUNCH_PROFILE_WINDOW,
    ));
}

#[test]
fn process_guard_controls_background_restraint_independently_of_focus_protection() {
    let name = "audiodg.exe";
    let mut guard = ProcessGuardSettings::default();
    let skip =
        |guard: &ProcessGuardSettings, focused| should_skip_process(guard, 42, name, 100, focused);
    assert!(skip(&guard, false));
    guard.set_enabled(name, false);
    assert!(!skip(&guard, false));
    assert!(skip(&guard, true));
    guard.set_enabled(name, true);
    assert!(skip(&guard, false));
}

#[test]
fn foreground_skip_matches_pid_or_process_group() {
    let foreground_group = BTreeSet::from([42, 43]);
    assert!(should_skip_foreground_process(
        42,
        Some(42),
        &foreground_group
    ));
    assert!(should_skip_foreground_process(
        43,
        Some(42),
        &foreground_group
    ));
    assert!(!should_skip_foreground_process(
        99,
        Some(42),
        &foreground_group
    ));
}

#[test]
fn observed_window_owner_is_protected_without_an_executable_image() {
    let process = |id, image_path: Option<&str>| ProcessInfo {
        id,
        creation_time: image_path.map(|_| u64::from(id)),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "app.exe".to_owned(),
        image_path: image_path.map(PathBuf::from),
    };
    let pathless_id = u32::MAX;
    let processes = [
        process(42, Some(r"C:\Apps\Visible\app.exe")),
        process(43, Some(r"c:\apps\visible\APP.EXE")),
        process(44, Some(r"C:\Apps\Other\app.exe")),
        process(45, Some(r"C:\Apps\Foreground\app.exe")),
        process(pathless_id, None),
    ];
    let windows = Arc::new(BTreeSet::from([42, 45, pathless_id]));
    let mut executable_paths = BTreeMap::new();
    assert_eq!(
        visible_window_group_ids(
            &CycleObservations::default(),
            &processes,
            &BTreeSet::from([45]),
            &windows,
            &mut executable_paths,
        ),
        BTreeSet::from([42, 43, pathless_id])
    );
    assert!(!executable_paths.contains_key(&42));
}

#[test]
fn adaptive_engine_process_keeps_relative_restraints_when_foreground_saturates_cpu() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };

    assert!(!cpu_pressure_restraint_should_run(
        &settings,
        Some(69.0),
        None
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(70.0),
        None
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(85.0),
        None
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(100.0),
        None
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(85.0),
        Some(100.0)
    ));
}

#[test]
fn adaptive_engine_process_runs_under_system_cpu_pressure() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };

    assert!(!cpu_pressure_restraint_should_run(
        &settings,
        Some(10.0),
        Some(69.0)
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(10.0),
        Some(70.0)
    ));
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        None,
        Some(70.0)
    ));
}

#[test]
fn cpu_pressure_restraint_uses_recovery_band_before_stopping() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        cpu_recovery_threshold_percent: 20,
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();

    assert!(!manager.update_background_pressure(&settings, Some(10.0), Some(69.0)));
    assert!(manager.update_background_pressure(&settings, Some(10.0), Some(70.0)));
    assert!(manager.update_background_pressure(&settings, None, None));
    assert!(manager.update_background_pressure(&settings, Some(10.0), Some(66.0)));
    assert!(manager.update_background_pressure(&settings, Some(10.0), Some(65.0)));
    assert!(manager.update_background_pressure(&settings, Some(85.0), Some(65.0)));
    assert!(!manager.update_background_pressure(&settings, Some(10.0), Some(64.9)));
}

#[test]
fn selected_pressure_source_controls_trigger_and_recovery() {
    use AdaptivePressureSource::{Both, Either, Foreground, System};

    for (source, trigger_inputs, recovery_inputs, rejected_inputs) in [
        (
            Either,
            [Some(70.0), None],
            [None, Some(65.0)],
            [None, Some(64.0)],
        ),
        (
            System,
            [None, Some(70.0)],
            [None, Some(65.0)],
            [Some(75.0), None],
        ),
        (
            Foreground,
            [Some(70.0), None],
            [Some(65.0), None],
            [None, Some(75.0)],
        ),
        (
            Both,
            [Some(70.0), Some(70.0)],
            [Some(65.0), Some(65.0)],
            [Some(75.0), None],
        ),
    ] {
        let settings = AdaptiveEngineProcessSettings {
            cpu_pressure_restraint_enabled: true,
            pressure_source: source,
            foreground_or_system_cpu_threshold_percent: 70,
            ..Default::default()
        };
        let mut manager = AdaptiveEngineProcessManager::default();
        assert!(!manager.update_background_pressure(
            &settings,
            recovery_inputs[0],
            recovery_inputs[1]
        ));
        assert!(manager.update_background_pressure(
            &settings,
            trigger_inputs[0],
            trigger_inputs[1]
        ));
        assert!(manager.update_background_pressure(
            &settings,
            recovery_inputs[0],
            recovery_inputs[1]
        ));
        assert!(!manager.update_background_pressure(
            &settings,
            rejected_inputs[0],
            rejected_inputs[1]
        ));
    }
}

#[test]
fn new_pressure_source_requires_fresh_trigger_instead_of_old_recovery_band() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(manager.update_background_pressure(&settings, Some(70.0), Some(65.0)));
    manager.allocation_settings = Some(settings.clone());
    assert!(!manager.update_background_pressure(
        &AdaptiveEngineProcessSettings {
            pressure_source: AdaptivePressureSource::System,
            ..settings
        },
        Some(70.0),
        Some(65.0),
    ));
}

#[test]
fn both_pressure_signals_use_their_own_trigger_and_recovery_boundaries() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pressure_source: AdaptivePressureSource::Both,
        foreground_or_system_cpu_threshold_percent: 80,
        foreground_cpu_threshold_percent: Some(30),
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(!manager.update_background_pressure(&settings, None, Some(80.0)));
    assert!(!manager.update_background_pressure(&settings, Some(30.0), None));
    assert!(!manager.update_background_pressure(&settings, Some(29.9), Some(80.0)));
    assert!(!manager.update_background_pressure(&settings, Some(30.0), Some(79.9)));
    assert!(manager.update_background_pressure(&settings, Some(30.0), Some(80.0)));
    assert!(manager.update_background_pressure(&settings, Some(25.0), Some(75.0)));
    assert!(!manager.update_background_pressure(&settings, Some(30.0), Some(74.9)));
    assert!(manager.update_background_pressure(&settings, Some(30.0), Some(80.0)));
    assert!(!manager.update_background_pressure(&settings, Some(24.9), Some(80.0)));
}

#[test]
fn either_pressure_signal_can_maintain_an_existing_qualified_gate() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 80,
        foreground_cpu_threshold_percent: Some(30),
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(!manager.update_background_pressure(&settings, None, Some(75.0)));
    assert!(manager.update_background_pressure(&settings, Some(30.0), None));
    assert!(manager.update_background_pressure(&settings, None, Some(75.0)));
    assert!(!manager.update_background_pressure(&settings, None, Some(74.9)));
    assert!(manager.update_background_pressure(&settings, None, Some(80.0)));
    assert!(manager.update_background_pressure(&settings, Some(25.0), None));
    assert!(!manager.update_background_pressure(&settings, Some(24.9), None));
}

#[test]
fn zero_foreground_usage_releases_pressure_with_a_one_percent_override() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 80,
        foreground_cpu_threshold_percent: Some(1),
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(manager.update_background_pressure(&settings, Some(1.0), Some(30.0)));
    assert!(manager.update_background_pressure(&settings, Some(0.25), Some(30.0)));
    assert!(!manager.update_background_pressure(&settings, Some(0.0), Some(30.0)));
}

#[test]
fn effective_threshold_changes_require_fresh_pressure() {
    let mut settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 80,
        foreground_cpu_threshold_percent: Some(30),
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(manager.update_background_pressure(&settings, Some(30.0), None));
    manager.allocation_settings = Some(settings.clone());
    settings.foreground_cpu_threshold_percent = Some(35);
    assert!(!manager.update_background_pressure(&settings, Some(33.0), None));
    assert!(manager.update_background_pressure(&settings, Some(35.0), None));

    manager.allocation_settings = Some(settings.clone());
    settings.foreground_or_system_cpu_threshold_percent = 85;
    assert!(!manager.update_background_pressure(&settings, None, Some(83.0)));
    assert!(manager.update_background_pressure(&settings, None, Some(85.0)));
}

#[test]
fn unused_foreground_override_does_not_reset_system_pressure() {
    let mut settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pressure_source: AdaptivePressureSource::System,
        foreground_or_system_cpu_threshold_percent: 80,
        foreground_cpu_threshold_percent: Some(30),
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    assert!(manager.update_background_pressure(&settings, None, Some(80.0)));
    manager.allocation_settings = Some(settings.clone());
    settings.foreground_cpu_threshold_percent = Some(95);
    assert!(manager.update_background_pressure(&settings, None, Some(75.0)));
}

#[test]
fn adaptive_engine_process_selects_highest_scored_candidates() {
    let max_targeted = 6;
    let candidates = (0..=u32::from(max_targeted))
        .map(|process_id| AdaptiveEngineProcessCandidate {
            process_id,
            decision: AdaptiveEngineProcessDecision::LimitProcessors,
            usage_tenths: Some(process_id as u16),
            score: process_id,
        })
        .collect::<Vec<_>>();

    let selected = select_adaptive_engine_process_candidates(candidates, max_targeted, true, None);

    assert_eq!(selected.len(), usize::from(max_targeted));
    assert!(!selected.iter().any(|candidate| candidate.process_id == 0));
}

#[test]
fn background_placement_ranking_matches_full_order_at_each_cap() {
    for scores in [
        vec![700; 64],
        (0..64).collect(),
        (0..64).rev().collect(),
        (0..64).map(|id| (id * 19) % 7).collect(),
        // A sorted prefix alone is insufficient when the last row outranks it.
        [vec![200; 63], vec![900]].concat(),
    ] {
        let mut expected = (0..scores.len()).collect::<Vec<_>>();
        expected.sort_by_key(|&id| (Reverse(scores[id]), id));
        for cap in [0, 1, 4, 8, 31, 32, 33, 64, 80] {
            let candidates = scores
                .iter()
                .enumerate()
                .map(|(id, &score)| AdaptiveEngineProcessCandidate {
                    process_id: id as u32,
                    decision: AdaptiveEngineProcessDecision::LimitProcessors,
                    score,
                    usage_tenths: Some(score as u16),
                })
                .collect();
            let selected = select_adaptive_engine_process_candidates(candidates, cap, true, None);
            assert_eq!(
                selected
                    .iter()
                    .map(|c| c.process_id as usize)
                    .collect::<Vec<_>>(),
                expected[..usize::from(cap.max(1)).min(expected.len())],
                "cap {cap}, scores {scores:?}",
            );
        }
    }
}

#[test]
fn background_placement_uses_current_sample_identity_and_preserves_cooldown() {
    let mut samples = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: true,
        background_app_cpu_threshold_percent: 70,
        ..Default::default()
    });
    assert!(samples.sample(0, 0).is_none());
    let candidate = samples.sample(1, 10_000_000).unwrap();
    let process = ProcessInfo {
        id: 42,
        name: "worker.exe".into(),
        creation_time: Some(samples.creation_time),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        image_path: None,
    };
    let limit = crate::cpu_topology::test_selection(0b11);
    let zone = crate::cpu_topology::test_selection(0b01);
    let tracked = &mut samples.manager.tracked_processes;
    let mut cooling = tracked[&42].clone();
    cooling.selected = true;
    cooling.below_since = Some(samples.started_at);
    tracked.insert(43, cooling);
    let plan = |process: &ProcessInfo, tracked: &mut BTreeMap<_, _>, candidate| {
        plan_background_placement(
            &samples.settings,
            vec![candidate],
            &BTreeMap::from([(process.id, (process, samples.tier))]),
            tracked,
            Some(&limit),
            Some(&zone),
        )
    };
    let placement = plan(&process, tracked, candidate);
    assert_eq!(placement.limits.len(), 1);
    assert_eq!(placement.zones.len(), 1);
    assert_eq!(placement.limits[0].selection, limit);
    assert_eq!(placement.zones[0].selection, zone);
    for target in [&placement.limits[0], &placement.zones[0]] {
        assert_eq!(target.process_id, 42);
        assert_eq!(target.creation_time, samples.creation_time);
        assert_eq!(target.executable_path, samples.path);
    }
    assert!(tracked[&42].selected);
    let reused = ProcessInfo {
        creation_time: Some(samples.creation_time + 1),
        ..process
    };
    let candidate = adaptive_engine_process_candidate(
        42,
        &tracked[&42],
        AdaptiveEngineProcessDecision::LimitProcessors,
    );
    let stale = plan(&reused, tracked, candidate);
    assert!(stale.limits.is_empty() && stale.zones.is_empty());
    assert!(!tracked[&42].selected);
    assert!(tracked[&43].selected);
    assert_eq!(tracked[&43].below_since, Some(samples.started_at));
}

#[test]
fn restraint_limit_counts_accepted_targets_and_preserves_exact_samples() {
    let now = Instant::now();
    let candidates = || {
        [
            (1, 700, true),
            (2, 800, false),
            (3, 750, false),
            (4, 710, false),
        ]
        .into_iter()
        .map(|(id, usage, selected)| {
            (
                candidate_score(usage, selected),
                now + Duration::from_millis(u64::from(id)),
                ProcessControlTarget::automatic(
                    id,
                    "worker.exe".into(),
                    PathBuf::from(r"C:\Apps\worker.exe"),
                    100 + u64::from(id),
                ),
            )
        })
        .collect()
    };
    let mut visited = Vec::new();
    let selected = select_restraint_candidates(candidates(), Some(1), |target| {
        visited.push(target.id);
        target.id != 2
    });
    assert_eq!(visited, [2, 1]);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].0, now + Duration::from_millis(1));
    assert_eq!(selected[0].1.id, 1);
    assert_eq!(selected[0].1.creation_time, 101);
    let placement = select_restraint_candidates(candidates(), None, |_| true);
    assert_eq!(
        placement
            .iter()
            .map(|(_, target)| target.id)
            .collect::<Vec<_>>(),
        [2, 1, 3, 4],
    );
}

#[test]
fn independent_placement_cap_skips_candidates_that_would_take_no_action() {
    for (limiter_available, decision) in [
        (true, AdaptiveEngineProcessDecision::LowerPriority),
        (false, AdaptiveEngineProcessDecision::LimitProcessors),
    ] {
        let candidates = vec![
            AdaptiveEngineProcessCandidate {
                process_id: 1,
                decision,
                usage_tenths: Some(790),
                score: 1_200,
            },
            AdaptiveEngineProcessCandidate {
                process_id: 2,
                decision: AdaptiveEngineProcessDecision::LimitProcessors,
                usage_tenths: Some(810),
                score: 810,
            },
        ];
        let selected =
            select_adaptive_engine_process_candidates(candidates, 1, limiter_available, Some(80));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].process_id, 2);
    }
}

#[test]
fn adaptive_engine_process_selection_can_replace_cooler_selected_process() {
    let now = Instant::now();
    let selected = AdaptiveEngineProcessProcess {
        executable_path: r"C:\Apps\selected.exe".to_owned(),
        creation_time: 1,
        tier: AdaptiveEngineProcessTier::Background,
        previous_cpu_time: None,
        last_usage_tenths: Some(100),
        pressure_restraint: PressureRestraintEpisode::default(),
        below_since: None,
        active_since: Some(now - Duration::from_secs(60)),
        selected: true,
    };
    let hotter = AdaptiveEngineProcessProcess {
        executable_path: r"C:\Apps\hotter.exe".to_owned(),
        creation_time: 2,
        tier: AdaptiveEngineProcessTier::Background,
        previous_cpu_time: None,
        last_usage_tenths: Some(900),
        pressure_restraint: PressureRestraintEpisode::default(),
        below_since: None,
        active_since: Some(now),
        selected: false,
    };

    let selected = select_adaptive_engine_process_candidates(
        vec![
            adaptive_engine_process_candidate(
                1,
                &selected,
                AdaptiveEngineProcessDecision::LimitProcessors,
            ),
            adaptive_engine_process_candidate(
                2,
                &hotter,
                AdaptiveEngineProcessDecision::LimitProcessors,
            ),
        ],
        1,
        true,
        None,
    );

    assert_eq!(selected[0].process_id, 2);
}

#[test]
fn adaptive_engine_process_candidate_score_uses_only_cpu_and_selection_stickiness() {
    let now = Instant::now();
    let process = |selected| AdaptiveEngineProcessProcess {
        executable_path: r"C:\Apps\worker.exe".to_owned(),
        creation_time: 1,
        tier: AdaptiveEngineProcessTier::Background,
        previous_cpu_time: None,
        last_usage_tenths: Some(100),
        pressure_restraint: PressureRestraintEpisode::default(),
        below_since: None,
        active_since: Some(now),
        selected,
    };

    let first = adaptive_engine_process_candidate(
        1,
        &process(false),
        AdaptiveEngineProcessDecision::LowerPriority,
    );
    let repeated = adaptive_engine_process_candidate(
        1,
        &process(false),
        AdaptiveEngineProcessDecision::LowerPriority,
    );

    assert_eq!(first.score, repeated.score);
    let selected = adaptive_engine_process_candidate(
        1,
        &process(true),
        AdaptiveEngineProcessDecision::LowerPriority,
    );
    assert_eq!(selected.score, first.score + SELECTION_STICKINESS_TENTHS);
}

#[test]
fn limit_background_processors_is_immediate_for_background_only() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        limit_background_processors_enabled: true,
        ..Default::default()
    };

    assert_eq!(
        adaptive_engine_process_process_decision(
            &settings,
            AdaptiveEngineProcessTier::VisibleWindow
        ),
        AdaptiveEngineProcessDecision::LowerPriority
    );
    assert_eq!(
        adaptive_engine_process_process_decision(&settings, AdaptiveEngineProcessTier::Background),
        AdaptiveEngineProcessDecision::LimitProcessors
    );

    let priority_only = AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: false,
        ..settings
    };
    assert_eq!(
        adaptive_engine_process_process_decision(
            &priority_only,
            AdaptiveEngineProcessTier::Background
        ),
        AdaptiveEngineProcessDecision::LowerPriority
    );
}

#[test]
fn load_aware_core_mask_picks_low_load_standard_processors() {
    let processors = vec![
        LogicalProcessorInfo {
            index: 0,
            core_index: 0,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 1,
            core_index: 1,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 2,
            core_index: 2,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 3,
            core_index: 3,
            kind: LogicalProcessorKind::Standard,
            efficiency_class: 0,
        },
    ];
    let usages = vec![80.0, 10.0, 70.0, 20.0];

    let mask = load_aware_limited_core_mask(&processors, &usages, 50, None).unwrap();

    assert_eq!(mask, 0b1010);
}

#[test]
fn scoped_placement_waits_for_a_meaningful_load_improvement() {
    let processors: [_; 4] = std::array::from_fn(|index| LogicalProcessorInfo {
        index,
        core_index: index,
        kind: LogicalProcessorKind::Standard,
        efficiency_class: 0,
    });
    let mut manager = AdaptiveEngineProcessManager::default();
    let start = Instant::now();
    let mut select = |percent, usages: [f32; 4], elapsed_ms| {
        manager.load_aware_cpu_allocation_mask(
            percent,
            None,
            CpuAllocationPolicy::ScopedRestraint,
            &processors,
            &usages,
            start + Duration::from_millis(elapsed_ms),
        )
    };
    let first_pair_is_cooler = [5.0, 5.0, 35.0, 35.0];
    let second_pair_is_cooler = [35.0, 35.0, 5.0, 5.0];

    assert_eq!(select(50, first_pair_is_cooler, 0), Some(0b0011));
    assert_eq!(select(50, second_pair_is_cooler, 2_999), Some(0b0011));
    assert_eq!(select(50, [10.0, 10.0, 5.0, 5.0], 3_000), Some(0b0011));
    assert_eq!(select(50, second_pair_is_cooler, 3_001), Some(0b1100));
    assert_eq!(select(50, first_pair_is_cooler, 3_002), Some(0b1100));
    assert_eq!(select(25, first_pair_is_cooler, 3_003), Some(0b0001));
}

#[test]
fn processor_limiting_detects_pressure_without_priority_restraint() {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: false,
        limit_background_processors_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };

    assert!(cpu_pressure_restraint_should_run(
        &settings,
        None,
        Some(70.0)
    ));
}

#[test]
fn dynamic_resource_zones_keep_foreground_and_background_disjoint() {
    assert_eq!(dynamic_background_zone_percent(75), 25);
    assert_eq!(dynamic_background_zone_percent(100), 1);
    assert_eq!(
        dynamic_resource_zone_masks(0xFFFF, 0xF000),
        Some((0x0FFF, 0xF000))
    );
    assert_eq!(dynamic_resource_zone_masks(0xFFFF, 0xFFFF), None);
    assert_eq!(dynamic_resource_zone_masks(0xFFFF, 0), None);
}

#[test]
fn load_aware_core_mask_respects_all_performance_and_efficiency_pools() {
    let processors = vec![
        LogicalProcessorInfo {
            index: 0,
            core_index: 0,
            kind: LogicalProcessorKind::Performance,
            efficiency_class: 1,
        },
        LogicalProcessorInfo {
            index: 1,
            core_index: 1,
            kind: LogicalProcessorKind::Efficiency,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 2,
            core_index: 2,
            kind: LogicalProcessorKind::Efficiency,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 3,
            core_index: 3,
            kind: LogicalProcessorKind::Performance,
            efficiency_class: 1,
        },
    ];
    let usages = vec![1.0, 90.0, 10.0, 2.0];

    assert_eq!(
        load_aware_limited_core_mask(&processors, &usages, 50, None),
        Some(0b1001)
    );
    assert_eq!(
        load_aware_limited_core_mask(
            &processors,
            &usages,
            50,
            Some(LogicalProcessorKind::Performance),
        ),
        Some(0b0001)
    );
    assert_eq!(
        load_aware_limited_core_mask(
            &processors,
            &usages,
            50,
            Some(LogicalProcessorKind::Efficiency),
        ),
        Some(0b0100)
    );
    assert_eq!(
        load_aware_limited_core_mask(
            &processors,
            &usages,
            100,
            Some(LogicalProcessorKind::Performance),
        ),
        Some(0b1001)
    );
    assert_eq!(
        load_aware_limited_core_mask(
            &processors,
            &usages,
            100,
            Some(LogicalProcessorKind::Efficiency),
        ),
        Some(0b0110)
    );
}

#[test]
fn processor_selection_resolves_topology_and_custom_masks() {
    let processors = vec![
        LogicalProcessorInfo {
            index: 0,
            core_index: 0,
            kind: LogicalProcessorKind::Performance,
            efficiency_class: 1,
        },
        LogicalProcessorInfo {
            index: 1,
            core_index: 0,
            kind: LogicalProcessorKind::Performance,
            efficiency_class: 1,
        },
        LogicalProcessorInfo {
            index: 2,
            core_index: 1,
            kind: LogicalProcessorKind::Efficiency,
            efficiency_class: 0,
        },
        LogicalProcessorInfo {
            index: 3,
            core_index: 2,
            kind: LogicalProcessorKind::Efficiency,
            efficiency_class: 0,
        },
    ];

    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::EfficiencyCores,
            &CpuSelection::default(),
            &crate::cpu_topology::test_topology(),
        ),
        Some(0b1100)
    );
    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::AllCoresNoSmt,
            &CpuSelection::default(),
            &crate::cpu_topology::test_topology(),
        ),
        Some(0b1101)
    );
    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::Custom,
            &crate::cpu_topology::test_selection(0b10010),
            &crate::cpu_topology::test_topology(),
        ),
        None
    );
}

#[test]
fn saved_custom_processors_require_their_topology_while_current_topology_presets_remain_available()
{
    let original = crate::cpu_topology::test_topology();
    let mut members = original.processors().to_vec();
    members[0].efficiency_class = 1;
    let changed =
        CpuTopology::new(members, original.groups().to_vec(), Vec::new(), Vec::new()).unwrap();
    let processors = cpu_allocation::logical_processors_for_group_zero(&changed);
    let saved = CpuSelection::from_group_zero_mask(&original, 3).unwrap();
    assert!(saved_processor_selection_error(
        BackgroundProcessorSelection::Custom,
        &saved,
        Ok(&changed)
    )
    .is_some());
    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::Custom,
            &saved,
            &changed
        ),
        None
    );
    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::PerformanceCores,
            &saved,
            &changed
        ),
        Some(1)
    );
    assert!(saved_processor_selection_error(
        BackgroundProcessorSelection::PerformanceCores,
        &saved,
        Err("topology unavailable")
    )
    .is_some());
    let reviewed = saved.rebind(&changed).unwrap();
    assert_eq!(
        selected_background_processor_mask(
            &processors,
            BackgroundProcessorSelection::Custom,
            &reviewed,
            &changed
        ),
        Some(3)
    );
}

#[test]
fn process_cpu_demand_percent_uses_one_logical_processor_capacity() {
    let now = Instant::now();
    let previous = ProcessCpuSample {
        cpu_time_100ns: 0,
        sampled_at: now,
    };
    let current = ProcessCpuSample {
        cpu_time_100ns: 10_000_000,
        sampled_at: now + Duration::from_secs(1),
    };

    let usage = process_cpu_demand_percent(previous, current).unwrap();

    assert_eq!(usage, 100.0);
}

struct AdaptiveCpuObservations {
    manager: AdaptiveEngineProcessManager,
    settings: AdaptiveEngineProcessSettings,
    started_at: Instant,
    path: &'static str,
    creation_time: u64,
    tier: AdaptiveEngineProcessTier,
}

#[test]
fn pressure_restraint_requires_sustained_hot_samples_and_clears_after_cooling() {
    let settings = AdaptiveEngineProcessSettings {
        background_app_cpu_threshold_percent: 30,
        cpu_recovery_threshold_percent: 10,
        reaction_time_ms: 500,
        restraint_trigger_time_ms: 1_500,
        minimum_restraint_time_ms: 2_100,
        cpu_recovery_time_seconds: 1,
        ..Default::default()
    };
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    let mut episode = PressureRestraintEpisode::default();

    assert!(!episode.qualifies(&settings, at(0), 600));
    assert!(!episode.qualifies(&settings, at(500), 0));
    assert!(!episode.qualifies(&settings, at(1000), 600));
    assert!(!episode.qualifies(&settings, at(1500), 600));
    assert!(!episode.qualifies(&settings, at(2000), 600));
    assert!(!episode.qualifies(&settings, at(2499), 600));
    assert!(episode.qualifies(&settings, at(2500), 600));
    episode.selected_since = Some(at(2500));

    assert!(episode.qualifies(&settings, at(3000), 0));
    assert!(episode.qualifies(&settings, at(3500), 0));
    assert!(episode.qualifies(&settings, at(4000), 600));
    assert!(episode.qualifies(&settings, at(4500), 0));
    assert!(episode.qualifies(&settings, at(4599), 0));
    assert!(episode.below_since.is_none());
    assert!(episode.qualifies(&settings, at(4600), 0));
    assert_eq!(episode.below_since, Some(at(4600)));
    assert!(episode.qualifies(&settings, at(5599), 0));
    assert!(!episode.qualifies(&settings, at(5600), 0));
    assert!(!episode.qualifies(&settings, at(6000), 600));
}

#[test]
fn elapsed_restraint_cap_releases_hot_process_and_requires_new_hot_interval() {
    let mut settings = AdaptiveEngineProcessSettings {
        minimum_restraint_time_ms: 1_000,
        restraint_trigger_time_ms: 500,
        ..Default::default()
    };
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    let mut episode = PressureRestraintEpisode::default();

    assert!(!episode.qualifies(&settings, at(0), 1000));
    assert!(episode.qualifies(&settings, at(500), 1000));
    episode.selected_since = Some(at(500));
    assert!(episode.qualifies(&settings, at(2000), 1000));
    // A live cap uses the elapsed time of the current claim.
    settings.maximum_restraint_time_ms = 2_100;
    assert!(episode.qualifies(&settings, at(2599), 1000));
    assert!(!episode.qualifies(&settings, at(2600), 1000));
    assert!(episode.selected_since.is_none());
    assert!(!episode.qualifies(&settings, at(2700), 1000));
    assert!(!episode.qualifies(&settings, at(3199), 1000));
    assert!(episode.qualifies(&settings, at(3200), 1000));
}

#[test]
fn scoped_placement_requires_current_verified_priority_on_the_exact_process() {
    let process = |id, creation_time, path| {
        ProcessIdentity::new(
            id,
            "worker.exe".into(),
            PathBuf::from(path),
            creation_time,
            None,
        )
    };
    let current = process(42, 2, r"C:\Apps\worker.exe");
    let old_process = process(42, 1, r"C:\Apps\worker.exe");
    let stale_path = process(42, 2, r"C:\Old\worker.exe");
    let pending_restore = process(43, 2, r"C:\Apps\worker.exe");
    let unconfirmed = process(44, 2, r"C:\Apps\worker.exe");
    let previously_verified = process(45, 2, r"C:\Apps\worker.exe");
    let explicit = process(46, 2, r"C:\Pinned\worker.exe");
    let successful = BTreeSet::from([
        current.key(),
        pending_restore.key(),
        unconfirmed.key(),
        explicit.key(),
    ]);
    let audit = [
        (&current, AdaptiveRestraintState::Verified),
        (&old_process, AdaptiveRestraintState::Verified),
        (&stale_path, AdaptiveRestraintState::Verified),
        (&pending_restore, AdaptiveRestraintState::RestorationPending),
        (&unconfirmed, AdaptiveRestraintState::ConfirmationPending),
        (&previously_verified, AdaptiveRestraintState::Verified),
        (&explicit, AdaptiveRestraintState::Verified),
    ];
    let selection = crate::cpu_topology::test_selection(1);
    let explicit_rule = CpuAllocationRule {
        enabled: true,
        selector: r"C:\Pinned\worker.exe".into(),
        focus_selection: selection.clone(),
        visible_window_selection: selection.clone(),
        background_selection: selection.clone(),
    };
    let targets = verified_restraint_allocation_targets(
        audit.into_iter(),
        &successful,
        &[std::slice::from_ref(&explicit_rule)],
        CpuAllocationMode::HardAffinity,
        &selection,
    );

    let [target] = targets.as_slice() else {
        panic!("expected one verified placement, got {}", targets.len());
    };
    assert_eq!(target.process_id, current.id);
    assert_eq!(target.creation_time, current.creation_time);
    assert_eq!(Path::new(&target.executable_path), current.executable_path);
}

#[test]
fn restraint_idle_pause_distinguishes_inactivity_from_unavailable_input() {
    let mut settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pause_restraint_when_idle: true,
        restraint_idle_timeout_seconds: 30,
        ..Default::default()
    };
    assert_eq!(
        RestraintIdlePause::detect(&settings, Some(Duration::from_millis(29_999))),
        None
    );
    assert_eq!(
        RestraintIdlePause::detect(&settings, Some(Duration::from_secs(30))),
        Some(RestraintIdlePause::Idle)
    );
    assert_eq!(
        RestraintIdlePause::detect(&settings, None),
        Some(RestraintIdlePause::Unavailable)
    );
    settings.pause_restraint_when_idle = false;
    assert_eq!(RestraintIdlePause::detect(&settings, None), None);
    settings.pause_restraint_when_idle = true;
    settings.cpu_pressure_restraint_enabled = false;
    assert_eq!(RestraintIdlePause::detect(&settings, None), None);
}

impl AdaptiveCpuObservations {
    fn new(settings: AdaptiveEngineProcessSettings) -> Self {
        Self {
            manager: AdaptiveEngineProcessManager::default(),
            settings,
            started_at: Instant::now(),
            path: r"C:\Apps\worker.exe",
            creation_time: 1,
            tier: AdaptiveEngineProcessTier::Background,
        }
    }

    fn sample(
        &mut self,
        seconds: u64,
        cpu_time_100ns: u64,
    ) -> Option<AdaptiveEngineProcessCandidate> {
        self.observe(Some((
            ProcessCpuSample {
                cpu_time_100ns,
                sampled_at: self.started_at + Duration::from_secs(seconds),
            },
            self.creation_time,
        )))
    }

    fn observe(
        &mut self,
        sample: Option<(ProcessCpuSample, u64)>,
    ) -> Option<AdaptiveEngineProcessCandidate> {
        let decision = self.manager.update_adaptive_engine_process_sample(
            42,
            self.path,
            &self.settings,
            self.tier,
            sample,
        )?;
        Some(adaptive_engine_process_candidate(
            42,
            &self.manager.tracked_processes[&42],
            decision,
        ))
    }
}

#[test]
fn reset_pressure_observations_requires_fresh_cpu_intervals() {
    let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        background_app_cpu_threshold_percent: 70,
        minimum_restraint_time_ms: 5_000,
        ..Default::default()
    });
    let started_at = observations.started_at;
    observations.manager.foreground_cpu_history.update(
        [(21, 1)].into_iter().collect::<BTreeMap<_, _>>().into(),
        Some(ProcessCpuSample {
            cpu_time_100ns: 10_000_000,
            sampled_at: started_at,
        }),
        || panic!("a first sample cannot yield a CPU delta"),
    );
    assert!(observations.manager.update_background_pressure(
        &observations.settings,
        Some(80.0),
        None
    ));
    assert!(observations.sample(0, 0).is_none());
    assert!(observations.sample(1, 10_000_000).is_some());
    observations
        .manager
        .tracked_processes
        .get_mut(&42)
        .unwrap()
        .selected = true;

    let monitor = &mut observations.manager.per_processor_usage;
    assert!(monitor.sample_busy_processor_for_test(0).is_none());
    assert!(monitor.sample_busy_processor_for_test(100).is_some());

    let paused = observations.manager.update(
        AdaptiveEngineProcessUpdate {
            settings: &observations.settings,
            process_guard: &Default::default(),
            automation_enabled: true,
            allow_cross_session_process_control: true,
            foreground_process_id: Some(21),
            total_cpu_usage_percent: Some(100.0),
            user_idle_for: None,
            running_app: &RunningAppSelection::Unknown,
            explicit_cpu_allocation_rules: &[],
            observations: &mut CycleObservations::default()
                .with_session_source(|| panic!("selection is still unknown")),
        },
        &mut Default::default(),
        &mut Default::default(),
        &mut Default::default(),
    );
    let paused = paused.unwrap();
    assert!(paused.observation_paused);

    let monitor = &mut observations.manager.per_processor_usage;
    assert!(monitor.sample_busy_processor_for_test(200).is_none());
    assert!(monitor.sample_busy_processor_for_test(300).is_some());

    assert_eq!(
        observations.manager.foreground_cpu_history,
        ForegroundCpuHistory::default()
    );
    assert!(!observations
        .manager
        .update_background_pressure(&observations.settings, None, None));
    assert!(observations.manager.tracked_processes.is_empty());
    assert!(observations.sample(2, 10_000_000).is_none());
    assert!(observations.sample(3, 20_000_000).is_some());
}

#[test]
fn adaptive_cpu_sample_gap_discards_only_the_targets_baseline_and_recovery() {
    let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: true,
        background_app_cpu_threshold_percent: 70,
        cpu_recovery_threshold_percent: 20,
        minimum_restraint_time_ms: 0,
        cpu_recovery_time_seconds: 10,
        ..Default::default()
    });
    assert!(observations.sample(0, 0).is_none());
    assert!(observations.sample(1, 10_000_000).is_some());
    observations
        .manager
        .tracked_processes
        .get_mut(&42)
        .unwrap()
        .selected = true;
    assert_eq!(
        observations.sample(2, 10_000_000).unwrap().decision,
        AdaptiveEngineProcessDecision::LowerPriority
    );
    let unrelated = observations.manager.tracked_processes[&42].clone();
    assert!(unrelated.below_since.is_some());
    observations
        .manager
        .tracked_processes
        .insert(99, unrelated.clone());

    assert!(observations.observe(None).is_none());
    assert!(!observations.manager.tracked_processes.contains_key(&42));
    assert_eq!(
        observations.manager.tracked_processes[&99].below_since,
        unrelated.below_since
    );
    assert!(observations.manager.tracked_processes[&99]
        .active_since
        .is_some());
    assert!(observations.sample(10, 90_000_000).is_none());
    assert!(observations.manager.tracked_processes[&42]
        .active_since
        .is_none());
    assert!(observations.manager.tracked_processes[&42]
        .below_since
        .is_none());
    assert!(observations.sample(11, 100_000_000).is_some());
    assert_eq!(
        observations.manager.tracked_processes[&42].active_since,
        Some(observations.started_at + Duration::from_secs(11))
    );
}

#[test]
fn adaptive_invalid_cpu_delta_restarts_the_incident_from_a_fresh_interval() {
    for (invalid_cpu_time, invalid_seconds) in [(0, 2), (20_000_000, 1)] {
        let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
            limit_background_processors_enabled: true,
            background_app_cpu_threshold_percent: 70,
            ..Default::default()
        });
        assert!(observations.sample(0, 0).is_none());
        assert!(observations.sample(1, 10_000_000).is_some());
        observations
            .manager
            .tracked_processes
            .get_mut(&42)
            .unwrap()
            .selected = true;
        assert!(observations
            .sample(invalid_seconds, invalid_cpu_time)
            .is_none());
        let state = &observations.manager.tracked_processes[&42];
        assert!(!state.selected);
        assert!(state.below_since.is_none());
        assert!(state.active_since.is_none());
        assert!(state.last_usage_tenths.is_none());

        assert!(observations
            .sample(invalid_seconds + 1, invalid_cpu_time + 10_000_000)
            .is_some());
        assert_eq!(
            observations.manager.tracked_processes[&42].active_since,
            Some(observations.started_at + Duration::from_secs(invalid_seconds + 1))
        );
    }
}

#[test]
fn adaptive_replacement_identity_does_not_reuse_the_previous_cpu_incident() {
    for (creation, path) in [(2, r"C:\Apps\worker.exe"), (1, r"C:\Other\worker.exe")] {
        let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
            background_app_cpu_threshold_percent: 70,
            ..Default::default()
        });
        assert!(observations.sample(0, 0).is_none());
        assert!(observations.sample(1, 10_000_000).is_some());
        observations
            .manager
            .tracked_processes
            .get_mut(&42)
            .unwrap()
            .selected = true;
        observations.creation_time = creation;
        observations.path = path;
        assert!(observations.sample(2, 20_000_000).is_none());
        assert!(observations.manager.tracked_processes[&42]
            .active_since
            .is_none());
        assert!(observations.sample(3, 30_000_000).is_some());
        assert_eq!(
            observations.manager.tracked_processes[&42].active_since,
            Some(observations.started_at + Duration::from_secs(3))
        );
    }
}

#[test]
fn adaptive_role_changes_require_a_fresh_hot_interval() {
    use AdaptiveEngineProcessDecision::{LimitProcessors, LowerPriority};
    use AdaptiveEngineProcessTier::{Background, VisibleWindow};

    for (from, to, active_decision, next_decision) in [
        (VisibleWindow, Background, LowerPriority, LimitProcessors),
        (Background, VisibleWindow, LimitProcessors, LowerPriority),
    ] {
        let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
            cpu_pressure_restraint_enabled: true,
            limit_background_processors_enabled: true,
            background_app_cpu_threshold_percent: 70,
            cpu_recovery_threshold_percent: 20,
            minimum_restraint_time_ms: 10_000,
            ..Default::default()
        });
        observations.tier = from;
        assert!(observations.sample(0, 0).is_none());
        assert_eq!(
            observations.sample(1, 10_000_000).unwrap().decision,
            active_decision
        );
        let tracked = &mut observations.manager.tracked_processes;
        let active = tracked.get_mut(&42).unwrap();
        active.selected = true;
        let unrelated = active.clone();
        let unrelated_active_since = unrelated.active_since;
        tracked.insert(99, unrelated);

        observations.tier = to;
        assert!(observations.sample(2, 11_000_000).is_none());
        assert!(observations.sample(3, 12_000_000).is_none());
        let tracked = &observations.manager.tracked_processes;
        assert!(!tracked[&42].selected);
        assert!(tracked[&42].active_since.is_none());
        assert_eq!(tracked[&99].active_since, unrelated_active_since);
        assert!(tracked[&99].selected);

        let renewed = observations.sample(4, 22_000_000).unwrap();
        assert_eq!(observations.manager.tracked_processes[&42].tier, to);
        assert_eq!(renewed.decision, next_decision);
        assert_eq!(
            observations.manager.tracked_processes[&42].active_since,
            Some(observations.started_at + Duration::from_secs(4))
        );
    }
}

#[test]
fn adaptive_complete_cpu_intervals_preserve_hold_then_priority_only_recovery() {
    let mut observations = AdaptiveCpuObservations::new(AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: true,
        background_app_cpu_threshold_percent: 70,
        cpu_recovery_threshold_percent: 20,
        minimum_restraint_time_ms: 2_100,
        cpu_recovery_time_seconds: 2,
        ..Default::default()
    });
    assert!(observations.sample(0, 0).is_none());
    assert!(observations.sample(1, 10_000_000).is_some());
    observations
        .manager
        .tracked_processes
        .get_mut(&42)
        .unwrap()
        .selected = true;
    let started_at = observations.started_at;
    let creation_time = observations.creation_time;
    for (milliseconds, expected) in [
        (3_099, Some(AdaptiveEngineProcessDecision::LimitProcessors)),
        (3_100, Some(AdaptiveEngineProcessDecision::LowerPriority)),
        (5_099, Some(AdaptiveEngineProcessDecision::LowerPriority)),
        (5_100, None),
    ] {
        assert_eq!(
            observations
                .observe(Some((
                    ProcessCpuSample {
                        cpu_time_100ns: 10_000_000,
                        sampled_at: started_at + Duration::from_millis(milliseconds),
                    },
                    creation_time,
                )))
                .map(|candidate| candidate.decision),
            expected
        );
    }
    assert!(observations.manager.tracked_processes[&42]
        .active_since
        .is_none());
}

#[test]
fn zoning_alone_reads_pressure_and_masks_never_create_empty_partitions() {
    let settings = AdaptiveEngineProcessSettings {
        dynamic_resource_zones_enabled: true,
        foreground_or_system_cpu_threshold_percent: 50,
        ..Default::default()
    };
    assert!(cpu_pressure_restraint_should_run(
        &settings,
        Some(60.0),
        None
    ));
    assert!(!cpu_pressure_restraint_should_run(&settings, None, None));
    for count in [1, 2, 3, 8, 12, 16, 24] {
        let processors = (0..count)
            .map(|index| LogicalProcessorInfo {
                index,
                core_index: index,
                kind: LogicalProcessorKind::Standard,
                efficiency_class: 0,
            })
            .collect::<Vec<_>>();
        let all = cpu_allocation::logical_processor_mask(&processors);
        for share in [1, 25, 50, 75, 99] {
            let background_count = (count * usize::from(100 - share)).div_ceil(100);
            let mask =
                load_aware_limited_core_mask(&processors, &vec![0.0; count], 100 - share, None)
                    .unwrap();
            let partition = dynamic_resource_zone_masks(all, mask);
            if background_count == count {
                assert!(partition.is_none());
            } else {
                let (foreground, background) = partition.unwrap();
                assert_eq!(background.count_ones() as usize, background_count);
                assert_eq!(foreground | background, all);
                assert_eq!(foreground & background, 0);
            }
        }
        assert!(load_aware_limited_core_mask(
            &processors,
            &vec![0.0; count],
            25,
            Some(LogicalProcessorKind::Efficiency)
        )
        .is_none());
    }
}

#[test]
fn foreground_capacity_is_not_held_by_stale_or_idle_background_demand() {
    assert!(!fresh_background_competition(None, 4));
    assert!(!fresh_background_competition(Some(0), 0));
    assert!(!fresh_background_competition(Some(39), 4));
    assert!(fresh_background_competition(Some(40), 4));
}

#[test]
fn adaptive_engine_source_wait_clears_qualification_and_rearms_after_update() {
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = CpuAllocationCoordinator::default();
    let mut priority = PriorityEfficiencyController::default();
    let mut log = ActionLog::new(8);
    let settings = AdaptiveEngineProcessSettings {
        reaction_time_ms: 250,
        restraint_trigger_time_ms: 250,
        ..AdaptiveEngineProcessSettings::default()
    };
    let now = Instant::now();
    let mut episode = PressureRestraintEpisode::default();
    assert!(!episode.qualifies(&settings, now, 950));
    assert!(episode.qualifies(&settings, now + Duration::from_millis(250), 950));
    manager.tracked_processes.insert(
        42,
        AdaptiveEngineProcessProcess {
            executable_path: String::new(),
            creation_time: 1,
            tier: AdaptiveEngineProcessTier::Background,
            previous_cpu_time: None,
            last_usage_tenths: None,
            pressure_restraint: episode,
            below_since: None,
            active_since: None,
            selected: false,
        },
    );
    manager.background_pressure_active = true;
    let waiting = manager.pause_for_unknown_power_source(&mut allocation, &mut priority, &mut log);
    assert_eq!(waiting.source, None);
    assert!(waiting.waiting_for_power_source && waiting.observation_paused);
    assert!(manager.tracked_processes.is_empty());
    assert!(!manager.background_pressure_active);
    assert_eq!(
        manager.pause_for_unknown_power_source(&mut allocation, &mut priority, &mut log),
        waiting
    );
    let confirmed = manager.update(
        AdaptiveEngineProcessUpdate {
            process_guard: &Default::default(),
            settings: &settings,
            automation_enabled: false,
            allow_cross_session_process_control: false,
            foreground_process_id: None,
            total_cpu_usage_percent: None,
            user_idle_for: None,
            running_app: &RunningAppSelection::NoMatch,
            explicit_cpu_allocation_rules: &[],
            observations: &mut CycleObservations::default(),
        },
        &mut allocation,
        &mut priority,
        &mut log,
    );
    let confirmed = confirmed.unwrap();
    assert!(!confirmed.waiting_for_power_source);
    assert!(manager.source_release.is_none());
    assert!(!PressureRestraintEpisode::default().qualifies(
        &settings,
        now + Duration::from_secs(1),
        950,
    ));
}

struct DisposableProcess(std::process::Child);

impl Drop for DisposableProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn disposable_restraint_target(
) -> Result<(DisposableProcess, crate::foreground::ProcessActionTarget), String> {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, NORMAL_PRIORITY_CLASS};

    let executable_path = std::env::var_os("SystemRoot")
        .map(|path| PathBuf::from(path).join(r"System32\PING.EXE"))
        .ok_or_else(|| "SystemRoot is unavailable.".to_owned())?;
    let child = DisposableProcess(
        Command::new(&executable_path)
            .args(["-t", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW | NORMAL_PRIORITY_CLASS)
            .spawn()
            .map_err(|error| format!("Could not start disposable process: {error}"))?,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match crate::foreground::capture_process_action_target(
            child.0.id(),
            &executable_path,
            false,
        ) {
            Ok(target) => return Ok((child, target)),
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

fn restraint_target_process_info(target: &crate::foreground::ProcessActionTarget) -> ProcessInfo {
    ProcessInfo {
        id: target.id,
        name: target.name.clone(),
        creation_time: Some(target.creation_time),
        parent_id: None,
        session_id: target.session_id,
        user_name: None,
        is_service_account: target.is_service_account,
        is_critical: Some(false),
        can_set_information: true,
        image_path: Some(target.executable_path.clone()),
    }
}

fn restraint_target_observations(
    target: &crate::foreground::ProcessActionTarget,
) -> CycleObservations {
    let foreground_id = std::process::id();
    let worker = restraint_target_process_info(target);
    let foreground = ProcessInfo {
        id: foreground_id,
        name: "foreground.exe".into(),
        creation_time: Some(1),
        image_path: None,
        ..worker.clone()
    };
    CycleObservations::with_adaptive_cpu_sample(vec![foreground, worker], Some(foreground_id), None)
        .with_visible_windows(BTreeSet::new())
}

#[test]
#[ignore = "modifies and restores a disposable Windows process; run in explicit integration QA"]
fn native_pressure_restraint_idle_restores_priority() -> Result<(), String> {
    use crate::config::{AdaptiveEngineExclusionRule, ProcessPrioritySetting};
    use crate::control::priority_efficiency::current_process_priority;
    use RunningAppSelection::{NoMatch, Unknown};

    let (_child, target) = disposable_restraint_target()?;
    let read_priority =
        || current_process_priority(&target, false).map_err(|error| error.to_string());
    assert_eq!(read_priority()?, ProcessPrioritySetting::Normal);

    let mut settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pause_restraint_when_idle: true,
        restraint_idle_timeout_seconds: 30,
        ..Default::default()
    };
    let mut priority = PriorityEfficiencyController::default();
    let control_target = ProcessControlTarget::from_action_target(&target);
    let below_normal = PriorityClassValue::BelowNormal;
    for (priority_class, exclusion, running_app) in [
        (below_normal, None, NoMatch),
        (PriorityClassValue::Idle, None, NoMatch),
        (below_normal, None, Unknown),
        (
            below_normal,
            Some(AdaptiveEngineExclusionRule::exact_name(
                target.name.to_ascii_uppercase(),
            )),
            NoMatch,
        ),
        (
            below_normal,
            Some(
                toml::from_str("executable_name_pattern = 'P?NG*.EXE'")
                    .map_err(|error| format!("Invalid fixture exclusion: {error}"))?,
            ),
            NoMatch,
        ),
    ] {
        let outcome = priority
            .apply_priority_claim(
                PriorityClassClaim {
                    target: control_target.clone(),
                    owner: ControlOwner::AdaptiveEngine,
                    priority: priority_class,
                    preservation: PriorityClassPreservation::OnlyNormal,
                },
                false,
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(outcome, ProcessPropertyApplyOutcome::Applied);
        assert_eq!(read_priority()?, priority_class.setting());
        assert_eq!(
            priority.can_apply_adaptive_restraint(
                &control_target,
                false,
                Some(priority_class),
                true,
            ),
            Ok(true)
        );

        let exclude_by_name = exclusion.is_some();
        let idle = !exclude_by_name && !running_app.is_unknown();
        settings.custom_rules = exclusion.into_iter().collect();
        settings.limit_background_processors_enabled = exclude_by_name;
        let (foreground_id, mut observations) = if idle {
            (None, CycleObservations::default())
        } else {
            (
                Some(std::process::id()),
                restraint_target_observations(&target),
            )
        };
        let mut manager = AdaptiveEngineProcessManager::default();
        let snapshot = manager.update(
            AdaptiveEngineProcessUpdate {
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: false,
                foreground_process_id: foreground_id,
                total_cpu_usage_percent: Some(100.0),
                user_idle_for: Some(Duration::from_secs(if idle { 30 } else { 0 })),
                running_app: &running_app,
                explicit_cpu_allocation_rules: &[],
                observations: &mut observations,
            },
            &mut CpuAllocationCoordinator::default(),
            &mut priority,
            &mut ActionLog::default(),
        );
        let snapshot = snapshot.unwrap();
        assert_eq!(snapshot.observation_paused, running_app.is_unknown());
        assert_eq!(
            snapshot.restraint_idle_pause,
            idle.then_some(RestraintIdlePause::Idle)
        );
        assert_eq!(
            snapshot.cpu_pressure_restraint_active, exclude_by_name,
            "unexpected Adaptive Engine snapshot: {snapshot:?}"
        );
        if exclude_by_name {
            assert_eq!(snapshot.scanned_processes, 2);
            assert!(!manager.tracked_processes.contains_key(&target.id));
        }
        assert_eq!(snapshot.failed_processes, 0);
        assert_eq!(read_priority()?, ProcessPrioritySetting::Normal);
        assert!(priority.adaptive_restraint_processes().next().is_none());
    }
    Ok(())
}

#[test]
#[ignore = "modifies and restores priority on a disposable Windows process"]
fn native_pressure_restraint_focus_protections_are_independent() -> Result<(), String> {
    use crate::{
        config::ProcessPrioritySetting, control::priority_efficiency::current_process_priority,
    };

    let (_child, target) = disposable_restraint_target()?;
    for (is_focused, playing_audio, protect_app, protect_children, should_restrain) in [
        (true, false, true, false, false),
        (true, false, false, true, true),
        (false, false, false, true, false),
        (false, false, true, false, true),
        (true, true, false, true, false),
    ] {
        let mut worker = restraint_target_process_info(&target);
        let (processes, foreground_id) = if is_focused {
            (vec![worker], target.id)
        } else {
            let foreground_id = std::process::id();
            worker.parent_id = Some(foreground_id);
            let foreground = ProcessInfo {
                id: foreground_id,
                name: "foreground.exe".into(),
                creation_time: Some(1),
                image_path: None,
                parent_id: None,
                ..worker.clone()
            };
            (vec![foreground, worker], foreground_id)
        };
        let mut settings = AdaptiveEngineProcessSettings {
            cpu_pressure_restraint_enabled: true,
            protect_focused_app: protect_app,
            protect_focused_children: protect_children,
            background_app_cpu_threshold_percent: 25,
            pressure_source: AdaptivePressureSource::System,
            restraint_trigger_time_ms: 250,
            ..Default::default()
        };
        let mut manager = AdaptiveEngineProcessManager::default();
        let mut allocation = CpuAllocationCoordinator::default();
        let mut priority = PriorityEfficiencyController::default();
        let mut log = ActionLog::default();
        let started_at = Instant::now();
        for elapsed_ms in [0, 250, 500, 750] {
            if elapsed_ms == 750 {
                settings.protect_focused_app = true;
                settings.protect_focused_children = true;
            }
            let mut observations = CycleObservations::with_adaptive_cpu_sample(
                processes.clone(),
                Some(foreground_id),
                None,
            )
            .with_visible_windows(BTreeSet::from([target.id]));
            let status = manager.update_with_activity(
                AdaptiveEngineProcessUpdate {
                    process_guard: &Default::default(),
                    settings: &settings,
                    automation_enabled: true,
                    allow_cross_session_process_control: false,
                    foreground_process_id: Some(foreground_id),
                    total_cpu_usage_percent: Some(100.0),
                    user_idle_for: Some(Duration::ZERO),
                    running_app: &RunningAppSelection::NoMatch,
                    explicit_cpu_allocation_rules: &[],
                    observations: &mut observations,
                },
                &mut allocation,
                &mut priority,
                &mut log,
                |id| {
                    (id == target.id).then_some((
                        ProcessCpuSample {
                            cpu_time_100ns: elapsed_ms * 10_000,
                            sampled_at: started_at + Duration::from_millis(elapsed_ms),
                        },
                        target.creation_time,
                    ))
                },
                || Ok(playing_audio.then_some(target.id).into_iter().collect()),
            );
            let status = status.unwrap();
            assert!(!status.observation_paused, "{status:?}");
            assert_eq!(status.failed_processes, 0, "{status:?}");
            assert_eq!(
                current_process_priority(&target, false).map_err(|error| error.to_string())?,
                if elapsed_ms == 500 && should_restrain {
                    ProcessPrioritySetting::BelowNormal
                } else {
                    ProcessPrioritySetting::Normal
                },
                "at {elapsed_ms} ms: focused {is_focused}, playing audio {playing_audio}, protect app {protect_app}, protect children {protect_children}"
            );
        }
    }
    Ok(())
}

#[test]
#[ignore = "modifies and restores priority and affinity on a disposable Windows process"]
fn native_scoped_placement_follows_verified_episodes() -> Result<(), String> {
    native_restraint_placement_lifecycle(false)
}

#[test]
#[ignore = "modifies and restores affinity on a disposable Windows process"]
fn native_placement_only_restraint_follows_episode_without_priority_changes() -> Result<(), String>
{
    native_restraint_placement_lifecycle(true)
}

fn native_restraint_placement_lifecycle(placement_only: bool) -> Result<(), String> {
    use crate::{
        config::ProcessPrioritySetting,
        control::{
            priority_efficiency::current_process_priority,
            process::open_process_for_set_information,
        },
        platform::windows::cpu_allocation::query_affinity,
    };

    let (_child, target) = disposable_restraint_target()?;
    let (_, process) =
        open_process_for_set_information(&ProcessControlTarget::from_action_target(&target), false)
            .map_err(|error| error.to_string())?;
    let read_affinity = || {
        query_affinity(&process)
            .map(|(current, _)| current)
            .map_err(|error| format!("Read test process affinity: {error:?}"))
    };
    let baseline = read_affinity()?;
    if baseline.count_ones() < 2 {
        return Err("the affinity test needs at least two available processors".into());
    }
    let expected = 1_usize << baseline.trailing_zeros();
    let topology = cpu_allocation::processor_topology()?;
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        restraint_priority: if placement_only {
            AdaptiveRestraintPriority::ProcessorPlacementOnly
        } else {
            AdaptiveRestraintPriority::BelowNormal
        },
        limit_background_processors_enabled: !placement_only,
        limit_background_processors_during_restraint: !placement_only,
        cpu_allocation_method: CpuAllocationMethod::ProcessorAffinityHard,
        background_processor_selection: BackgroundProcessorSelection::Custom,
        specific_processors: CpuSelection::from_group_zero_mask(&topology, expected as u64)
            .map_err(|error| error.to_string())?,
        background_app_cpu_threshold_percent: 25,
        pressure_source: AdaptivePressureSource::System,
        restraint_trigger_time_ms: 250,
        minimum_restraint_time_ms: 250,
        maximum_restraint_time_ms: 250,
        pause_restraint_when_idle: true,
        restraint_idle_timeout_seconds: 30,
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = CpuAllocationCoordinator::default();
    let mut priority = PriorityEfficiencyController::default();
    let mut log = ActionLog::default();
    let started_at = Instant::now();
    for (elapsed_ms, idle, restrained) in [
        (0, false, false),
        (250, false, false),
        (500, false, true),
        (749, false, true),
        (750, false, false),
        (1_000, false, false),
        (1_250, false, true),
        (1_499, true, false),
    ] {
        let status = manager.update_with_activity(
            AdaptiveEngineProcessUpdate {
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: false,
                foreground_process_id: Some(std::process::id()),
                total_cpu_usage_percent: Some(100.0),
                user_idle_for: Some(Duration::from_secs(if idle { 30 } else { 0 })),
                running_app: &RunningAppSelection::NoMatch,
                explicit_cpu_allocation_rules: &[],
                observations: &mut restraint_target_observations(&target),
            },
            &mut allocation,
            &mut priority,
            &mut log,
            |id| {
                (id == target.id).then_some((
                    ProcessCpuSample {
                        cpu_time_100ns: elapsed_ms * 10_000,
                        sampled_at: started_at + Duration::from_millis(elapsed_ms),
                    },
                    target.creation_time,
                ))
            },
            || Ok(BTreeSet::new()),
        );
        let status = status.unwrap();
        assert!(!status.observation_paused, "{status:?}");
        assert_eq!(status.failed_processes, 0, "{status:?}");
        assert_eq!(
            read_affinity()?,
            if restrained { expected } else { baseline },
            "at {elapsed_ms} ms: {status:?}"
        );
        assert_eq!(
            current_process_priority(&target, false).map_err(|error| error.to_string())?,
            if restrained && !placement_only {
                ProcessPrioritySetting::BelowNormal
            } else {
                ProcessPrioritySetting::Normal
            }
        );
        assert_eq!(
            allocation
                .adaptive_episode_placement_processes()
                .map(|process| process.id)
                .collect::<Vec<_>>(),
            if restrained && placement_only {
                vec![target.id]
            } else {
                Vec::new()
            }
        );
    }
    Ok(())
}
