use super::*;

fn rendered_status(panel: FeatureStatus) -> Vec<String> {
    fn collect(rows: Vec<StatusRow>, text: &mut Vec<String>) {
        for row in rows {
            match row {
                StatusRow::Badge { label, .. } => text.push(t!(label).into_owned()),
                StatusRow::Muted(value) => text.push(value),
                StatusRow::Metric { label, value } | StatusRow::Detail { label, value } => {
                    text.extend([t!(label).into_owned(), value]);
                }
                StatusRow::Pair { title, detail } => text.extend([title, detail]),
            }
        }
    }

    let mut text = Vec::new();
    collect(panel.overview, &mut text);
    for section in panel.sections {
        text.push(t!(section.title).into_owned());
        collect(section.rows, &mut text);
    }
    text
}

fn game_restraint_settings() -> Settings {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_game_profiles
        .push(crate::config::AdaptiveGameProfile {
            name: "Game".into(),
            executable_path: r"C:\Games\game.exe".into(),
            enabled: true,
            background_app_cpu_threshold_percent: 15,
            cpu_recovery_threshold_percent: 5,
        });
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    settings
}

#[test]
fn game_status_limits_precedence_and_identity_warnings_to_current_evidence() {
    let editor = SettingsEditor::with_settings(game_restraint_settings());
    let source = Some(PowerSourceProfile::PluggedIn);
    let mut pass = AdaptiveEngineProcessSnapshot {
        enabled: true,
        source,
        scanned_processes: 2,
        game_match: Some((42, 15, 5)),
        ..Default::default()
    };
    let render = |pass: &AdaptiveEngineProcessSnapshot, current, generation, worker_error| {
        let mut runtime = WorkspaceStatus {
            generation,
            worker_error,
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut runtime.feature_status).adaptive_engine_process =
            pass.clone();
        rendered_status(adaptive_engine_status(&editor, &runtime, current))
    };
    let current = |pass: &AdaptiveEngineProcessSnapshot| render(pass, source, 1, None);
    let priority = t!("nav.process_priority");
    let efficiency = t!("nav.efficiency_mode");
    let label = t!("adaptive_game.restraint_precedence");
    let warning = t!("adaptive_game.identity_unknown");
    for (priority_won, efficiency_won, owners) in [
        (false, false, None),
        (true, false, Some(priority.to_string())),
        (false, true, Some(efficiency.to_string())),
        (true, true, Some(format!("{priority} · {efficiency}"))),
    ] {
        pass.restraint_yielded_to_priority = priority_won;
        pass.restraint_yielded_to_efficiency = efficiency_won;
        let status = current(&pass);
        let mut rows = status.windows(2).filter(|row| row[0] == label.as_ref());
        assert_eq!(rows.next().map(|row| row[1].as_str()), owners.as_deref());
        assert!(rows.next().is_none());
    }
    let no_details = |status: &[String]| {
        assert!(!status
            .iter()
            .any(|line| line == label.as_ref() || line == warning.as_ref()));
    };
    let check_stale = |pass: &AdaptiveEngineProcessSnapshot| {
        no_details(&render(pass, source, 0, None));
        no_details(&render(pass, Some(PowerSourceProfile::OnBattery), 1, None));
        no_details(&render(pass, source, 1, Some("worker stopped".into())));
    };
    check_stale(&pass);
    pass.scanned_processes = 0;
    let skipped = current(&pass);
    no_details(&skipped);
    assert!(skipped.contains(&t!("adaptive_game.not_evaluated").into_owned()));
    pass.scanned_processes = 2;
    pass.game_match = None;
    no_details(&current(&pass));
    pass.observation_paused = true;
    assert_eq!(current(&pass)[1], t!("feature_status.paused_help"));
    pass.game_identity_unknown = true;
    let paused = current(&pass);
    assert_eq!(paused[1], warning);
    assert!(!paused.contains(&t!("adaptive_game.title").into_owned()));
    check_stale(&pass);
    pass.last_error = Some("restoration pending".into());
    assert_eq!(current(&pass)[1], t!("feature_status.error_help"));
    pass.last_error = None;
    pass.waiting_for_power_source = true;
    assert_eq!(current(&pass)[1], t!("dashboard.power_source_unavailable"));
}

#[test]
fn adaptive_engine_restraint_status_keeps_pending_rows_across_sources_and_pauses() {
    use crate::runtime::automation::adaptive_engine::AdaptiveRestraintProcess;
    use std::sync::Arc;

    let mut settings = game_restraint_settings();
    let row = AdaptiveRestraintProcess::for_test;
    let mut runtime = WorkspaceStatus {
        generation: 1,
        ..Default::default()
    };
    Arc::make_mut(&mut runtime.feature_status).adaptive_engine_process =
        AdaptiveEngineProcessSnapshot {
            source: Some(PowerSourceProfile::PluggedIn),
            enabled: true,
            game_match: Some((42, 15, 5)),
            scanned_processes: 2,
            restraint_processes: Some(Arc::from([
                row(1, "verified.exe", AdaptiveRestraintState::Verified),
                row(2, "restore.exe", AdaptiveRestraintState::RestorationPending),
                row(
                    3,
                    "uncertain.exe",
                    AdaptiveRestraintState::ConfirmationPending,
                ),
                row(
                    4,
                    "placement.exe",
                    AdaptiveRestraintState::PlacementVerified,
                ),
            ])),
            ..Default::default()
        };
    let render = |settings: &Settings, runtime: &WorkspaceStatus, source| {
        rendered_status(adaptive_engine_status(
            &SettingsEditor::with_settings(settings.clone()),
            runtime,
            source,
        ))
    };
    let live = render(&settings, &runtime, Some(PowerSourceProfile::PluggedIn));
    let mismatched = render(&settings, &runtime, Some(PowerSourceProfile::OnBattery));
    let mut disabled = settings.clone();
    disabled.adaptive_engine.enabled = false;
    let inactive = render(&disabled, &runtime, Some(PowerSourceProfile::PluggedIn));
    let game = t!(
        "adaptive_game.last_match",
        pid = 42,
        busy = 15,
        recovery = 5
    );
    assert!(live.iter().any(|line| line == game.as_ref()));
    let mut unchanged = settings.clone();
    for enabled in [false, true] {
        let profile = &mut unchanged.adaptive_game_profiles[0];
        profile.enabled = enabled;
        if enabled {
            let base = &unchanged.adaptive_engine_process;
            profile.background_app_cpu_threshold_percent =
                base.background_app_cpu_threshold_percent;
            profile.cpu_recovery_threshold_percent = base.cpu_recovery_threshold_percent;
        }
        let text = render(&unchanged, &runtime, Some(PowerSourceProfile::PluggedIn));
        assert!(!text
            .iter()
            .any(|line| line == t!("adaptive_game.title").as_ref()));
    }
    let mut sample = runtime.clone();
    for (scanned, key) in [
        (0, "adaptive_game.not_evaluated"),
        (2, "adaptive_game.no_override"),
    ] {
        let pass = &mut Arc::make_mut(&mut sample.feature_status).adaptive_engine_process;
        pass.game_match = None;
        pass.scanned_processes = scanned;
        pass.last_error = (scanned > 0).then(|| "Audio unavailable".into());
        let text = render(&settings, &sample, Some(PowerSourceProfile::PluggedIn));
        assert_eq!(
            text.iter().any(|line| line == "Audio unavailable"),
            scanned > 0
        );
        assert!(text.iter().any(|line| line == t!(key).as_ref()));
        assert!(!text.iter().any(|line| line == game.as_ref()));
    }
    Arc::make_mut(&mut sample.feature_status)
        .adaptive_engine_process
        .observation_paused = true;
    let paused = render(&settings, &sample, Some(PowerSourceProfile::PluggedIn));
    assert!(!paused
        .iter()
        .any(|line| line == t!("adaptive_game.title").as_ref()));

    let item_visible = |status: &[String], name: &str, key: &str| {
        status
            .windows(2)
            .any(|pair| pair[0] == name && pair[1] == t!(key))
    };
    assert!(item_visible(
        &live,
        "verified.exe (1)",
        "adaptive_engine_process.restraint_verified",
    ));
    assert!(item_visible(
        &live,
        "placement.exe (4)",
        "adaptive_engine_process.restraint_placement_verified",
    ));
    for status in [&live, &mismatched, &inactive] {
        assert!(item_visible(
            status,
            "restore.exe (2)",
            "adaptive_engine_process.restraint_restoration_pending",
        ));
        assert!(item_visible(
            status,
            "uncertain.exe (3)",
            "adaptive_engine_process.restraint_confirmation_pending",
        ));
    }
    for status in [mismatched, inactive] {
        assert!(!status.iter().any(|line| line == game.as_ref()));
        assert!(!status.iter().any(|line| line == "verified.exe (1)"));
        assert!(!status.iter().any(|line| line == "placement.exe (4)"));
    }

    settings.adaptive_engine_process.pause_restraint_when_idle = true;
    for (pause, key) in [
        (
            RestraintIdlePause::Idle,
            "adaptive_engine_process.restraint_paused_idle",
        ),
        (
            RestraintIdlePause::Unavailable,
            "adaptive_engine_process.restraint_paused_input_unavailable",
        ),
    ] {
        Arc::make_mut(&mut runtime.feature_status)
            .adaptive_engine_process
            .restraint_idle_pause = Some(pause);
        let live = render(&settings, &runtime, Some(PowerSourceProfile::PluggedIn));
        assert!(live.iter().any(|line| line == t!(key).as_ref()));
        assert!(item_visible(
            &live,
            "restore.exe (2)",
            "adaptive_engine_process.restraint_restoration_pending",
        ));
        assert!(!live.iter().any(|line| line == "verified.exe (1)"));
        let mismatched = render(&settings, &runtime, Some(PowerSourceProfile::OnBattery));
        assert!(!mismatched.iter().any(|line| line == t!(key).as_ref()));
    }
}

#[test]
fn adaptive_engine_policy_status_follows_saved_live_source_and_preserves_cleanup_failures() {
    use crate::action_log::{ActionLog, ActionLogFeature, ActionLogResult};
    use crate::features::cpu_control::adaptive_engine_process::{
        DynamicResourceZoneSnapshot, ZoneStatus,
    };

    fn value<'a>(status: &'a [String], key: &str) -> &'a str {
        let label = t!(key);
        status
            .windows(2)
            .find(|pair| pair[0] == label)
            .map(|pair| pair[1].as_str())
            .expect("status metric")
    }

    let mut saved = Settings::default();
    let battery = saved.battery_profile_mut();
    battery.adaptive_engine.enabled = true;
    battery
        .adaptive_engine_process
        .dynamic_resource_zones_enabled = true;
    battery
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    let mut editor = SettingsEditor::with_settings(saved);
    editor.adaptive_engine.enabled = true;
    let mut action_log = ActionLog::new(4);
    action_log.record(
        ActionLogFeature::AdaptiveEngine,
        None,
        "test.exe",
        ActionLogResult::Failed,
        "earlier process error",
    );
    let mut runtime = WorkspaceStatus {
        generation: 1,
        log: crate::application::workspace::LogStatus {
            summaries: action_log.summaries().into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.adaptive_engine_process = AdaptiveEngineProcessSnapshot {
        source: Some(PowerSourceProfile::OnBattery),
        zones: DynamicResourceZoneSnapshot {
            status: ZoneStatus::Active,
            foreground_targets: 3,
            ..Default::default()
        },
        enabled: true,
        adjusted_processes: 4,
        last_error: Some("reported process error".into()),
        ..Default::default()
    };
    features.bottleneck_classifier.enabled = true;
    features.bottleneck_classifier.total_cpu_tenths = Some(420);
    let render = |observed, runtime: &WorkspaceStatus| {
        rendered_status(adaptive_engine_status(&editor, runtime, observed))
    };
    for observed in [Some(PowerSourceProfile::OnBattery), None] {
        let status = render(observed, &runtime);
        assert_eq!(value(&status, "common.adjusted_processes"), "4");
        assert_eq!(
            value(&status, "adaptive_engine_process.zone_foreground_targets"),
            "3"
        );
        assert!(status.iter().any(|text| text == "reported process error"));
    }

    let status = render(Some(PowerSourceProfile::PluggedIn), &runtime);
    assert_eq!(status[0], t!("common.inactive"));
    assert_eq!(
        value(&status, "adaptive_engine_process.dynamic_resource_zones"),
        t!("common.inactive")
    );
    assert_eq!(
        value(&status, "adaptive_engine_process.zone_foreground_targets"),
        count(None)
    );
    assert_eq!(value(&status, "common.adjusted_processes"), count(None));
    assert!(!status.iter().any(|text| text == "reported process error"));
    assert!(!status
        .iter()
        .any(|text| text.contains("earlier process error")));

    std::sync::Arc::make_mut(&mut runtime.feature_status).adaptive_engine_process =
        AdaptiveEngineProcessSnapshot {
            source: Some(PowerSourceProfile::PluggedIn),
            zones: DynamicResourceZoneSnapshot {
                status: ZoneStatus::Degraded,
                reason: "zone_retry",
                ..Default::default()
            },
            last_error: Some("could not restore process allocation".into()),
            ..Default::default()
        };
    let status = render(Some(PowerSourceProfile::PluggedIn), &runtime);
    assert_eq!(
        value(&status, "adaptive_engine_process.dynamic_resource_zones"),
        t!("adaptive_engine_process.zone_degraded")
    );
    assert!(status
        .iter()
        .any(|text| text == "could not restore process allocation"));
    let status = render(Some(PowerSourceProfile::OnBattery), &runtime);
    assert_eq!(status[0], t!("common.unknown"));
    assert_eq!(
        value(&status, "adaptive_engine_process.dynamic_resource_zones"),
        t!("common.unknown")
    );
    assert_eq!(
        value(
            &status,
            "adaptive_engine_process.limit_background_processors"
        ),
        t!("common.unknown")
    );
    assert_eq!(
        value(&status, "adaptive_engine_process.zone_foreground_targets"),
        count(None)
    );
    assert!(!status
        .iter()
        .any(|text| text == "could not restore process allocation"));
    assert!(status.iter().any(|text| text == "42.0%"));
}

#[test]
fn adaptive_background_limit_status_follows_effective_restraint_scope() {
    use crate::config::AdaptiveRestraintPriority;

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = true;
    settings
        .adaptive_engine_process
        .limit_background_processors_during_restraint = true;
    let runtime = WorkspaceStatus::default();
    let label = t!("adaptive_engine_process.limit_background_processors");
    let shows_limit = |settings: &Settings| {
        rendered_status(adaptive_engine_status(
            &SettingsEditor::with_settings(settings.clone()),
            &runtime,
            Some(PowerSourceProfile::PluggedIn),
        ))
        .iter()
        .any(|text| text == label.as_ref())
    };
    assert!(!shows_limit(&settings));

    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    assert!(shows_limit(&settings));

    settings
        .adaptive_engine_process
        .limit_background_processors_enabled = false;
    settings.adaptive_engine_process.restraint_priority =
        AdaptiveRestraintPriority::ProcessorPlacementOnly;
    assert!(shows_limit(&settings));
}

#[test]
fn bottleneck_status_distinguishes_inactive_priming_and_unavailable_readings() {
    use crate::metric_values::{BottleneckSnapshot, BottleneckState};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.enabled = true;
    let status_text = |settings: &Settings, snapshot, key| {
        let mut runtime = WorkspaceStatus {
            generation: 1,
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut runtime.feature_status).bottleneck_classifier = snapshot;
        let status = adaptive_engine_status(
            &SettingsEditor::with_settings(settings.clone()),
            &runtime,
            Some(PowerSourceProfile::PluggedIn),
        );
        let title = t!("adaptive_engine.bottleneck_classifier");
        let mut values = rendered_status(status)
            .into_iter()
            .skip_while(|value| value != title.as_ref())
            .skip(1);
        assert_eq!(values.next(), Some(t!("common.status").into_owned()));
        assert_eq!(values.next(), Some(t!(key).into_owned()));
        values.collect::<Vec<_>>()
    };

    let collecting = "adaptive_engine.bottleneck_unknown";
    let startup = status_text(&settings, BottleneckSnapshot::default(), collecting);
    assert_eq!(
        startup
            .iter()
            .filter(|value| value.as_str() == "\u{2014}")
            .count(),
        3
    );

    let priming = BottleneckSnapshot {
        enabled: true,
        total_cpu_tenths: Some(420),
        ..Default::default()
    };
    let pending = status_text(&settings, priming.clone(), collecting);
    assert!(pending.iter().any(|value| value == "42.0%"));

    let pdh_error = "PDH GPU Engine query failed with status 0xC0000BB8.";
    let failure = BottleneckSnapshot {
        last_error: Some(pdh_error.into()),
        ..priming.clone()
    };
    let unavailable = status_text(&settings, failure.clone(), "common.unavailable");
    assert!(unavailable.iter().any(|value| value == "42.0%"));
    assert!(unavailable.iter().any(|value| value == pdh_error));

    let recovered = BottleneckSnapshot {
        state: BottleneckState::GpuBound,
        busiest_gpu_tenths: Some(875),
        ..priming
    };
    let healthy = status_text(
        &settings,
        recovered.clone(),
        "adaptive_engine.bottleneck_gpu_bound",
    );
    assert!(healthy.iter().any(|value| value == "87.5%"));
    assert!(!healthy.iter().any(|value| value == pdh_error));

    settings.adaptive_engine.enabled = false;
    let inactive = status_text(&settings, failure, "common.inactive");
    assert!(!inactive.iter().any(|value| value == pdh_error));
    assert_eq!(
        inactive
            .iter()
            .filter(|value| value.as_str() == "\u{2014}")
            .count(),
        3
    );

    settings.adaptive_engine.enabled = true;
    settings.general.enabled = false;
    assert_eq!(
        status_text(&settings, recovered, "common.inactive"),
        inactive
    );
}
