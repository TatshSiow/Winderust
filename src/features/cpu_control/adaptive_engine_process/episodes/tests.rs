use super::super::AdaptiveEngineProcessTier;
use super::*;
use crate::config::{AdaptivePressureSource, AdaptiveRestraintPriority};

#[test]
fn only_verified_placement_starts_a_hold_and_losing_it_requires_fresh_heat() {
    let settings = AdaptiveEngineProcessSettings {
        restraint_trigger_time_ms: 500,
        ..Default::default()
    };
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let thresholds = BackgroundThresholds::from(&settings);
    let mut episode = PressureRestraintEpisode::default();
    assert!(!episode.qualifies(&settings, thresholds, start, 900));
    assert!(episode.qualifies(&settings, thresholds, at(500), 900));
    episode.confirm_placement(at(500), false);
    assert!(!episode.is_selected());
    assert!(episode.qualifies(&settings, thresholds, at(501), 900));

    episode.confirm_placement(at(501), true);
    episode.confirm_placement(at(900), true);
    assert_eq!(episode.selected_since, Some(at(501)));
    for lost_slot in [true, false] {
        let mut active = episode.clone();
        if lost_slot {
            active.lose_selection(true);
        } else {
            active.confirm_placement(at(950), false);
        }
        assert!(!active.is_selected());
        assert!(!active.qualifies(&settings, thresholds, at(950), 900));
        assert!(active.qualifies(&settings, thresholds, at(1450), 900));
    }
    // Ordinary priority selection can reuse a sustained hot interval.
    episode.lose_selection(false);
    assert!(!episode.is_selected());
    assert!(episode.qualifies(&settings, thresholds, at(950), 900));
}

fn tracked(start: Instant) -> BTreeMap<u32, TrackedProcess> {
    let process = |hot: bool| TrackedProcess {
        executable_path: String::new(),
        creation_time: 1,
        tier: AdaptiveEngineProcessTier::Background,
        previous_cpu_time: None,
        last_usage_tenths: None,
        pressure_restraint: PressureRestraintEpisode {
            hot_since: hot.then_some(start),
            below_since: (!hot).then_some(start),
            selected_since: Some(start),
        },
        below_since: None,
        active_since: None,
        selected: false,
    };
    BTreeMap::from([(7, process(true)), (8, process(false))])
}

#[test]
fn game_profile_changes_keep_placement_holds_and_cooldown() {
    let start = Instant::now();
    let mut tracked = tracked(start);
    for (&id, process) in &mut tracked {
        process.selected = true;
        process.active_since = Some(start);
        process.below_since = (id == 8).then_some(start);
        process.pressure_restraint.selected_since = None;
    }
    let mut settings = AdaptiveEngineProcessSettings::default();
    let mut previous = Some(settings.clone());
    let game = Some(GameWorkload {
        generation: (42, 1),
        thresholds: BackgroundThresholds {
            background: 20,
            recovery: 5,
        },
    });
    assert!(refresh_allocation_settings(
        &mut previous,
        &mut tracked,
        &settings,
        false,
        None,
        game
    ));
    for (&id, process) in &tracked {
        assert_eq!(
            process.pressure_restraint,
            PressureRestraintEpisode::default()
        );
        assert!(process.selected);
        assert_eq!(process.active_since, Some(start));
        assert_eq!(process.below_since, (id == 8).then_some(start));
    }
    settings.background_app_cpu_threshold_percent = 40;
    assert!(!refresh_allocation_settings(
        &mut previous,
        &mut tracked,
        &settings,
        false,
        game,
        game
    ));
    // Only the busy threshold matches Game. The new recovery threshold requires
    // fresh qualification without cancelling the independent placement hold.
    tracked
        .get_mut(&7)
        .unwrap()
        .pressure_restraint
        .mark_selected(start);
    settings.background_app_cpu_threshold_percent = 20;
    settings.cpu_recovery_threshold_percent = 6;
    assert!(refresh_allocation_settings(
        &mut previous,
        &mut tracked,
        &settings,
        false,
        game,
        None
    ));
    assert!(!tracked[&7].pressure_restraint.is_selected());
    assert_eq!(tracked[&7].active_since, Some(start));
    assert_eq!(tracked[&8].below_since, Some(start));
}

#[test]
fn only_effective_pressure_changes_restart_the_gate_and_keep_active_holds() {
    let start = Instant::now();
    let mut tracked = tracked(start);
    let mut settings = AdaptiveEngineProcessSettings {
        pressure_source: AdaptivePressureSource::System,
        foreground_or_system_cpu_threshold_percent: 75,
        ..Default::default()
    };
    let mut previous = None;
    let mut refresh = |settings: &AdaptiveEngineProcessSettings, changed| {
        let invalidate =
            refresh_allocation_settings(&mut previous, &mut tracked, settings, changed, None, None);
        assert_eq!(previous.as_ref(), Some(settings));
        invalidate
    };
    assert!(refresh(&settings, false));
    settings.foreground_cpu_threshold_percent = Some(30);
    assert!(!refresh(&settings, false));
    assert!(refresh(&settings, true));
    assert_eq!(tracked[&7].pressure_restraint.hot_since, Some(start));
    assert_eq!(tracked[&8].pressure_restraint.below_since, Some(start));

    settings.pressure_source = AdaptivePressureSource::Either;
    assert!(refresh_allocation_settings(
        &mut previous,
        &mut tracked,
        &settings,
        false,
        None,
        None,
    ));
    for process in tracked.values() {
        let episode = &process.pressure_restraint;
        assert_eq!(episode.selected_since, Some(start));
        assert!(episode.hot_since.is_none() && episode.below_since.is_none());
    }
}

#[test]
fn restraint_changes_can_require_requalification_without_replacing_masks() {
    let start = Instant::now();
    let settings = AdaptiveEngineProcessSettings {
        cpu_pressure_restraint_enabled: true,
        ..Default::default()
    };
    let mut trigger = settings.clone();
    trigger.restraint_trigger_time_ms += 1;
    let mut placement = settings.clone();
    placement.restraint_priority = AdaptiveRestraintPriority::ProcessorPlacementOnly;
    for next in [trigger, placement] {
        let mut previous = Some(settings.clone());
        let mut tracked = tracked(start);
        assert!(!refresh_allocation_settings(
            &mut previous,
            &mut tracked,
            &next,
            false,
            None,
            None,
        ));
        assert_eq!(previous.as_ref(), Some(&next));
        for process in tracked.values() {
            let episode = &process.pressure_restraint;
            assert!(!episode.is_selected());
            assert!(episode.hot_since.is_none() && episode.below_since.is_none());
        }
    }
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
    let thresholds = BackgroundThresholds::from(&settings);
    let mut episode = PressureRestraintEpisode::default();

    assert!(!episode.qualifies(&settings, thresholds, at(0), 600));
    assert!(!episode.qualifies(&settings, thresholds, at(500), 0));
    assert!(!episode.qualifies(&settings, thresholds, at(1000), 600));
    assert!(!episode.qualifies(&settings, thresholds, at(1500), 600));
    assert!(!episode.qualifies(&settings, thresholds, at(2000), 600));
    assert!(!episode.qualifies(&settings, thresholds, at(2499), 600));
    assert!(episode.qualifies(&settings, thresholds, at(2500), 600));
    episode.mark_selected(at(2500));

    assert!(episode.qualifies(&settings, thresholds, at(3000), 0));
    assert!(episode.qualifies(&settings, thresholds, at(3500), 0));
    assert!(episode.qualifies(&settings, thresholds, at(4000), 600));
    assert!(episode.qualifies(&settings, thresholds, at(4500), 0));
    assert!(episode.qualifies(&settings, thresholds, at(4599), 0));
    assert!(episode.below_since.is_none());
    assert!(episode.qualifies(&settings, thresholds, at(4600), 0));
    assert_eq!(episode.below_since, Some(at(4600)));
    assert!(episode.qualifies(&settings, thresholds, at(5599), 0));
    assert!(!episode.qualifies(&settings, thresholds, at(5600), 0));
    assert!(!episode.qualifies(&settings, thresholds, at(6000), 600));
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
    let thresholds = BackgroundThresholds::from(&settings);
    let mut episode = PressureRestraintEpisode::default();

    assert!(!episode.qualifies(&settings, thresholds, at(0), 1000));
    assert!(episode.qualifies(&settings, thresholds, at(500), 1000));
    episode.mark_selected(at(500));
    assert!(episode.qualifies(&settings, thresholds, at(2000), 1000));
    // A live cap uses the elapsed time of the current claim.
    settings.maximum_restraint_time_ms = 2_100;
    assert!(episode.qualifies(&settings, thresholds, at(2599), 1000));
    assert!(!episode.qualifies(&settings, thresholds, at(2600), 1000));
    assert!(!episode.is_selected());
    assert!(!episode.qualifies(&settings, thresholds, at(2700), 1000));
    assert!(!episode.qualifies(&settings, thresholds, at(3199), 1000));
    assert!(episode.qualifies(&settings, thresholds, at(3200), 1000));
}
