use super::restraint::select_restraint_candidates;
use super::*;
use crate::config::{AdaptiveEngineProcessSettings, AdaptivePressureSource};
use crate::{
    config::{BackgroundProcessorSelection, CpuAllocationMethod},
    runtime::observations::process_cpu_demand_percent,
};

#[test]
fn demand_estimates_use_a_bounded_count_only_without_group_zero_evidence() {
    use crate::cpu_topology::{CpuTopology, LogicalProcessor, ProcessorGroup, ProcessorId};
    let mut reads = ObservationSources {
        cpu_topology: || Ok(crate::cpu_topology::test_topology()),
        logical_processor_count: || panic!("a verified layout must not request the estimate"),
        ..Default::default()
    };
    assert_eq!(demand_processors(&reads).len(), 64);

    reads.cpu_topology = || Err("unavailable".into());
    reads.logical_processor_count = || 0;
    assert_eq!(demand_processors(&reads).len(), 1);
    reads.cpu_topology = || {
        let id = ProcessorId {
            group: 1,
            number: 0,
        };
        Ok(CpuTopology::new(
            vec![LogicalProcessor {
                id,
                core: id,
                efficiency_class: 1,
            }],
            vec![ProcessorGroup {
                number: 1,
                active_mask: 1,
            }],
            vec![],
            vec![],
        )
        .unwrap())
    };
    reads.logical_processor_count = || 128;
    let estimate = demand_processors(&reads);
    assert_eq!(estimate.len(), 64);
    assert_eq!(estimate[63].index, 63);
    assert_eq!(estimate[63].kind, LogicalProcessorKind::Standard);
}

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
    let episode = &mut samples
        .manager
        .tracked_processes
        .get_mut(&42)
        .unwrap()
        .pressure_restraint;
    assert!(!episode.qualifies(
        &samples.settings,
        (&samples.settings).into(),
        samples.started_at,
        1000
    ));
    episode.mark_selected(samples.started_at);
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
    assert_eq!(episode, &PressureRestraintEpisode::default());
}

fn game_pressure_replay(
    profiles: &[AdaptiveGameProfile],
) -> impl FnMut(u64, CycleObservations) -> (bool, bool, Option<u16>, bool) + '_ {
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pressure_source: AdaptivePressureSource::System,
        // Inspect qualification without ever admitting a restraint.
        restraint_trigger_time_ms: 60_000,
        ..Default::default()
    };
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut allocation = CpuAllocationCoordinator::default();
    let mut priority = PriorityEfficiencyController::default();
    let mut log = ActionLog::default();
    let start = Instant::now();
    move |second, mut observations: CycleObservations| {
        let mut sampled = false;
        let status = manager
            .update_with_activity(
                AdaptiveEngineProcessUpdate {
                    settings: &settings,
                    game_profiles: profiles,
                    process_guard: &Default::default(),
                    automation_enabled: true,
                    allow_cross_session_process_control: true,
                    foreground_process_id: observations.foreground_process_id(),
                    total_cpu_usage_percent: Some(90.0),
                    user_idle_for: None,
                    running_app: None,
                    explicit_cpu_allocation_rules: &[],
                    observations: &mut observations,
                },
                &mut allocation,
                &mut priority,
                &mut log,
                |pid| {
                    assert_eq!(pid, 43);
                    sampled = true;
                    Some((
                        ProcessCpuSample {
                            cpu_time_100ns: second * 2_000_000,
                            sampled_at: start + Duration::from_secs(second),
                        },
                        43,
                    ))
                },
                || Ok(BTreeSet::new()),
            )
            .unwrap();
        assert_eq!((status.adjusted_processes, status.failed_processes), (0, 0));
        assert_eq!(status.game_identity_unknown, status.observation_paused);
        assert!(!status.restraint_yielded_to_priority && !status.restraint_yielded_to_efficiency);
        assert_eq!(sampled, !status.observation_paused);
        assert_eq!(settings.background_app_cpu_threshold_percent, 30);
        assert_eq!(
            status.game_match,
            manager.previous_game.map(GameWorkload::status)
        );
        if let Some((pid, _, _)) = status.game_match {
            assert_eq!(Some(pid), observations.foreground_process_id());
        }
        let worker = manager.tracked_processes.get(&43);
        (
            status.observation_paused,
            manager.previous_game.is_some(),
            worker.and_then(|p| p.last_usage_tenths),
            worker.is_some_and(|p| p.active_since.is_some()),
        )
    }
}

#[test]
fn game_profile_checks_the_live_windows_image_and_generation_before_sampling() {
    use crate::foreground::{active_window::process_from_id, process_list::process_cpu_times};

    // Only identity is native. Supply focus, session and pressure so this runs in
    // session-zero CI without touching the desktop or qualifying a real target.
    let pid = std::process::id();
    let image = process_from_id(pid).unwrap();
    let (created, _) = process_cpu_times(pid).unwrap();
    let profiles = [AdaptiveGameProfile {
        name: "Replay".into(),
        enabled: true,
        executable_path: image.executable_path.to_str().unwrap().into(),
        background_app_cpu_threshold_percent: 15,
        cpu_recovery_threshold_percent: 5,
    }];
    let mut replay = game_pressure_replay(&profiles);
    let mut pass = |second, generation, cached: &Path| {
        let foreground = ProcessInfo {
            name: image.name.clone(),
            creation_time: Some(generation),
            image_path: Some(cached.to_owned()),
            ..observed_process(pid)
        };
        let observations =
            CycleObservations::with_processes(vec![foreground, observed_process(43)])
                .with_foreground_source(|| Some(std::process::id()))
                .with_session_source(|| Some(1))
                .with_visible_windows(BTreeSet::new());
        replay(second, observations)
    };
    let other = image
        .executable_path
        .with_file_name("other")
        .join(&image.name);
    let fresh = (false, true, None, false);
    let hot = (false, true, Some(200), true);
    // The live image wins over a different installation with the same name.
    assert_eq!(pass(0, created, &other), fresh);
    assert_eq!(pass(1, created, &other), hot);
    // A matching cached path must never rescue a stale generation.
    assert_eq!(
        pass(2, created + 1, &image.executable_path),
        (true, false, None, false)
    );
    assert_eq!(pass(3, created, &other), fresh);
    assert_eq!(pass(4, created, &other), hot);
}

#[test]
fn game_profile_rechecks_the_foreground_generation_and_restarts_background_sampling() {
    fn catalog() -> Result<Vec<ProcessInfo>, String> {
        Ok(vec![observed_process(42), observed_process(43)])
    }
    let game = AdaptiveGameProfile {
        name: "Game".into(),
        enabled: true,
        executable_path: r"C:\Apps\42.exe".into(),
        background_app_cpu_threshold_percent: 15,
        cpu_recovery_threshold_percent: 5,
    };
    let profiles = [
        AdaptiveGameProfile {
            name: "Other".into(),
            executable_path: r"C:\Games\42.exe".into(),
            background_app_cpu_threshold_percent: 25,
            ..game.clone()
        },
        game,
    ];
    let mut replay = game_pressure_replay(&profiles);
    let mut pass = |second,
                    rows: fn() -> Result<Vec<ProcessInfo>, String>,
                    path: fn(&ProcessInfo) -> Option<PathBuf>| {
        let observations = CycleObservations::with_sources(ObservationSources {
            process_entries: rows,
            process_metadata: |_, _| {},
            observed_process_executable_path: path,
            current_session_id: || Some(1),
            foreground_process_id: || Some(42),
            visible_window_process_ids: || Some(BTreeSet::new()),
            ..Default::default()
        });
        replay(second, observations)
    };
    let matched = |p: &ProcessInfo| p.image_path.clone();
    let other = |_: &ProcessInfo| Some(PathBuf::from(r"C:\Games\42.exe"));
    let mismatch = |_: &ProcessInfo| Some(PathBuf::from(r"C:\Other\42.exe"));
    let replaced = || {
        Ok(vec![
            ProcessInfo {
                creation_time: Some(142),
                ..observed_process(42)
            },
            observed_process(43),
        ])
    };
    let unavailable = (true, false, None, false);
    let new_game = (false, true, None, false);
    let hot_game = (false, true, Some(200), true);
    assert_eq!(pass(0, catalog, matched), new_game);
    assert_eq!(pass(1, catalog, matched), hot_game);
    assert_eq!(pass(2, catalog, |_| None), unavailable);
    assert_eq!(pass(3, catalog, matched), new_game);
    assert_eq!(pass(4, catalog, matched), hot_game);
    assert_eq!(pass(5, replaced, matched), new_game);
    assert_eq!(pass(6, replaced, matched), hot_game);
    let other_catalog = || {
        Ok(vec![
            ProcessInfo {
                creation_time: Some(242),
                image_path: Some(PathBuf::from(r"C:\Games\42.exe")),
                ..observed_process(42)
            },
            observed_process(43),
        ])
    };
    assert_eq!(pass(7, other_catalog, other), new_game);
    assert_eq!(
        pass(8, other_catalog, other),
        (false, true, Some(200), false)
    );
    assert_eq!(pass(9, replaced, mismatch), (false, false, None, false));
    assert_eq!(
        pass(10, replaced, mismatch),
        (false, false, Some(200), false)
    );
}

#[test]
fn game_profile_transitions_keep_a_verified_priority_only_hold_until_its_original_cap() {
    use crate::control::priority_efficiency::EfficiencyVerificationFixture;
    use ProcessPropertyApplyOutcome::{Applied, Unchanged};

    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        restraint_trigger_time_ms: 500,
        minimum_restraint_time_ms: 2_000,
        maximum_restraint_time_ms: 3_000,
        cpu_recovery_time_seconds: 0,
        ..Default::default()
    };
    let foreground = observed_process(42);
    let profile = AdaptiveGameProfile {
        enabled: true,
        name: "Game".into(),
        executable_path: r"C:\Apps\42.exe".into(),
        background_app_cpu_threshold_percent: 20,
        cpu_recovery_threshold_percent: 5,
    };
    let matching_base = AdaptiveEngineProcessSettings {
        background_app_cpu_threshold_percent: profile.background_app_cpu_threshold_percent,
        cpu_recovery_threshold_percent: profile.cpu_recovery_threshold_percent,
        ..settings.clone()
    };
    let resolve = |base: &AdaptiveEngineProcessSettings| {
        game_workload(
            base,
            std::slice::from_ref(&profile),
            || Some(&foreground),
            1,
            &crate::config::TestIdentity,
            |row| row.image_path.clone(),
        )
        .unwrap()
    };
    let game = resolve(&settings);
    assert!(game.is_some());
    assert_eq!(resolve(&matching_base), None);

    let mut manager = AdaptiveEngineProcessManager::default();
    let mut fixture = EfficiencyVerificationFixture::new(7, 0, false);
    let controller = fixture.controller();
    let path = r"C:\Apps\app7.exe";
    let claim = PriorityClassClaim {
        target: ProcessControlTarget::automatic(7, "app7.exe".into(), path.into(), 1),
        owner: ControlOwner::AdaptiveEngine,
        priority: PriorityClassValue::BelowNormal,
        preservation: PriorityClassPreservation::OnlyNormal,
    };
    let start = Instant::now();
    // Cold CPU on entry and exit must keep the minimum hold. Heat at the cap
    // cannot extend it, even if the workload changes on that very sample.
    for (ms, cpu_time_100ns, settings, active, expected) in [
        (0, 0, &settings, None, None),
        (500, 4_000_000, &settings, None, None),
        (1_000, 8_000_000, &settings, None, Some(Applied)),
        (1_500, 8_000_000, &settings, game, Some(Unchanged)),
        // Another source already uses the Game pair. The same game stays focused.
        (1_750, 8_000_000, &matching_base, None, Some(Unchanged)),
        (1_900, 8_000_000, &settings, game, Some(Unchanged)),
        (2_000, 8_000_000, &settings, None, Some(Unchanged)),
        (2_999, 8_000_000, &settings, game, Some(Unchanged)),
        (3_999, 17_000_000, &settings, None, Some(Unchanged)),
        (4_000, 17_010_000, &settings, game, None),
    ] {
        let now = start + Duration::from_millis(ms);
        let thresholds = active.map_or_else(|| settings.into(), |g| g.thresholds);
        refresh_allocation_settings(
            &mut manager.allocation_settings,
            &mut manager.tracked_processes,
            settings,
            false,
            manager.previous_game,
            active,
        );
        manager.previous_game = active;
        let _ = manager.update_adaptive_engine_process_sample(
            7,
            path,
            settings,
            thresholds,
            AdaptiveEngineProcessTier::Background,
            Some((
                ProcessCpuSample {
                    sampled_at: now,
                    cpu_time_100ns,
                },
                1,
            )),
        );
        let state = manager.tracked_processes.get_mut(&7).unwrap();
        assert!(!state.selected, "no independent placement");
        let episode = &mut state.pressure_restraint;
        let qualified = state
            .last_usage_tenths
            .is_some_and(|usage| episode.qualifies(settings, thresholds, now, usage));
        assert_eq!(qualified, expected.is_some(), "{ms} ms");
        if let Some(outcome) = expected {
            assert_eq!(
                controller.adaptive_restraint_preflight(
                    &claim.target,
                    true,
                    Some(claim.priority),
                    true
                ),
                Ok(AdaptiveRestraintPreflight::Eligible)
            );
            assert_eq!(
                controller
                    .apply_priority_claim(claim.clone(), true)
                    .unwrap(),
                outcome
            );
            episode.mark_selected(now);
            assert!(controller
                .adaptive_restraint_processes()
                .any(|(process, state)| {
                    process.key() == claim.target.key() && state == AdaptiveRestraintState::Verified
                }));
        } else {
            let released = controller.release_all_priority_policy(ControlOwner::AdaptiveEngine);
            assert_eq!(released.restored_processes, usize::from(ms == 4_000));
            assert!(released.failures.is_empty());
        }
    }
    assert!(!controller.has_adaptive_restraint_claims());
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
                thresholds: settings.into(),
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
    let window_ids = Arc::new(BTreeSet::from([42, 45, pathless_id]));
    let mut executable_paths = BTreeMap::new();
    assert_eq!(
        visible_window_group_ids(
            &CycleObservations::default(),
            &processes,
            &BTreeSet::from([45]),
            &window_ids,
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
            (&samples.settings).into(),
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
fn zone_competition_needs_fresh_samples_under_the_active_power_profile() {
    use super::super::{active_power_source_settings, SourcePolicy};

    let mut settings = crate::config::Settings::default();
    settings.adaptive_engine.enabled = true;
    let ac = &mut settings.adaptive_engine_process;
    ac.dynamic_resource_zones_enabled = true;
    ac.background_app_cpu_threshold_percent = 70;
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.background_app_cpu_threshold_percent = 40;
    let unknown = SourcePolicy::new(&settings, &settings, None, true);
    assert!(unknown.adaptive_engine_process_waits_for_source);

    // Replay the same 50% background load on both sources. Only Battery has competition.
    let zone = crate::cpu_topology::test_selection(1);
    let zone_at = |samples: &mut AdaptiveCpuObservations, second| {
        let candidate = samples.sample(second, second * 5_000_000)?;
        let mut process = observed_process(42);
        process.creation_time = Some(samples.creation_time);
        let placement = plan_background_placement(
            &samples.settings,
            (&samples.settings).into(),
            vec![candidate],
            &BTreeMap::from([(42, (&process, samples.tier))]),
            &mut samples.manager.tracked_processes,
            None,
            Some(&zone),
        );
        placement.zones.first().map(|target| target.creation_time)
    };
    for plugged_in in [true, false] {
        let active = active_power_source_settings(&settings, Some(plugged_in));
        let mut samples = AdaptiveCpuObservations::new(active.adaptive_engine_process.clone());
        samples.path = r"C:\Apps\42.exe";
        let expected = (!plugged_in).then_some(samples.creation_time);
        assert_eq!(zone_at(&mut samples, 0), None);
        assert_eq!(zone_at(&mut samples, 1), expected);

        let paused = samples.manager.pause_for_unknown_power_source(
            &mut Default::default(),
            &mut Default::default(),
            &mut ActionLog::default(),
        );
        assert!(paused.observation_paused);
        assert_eq!(zone_at(&mut samples, 2), None);
        assert_eq!(zone_at(&mut samples, 3), expected);

        assert!(samples.observe(None).is_none());
        assert_eq!(zone_at(&mut samples, 5), None);
        assert_eq!(zone_at(&mut samples, 6), expected);
        samples.creation_time += 1;
        assert_eq!(zone_at(&mut samples, 7), None);
        let replacement = (!plugged_in).then_some(samples.creation_time);
        assert_eq!(zone_at(&mut samples, 8), replacement);
    }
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
            (&self.settings).into(),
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
            game_profiles: &[],
            settings: &observations.settings,
            process_guard: &Default::default(),
            automation_enabled: true,
            allow_cross_session_process_control: true,
            foreground_process_id: Some(21),
            total_cpu_usage_percent: Some(100.0),
            user_idle_for: None,
            running_app: Some(&RunningAppSelection::Unknown),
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
    assert!(!episode.qualifies(&settings, (&settings).into(), now, 950));
    assert!(episode.qualifies(
        &settings,
        (&settings).into(),
        now + Duration::from_millis(250),
        950
    ));
    manager.tracked_processes.insert(
        42,
        TrackedProcess {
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
            game_profiles: &[],
            process_guard: &Default::default(),
            settings: &settings,
            automation_enabled: false,
            allow_cross_session_process_control: false,
            foreground_process_id: None,
            total_cpu_usage_percent: None,
            user_idle_for: None,
            running_app: None,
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
        (&settings).into(),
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
#[ignore = "modifies and restores only an owned disposable Windows process"]
fn native_game_profile_withdraws_and_restores_the_owned_worker() -> Result<(), String> {
    use super::super::{active_power_source_settings, SourcePolicy};
    use crate::{
        config::ProcessPrioritySetting::{AboveNormal, BelowNormal, Idle, Normal},
        control::priority_efficiency::current_process_priority,
        foreground::{active_window::process_from_id, process_list::process_cpu_times},
    };
    use Step::*;

    enum Step {
        Base,
        Game,
        SourceLost,
        StaleGeneration,
        FocusLost,
        ManualOverride,
        ProfileDisabled,
        ExplicitClaim,
    }

    // The current executable stands in for a game. It can never be a control target.
    let pid = std::process::id();
    let image = process_from_id(pid).ok_or("Cannot verify the test image.")?;
    let (created, _) = process_cpu_times(pid).ok_or("Cannot verify the test generation.")?;
    let session = process_session_id(pid).ok_or("Cannot verify the test session.")?;
    let profile = AdaptiveGameProfile {
        name: "Fixture".into(),
        enabled: true,
        executable_path: image
            .executable_path
            .to_str()
            .ok_or("Invalid game path.")?
            .into(),
        background_app_cpu_threshold_percent: 15,
        cpu_recovery_threshold_percent: 5,
    };
    let mut configured = crate::config::Settings::default();
    configured.general.enabled = true;
    configured.general.allow_cross_session_process_control = session == 0;
    configured.adaptive_engine.enabled = true;
    configured.adaptive_engine_process = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        pressure_source: AdaptivePressureSource::System,
        background_app_cpu_threshold_percent: 30,
        restraint_trigger_time_ms: 250,
        restraint_priority: AdaptiveRestraintPriority::BelowNormal,
        ..Default::default()
    };
    configured
        .battery_profile_mut()
        .adaptive_game_profiles
        .push(profile);
    // Drop the controllers before the child guard, including during unwinding.
    let (child, target) = disposable_restraint_target()?;
    assert_eq!(target.id, child.0.id());
    assert_eq!(target.session_id, Some(session));
    let control_target = ProcessControlTarget::from_action_target(&target);
    let read = || current_process_priority(&target, false).map_err(|error| error.to_string());
    let baseline = read()?;
    assert_eq!(baseline, Normal);
    let mut priority = PriorityEfficiencyController::default();
    let mut allocation = CpuAllocationCoordinator::default();
    let mut manager = AdaptiveEngineProcessManager::default();
    let mut log = ActionLog::default();
    let start = Instant::now();
    // Simulate 20% CPU, enough only for the Game profile. Each re-entry needs
    // a new baseline, one hot delta and a full trigger interval.
    for (tick, (step, expected)) in [
        (Base, Normal),
        (Base, Normal),
        (Base, Normal),
        (Game, Normal),
        (Game, Normal),
        (Game, BelowNormal),
        // Hold focus and generation steady across a repeated power-source outage.
        (SourceLost, Normal),
        (SourceLost, Normal),
        (Game, Normal),
        (Game, Normal),
        (Game, BelowNormal),
        (StaleGeneration, Normal),
        (Game, Normal),
        (Game, Normal),
        (Game, BelowNormal),
        (FocusLost, Normal),
        (Game, Normal),
        (Game, Normal),
        (Game, BelowNormal),
        (ManualOverride, AboveNormal),
        (ProfileDisabled, AboveNormal),
        (Game, Normal),
        (Game, Normal),
        (Game, BelowNormal),
        (ExplicitClaim, Idle),
        (SourceLost, Idle),
        (SourceLost, Idle),
        (Game, Idle),
        (FocusLost, Idle),
    ]
    .into_iter()
    .enumerate()
    {
        if matches!(step, ManualOverride) {
            assert_eq!(read()?, BelowNormal);
            let result = priority
                .apply_process_list_priority(
                    &target,
                    AboveNormal,
                    false,
                    &configured.advanced.process_guard,
                )
                .map_err(|error| error.to_string())?;
            assert_eq!(result, ProcessPropertyApplyOutcome::Applied);
            assert_eq!(read()?, AboveNormal);
        }
        if matches!(step, ProfileDisabled) {
            configured.battery_profile_mut().adaptive_game_profiles[0].enabled = false;
        }
        if matches!(step, ExplicitClaim) {
            let outcome = priority
                .apply_priority_claim(
                    PriorityClassClaim {
                        target: control_target.clone(),
                        owner: ControlOwner::ProcessPriority,
                        priority: PriorityClassValue::Idle,
                        preservation: PriorityClassPreservation::Exact,
                    },
                    false,
                )
                .map_err(|error| error.to_string())?;
            assert_eq!(outcome, ProcessPropertyApplyOutcome::Applied);
            assert_eq!(read()?, Idle);
        }
        let plugged_in = match step {
            Base => Some(true),
            SourceLost => None,
            _ => Some(false),
        };
        let active = active_power_source_settings(&configured, plugged_in);
        let policy = SourcePolicy::new(&configured, active, plugged_in, true);
        let waiting = policy.adaptive_engine_process_waits_for_source;
        assert_eq!(waiting, matches!(step, SourceLost));
        let paused = waiting || matches!(step, StaleGeneration | FocusLost);
        let focus = (!matches!(step, FocusLost)).then_some(pid);
        let foreground = ProcessInfo {
            name: image.name.clone(),
            image_path: Some(image.executable_path.clone()),
            creation_time: Some(created + u64::from(matches!(step, StaleGeneration))),
            session_id: Some(session.max(1)),
            ..observed_process(pid)
        };
        let mut observations = CycleObservations::with_adaptive_cpu_sample(
            vec![foreground, restraint_target_process_info(&target)],
            focus,
            None,
        )
        .with_visible_windows(BTreeSet::new());
        // Session zero has no interactive foreground. Simulate a foreground session
        // separately from the child. Never relabel the child's session to match it.
        if session == 0 {
            observations = observations.with_session_source(|| Some(1));
        }
        let elapsed_ms = tick as u64 * 250;
        let mut sampled = false;
        let status = if waiting {
            let status =
                manager.pause_for_unknown_power_source(&mut allocation, &mut priority, &mut log);
            assert!(manager.previous_game.is_none() && manager.tracked_processes.is_empty());
            status
        } else {
            manager
                .update_with_activity(
                    AdaptiveEngineProcessUpdate {
                        game_profiles: &active.adaptive_game_profiles,
                        process_guard: &active.advanced.process_guard,
                        settings: &active.adaptive_engine_process,
                        automation_enabled: policy.adaptive_engine_process_active,
                        allow_cross_session_process_control: active
                            .general
                            .allow_cross_session_process_control,
                        foreground_process_id: focus,
                        total_cpu_usage_percent: Some(100.0),
                        user_idle_for: Some(Duration::ZERO),
                        running_app: None,
                        explicit_cpu_allocation_rules: &[],
                        observations: &mut observations,
                    },
                    &mut allocation,
                    &mut priority,
                    &mut log,
                    |id| {
                        assert_eq!(id, target.id);
                        assert_eq!(process_session_id(id), Some(session));
                        sampled = true;
                        Some((
                            ProcessCpuSample {
                                sampled_at: start + Duration::from_millis(elapsed_ms),
                                cpu_time_100ns: elapsed_ms * 2_000,
                            },
                            target.creation_time,
                        ))
                    },
                    || Ok(BTreeSet::new()),
                )
                .ok_or("Unexpected deferral without By Running App.")?
        };
        assert_eq!(status.waiting_for_power_source, waiting);
        assert_eq!(
            status.game_identity_unknown,
            matches!(step, StaleGeneration)
        );
        // The explicit claim survives the outage. Only a qualified candidate
        // blocked on this pass should report yielding to Process Priority.
        assert_eq!(
            status.restraint_yielded_to_priority,
            matches!(step, ExplicitClaim),
            "{elapsed_ms} ms: {status:?}"
        );
        assert!(!status.restraint_yielded_to_efficiency);
        assert_eq!(
            status.observation_paused, paused,
            "{elapsed_ms} ms: {status:?}"
        );
        assert_eq!(sampled, !paused);
        assert_eq!(
            status.game_match,
            (plugged_in == Some(false) && !paused && !matches!(step, ProfileDisabled))
                .then_some((pid, 15, 5))
        );
        assert_eq!(status.failed_processes, 0, "{status:?}");
        assert_eq!(read()?, expected, "{elapsed_ms} ms: {status:?}");
        assert_eq!(priority.has_managed_state(), expected != Normal);
        assert_eq!(
            priority.has_policy_claims(),
            matches!(expected, BelowNormal | Idle)
        );
        let restrained = expected == BelowNormal;
        assert_eq!(priority.has_adaptive_restraint_claims(), restrained);
        assert_eq!(
            priority
                .adaptive_restraint_processes()
                .next()
                .map(|(process, state)| (process.key(), state)),
            restrained.then(|| (control_target.key(), AdaptiveRestraintState::Verified)),
        );
        assert_eq!(
            priority.policy_managed_process_count(ControlOwner::ProcessPriority),
            usize::from(expected == Idle)
        );
        assert_eq!(
            priority.policy_managed_process_count(ControlOwner::ProcessList),
            usize::from(expected == AboveNormal)
        );
        if matches!(step, ProfileDisabled) {
            // The previous restraint cannot authorize restoring the manual override.
            let guard = &configured.advanced.process_guard;
            assert!(!priority
                .restore_process_list_priority(&target, BelowNormal, false, guard)
                .map_err(|error| error.to_string())?);
            assert_eq!(read()?, AboveNormal);
            assert!(priority
                .restore_process_list_priority(&target, AboveNormal, false, guard)
                .map_err(|error| error.to_string())?);
            assert_eq!(read()?, baseline);
            assert!(!priority.has_managed_state() && !priority.has_policy_claims());
            configured.battery_profile_mut().adaptive_game_profiles[0].enabled = true;
        }
    }
    let release = priority.release_all_priority_policy(ControlOwner::ProcessPriority);
    assert!(release.failures.is_empty());
    assert_eq!(release.restored_processes, 1);
    assert_eq!(read()?, baseline);
    assert!(!priority.has_managed_state() && !priority.has_policy_claims());
    println!(
        "Verified owned child priority and restoration. Simulated focus, process grouping and CPU. \
         Simulated AC, battery and repeated power-source loss. \
         Verified manual Process List override across Game disable and checked restore. \
         Native session {session}, simulated foreground session: {}",
        session == 0
    );
    Ok(())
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
            priority.adaptive_restraint_preflight(
                &control_target,
                false,
                Some(priority_class),
                true,
            ),
            Ok(AdaptiveRestraintPreflight::Eligible)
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
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: false,
                foreground_process_id: foreground_id,
                total_cpu_usage_percent: Some(100.0),
                user_idle_for: Some(Duration::from_secs(if idle { 30 } else { 0 })),
                running_app: Some(&running_app),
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
                    game_profiles: &[],
                    process_guard: &Default::default(),
                    settings: &settings,
                    automation_enabled: true,
                    allow_cross_session_process_control: false,
                    foreground_process_id: Some(foreground_id),
                    total_cpu_usage_percent: Some(100.0),
                    user_idle_for: Some(Duration::ZERO),
                    running_app: None,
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
    let topology = (ObservationSources::default().cpu_topology)()?;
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
                game_profiles: &[],
                process_guard: &Default::default(),
                settings: &settings,
                automation_enabled: true,
                allow_cross_session_process_control: false,
                foreground_process_id: Some(std::process::id()),
                total_cpu_usage_percent: Some(100.0),
                user_idle_for: Some(Duration::from_secs(if idle { 30 } else { 0 })),
                running_app: None,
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
