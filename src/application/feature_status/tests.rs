use super::*;

#[test]
fn adaptive_processor_power_status_tracks_confirmed_ownership_and_release() {
    use crate::control::power_plan::PowerPlanOwner;

    let mut runtime = RuntimeStatusSnapshot::default();
    assert_eq!(
        adaptive_processor_power_state(true, &runtime, &[]),
        (FeatureRunState::Unknown, None)
    );

    runtime.generation = 1;
    std::sync::Arc::make_mut(&mut runtime.power_plan_status).current_guid =
        Some("balanced".to_owned());
    assert_eq!(
        adaptive_processor_power_state(true, &runtime, &[]),
        (FeatureRunState::Waiting, None)
    );

    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    plan.current_guid = Some("adaptive".to_owned());
    plan.target_guid = Some("adaptive".to_owned());
    plan.owner = Some(PowerPlanOwner::AdaptiveProcessorPower);
    assert_eq!(
        adaptive_processor_power_state(true, &runtime, &[]),
        (FeatureRunState::Running, None)
    );
    assert_eq!(
        adaptive_processor_power_state(false, &runtime, &[]),
        (FeatureRunState::Waiting, None)
    );

    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    plan.adaptive_processor_power_error = Some(
        crate::control::power_plan::AdaptiveProcessorPowerError::Operation(
            "Could not restore previous plan".to_owned(),
        ),
    );
    assert_eq!(
        adaptive_processor_power_state(false, &runtime, &[]),
        (
            FeatureRunState::Error,
            Some(Cow::Borrowed("Could not restore previous plan"))
        )
    );

    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    plan.current_guid = Some("balanced".to_owned());
    plan.target_guid = None;
    plan.owner = None;
    plan.adaptive_processor_power_error = None;
    assert_eq!(
        adaptive_processor_power_state(false, &runtime, &[]),
        (FeatureRunState::Inactive, None)
    );
}

#[test]
fn adaptive_processor_power_status_distinguishes_source_wait_from_restoration() {
    use crate::control::power_plan::{PowerPlanOwner, PowerPlanStatus};

    let settings = Settings::default();
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        power_plan_status: PowerPlanStatus {
            current_guid: Some("adaptive".into()),
            target_guid: Some("adaptive".into()),
            owner: Some(PowerPlanOwner::AdaptiveProcessorPower),
            adaptive_processor_power_waiting_for_source: true,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let labels = rendered_status(adaptive_processor_power_panel(&settings, &runtime, &[]));
    assert_eq!(labels[0], t!("common.waiting"));
    assert_eq!(
        labels[1],
        t!("adaptive_processor_power.waiting_for_power_source")
    );
    assert!(labels.iter().any(|label| label == "Winderust Adaptive"));

    std::sync::Arc::make_mut(&mut runtime.power_plan_status)
        .adaptive_processor_power_waiting_for_source = false;
    let labels = rendered_status(adaptive_processor_power_panel(&settings, &runtime, &[]));
    assert_eq!(labels[0], t!("common.waiting"));
    assert_eq!(labels[1], t!("adaptive_processor_power.releasing_plan"));
}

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

#[test]
fn adaptive_engine_restraint_status_keeps_pending_rows_across_sources_and_pauses() {
    use crate::control::{priority_efficiency::AdaptiveRestraintProcess, process::ProcessIdentity};
    use std::sync::Arc;

    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine_process
        .cpu_pressure_restraint_enabled = true;
    let row = |id, name: &str, state| AdaptiveRestraintProcess {
        process: ProcessIdentity::new(id, name.into(), format!("C:\\Apps\\{name}").into(), 1, None),
        state,
    };
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    Arc::make_mut(&mut runtime.feature_status).adaptive_engine_process =
        AdaptiveEngineProcessSnapshot {
            source: Some(PowerSourceProfile::PluggedIn),
            enabled: true,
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
    let render = |settings: &Settings, runtime: &RuntimeStatusSnapshot, plugged_in| {
        rendered_status(
            project(
                Page::AdaptiveEngine,
                settings,
                runtime,
                &[],
                plugged_in,
                Layout::Detailed,
            )
            .unwrap(),
        )
    };
    let live = render(&settings, &runtime, Some(true));
    let mismatched = render(&settings, &runtime, Some(false));
    let mut disabled = settings.clone();
    disabled.adaptive_engine.enabled = false;
    let inactive = render(&disabled, &runtime, Some(true));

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
        let live = render(&settings, &runtime, Some(true));
        assert!(live.iter().any(|line| line == t!(key).as_ref()));
        assert!(item_visible(
            &live,
            "restore.exe (2)",
            "adaptive_engine_process.restraint_restoration_pending",
        ));
        assert!(!live.iter().any(|line| line == "verified.exe (1)"));
        let mismatched = render(&settings, &runtime, Some(false));
        assert!(!mismatched.iter().any(|line| line == t!(key).as_ref()));
    }
}

#[test]
fn adaptive_engine_policy_status_follows_live_source_and_preserves_cleanup_failures() {
    use crate::action_log::{ActionLog, ActionLogResult};
    use crate::adaptive_engine_process::{
        AdaptiveEngineProcessSnapshot, DynamicResourceZoneSnapshot, ZoneStatus,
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
    let editor = crate::application::SettingsEditor::with_settings(saved);
    let mut action_log = ActionLog::new(4);
    action_log.record(
        ActionLogFeature::AdaptiveEngine,
        None,
        "test.exe",
        ActionLogResult::Failed,
        "earlier process error",
    );
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        action_log_summaries: action_log.summaries().into(),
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
    let render = |observed, runtime: &RuntimeStatusSnapshot| {
        let page = Page::AdaptiveEngine;
        let settings = saved_feature_settings(&editor, page, runtime, observed);
        rendered_status(project(page, settings, runtime, &[], observed, Layout::Detailed).unwrap())
    };
    for observed in [Some(false), None] {
        let status = render(observed, &runtime);
        assert_eq!(value(&status, "common.adjusted_processes"), "4");
        assert_eq!(
            value(&status, "adaptive_engine_process.zone_foreground_targets"),
            "3"
        );
        assert!(status.iter().any(|text| text == "reported process error"));
    }

    let status = render(Some(true), &runtime);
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
    let status = render(Some(true), &runtime);
    assert_eq!(
        value(&status, "adaptive_engine_process.dynamic_resource_zones"),
        t!("adaptive_engine_process.zone_degraded")
    );
    assert!(status
        .iter()
        .any(|text| text == "could not restore process allocation"));
    let status = render(Some(false), &runtime);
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
    let runtime = RuntimeStatusSnapshot::default();
    let label = t!("adaptive_engine_process.limit_background_processors");
    let shows_limit = |settings: &Settings| {
        rendered_status(
            project(
                Page::AdaptiveEngine,
                settings,
                &runtime,
                &[],
                Some(true),
                Layout::Detailed,
            )
            .unwrap(),
        )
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
    use crate::bottleneck_classifier::{BottleneckSnapshot, BottleneckState};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.adaptive_engine.enabled = true;
    let status_text = |settings: &Settings, snapshot, key| {
        let mut runtime = RuntimeStatusSnapshot {
            generation: 1,
            ..Default::default()
        };
        std::sync::Arc::make_mut(&mut runtime.feature_status).bottleneck_classifier = snapshot;
        let status = project(
            Page::AdaptiveEngine,
            settings,
            &runtime,
            &[],
            Some(true),
            Layout::Detailed,
        )
        .unwrap();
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

#[test]
fn live_status_preserves_current_error_when_action_log_contains_it() {
    use crate::action_log::{ActionLog, ActionLogResult};

    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.io_priority.enabled = true;
    let mut log = ActionLog::new(4);
    log.record(
        ActionLogFeature::IoPriority,
        Some(42),
        "app.exe",
        ActionLogResult::Failed,
        "older apply failure",
    );
    log.record(
        ActionLogFeature::IoPriority,
        Some(42),
        "app.exe",
        ActionLogResult::Failed,
        "current restore failure",
    );
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        action_log_summaries: log.summaries().into(),
        worker_error: Some("global worker error".into()),
        ..Default::default()
    };
    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.io_priority.last_error = Some("current restore failure".to_owned());

    let status = project(
        Page::IoPriority,
        &settings,
        &runtime,
        &[],
        None,
        Layout::Inline,
    )
    .unwrap();
    assert_eq!(status.log_feature, Some(ActionLogFeature::IoPriority));
    assert!(status.sections.is_empty());
    let details = rendered_status(status);
    assert!(details.iter().any(|text| text == "current restore failure"));
    assert!(!details
        .iter()
        .any(|text| text.contains("older apply failure")));
    assert!(!details
        .iter()
        .any(|text| text.contains("global worker error")));
}

#[test]
fn unsaved_toggle_edits_do_not_change_status_settings() {
    let mut saved = Settings::default();
    saved.general.enabled = true;
    saved.process_priority.enabled = true;
    let mut editor = crate::application::SettingsEditor::with_settings(saved);
    editor.general.enabled = false;
    editor.process_priority.enabled = false;
    assert!(saved_runtime_settings(&editor, Some(true)).general.enabled);
    assert!(
        saved_runtime_settings(&editor, Some(true))
            .process_priority
            .enabled
    );
    editor.process_priority.enabled = true;
    assert!(
        saved_runtime_settings(&editor, Some(true))
            .process_priority
            .enabled
    );
}

#[test]
fn status_distinguishes_enabled_from_actual_work() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.process_priority.enabled = true;
    let mut runtime = RuntimeStatusSnapshot::default();
    let state = |settings: &Settings, runtime: &RuntimeStatusSnapshot| {
        let summary = feature_status_summary(Page::ProcessPriority, runtime).unwrap();
        run_state(Page::ProcessPriority, settings, runtime, &summary, None)
    };
    assert_eq!(state(&settings, &runtime), FeatureRunState::Unknown);
    runtime.generation = 1;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Unknown);
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .process_priority
        .enabled = true;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Waiting);
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .process_priority
        .adjusted_processes = 1;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Running);
    std::sync::Arc::get_mut(&mut runtime.feature_status)
        .unwrap()
        .process_priority
        .last_error = Some("apply failed".into());
    assert_eq!(state(&settings, &runtime), FeatureRunState::Error);
    settings.process_priority.enabled = false;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Inactive);
}

#[test]
fn cpu_control_status_preserves_pause_and_restore_errors() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.cpu_limiter.enabled = true;
    settings.cpu_sets_soft.enabled = true;
    settings.processor_affinity_hard.enabled = true;
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let activity = |runtime: &RuntimeStatusSnapshot| {
        [
            Page::CpuLimiter,
            Page::CpuSetsSoft,
            Page::ProcessorAffinityHard,
        ]
        .map(|page| {
            let summary = feature_status_summary(page, runtime).unwrap();
            (
                run_state(page, &settings, runtime, &summary, None),
                [summary.scanned, summary.adjusted, summary.skipped],
            )
        })
    };
    assert_eq!(
        activity(&runtime),
        [(FeatureRunState::Waiting, [Some(0); 3]); 3]
    );

    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.cpu_limiter.observation_paused = true;
    features.cpu_sets_soft.observation_paused = true;
    features.processor_affinity_hard.observation_paused = true;
    assert_eq!(
        activity(&runtime),
        [(FeatureRunState::Paused, [None; 3]); 3]
    );

    let limiter = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).cpu_limiter;
    limiter.limited_processes = 1;
    limiter.active_affinity.push((
        r"C:\Apps\test.exe".into(),
        crate::features::cpu_control::cpu_limiter::CpuLimiterAffinityStatus::Active(2),
    ));
    assert_eq!(
        activity(&runtime)[0],
        (FeatureRunState::Running, [Some(0), Some(1), Some(0)])
    );

    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.cpu_limiter.active_affinity.clear();
    features.cpu_limiter.limited_processes = 0;
    features.cpu_limiter.last_error = Some("restore failed".into());
    features.cpu_sets_soft.last_error = Some("restore failed".into());
    features.processor_affinity_hard.last_error = Some("restore failed".into());
    assert_eq!(activity(&runtime), [(FeatureRunState::Error, [None; 3]); 3]);

    settings.cpu_limiter.enabled = false;
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .cpu_limiter
        .waiting_for_power_source = true;
    let labels = |runtime: &RuntimeStatusSnapshot| {
        rendered_status(
            project(
                Page::CpuLimiter,
                &settings,
                runtime,
                &[],
                None,
                Layout::Inline,
            )
            .unwrap(),
        )
    };
    assert_eq!(labels(&runtime)[0], t!("common.error"));
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .cpu_limiter
        .last_error = None;
    let waiting = labels(&runtime);
    assert_eq!(waiting[0], t!("feature_status.paused"));
    assert_eq!(waiting[1], t!("cpu_limiter.waiting_for_power_source"));

    let limiter = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).cpu_limiter;
    limiter.waiting_for_power_source = false;
    limiter.release_pending = true;
    limiter.last_error = Some("release failed".into());
    let releasing = labels(&runtime);
    assert_eq!(releasing[0], t!("common.error"));
    assert!(releasing.iter().any(|text| text == "release failed"));

    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .cpu_limiter
        .last_error = None;
    let releasing = labels(&runtime);
    assert_eq!(releasing[0], t!("common.waiting"));
    assert_eq!(releasing[1], t!("cpu_limiter.restore_pending"));

    let limiter = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).cpu_limiter;
    limiter.release_pending = false;
    assert_eq!(labels(&runtime)[0], t!("common.inactive"));
}

#[test]
fn process_control_status_shows_source_wait_and_restore_failure() {
    let settings = Settings::default();
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.adaptive_engine_process.waiting_for_power_source = true;
    features.process_priority.waiting_for_power_source = true;
    features.thread_priority.waiting_for_power_source = true;
    features.dynamic_priority_boost.waiting_for_power_source = true;
    features.io_priority.waiting_for_power_source = true;
    features.gpu_priority.waiting_for_power_source = true;
    features.memory_priority.waiting_for_power_source = true;
    features.cpu_sets_soft.waiting_for_power_source = true;
    features.processor_affinity_hard.waiting_for_power_source = true;
    for page in [
        Page::AdaptiveEngine,
        Page::ProcessPriority,
        Page::ThreadPriority,
        Page::DynamicPriorityBoost,
        Page::IoPriority,
        Page::GpuPriority,
        Page::MemoryPriority,
        Page::CpuSetsSoft,
        Page::ProcessorAffinityHard,
    ] {
        let paused =
            rendered_status(project(page, &settings, &runtime, &[], None, Layout::Inline).unwrap());
        assert_eq!(paused[0], t!("feature_status.paused"));
        assert_eq!(paused[1], t!("dashboard.power_source_unavailable"));
    }

    let features = std::sync::Arc::make_mut(&mut runtime.feature_status);
    features.adaptive_engine_process.last_error = Some("Adaptive restore failed".into());
    features.process_priority.last_error = Some("priority restore failed".into());
    features.thread_priority.last_error = Some("thread restore failed".into());
    features.dynamic_priority_boost.last_error = Some("boost restore failed".into());
    features.io_priority.last_error = Some("I/O restore failed".into());
    features.gpu_priority.last_error = Some("GPU restore failed".into());
    features.memory_priority.last_error = Some("memory restore failed".into());
    features.cpu_sets_soft.last_error = Some("CPU Sets restore failed".into());
    features.processor_affinity_hard.last_error = Some("affinity restore failed".into());
    for (page, reason) in [
        (Page::AdaptiveEngine, "Adaptive restore failed"),
        (Page::ProcessPriority, "priority restore failed"),
        (Page::ThreadPriority, "thread restore failed"),
        (Page::DynamicPriorityBoost, "boost restore failed"),
        (Page::IoPriority, "I/O restore failed"),
        (Page::GpuPriority, "GPU restore failed"),
        (Page::MemoryPriority, "memory restore failed"),
        (Page::CpuSetsSoft, "CPU Sets restore failed"),
        (Page::ProcessorAffinityHard, "affinity restore failed"),
    ] {
        let error =
            rendered_status(project(page, &settings, &runtime, &[], None, Layout::Inline).unwrap());
        assert_eq!(error[0], t!("common.error"));
        assert!(error.iter().any(|text| text == reason));
    }
}

#[test]
fn efficiency_mode_status_keeps_power_source_pause_and_restore_errors_across_drafts() {
    let mut saved = Settings::default();
    saved.general.enabled = true;
    saved.efficiency_mode.enabled = false;
    saved.battery_profile_mut().efficiency_mode.enabled = true;
    let mut editor = crate::application::SettingsEditor::with_settings(saved);
    editor.select_power_source(PowerSourceProfile::OnBattery);
    editor.efficiency_mode.enabled = false;
    let page = Page::EfficiencyMode;
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let render = |runtime: &RuntimeStatusSnapshot, plugged_in| {
        let settings = saved_feature_settings(&editor, page, runtime, plugged_in);
        rendered_status(project(page, settings, runtime, &[], plugged_in, Layout::Inline).unwrap())
    };
    assert_eq!(render(&runtime, Some(true))[0], t!("common.inactive"));

    let efficiency = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).efficiency_mode;
    efficiency.enabled = true;
    efficiency.observation_paused = true;
    efficiency.waiting_for_power_source = true;
    let paused = render(&runtime, None);
    assert_eq!(paused[0], t!("feature_status.paused"));
    assert_eq!(paused[1], t!("dashboard.power_source_unavailable"));

    let efficiency = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).efficiency_mode;
    efficiency.last_error = Some("restore failed".into());
    let error = render(&runtime, None);
    assert_eq!(error[0], t!("common.error"));
    assert!(error.iter().any(|text| text == "restore failed"));

    let efficiency = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).efficiency_mode;
    efficiency.last_error = None;
    efficiency.waiting_for_power_source = false;
    efficiency.observation_paused = false;
    efficiency.throttled_processes = 1;
    let summary = feature_status_summary(page, &runtime).unwrap();
    let settings = saved_feature_settings(&editor, page, &runtime, Some(false));
    assert_eq!(
        run_state(page, settings, &runtime, &summary, None),
        FeatureRunState::Running
    );
}

#[test]
fn timer_resolution_status_shows_power_source_pause_and_release_failure() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.timer_resolution.enabled = false;
    let battery = &mut settings.battery_profile_mut().timer_resolution;
    battery.enabled = true;
    battery.rules.push(crate::config::TimerResolutionRule {
        enabled: true,
        selector: r"C:\Apps\timer.exe".into(),
        desired_100ns: 100_000,
    });
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let labels = |runtime: &RuntimeStatusSnapshot| {
        rendered_status(
            project(
                Page::TimerResolution,
                &settings,
                runtime,
                &[],
                None,
                Layout::Inline,
            )
            .unwrap(),
        )
    };
    assert_eq!(labels(&runtime)[0], t!("common.inactive"));

    let timer = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).timer_resolution;
    timer.enabled = true;
    timer.observation_paused = true;
    timer.waiting_for_power_source = true;
    let paused = labels(&runtime);
    assert_eq!(paused[0], t!("feature_status.paused"));
    assert_eq!(paused[1], t!("dashboard.power_source_unavailable"));

    let timer = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).timer_resolution;
    timer.requested_100ns = Some(100_000);
    timer.last_error = Some("release failed".into());
    let failed = labels(&runtime);
    assert_eq!(failed[0], t!("common.error"));
    assert!(failed.iter().any(|text| text == "release failed"));
    assert!(failed
        .iter()
        .any(|text| text == &crate::timer_resolution::format_resolution_ms(100_000)));
}

#[test]
fn instance_balancing_status_waits_for_accepted_runtime_work() {
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.instance_balancing.enabled = true;
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    assert_eq!(
        process_status_feature(Page::InstanceBalancing),
        Some(ActionLogFeature::InstanceBalancing)
    );
    let state = |settings: &Settings, runtime: &RuntimeStatusSnapshot| {
        let summary = feature_status_summary(Page::InstanceBalancing, runtime).unwrap();
        run_state(Page::InstanceBalancing, settings, runtime, &summary, None)
    };
    assert_eq!(state(&settings, &runtime), FeatureRunState::Unknown);
    let pending = feature_status_summary(Page::InstanceBalancing, &runtime).unwrap();
    assert_eq!(
        (pending.scanned, pending.adjusted, pending.skipped),
        (None, None, None)
    );
    let balancing = &mut std::sync::Arc::make_mut(&mut runtime.feature_status).instance_balancing;
    balancing.enabled = true;
    balancing.detail =
        Some(crate::runtime::automation::InstanceBalancingDetail::WaitingForStableCohort);
    assert_eq!(state(&settings, &runtime), FeatureRunState::Waiting);
    assert_eq!(
        feature_status_summary(Page::InstanceBalancing, &runtime)
            .unwrap()
            .scanned,
        None
    );
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .instance_balancing
        .process_activity_known = true;
    assert_eq!(
        feature_status_summary(Page::InstanceBalancing, &runtime)
            .unwrap()
            .adjusted,
        Some(0)
    );
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .instance_balancing
        .adjusted_processes = 2;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Running);
    std::sync::Arc::make_mut(&mut runtime.feature_status)
        .instance_balancing
        .last_error = Some("apply failed".into());
    assert_eq!(state(&settings, &runtime), FeatureRunState::Error);
    settings.instance_balancing.enabled = false;
    assert_eq!(state(&settings, &runtime), FeatureRunState::Inactive);
}

#[test]
fn ordinary_power_rule_status_explain_pause_reasons() {
    use crate::control::power_plan::PowerPlanStatus;

    let pages = [
        Page::ByActivity,
        Page::ByFocus,
        Page::ByRunningApp,
        Page::ByCpuLoad,
        Page::ByTime,
    ];
    let mut settings = Settings::default();
    settings.general.enabled = true;
    for page in pages {
        *super::super::navigation::feature_toggle(page).unwrap()(&mut settings) = true;
    }
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let assert_status = |page,
                         settings: &Settings,
                         runtime: &RuntimeStatusSnapshot,
                         label: &str,
                         detail: Option<&str>| {
        let text =
            rendered_status(project(page, settings, runtime, &[], None, Layout::Inline).unwrap());
        assert_eq!(text[0], t!(label), "{page:?}");
        if let Some(detail) = detail {
            assert!(text.iter().any(|line| line == detail), "{page:?}");
        } else {
            assert_eq!(text.len(), 3, "{page:?}");
        }
    };
    for (owner, decision, detail) in [
        (
            None,
            DecisionState::PausedWhilePluggedIn,
            "power_plan_control.paused_on_ac",
        ),
        (
            None,
            DecisionState::WaitingForObservation,
            "power_plan_control.waiting_for_observation",
        ),
        (
            Some(PowerPlanOwner::AdaptiveProcessorPower),
            DecisionState::PausedWhilePluggedIn,
            "power_plan_control.switch_managed_active",
        ),
    ] {
        *std::sync::Arc::make_mut(&mut runtime.power_plan_status) = PowerPlanStatus {
            owner,
            decision_state: Some(decision),
            current_guid: Some("active".into()),
            target_guid: owner.map(|_| "active".into()),
            ..Default::default()
        };
        for page in pages {
            assert_status(
                page,
                &settings,
                &runtime,
                "feature_status.paused",
                Some(&t!(detail)),
            );
        }
    }

    settings.by_time.enabled = false;
    assert_status(Page::ByTime, &settings, &runtime, "common.inactive", None);
    settings.by_time.enabled = true;
    std::sync::Arc::make_mut(&mut runtime.power_plan_status).active_plan_read_error =
        Some("Could not read the active plan.".into());
    assert_status(
        Page::ByTime,
        &settings,
        &runtime,
        "common.error",
        Some("Could not read the active plan."),
    );
}

#[test]
fn power_status_requires_ownership_and_confirmed_target() {
    use crate::{
        control::power_plan::{PowerPlanOwner, PowerPlanStatus},
        rules::DecisionState,
    };
    let mut settings = Settings::default();
    settings.general.enabled = true;
    settings.by_time.enabled = true;
    let mut runtime = RuntimeStatusSnapshot {
        generation: 1,
        ..Default::default()
    };
    let summary = FeatureStatusSummary {
        scanned: None,
        adjusted: None,
        protected_or_denied: None,
        skipped: None,
        last_error: None,
    };
    let state = |runtime: &RuntimeStatusSnapshot| {
        run_state(Page::ByTime, &settings, runtime, &summary, None)
    };
    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    *plan = PowerPlanStatus {
        owner: Some(PowerPlanOwner::OrdinaryAutomation),
        decision_state: Some(DecisionState::ByTime),
        current_guid: Some("old".into()),
        target_guid: Some("new".into()),
        ..Default::default()
    };
    assert_eq!(state(&runtime), FeatureRunState::Waiting);
    std::sync::Arc::make_mut(&mut runtime.power_plan_status).apply_failed = true;
    assert_eq!(state(&runtime), FeatureRunState::Error);
    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    plan.apply_failed = false;
    plan.current_guid = Some("NEW".into());
    assert_eq!(state(&runtime), FeatureRunState::Running);
    std::sync::Arc::make_mut(&mut runtime.power_plan_status).restoring_previous = true;
    assert_eq!(state(&runtime), FeatureRunState::Waiting);
    std::sync::Arc::make_mut(&mut runtime.power_plan_status).apply_failed = true;
    assert_eq!(state(&runtime), FeatureRunState::Error);
    let plan = std::sync::Arc::make_mut(&mut runtime.power_plan_status);
    plan.apply_failed = false;
    plan.restoring_previous = false;
    plan.owner = Some(PowerPlanOwner::AdaptiveProcessorPower);
    assert_eq!(state(&runtime), FeatureRunState::Paused);
}

#[test]
fn unavailable_metrics_are_not_reported_as_zero() {
    assert_eq!(count(None), "\u{2014}");
    assert_eq!(count(Some(0)), "0");
    let runtime = RuntimeStatusSnapshot::default();
    let summary = feature_status_summary(Page::MemoryPriority, &runtime).unwrap();
    assert_eq!(summary.scanned, None);
    assert_eq!(summary.adjusted, None);
    assert_eq!(summary.protected_or_denied, None);
    assert_eq!(summary.skipped, None);
}
