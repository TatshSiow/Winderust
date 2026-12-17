use super::*;
use crate::config::TestIdentity;

#[test]
fn failure_suppression_threshold_defaults_to_three_and_clamps_on_read() {
    let mut settings: AdvancedSettings = toml::from_str("").unwrap();
    assert_eq!(settings.execution_failure_suppression_threshold, 3);
    let defaults = AdvancedSettings::default();
    assert_eq!(defaults.execution_failure_suppression_threshold, 3);

    for (stored, effective) in [(0, 1), (1, 1), (5, 5), (100, 100), (101, 100), (255, 100)] {
        settings.execution_failure_suppression_threshold = stored;
        let actual = settings.execution_failure_suppression_threshold();
        assert_eq!(actual, effective, "stored threshold {stored}");
    }
}

#[test]
fn priority_child_protection_defaults_on_and_is_independent_by_feature_and_power_source() {
    let default: PriorityChildProtectionSettings = toml::from_str("").unwrap();
    assert!(default.focused_app_children && default.visible_window_app_children);

    let mut settings = Settings::default();
    for protection in [
        settings.process_priority.child_protection,
        settings.thread_priority.child_protection,
        settings.dynamic_priority_boost.child_protection,
        settings.io_priority.child_protection,
        settings.gpu_priority.child_protection,
        settings.memory_priority.child_protection,
        settings.efficiency_mode.child_protection,
    ] {
        assert_eq!(protection, default);
    }
    let defaults = toml::to_string(&settings).unwrap();
    assert!(!defaults.contains(".child_protection]"));

    settings
        .battery_profile_mut()
        .io_priority
        .child_protection
        .visible_window_app_children = false;
    settings
        .process_priority
        .child_protection
        .focused_app_children = false;
    settings.sync_shared_settings_to_battery();

    let battery = settings.battery_profile();
    assert_eq!(battery.process_priority.child_protection, default);
    assert!(
        !battery
            .io_priority
            .child_protection
            .visible_window_app_children
    );
    assert_eq!(settings.io_priority.child_protection, default);
    assert!(
        !settings
            .process_priority
            .child_protection
            .focused_app_children
    );
    let encoded = toml::to_string(&settings).unwrap();
    assert_eq!(toml::from_str::<Settings>(&encoded).unwrap(), settings);
}

#[test]
fn sleep_prevention_is_opt_in_and_round_trips_shared_policy() {
    let mut settings = Settings::default();
    assert!(!settings.sleep_prevention.enabled);
    assert!(settings.sleep_prevention.rules.is_empty());
    assert!(!settings.battery_profile_mut().sleep_prevention.enabled);
    settings.sleep_prevention.enabled = true;
    settings.sleep_prevention.rules.push(SleepPreventionRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".into(),
        keep_display_on: true,
    });
    settings.sync_shared_settings_to_battery();
    assert_eq!(
        settings.battery_profile().sleep_prevention,
        settings.sleep_prevention
    );
    let selector = &settings.sleep_prevention.rules[0].selector;
    assert!(selector.matches_path(Path::new(r"c:/apps/WORKER.exe"), &TestIdentity));
    assert!(!selector.matches_path(Path::new(r"C:\Other\worker.exe"), &TestIdentity));
    let raw = toml::to_string(&settings).unwrap();
    assert_eq!(toml::from_str::<Settings>(&raw).unwrap(), settings);
    let rule: SleepPreventionRule =
        toml::from_str("executable_path = 'C:\\Apps\\worker.exe'").unwrap();
    assert!(rule.enabled);
    assert!(!rule.keep_display_on);
}

#[test]
fn sleep_prevention_validates_paths_in_the_shared_policy() {
    for battery in [false, true] {
        for path in ["", "worker.exe", r"C:\Apps\worker.exe\0"] {
            let path = path.replace("\\0", "\0");
            let mut settings = Settings::default();
            let profile = if battery {
                settings.battery_profile_mut()
            } else {
                &mut settings
            };
            profile.sleep_prevention.rules.push(SleepPreventionRule {
                enabled: false,
                selector: path.into(),
                keep_display_on: false,
            });
            let result = settings.validate(&TestIdentity);
            if battery {
                assert!(result.is_ok());
            } else {
                assert!(result.unwrap_err().contains("Sleep Prevention"));
            }
        }
    }
}

#[test]
fn keep_running_and_resource_thresholds_validate_shared_settings() {
    use crate::config::KeepRunningRule;

    let mut settings = Settings::default();
    let battery = settings.battery_profile_mut();
    battery.resource_thresholds.sustained_seconds = 0;
    battery
        .keep_running
        .rules
        .push(KeepRunningRule::new("relative.exe".into()));

    assert!(settings.validate(&TestIdentity).is_ok());

    let battery = settings.on_battery.take().unwrap();
    settings.resource_thresholds = battery.resource_thresholds;
    settings.keep_running = battery.keep_running;
    assert!(settings.validate_resource_thresholds().is_err());
    assert!(settings.validate_keep_running(&TestIdentity).is_err());
}

#[test]
fn power_plan_control_keeps_input_detection_defaults_and_has_no_selected_plan() {
    let settings = Settings::default();
    let from_existing_toml: ByActivitySettings = toml::from_str(
        "enabled = false\nidle_timeout_seconds = 300\nswitch_to_performance_on_resume = true",
    )
    .unwrap();
    assert_eq!(from_existing_toml, settings.by_activity);
    let input = from_existing_toml.input_detection;
    assert!(input.keyboard && input.mouse && input.controller);
    assert_eq!(
        from_existing_toml.power_plans,
        PowerPlanSettings {
            power_save_guid: None,
            performance_guid: None,
        }
    );
    assert!(!settings.by_focus.enabled && settings.by_focus.rules.is_empty());
    assert!(!settings.by_running_app.enabled && settings.by_running_app.rules.is_empty());
    assert!(!settings.by_time.enabled);
    assert_eq!(settings.by_time.rules.len(), 1);
    let night = &settings.by_time.rules[0];
    assert!(night.enabled);
    assert_eq!(night.name, "Night Idle Plan");
    assert_eq!(night.days, WeekdaySetting::all());
    assert_eq!(night.start_time.to_string(), "22:00");
    assert_eq!(night.end_time.to_string(), "08:00");
    assert_eq!(night.configured_plan(), None);
    assert!(!settings.by_cpu_load.enabled);
    assert_eq!(
        settings
            .by_cpu_load
            .rules
            .iter()
            .map(|rule| (
                rule.name.as_str(),
                rule.threshold_percent.get(),
                rule.duration_seconds
            ))
            .collect::<Vec<_>>(),
        [("Low CPU Idle", 15, 60), ("High CPU Active", 50, 10)],
    );
    assert!(settings
        .by_cpu_load
        .rules
        .iter()
        .all(|rule| rule.enabled && rule.power_plan_guid.is_none() && !rule.else_enabled));
}

#[test]
fn cpu_load_percent_preserves_numeric_toml_and_rejects_out_of_range_values() {
    #[derive(Debug, Serialize, Deserialize)]
    struct Threshold {
        percent: CpuLoadPercent,
    }
    for value in [0, 100] {
        let raw = format!("percent = {value}\n");
        let parsed: Threshold = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.percent.get(), value);
        assert_eq!(toml::to_string(&parsed).unwrap(), raw);
    }
    for value in [-1, 101, 255, 256] {
        assert!(toml::from_str::<Threshold>(&format!("percent = {value}")).is_err());
    }
    assert!(CpuLoadPercent::new(101).is_err());
}

fn cpu_load_percent(value: u8) -> CpuLoadPercent {
    CpuLoadPercent::new(value).unwrap()
}

#[test]
fn cpu_load_ranges_match_inclusive_bounds_without_reordering() {
    let mut rule = ByCpuLoadRule {
        comparison: CpuUsageComparison::Between,
        threshold_percent: cpu_load_percent(20),
        upper_threshold_percent: Some(cpu_load_percent(80)),
        ..ByCpuLoadRule::default()
    };
    assert!(rule.validate().is_ok());
    for usage in [20.0, 50.0, 80.0] {
        assert!(rule.matches_usage(usage));
    }
    for usage in [0.0, 19.9, 80.1, 100.0] {
        assert!(!rule.matches_usage(usage));
    }
    rule.threshold_percent = cpu_load_percent(80);
    assert!(rule.validate().is_ok());
    assert!(rule.matches_usage(80.0));
    rule.upper_threshold_percent = Some(cpu_load_percent(20));
    assert!(rule.validate().is_err());
    assert!(!rule.matches_usage(50.0));
}

#[test]
fn automatic_cpu_load_stability_widens_only_available_release_ranges() {
    let mut rule = ByCpuLoadRule::default();
    let raw = toml::to_string(&rule).unwrap();
    assert!(!raw.contains("stability"));
    assert_eq!(toml::from_str::<ByCpuLoadRule>(&raw).unwrap(), rule);

    for (comparison, entry, upper, release, release_upper) in [
        (CpuUsageComparison::AtOrAbove, 75, None, 70, None),
        (CpuUsageComparison::AtOrAbove, 3, None, 1, None),
        (CpuUsageComparison::AtOrAbove, 0, None, 0, None),
        (CpuUsageComparison::AtOrBelow, 25, None, 30, None),
        (CpuUsageComparison::AtOrBelow, 97, None, 99, None),
        (CpuUsageComparison::AtOrBelow, 100, None, 100, None),
        (CpuUsageComparison::Between, 40, Some(60), 35, Some(65)),
        (CpuUsageComparison::Between, 2, Some(98), 1, Some(99)),
        (CpuUsageComparison::Between, 0, None, 0, Some(100)),
    ] {
        rule.comparison = comparison;
        rule.threshold_percent = cpu_load_percent(entry);
        rule.upper_threshold_percent = upper.map(cpu_load_percent);
        let expected = Some(ByCpuLoadStability {
            exit_threshold_percent: cpu_load_percent(release),
            exit_upper_threshold_percent: release_upper.map(cpu_load_percent),
            minimum_hold_seconds: 0,
        });
        assert_eq!(rule.automatic_stability(), expected);
        assert_eq!(rule.effective_stability(), expected);
    }
    rule.comparison = CpuUsageComparison::Else;
    assert_eq!(rule.automatic_stability(), None);
    assert_eq!(rule.effective_stability(), None);
}

#[test]
fn custom_cpu_load_release_bounds_must_enclose_entry_bounds() {
    let mut rule = ByCpuLoadRule::default();
    for (comparison, entry, upper, exit, exit_upper, valid) in [
        (CpuUsageComparison::AtOrAbove, 75, None, 65, None, true),
        (CpuUsageComparison::AtOrAbove, 75, None, 76, None, false),
        (CpuUsageComparison::AtOrBelow, 25, None, 35, None, true),
        (CpuUsageComparison::AtOrBelow, 25, None, 24, None, false),
        (CpuUsageComparison::AtOrBelow, 25, None, 35, Some(80), false),
        (
            CpuUsageComparison::Between,
            40,
            Some(60),
            30,
            Some(70),
            true,
        ),
        (
            CpuUsageComparison::Between,
            40,
            Some(60),
            41,
            Some(70),
            false,
        ),
        (
            CpuUsageComparison::Between,
            40,
            Some(60),
            30,
            Some(59),
            false,
        ),
        (CpuUsageComparison::Between, 40, Some(60), 30, None, false),
        (CpuUsageComparison::Between, 40, None, 30, Some(100), true),
        (CpuUsageComparison::Between, 40, None, 30, Some(99), false),
        (CpuUsageComparison::Else, 40, None, 30, None, false),
    ] {
        rule.comparison = comparison;
        rule.threshold_percent = cpu_load_percent(entry);
        rule.upper_threshold_percent = upper.map(cpu_load_percent);
        rule.stability = Some(ByCpuLoadStability {
            exit_threshold_percent: cpu_load_percent(exit),
            exit_upper_threshold_percent: exit_upper.map(cpu_load_percent),
            minimum_hold_seconds: 0,
        });
        assert_eq!(rule.validate().is_ok(), valid, "{rule:?}");
        let parsed = toml::from_str::<ByCpuLoadRule>(&toml::to_string(&rule).unwrap());
        if valid {
            let parsed = parsed.unwrap();
            assert_eq!(parsed, rule);
            assert_eq!(parsed.effective_stability(), rule.stability);
        } else {
            assert!(parsed.is_err());
        }
    }
    rule.comparison = CpuUsageComparison::AtOrAbove;
    for seconds in [i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
        rule.stability.as_mut().unwrap().minimum_hold_seconds = seconds;
        assert_eq!(rule.validate().is_ok(), seconds <= i64::MAX as u64);
    }
}

#[test]
fn visible_window_default_remains_independent_from_background() {
    let mut rule = ProcessExclusionRule {
        process_background_priority: Some(ProcessPrioritySetting::BelowNormal),
        thread_background_priority: Some(ProcessThreadPrioritySetting::Lowest),
        dynamic_priority_boost_background: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        io_background_priority: Some(ProcessIoPrioritySetting::VeryLow),
        gpu_background_priority: Some(ProcessGpuPrioritySetting::Idle),
        memory_background_priority: Some(ProcessMemoryPrioritySetting::VeryLow),
        ..Default::default()
    };

    rule.set_process_priority_override(false, true, ProcessPrioritySetting::Default);
    rule.set_thread_priority_override(false, true, ProcessThreadPrioritySetting::Default);
    rule.set_dynamic_priority_boost_override(
        false,
        true,
        ProcessDynamicPriorityBoostSetting::Default,
    );
    rule.set_io_priority_override(false, true, ProcessIoPrioritySetting::Default);
    rule.set_gpu_priority_override(false, true, ProcessGpuPrioritySetting::Default);
    rule.set_memory_priority_override(false, true, ProcessMemoryPrioritySetting::Default);

    assert_eq!(
        rule.process_priority_override(false, true),
        ProcessPrioritySetting::Default
    );
    assert_eq!(
        rule.thread_priority_override(false, true),
        ProcessThreadPrioritySetting::Default
    );
    assert_eq!(
        rule.dynamic_priority_boost_override(false, true),
        ProcessDynamicPriorityBoostSetting::Default
    );
    assert_eq!(
        rule.io_priority_override(false, true),
        ProcessIoPrioritySetting::Default
    );
    assert_eq!(
        rule.gpu_priority_override(false, true),
        ProcessGpuPrioritySetting::Default
    );
    assert_eq!(
        rule.memory_priority_override(false, true),
        ProcessMemoryPrioritySetting::Default
    );
}

#[test]
fn visible_window_priority_override_is_not_an_exclusion() {
    let path = r"C:\Apps\editor.exe";
    let rule = ProcessExclusionRule {
        selector: path.to_owned().into(),
        io_visible_window_priority: Some(ProcessIoPrioritySetting::Low),
        gpu_visible_window_priority: Some(ProcessGpuPrioritySetting::BelowNormal),
        memory_visible_window_priority: Some(ProcessMemoryPrioritySetting::Low),
        ..Default::default()
    };
    let mut settings = Settings::default();
    settings.io_priority.exclusions.push(rule.clone());
    settings.gpu_priority.exclusions.push(rule.clone());
    settings.memory_priority.exclusions.push(rule);

    assert_eq!(
        settings
            .io_priority
            .override_for(path, false, true, &TestIdentity),
        PriorityOverride::Value(ProcessIoPrioritySetting::Low)
    );
    assert_eq!(
        settings
            .io_priority
            .override_for(path, true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        settings
            .gpu_priority
            .override_for(path, false, true, &TestIdentity),
        PriorityOverride::Value(ProcessGpuPrioritySetting::BelowNormal)
    );
    assert_eq!(
        settings
            .gpu_priority
            .override_for(path, true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        settings
            .memory_priority
            .override_for(path, false, true, &TestIdentity),
        PriorityOverride::Value(ProcessMemoryPrioritySetting::Low)
    );
    assert_eq!(
        settings
            .memory_priority
            .override_for(path, true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
}

#[test]
fn first_run_rule_modules_are_disabled() {
    let settings = Settings::default();
    assert!(!settings.general.restore_previous_power_plan);

    assert!(![
        settings.adaptive_engine.enabled,
        settings.by_activity.enabled,
        settings.by_focus.enabled,
        settings.by_time.enabled,
        settings.by_cpu_load.enabled,
        settings.efficiency_mode.enabled,
        settings.app_suspension.enabled,
        settings.cpu_sets_soft.enabled,
        settings.processor_affinity_hard.enabled,
        settings.cpu_limiter.enabled,
        settings.by_running_app.enabled,
        settings.process_priority.enabled,
        settings.thread_priority.enabled,
        settings.dynamic_priority_boost.enabled,
        settings.io_priority.enabled,
        settings.gpu_priority.enabled,
        settings.memory_priority.enabled,
        settings.memory_trim.enabled,
        settings.resource_thresholds.enabled,
        settings.timer_resolution.enabled,
    ]
    .into_iter()
    .any(|enabled| enabled));
}

#[test]
fn cross_session_process_control_is_enabled_by_default() {
    assert!(
        Settings::default()
            .general
            .allow_cross_session_process_control
    );
}

#[test]
fn omitted_notification_switches_leave_existing_notifications_enabled() {
    let general: GeneralSettings =
        toml::from_str("enabled = true\nstartup_with_windows = false\ncheck_interval_ms = 1000")
            .unwrap();

    assert!(general.windows_notifications);
    assert!(general.keep_running_notifications);
}

#[test]
fn appearance_indicators_are_enabled_by_default() {
    let general = Settings::default().general;

    assert!(general.show_enabled_feature_counts);
    assert!(general.show_feature_status_on_cards);
}

#[test]
fn network_threshold_units_convert_to_canonical_bytes() {
    use NetworkThresholdUnit::{Bytes, Gigabytes, Kilobytes, Megabytes};
    let max = i64::MAX as u64;
    for unit in NetworkThresholdUnit::ALL {
        for bytes in [0, 1, 123, 2007, 1_250_000_000, (1 << 53) + 1, max] {
            assert_eq!(
                unit.parse_threshold(&unit.format_threshold(bytes)),
                Some(bytes)
            );
        }
        for invalid in ["NaN", "inf", "-1", "", ".", "1e-", "1e1000"] {
            assert_eq!(unit.parse_threshold(invalid), None);
        }
    }
    assert_eq!(Bytes.parse_threshold("1.1"), Some(2));
    assert_eq!(Kilobytes.parse_threshold("2.007"), Some(2007));
    assert_eq!(Megabytes.parse_threshold("0.000123"), Some(123));
    assert_eq!(Gigabytes.parse_threshold("1.25e-2"), Some(12_500_000));
    assert_eq!(Gigabytes.parse_threshold("9223372036.854775807"), Some(max));
    assert_eq!(Gigabytes.parse_threshold("9223372036.8547758071"), None);
}

#[test]
fn restraint_scoped_background_processor_limit_requires_restraint() {
    let mut settings = AdaptiveEngineProcessSettings {
        limit_background_processors_enabled: true,
        ..Default::default()
    };
    assert!(settings.background_processor_limit_enabled());
    assert!(settings.has_enabled_policies());

    settings.limit_background_processors_during_restraint = true;
    assert!(!settings.background_processor_limit_enabled());
    assert!(!settings.has_enabled_policies());

    settings.cpu_pressure_restraint_enabled = true;
    assert!(settings.background_processor_limit_enabled());
    assert!(settings.has_enabled_policies());

    settings.limit_background_processors_enabled = false;
    assert!(!settings.background_processor_limit_enabled());
    assert!(settings.has_enabled_policies());
}

#[test]
fn placement_only_restraint_uses_the_limiter_without_changing_its_saved_scope() {
    let mut settings = AdaptiveEngineProcessSettings {
        restraint_priority: AdaptiveRestraintPriority::ProcessorPlacementOnly,
        limit_background_processors_enabled: true,
        ..Default::default()
    };
    assert!(!settings.has_enabled_policies());
    assert!(!settings.background_processor_limit_enabled());

    settings.cpu_pressure_restraint_enabled = true;
    assert!(settings.placement_only_restraint_enabled());
    assert!(settings.background_processor_limit_enabled());
    assert!(settings.background_processor_limit_scoped());

    let file = toml::to_string(&settings).unwrap();
    assert!(file.contains("restraint_priority = \"processor_placement_only\""));
    assert_eq!(
        toml::from_str::<AdaptiveEngineProcessSettings>(&file).unwrap(),
        settings
    );

    settings.restraint_priority = AdaptiveRestraintPriority::BelowNormal;
    assert!(!settings.placement_only_restraint_enabled());
    assert!(settings.background_processor_limit_enabled());
    assert!(!settings.background_processor_limit_scoped());
}

#[test]
fn adaptive_custom_rules_match_the_configured_selector_kind() {
    let settings = AdaptiveEngineProcessSettings {
        custom_rules: vec![
            AdaptiveEngineExclusionRule::exact_path(r"C:\Games\game.exe"),
            AdaptiveEngineExclusionRule {
                enabled: false,
                ..AdaptiveEngineExclusionRule::exact_path(r"C:\Apps\disabled.exe")
            },
            AdaptiveEngineExclusionRule::exact_name("Éditeur.exe"),
            AdaptiveEngineExclusionRule {
                enabled: false,
                ..AdaptiveEngineExclusionRule::exact_name("disabled.exe")
            },
        ],
        ..Default::default()
    };

    let uncertain = crate::config::executable_identity::ComparisonFixture {
        name: None,
        path: None,
    };
    assert!(settings.excludes_executable_path("c:/games/GAME.exe", &uncertain));
    assert!(settings.excludes_executable_name("éditeur.EXE", &uncertain));
    assert!(settings.excludes_executable_path("c:/games/GAME.exe", &TestIdentity));
    assert!(!settings.excludes_executable_path(r"C:\Other\game.exe", &TestIdentity));
    assert!(!settings.excludes_executable_path(r"C:\Games\game*.exe", &TestIdentity));
    assert!(!settings.excludes_executable_path(r"C:\Apps\disabled.exe", &TestIdentity));
    assert!(!settings.excludes_executable_name("game.exe", &TestIdentity));
    assert!(settings.excludes_executable_name("éditeur.EXE", &TestIdentity));
    assert!(!settings.excludes_executable_name("my-éditeur.exe", &TestIdentity));
    assert!(!settings.excludes_executable_name("disabled.exe", &TestIdentity));
    assert!(!settings.excludes_executable_path(r"C:\Apps\éditeur.exe", &TestIdentity));
}

#[test]
fn high_process_priorities_downgrade_when_advanced_is_hidden() {
    assert_eq!(
        ProcessPrioritySetting::Realtime.safe_when_advanced_disabled(),
        ProcessPrioritySetting::AboveNormal
    );
    assert_eq!(
        ProcessPrioritySetting::High.safe_when_advanced_disabled(),
        ProcessPrioritySetting::AboveNormal
    );
    assert_eq!(
        ProcessPrioritySetting::BelowNormal.safe_when_advanced_disabled(),
        ProcessPrioritySetting::BelowNormal
    );
}

#[test]
fn time_critical_thread_priority_downgrades_when_advanced_is_hidden() {
    assert_eq!(
        ProcessThreadPrioritySetting::TimeCritical.safe_when_advanced_disabled(),
        ProcessThreadPrioritySetting::Highest
    );
    assert_eq!(
        ProcessThreadPrioritySetting::BelowNormal.safe_when_advanced_disabled(),
        ProcessThreadPrioritySetting::BelowNormal
    );
}

#[test]
fn high_io_priority_downgrades_when_advanced_is_hidden() {
    assert_eq!(
        ProcessIoPrioritySetting::Critical.safe_when_advanced_disabled(),
        ProcessIoPrioritySetting::Normal
    );
    assert_eq!(
        ProcessIoPrioritySetting::High.safe_when_advanced_disabled(),
        ProcessIoPrioritySetting::Normal
    );
    assert_eq!(
        ProcessIoPrioritySetting::Low.safe_when_advanced_disabled(),
        ProcessIoPrioritySetting::Low
    );
}

#[test]
fn high_gpu_priority_downgrades_when_advanced_is_hidden() {
    assert_eq!(
        ProcessGpuPrioritySetting::Realtime.safe_when_advanced_disabled(),
        ProcessGpuPrioritySetting::AboveNormal
    );
    assert_eq!(
        ProcessGpuPrioritySetting::High.safe_when_advanced_disabled(),
        ProcessGpuPrioritySetting::AboveNormal
    );
    assert_eq!(
        ProcessGpuPrioritySetting::BelowNormal.safe_when_advanced_disabled(),
        ProcessGpuPrioritySetting::BelowNormal
    );
}

#[test]
fn timer_resolution_prefers_an_exact_foreground_path_over_a_wildcard() {
    let settings = TimerResolutionSettings {
        enabled: true,
        desired_100ns: 10_000,
        rules: vec![
            TimerResolutionRule {
                enabled: true,
                selector: ExecutableSelector::from_name("game*.exe").unwrap(),
                desired_100ns: 30_000,
            },
            TimerResolutionRule {
                enabled: true,
                selector: r"C:\Games\game.exe".into(),
                desired_100ns: 20_000,
            },
            TimerResolutionRule {
                enabled: false,
                selector: "C:\\Apps\\disabled.exe".to_owned().into(),
                desired_100ns: 10_000,
            },
        ],
    };

    assert_eq!(
        settings.desired_resolution_for_foreground(
            r"C:\Games\game.exe",
            &ProcessGuardSettings::default(),
            &crate::config::executable_identity::ComparisonFixture {
                name: Some(true),
                path: None
            }
        ),
        Err(UnresolvedRule)
    );
    assert_eq!(
        settings.desired_resolution_for_foreground(
            "c:/games/GAME.exe",
            &ProcessGuardSettings::default(),
            &TestIdentity
        ),
        Ok(Some(("C:\\Games\\game.exe", 20_000)))
    );
    assert_eq!(
        settings.desired_resolution_for_foreground(
            "C:\\Other\\game.exe",
            &ProcessGuardSettings::default(),
            &TestIdentity
        ),
        Ok(Some(("game*.exe", 30_000)))
    );
    assert_eq!(
        settings.desired_resolution_for_foreground(
            "C:\\Apps\\disabled.exe",
            &ProcessGuardSettings::default(),
            &TestIdentity
        ),
        Ok(None)
    );
}

#[test]
fn timer_resolution_requires_guard_off_and_a_verified_foreground_path() {
    let settings = TimerResolutionSettings {
        rules: vec![TimerResolutionRule {
            enabled: true,
            selector: ExecutableSelector::from_name("search*.exe").unwrap(),
            desired_100ns: 20_000,
        }],
        ..Default::default()
    };
    let path = r"C:\Apps\SearchHost.exe";
    let mut guard = ProcessGuardSettings::default();
    assert_eq!(
        settings.desired_resolution_for_foreground(path, &guard, &TestIdentity),
        Ok(None)
    );
    guard.set_enabled("searchhost.exe", false);
    assert_eq!(
        settings.desired_resolution_for_foreground(path, &guard, &TestIdentity),
        Ok(Some(("search*.exe", 20_000)))
    );
    assert_eq!(
        settings.desired_resolution_for_foreground("SearchHost.exe", &guard, &TestIdentity),
        Ok(None)
    );
    guard.set_enabled("searchhost.exe", true);
    assert_eq!(
        settings.desired_resolution_for_foreground(path, &guard, &TestIdentity),
        Ok(None)
    );
}

#[test]
fn disabled_exact_suspension_rule_excludes_one_installation_from_a_wildcard() {
    let excluded = r"C:\Apps\chat.exe";
    let matched = r"D:\Apps\chat.exe";
    let mut settings = AppSuspensionSettings {
        enabled: true,
        background_delay_seconds: 60,
        suspend_visible_window_apps: false,
        suspend_background_apps: true,
        network_wake_enabled: true,
        audio_wake_enabled: true,
        suspendable_apps: vec![AppSuspensionRule {
            enabled: false,
            selector: excluded.into(),
            window_policy: None,
            network_wake_enabled: true,
            audio_wake_enabled: true,
            network_download_threshold_bytes: 1,
            network_download_threshold_unit: NetworkThresholdUnit::Bytes,
            network_upload_threshold_bytes: 0,
            network_upload_threshold_unit: NetworkThresholdUnit::Bytes,
        }],
        ..AppSuspensionSettings::default()
    };

    let custom = AppSuspensionWindowPolicy {
        suspend_visible_window_apps: true,
        suspend_background_apps: false,
    };
    let pattern = AppSuspensionRule {
        enabled: true,
        selector: ExecutableSelector::from_name("chat*.exe").unwrap(),
        window_policy: Some(custom),
        ..settings.suspendable_apps[0].clone()
    };
    settings.suspendable_apps.insert(0, pattern);
    let uncertain = crate::config::executable_identity::ComparisonFixture {
        name: Some(true),
        path: None,
    };
    assert!(settings
        .matching_suspendable_app(matched, &uncertain)
        .is_err());
    assert!(settings.window_policy_for(matched, &uncertain).is_err());
    assert!(!settings.suspendable_app_enabled_for(matched, &uncertain));
    assert!(!settings.suspendable_app_enabled_for(excluded, &TestIdentity));
    assert_eq!(
        settings.window_policy_for(excluded, &TestIdentity).unwrap(),
        settings.window_policy()
    );
    assert!(settings
        .matching_suspendable_app(excluded, &TestIdentity)
        .unwrap()
        .is_none());
    assert!(settings.suspendable_app_enabled_for(matched, &TestIdentity));
    assert_eq!(
        settings.window_policy_for(matched, &TestIdentity).unwrap(),
        custom
    );
    let matched_rule = settings
        .matching_suspendable_app(matched, &TestIdentity)
        .unwrap()
        .unwrap();
    assert!(matched_rule.network_wake_enabled);
    assert!(matched_rule.audio_wake_enabled);
    assert_eq!(
        (
            matched_rule.network_download_threshold_bytes,
            matched_rule.network_upload_threshold_bytes,
        ),
        (1, 0)
    );

    settings.suspendable_apps[1].enabled = true;
    assert!(settings
        .matching_suspendable_app(matched, &uncertain)
        .is_err());
    assert!(settings.suspendable_app_enabled_for(excluded, &TestIdentity));
    assert_eq!(
        settings.window_policy_for(excluded, &TestIdentity).unwrap(),
        settings.window_policy()
    );
}

#[test]
fn app_suspension_defaults_to_background_only() {
    let settings: AppSuspensionSettings =
        toml::from_str("enabled = false\nbackground_delay_seconds = 300").unwrap();
    assert_eq!(settings, AppSuspensionSettings::default());
    assert!(!settings.suspend_visible_window_apps);
    assert!(settings.suspend_background_apps);
    let rule: AppSuspensionRule = toml::from_str("executable_name = 'chat.exe'").unwrap();
    assert_eq!(rule.window_policy, None);
}

#[test]
fn process_custom_rules_use_first_enabled_exact_path_override_for_every_priority_property() {
    let disabled = ProcessExclusionRule {
        enabled: false,
        selector: r"C:\Apps\worker.exe".to_owned().into(),
        process_foreground_priority: Some(ProcessPrioritySetting::Idle),
        thread_foreground_priority: Some(ProcessThreadPrioritySetting::Idle),
        dynamic_priority_boost_foreground: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        io_foreground_priority: Some(ProcessIoPrioritySetting::VeryLow),
        gpu_foreground_priority: Some(ProcessGpuPrioritySetting::Idle),
        memory_foreground_priority: Some(ProcessMemoryPrioritySetting::VeryLow),
        ..Default::default()
    };
    let expected = ProcessExclusionRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".to_owned().into(),
        process_foreground_priority: Some(ProcessPrioritySetting::AboveNormal),
        process_visible_window_priority: Some(ProcessPrioritySetting::Normal),
        process_background_priority: Some(ProcessPrioritySetting::BelowNormal),
        thread_foreground_priority: Some(ProcessThreadPrioritySetting::Highest),
        thread_background_priority: Some(ProcessThreadPrioritySetting::Lowest),
        dynamic_priority_boost_foreground: Some(ProcessDynamicPriorityBoostSetting::Enabled),
        dynamic_priority_boost_background: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        io_foreground_priority: Some(ProcessIoPrioritySetting::Normal),
        io_background_priority: Some(ProcessIoPrioritySetting::VeryLow),
        gpu_foreground_priority: Some(ProcessGpuPrioritySetting::AboveNormal),
        gpu_background_priority: Some(ProcessGpuPrioritySetting::Idle),
        memory_foreground_priority: Some(ProcessMemoryPrioritySetting::Normal),
        memory_background_priority: Some(ProcessMemoryPrioritySetting::VeryLow),
        ..Default::default()
    };
    let later_duplicate = ProcessExclusionRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".to_owned().into(),
        process_foreground_priority: Some(ProcessPrioritySetting::High),
        thread_foreground_priority: Some(ProcessThreadPrioritySetting::TimeCritical),
        dynamic_priority_boost_foreground: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        io_foreground_priority: Some(ProcessIoPrioritySetting::Low),
        gpu_foreground_priority: Some(ProcessGpuPrioritySetting::Normal),
        memory_foreground_priority: Some(ProcessMemoryPrioritySetting::Medium),
        ..Default::default()
    };
    let exclusion = ProcessExclusionRule {
        enabled: true,
        selector: r"C:\Apps\excluded.exe".to_owned().into(),
        ..Default::default()
    };
    let rules = vec![disabled, expected, later_duplicate, exclusion];

    let process = ProcessPrioritySettings {
        exclusions: rules.clone(),
        ..Default::default()
    };
    let thread = ThreadPrioritySettings {
        exclusions: rules.clone(),
        ..Default::default()
    };
    let boost = DynamicPriorityBoostSettings {
        exclusions: rules.clone(),
        ..Default::default()
    };
    let io = IoPrioritySettings {
        exclusions: rules.clone(),
        ..Default::default()
    };
    let gpu = GpuPrioritySettings {
        exclusions: rules.clone(),
        ..Default::default()
    };
    let memory = MemoryPrioritySettings {
        exclusions: rules,
        ..Default::default()
    };

    let path = r"C:\Apps\worker.exe";
    let missing = crate::config::executable_identity::ComparisonFixture {
        name: Some(true),
        path: None,
    };
    macro_rules! check_uncertain {
        ($settings:ident) => {{
            let selected = $settings.override_for(path, true, false, &missing);
            assert_eq!(selected, PriorityOverride::Unresolved);
            assert!(selected.resolve(|| panic!("unverified default")).is_none());
        }};
    }
    check_uncertain!(process);
    check_uncertain!(thread);
    check_uncertain!(boost);
    check_uncertain!(io);
    check_uncertain!(gpu);
    check_uncertain!(memory);

    assert_eq!(
        process.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessPrioritySetting::AboveNormal)
    );
    assert_eq!(
        process.override_for(r"c:/apps/WORKER.exe", false, true, &TestIdentity),
        PriorityOverride::Value(ProcessPrioritySetting::Normal)
    );
    assert_eq!(
        process.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessPrioritySetting::BelowNormal)
    );
    assert_eq!(
        thread.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessThreadPrioritySetting::Highest)
    );
    assert_eq!(
        thread.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessThreadPrioritySetting::Lowest)
    );
    assert_eq!(
        boost.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessDynamicPriorityBoostSetting::Enabled)
    );
    assert_eq!(
        boost.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessDynamicPriorityBoostSetting::Disabled)
    );
    assert_eq!(
        io.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessIoPrioritySetting::Normal)
    );
    assert_eq!(
        io.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessIoPrioritySetting::VeryLow)
    );
    assert_eq!(
        gpu.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessGpuPrioritySetting::AboveNormal)
    );
    assert_eq!(
        gpu.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessGpuPrioritySetting::Idle)
    );
    assert_eq!(
        memory.override_for(r"c:/apps/WORKER.exe", true, false, &TestIdentity),
        PriorityOverride::Value(ProcessMemoryPrioritySetting::Normal)
    );
    assert_eq!(
        memory.override_for(r"c:/apps/WORKER.exe", false, false, &TestIdentity),
        PriorityOverride::Value(ProcessMemoryPrioritySetting::VeryLow)
    );

    assert_eq!(
        process.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        thread.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        boost.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        io.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        gpu.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );
    assert_eq!(
        memory.override_for(r"C:\Apps\excluded.exe", true, false, &TestIdentity),
        PriorityOverride::Excluded
    );

    assert_eq!(
        process.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
    assert_eq!(
        thread.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
    assert_eq!(
        boost.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
    assert_eq!(
        io.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
    assert_eq!(
        gpu.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
    assert_eq!(
        memory.override_for(r"C:\Other\worker.exe", true, false, &TestIdentity),
        PriorityOverride::NoRule
    );
}

#[test]
fn uncertain_priority_exclusion_blocks_a_name_default_and_recovers() {
    use crate::config::executable_identity::ComparisonFixture;
    let path = r"C:\Apps\worker.exe";
    let name = ProcessExclusionRule {
        selector: ExecutableSelector::from_name("worker.exe").unwrap(),
        enabled: true,
        process_background_priority: Some(ProcessPrioritySetting::BelowNormal),
        ..Default::default()
    };
    let exact = ProcessExclusionRule {
        selector: path.into(),
        enabled: true,
        ..Default::default()
    };
    for exclusions in [vec![exact.clone(), name.clone()], vec![name, exact]] {
        let settings = ProcessPrioritySettings {
            exclusions,
            ..Default::default()
        };
        let select = |evidence| {
            settings.override_for(
                path,
                false,
                false,
                &ComparisonFixture {
                    name: Some(true),
                    path: evidence,
                },
            )
        };
        assert_eq!(select(None), PriorityOverride::Unresolved);
        assert_eq!(select(Some(true)), PriorityOverride::Excluded);
        assert_eq!(
            select(Some(false)),
            PriorityOverride::Value(ProcessPrioritySetting::BelowNormal)
        );
    }
}

#[test]
fn unresolved_name_beats_a_pattern_but_cannot_displace_a_verified_path() {
    use crate::config::executable_identity::ComparisonFixture;
    let path = r"C:\Apps\worker.exe";
    let name = ExecutableSelector::from_name("worker.exe").unwrap();
    let pattern = ExecutableSelector::from_name("work*.exe").unwrap();
    let exact = ExecutableSelector::from(path.to_owned());
    let identity = ComparisonFixture {
        name: None,
        path: Some(true),
    };
    let mut settings = EfficiencyModeSettings::default();
    for selector in [pattern, name, exact] {
        settings.custom_rules.push(EfficiencyModeRule {
            enabled: true,
            selector,
            focus_efficiency_mode: ProcessRuleMode::Disabled,
            visible_window_efficiency_mode: ProcessRuleMode::Disabled,
            background_efficiency_mode: ProcessRuleMode::Enabled,
        });
    }
    assert_eq!(
        settings.custom_rule_for(path, &identity),
        Ok(Some(&settings.custom_rules[2]))
    );
    settings.custom_rules[2].enabled = false;
    assert_eq!(
        settings.custom_rule_for(path, &identity),
        Err(UnresolvedRule)
    );
    settings.custom_rules[1].enabled = false;
    assert_eq!(
        settings.custom_rule_for(path, &identity),
        Ok(Some(&settings.custom_rules[0]))
    );
}
