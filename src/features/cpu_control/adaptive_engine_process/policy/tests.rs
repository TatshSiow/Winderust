use super::*;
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
    let selected = TrackedProcess {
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
    let hotter = TrackedProcess {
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
    let process = |selected| TrackedProcess {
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
fn soft_preview_keeps_groups_and_smt_siblings_distinct() {
    use crate::cpu_topology::{test_multi_group_topology, LogicalProcessor, ProcessorGroup};
    use BackgroundProcessorSelection as Choice;

    let a = ProcessorId {
        group: 0,
        number: 2,
    };
    let b = ProcessorId {
        group: 0,
        number: 63,
    };
    let c = ProcessorId {
        group: 3,
        number: 2,
    };
    let d = ProcessorId {
        group: 3,
        number: 63,
    };
    let layout = CpuTopology::new(
        [(a, a, 1), (b, a, 1), (c, c, 0), (d, d, 1)]
            .map(|(id, core, efficiency_class)| LogicalProcessor {
                id,
                core,
                efficiency_class,
            })
            .to_vec(),
        [0, 3]
            .map(|number| ProcessorGroup {
                number,
                active_mask: 4 | (1 << 63),
            })
            .to_vec(),
        vec![],
        vec![],
    )
    .unwrap();
    let mut settings = AdaptiveEngineProcessSettings::default();
    for (choice, expected) in [
        (Choice::PerformanceCores, vec![a, b, d]),
        (Choice::EfficiencyCores, vec![c]),
        (Choice::AllCoresNoSmt, vec![a, c, d]),
        (Choice::PerformanceCoresNoSmt, vec![a, d]),
    ] {
        settings.background_processor_selection = choice;
        assert_eq!(preview_soft_background(&settings, &layout), Ok(expected));
    }
    settings.background_processor_selection = Choice::Custom;
    settings.specific_processors = CpuSelection::bind(&layout, vec![d, b]).unwrap();
    assert_eq!(preview_soft_background(&settings, &layout), Ok(vec![b, d]));
    let changed = test_multi_group_topology();
    assert_eq!(
        preview_soft_background(&settings, &changed),
        Err(SoftPreviewError::Custom(
            SavedSelectionError::TopologyChanged
        ))
    );
    for (choice, reason) in [
        (Choice::AllCoresNoSmt, SoftPreviewError::EntireLayout),
        (Choice::PerformanceCores, SoftPreviewError::Empty),
        (Choice::LeastUsed, SoftPreviewError::NeedsLoad),
    ] {
        settings.background_processor_selection = choice;
        assert_eq!(preview_soft_background(&settings, &changed), Err(reason));
    }
    settings.cpu_allocation_method = CpuAllocationMethod::ProcessorAffinityHard;
    assert_eq!(
        preview_soft_background(&settings, &layout),
        Err(SoftPreviewError::DifferentMethod)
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
#[test]
fn foreground_capacity_is_not_held_by_stale_or_idle_background_demand() {
    assert!(!fresh_background_competition(None, 4));
    assert!(!fresh_background_competition(Some(0), 0));
    assert!(!fresh_background_competition(Some(39), 4));
    assert!(fresh_background_competition(Some(40), 4));
}

#[test]
fn pressure_catalog_distinguishes_a_new_trigger_from_a_held_interval() {
    let settings = AdaptiveEngineProcessSettings {
        pressure_source: AdaptivePressureSource::System,
        cpu_pressure_restraint_enabled: true,
        foreground_or_system_cpu_threshold_percent: 70,
        ..Default::default()
    };
    let catalog = |usage, active| pressure_catalog(&settings, usage, active, Some(&settings));
    assert_eq!(catalog(Some(69.0), false), PressureCatalog::Quiet);
    assert_eq!(catalog(Some(70.0), false), PressureCatalog::Triggered);
    assert_eq!(catalog(Some(65.0), true), PressureCatalog::Held);
    assert_eq!(catalog(Some(64.0), true), PressureCatalog::Foreground);
    assert_eq!(catalog(None, false), PressureCatalog::Foreground);
}
