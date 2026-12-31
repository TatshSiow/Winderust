use super::*;
use crate::config::PriorityOverride;
use crate::platform::windows::executable_identity::WindowsIdentity;

#[test]
fn by_activity_requires_a_positive_saved_idle_timeout_in_both_profiles() {
    let path = std::env::temp_dir().join(format!(
        "winderust-settings-by-activity-{}.toml",
        std::process::id()
    ));
    let mut settings = Settings::default();
    settings.by_activity.idle_timeout_seconds = 1;
    settings
        .battery_profile_mut()
        .by_activity
        .idle_timeout_seconds = 3_601;
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);

    let mut invalid = settings.clone();
    invalid.by_activity.idle_timeout_seconds = 0;
    assert_rejected_without_rewriting_settings(&path, &invalid);
    settings
        .battery_profile_mut()
        .by_activity
        .idle_timeout_seconds = 0;
    assert_rejected_without_rewriting_settings(&path, &settings);

    fs::remove_file(path).unwrap();
}

#[test]
fn memory_trim_zero_thresholds_fail_persistence_preflight() {
    let path = std::env::temp_dir().join(format!(
        "winderust-settings-memory-trim-{}.toml",
        std::process::id()
    ));
    let mut settings = Settings::default();
    settings.memory_trim.system_memory_load_threshold_percent = 101;
    settings.memory_trim.process_working_set_threshold_mb = 1_000_001;
    settings.memory_trim.process_idle_seconds = 86_401;
    // Only the root Memory Trim settings are used on either power source.
    settings
        .battery_profile_mut()
        .memory_trim
        .process_idle_seconds = 0;
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);

    for (load, working_set, idle) in [(0, 1, 1), (1, 0, 1), (1, 1, 0)] {
        let mut invalid = settings.clone();
        invalid.memory_trim.system_memory_load_threshold_percent = load;
        invalid.memory_trim.process_working_set_threshold_mb = working_set;
        invalid.memory_trim.process_idle_seconds = idle;
        assert_rejected_without_rewriting_settings(&path, &invalid);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn timer_resolution_zero_periods_fail_persistence_preflight_in_both_profiles() {
    let path = std::env::temp_dir().join(format!(
        "winderust-settings-timer-resolution-{}.toml",
        std::process::id()
    ));
    let mut settings = Settings::default();
    settings.timer_resolution.enabled = true;
    settings.timer_resolution.desired_100ns = 1;
    settings.timer_resolution.rules.push(TimerResolutionRule {
        enabled: true,
        selector: r"C:\Apps\game.exe".into(),
        desired_100ns: 1,
    });
    let battery = &mut settings.battery_profile_mut().timer_resolution;
    battery.enabled = false;
    battery.rules[0].enabled = false;
    battery.rules[0].desired_100ns = u32::MAX;
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);

    for battery in [false, true] {
        for default_period in [false, true] {
            let mut invalid = settings.clone();
            let timer = if battery {
                &mut invalid.battery_profile_mut().timer_resolution
            } else {
                &mut invalid.timer_resolution
            };
            if default_period {
                timer.desired_100ns = 0;
            } else {
                timer.rules[0].desired_100ns = 0;
            }
            assert_rejected_without_rewriting_settings(&path, &invalid);
        }
    }
    fs::remove_file(path).unwrap();
}

fn assert_rejected_without_rewriting_settings(path: &Path, invalid: &Settings) {
    let original = fs::read_to_string(path).unwrap();
    let error = write_toml_settings(path, invalid).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    let export_error = export_toml_to(path, invalid).unwrap_err();
    assert!(export_error.contains(&error.to_string()), "{export_error}");
    assert_eq!(fs::read_to_string(path).unwrap(), original);

    let invalid = toml::to_string_pretty(invalid).unwrap();
    fs::write(path, &invalid).unwrap();
    assert!(load_from_path(path).is_err());
    assert!(import_toml_from(path).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), invalid);
    fs::write(path, original).unwrap();
}

#[test]
fn parked_exclusion_save_classifies_validation_before_file_access() {
    let file = std::env::temp_dir().join(format!("winderust-blocked-save-{}", std::process::id()));
    fs::write(&file, "not a directory").unwrap();
    let path = file.join("settings.toml");
    let mut settings = Settings::default();
    assert!(matches!(
        save_to_path(&path, &settings),
        Err(SaveError::Write(_))
    ));
    settings.timer_resolution.desired_100ns = 0;
    assert!(matches!(
        save_to_path(&path, &settings),
        Err(SaveError::Validation(_))
    ));
    fs::remove_file(file).unwrap();
}

#[test]
fn portable_settings_require_the_executable_directory() {
    assert_eq!(
        executable_directory(Ok(PathBuf::from(r"C:\Portable\Winderust.exe"))).unwrap(),
        Path::new(r"C:\Portable")
    );
    assert_eq!(
        executable_directory(Err(io::ErrorKind::PermissionDenied.into()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        executable_directory(Ok(PathBuf::from("Winderust.exe")))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn adaptive_processor_power_round_trips_and_rejects_invalid_entries() {
    use crate::config::{AdaptiveProcessorPowerPreset, PowerSourceProfile};

    let mut settings = Settings::default();
    settings.adaptive_engine.restraint_core_parking_min = 85;
    settings.adaptive_engine.restraint_core_parking_min_class1 = 100;
    let battery = &mut settings.battery_profile_mut().adaptive_engine;
    battery.restraint_core_parking_min = 60;
    battery.restraint_core_parking_min_class1 = 25;
    let preset = AdaptiveProcessorPowerPreset::capture(
        "Quiet".into(),
        &settings.battery_profile().adaptive_engine,
        PowerSourceProfile::OnBattery,
    );
    settings
        .adaptive_processor_power_presets
        .push(preset.clone());
    let path = std::env::temp_dir().join(format!(
        "winderust-adaptive-processor-power-presets-{}.toml",
        std::process::id()
    ));
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);
    let legacy = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("restraint_core_parking_min_class1 ="))
        .collect::<Vec<_>>()
        .join("\n");
    fs::remove_file(&path).unwrap();
    let legacy = parse_toml_settings(&path, &legacy).unwrap();
    assert_eq!(legacy.adaptive_engine.restraint_core_parking_min, 85);
    assert_eq!(legacy.adaptive_engine.restraint_core_parking_min_class1, 0);
    let battery = &legacy.battery_profile().adaptive_engine;
    assert_eq!(battery.restraint_core_parking_min, 60);
    assert_eq!(battery.restraint_core_parking_min_class1, 0);
    assert!(
        legacy.adaptive_processor_power_presets[0].matches(battery, PowerSourceProfile::OnBattery)
    );

    for battery in [false, true] {
        for (class0, class1) in [(101, 0), (0, 101)] {
            let mut invalid = settings.clone();
            let profile = if battery {
                invalid.battery_profile_mut()
            } else {
                &mut invalid
            };
            profile.adaptive_engine.restraint_core_parking_min = class0;
            profile.adaptive_engine.restraint_core_parking_min_class1 = class1;
            assert_eq!(
                parse_toml_settings(&path, &toml::to_string(&invalid).unwrap()).unwrap_err(),
                rust_i18n::t!("adaptive_processor_power.restraint_core_parking_min_invalid")
            );
        }
    }
    let saved = toml::Value::try_from(&settings).unwrap();
    for field in [
        "restraint_core_parking_min",
        "restraint_core_parking_min_class1",
    ] {
        let mut invalid = saved.clone();
        invalid["adaptive_processor_power_presets"][0][field] = 101.into();
        assert!(
            parse_toml_settings(&path, &toml::to_string(&invalid).unwrap())
                .unwrap_err()
                .contains("out-of-range processor settings")
        );
    }
    let mut invalid = saved;
    invalid["adaptive_processor_power_presets"][0]["background_pressure_profile"]["policy"] =
        101.into();
    assert!(
        parse_toml_settings(&path, &toml::to_string(&invalid).unwrap())
            .unwrap_err()
            .contains("out-of-range processor settings")
    );

    let mut duplicate = preset;
    duplicate.name = " quiet ".into();
    settings.adaptive_processor_power_presets.push(duplicate);
    assert!(
        parse_toml_settings(&path, &toml::to_string(&settings).unwrap())
            .unwrap_err()
            .contains("is already in use")
    );
}

#[test]
fn bytes_export_reserves_active_settings_even_when_missing() {
    let directory =
        std::env::temp_dir().join(format!("winderust-export-path-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let active = directory.join(CONFIG_FILE);
    let alias = directory.canonicalize().unwrap().join("SETTINGS.TOML");
    let csv = b"sequence,timestamp\r\n1,2026-12-08\r\n";
    for path in [&active, &alias] {
        assert_eq!(
            export_bytes_to(path, csv, &active).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(!active.exists());
    let saved = b"# Portable settings\n";
    fs::write(&active, saved).unwrap();
    assert_eq!(
        export_bytes_to(&alias, csv, &active).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    let report = directory.join("action-log.csv");
    fs::write(&report, b"previous report").unwrap();
    export_bytes_to(&report, csv, &active).unwrap();
    assert_eq!(fs::read(&report).unwrap(), csv);
    assert_eq!(fs::read(&active).unwrap(), saved);

    let separate = directory.join("backup").join(CONFIG_FILE);
    assert_eq!(export_destination(&separate, &active).unwrap(), separate);
    fs::remove_file(report).unwrap();
    fs::remove_file(active).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[test]
fn instance_limits_validation_guards_persistence_without_overwriting_files() {
    let path = std::env::temp_dir().join(format!(
        "winderust-instance-limits-{}.toml",
        std::process::id()
    ));
    fs::write(&path, "original settings").unwrap();
    for invalid in 0..4 {
        let mut settings = Settings::default();
        let mut rule = crate::config::InstanceLimitsRule::new(r"C:\Apps\app.exe".into());
        match invalid {
            0 => rule.max_instances = 0,
            1 => rule.selector = "relative.exe".into(),
            2 => rule.preview_grace_seconds = 0,
            _ => settings.instance_limits.rules.push(rule.clone()),
        }
        settings.instance_limits.rules.push(rule);
        assert_rejected_without_rewriting_settings(&path, &settings);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn disabled_balancing_and_at_launch_duplicates_fail_persistence_preflight() {
    use crate::config::{InstanceBalancingRule, ProcessPriorityAtLaunchRule};

    let path = std::env::temp_dir().join(format!(
        "winderust-settings-duplicate-targets-{}.toml",
        std::process::id()
    ));
    let mut settings = Settings::default();
    for executable in [
        "C:\\Apps\\\u{00c9}diteur.exe",
        "c:/other/\u{00e9}diteur.EXE",
    ] {
        settings
            .instance_balancing
            .rules
            .push(InstanceBalancingRule {
                enabled: false,
                selector: executable.into(),
            });
        settings
            .process_priority_at_launch
            .rules
            .push(ProcessPriorityAtLaunchRule {
                executable_path: executable.into(),
                enabled: false,
                priority: Some(ProcessPrioritySetting::Normal),
                io_priority: None,
                memory_priority: None,
            });
    }
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);

    let duplicate = "c:/apps/\u{00e9}diteur.EXE";
    let mut balancing = settings.clone();
    balancing.instance_balancing.rules[1].selector = duplicate.into();
    assert_rejected_without_rewriting_settings(&path, &balancing);
    settings.process_priority_at_launch.rules[1].executable_path = duplicate.into();
    assert_rejected_without_rewriting_settings(&path, &settings);
    fs::remove_file(path).unwrap();
}

#[test]
fn keep_running_launch_validation_guards_load_import_save_and_export() {
    let path = std::env::temp_dir().join(format!(
        "winderust-keep-running-{}.toml",
        std::process::id()
    ));
    fs::write(&path, "original settings").unwrap();
    for invalid in 0..4 {
        let mut settings = Settings::default();
        let mut rule = crate::config::KeepRunningRule::new(r"C:\Apps\test.exe".into());
        match invalid {
            0 => rule.selector = "relative.exe".into(),
            1 => rule.arguments.push('\0'),
            2 => rule.arguments = "x".repeat(32_767),
            _ => settings.keep_running.rules.push(rule.clone()),
        }
        settings.keep_running.rules.push(rule);
        assert_rejected_without_rewriting_settings(&path, &settings);
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn app_suspension_delay_limits_apply_to_the_shared_policy_before_io() {
    let path = std::env::temp_dir().join(format!(
        "winderust-suspension-delay-{}.toml",
        std::process::id()
    ));
    let mut settings = Settings::default();
    settings.battery_profile_mut();
    let base = toml::Value::try_from(&settings).unwrap();
    for battery in [false, true] {
        for (field, maximum) in [
            ("background_delay_seconds", 86_400),
            ("temporary_thaw_interval_seconds", 86_400),
            ("temporary_thaw_duration_seconds", 3600),
            ("network_wake_duration_seconds", 3600),
            ("audio_wake_duration_seconds", 3600),
        ] {
            for seconds in [0, 1, maximum, maximum + 1] {
                let mut value = base.clone();
                let profile = if battery {
                    &mut value["on_battery"]
                } else {
                    &mut value
                };
                profile["app_suspension"][field] = seconds.into();
                let raw = toml::to_string(&value).unwrap();
                let result = parse_toml_settings(&path, &raw);
                if battery || (1..=maximum).contains(&seconds) {
                    assert!(result.is_ok(), "{battery}/{field}/{seconds}");
                } else {
                    let error = result.unwrap_err();
                    assert!(error.contains(field), "{field}/{seconds}: {error}");
                }
            }
        }
    }

    settings
        .battery_profile_mut()
        .app_suspension
        .background_delay_seconds = 0;
    export_toml_to(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);
    assert_eq!(import_toml_from(&path).unwrap(), settings);
    settings.app_suspension.background_delay_seconds = 0;
    assert_rejected_without_rewriting_settings(&path, &settings);
    fs::remove_file(path).unwrap();
}

#[test]
fn unrepresentable_cpu_load_durations_fail_preflight_without_rewriting() {
    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-duration-{}.toml",
        std::process::id()
    ));
    for battery in [false, true] {
        let mut settings = Settings::default();
        let profile = if battery {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        for seconds in [i64::MAX as u64 + 1, u64::MAX] {
            profile.by_cpu_load.rules[0].duration_seconds = seconds;
            assert!(profile
                .validate_by_cpu_load_rules()
                .unwrap_err()
                .contains("duration"));
        }
        fs::write(&path, "existing settings").unwrap();
        assert!(export_toml_to(&path, &settings)
            .unwrap_err()
            .contains("duration"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing settings");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn nested_battery_profiles_fail_load_import_and_export_without_rewriting() {
    let mut settings = Settings::default();
    settings.battery_profile_mut().battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-nested-battery-{}.toml",
        std::process::id()
    ));
    let raw = toml::to_string(&settings).unwrap();
    fs::write(&path, &raw).unwrap();
    for result in [load_from_path(&path), import_toml_from(&path)] {
        assert!(result.unwrap_err().contains("another on_battery profile"));
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    let original = "existing export must survive";
    fs::write(&path, original).unwrap();
    assert!(export_toml_to(&path, &settings)
        .unwrap_err()
        .contains("another on_battery profile"));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    fs::remove_file(path).unwrap();
}

#[test]
fn resource_thresholds_settings_keep_supported_rules_and_reject_removed_options() {
    let mut settings = Settings::default();
    let mut rule = crate::config::ResourceThresholdsRule::new(r"C:\Apps\test.exe".into());
    rule.memory.enabled = true;
    rule.memory.critical.threshold = 50;
    settings.resource_thresholds.rules.push(rule);
    let raw = toml::to_string(&settings).unwrap();
    assert!(parse_toml_settings(Path::new("test.toml"), &raw).is_err());
    assert!(settings.validate_resource_thresholds().is_err());
    settings.resource_thresholds.rules[0]
        .memory
        .critical
        .threshold = 90;
    settings
        .resource_thresholds
        .rules
        .push(crate::config::ResourceThresholdsRule::with_selector(
            crate::config::ResourceThresholdsSelector::ExactName {
                executable_name: "test.exe".into(),
            },
        ));
    settings.battery_profile_mut();
    settings.sync_shared_settings_to_battery();
    let raw = toml::to_string(&settings).unwrap();
    assert!(raw.contains("[[watchdog.rules]]"));
    assert!(raw.contains("[[on_battery.watchdog.rules]]"));
    assert!(raw.contains("memory_unit = \"percent\""));
    assert_eq!(
        parse_toml_settings(Path::new("test.toml"), &raw).unwrap(),
        settings
    );

    let path = std::env::temp_dir().join(format!(
        "winderust-resource-thresholds-{}.toml",
        std::process::id()
    ));
    settings.resource_thresholds.rules[0].cpu.critical.action =
        crate::config::ResourceThresholdsAction::Terminate;
    settings.resource_thresholds.rules[0].memory.warning.action =
        crate::config::ResourceThresholdsAction::Restart;
    settings.resource_thresholds.rules[0].memory_unit =
        crate::config::ResourceThresholdsMemoryUnit::Megabytes;
    settings.resource_thresholds.rules[0]
        .memory
        .warning
        .threshold = 1_000;
    settings.resource_thresholds.rules[0]
        .memory
        .critical
        .threshold = 2_000;
    settings.resource_thresholds.rules[1].cpu.warning.action =
        crate::config::ResourceThresholdsAction::None;
    for seconds in [1, 3600] {
        settings.resource_thresholds.sustained_seconds = seconds;
        settings.sync_shared_settings_to_battery();
        write_toml_settings(&path, &settings).unwrap();
        assert_eq!(load_from_path(&path).unwrap(), settings);
    }
    let saved = settings.clone();
    let raw = toml::to_string(&saved).unwrap();
    assert!(raw.contains("memory_unit = \"megabytes\""));
    for (original, unsupported, field) in [
        (
            "[[watchdog.rules]]",
            "[[watchdog.rules]]\nscope = \"per_instance\"",
            "scope",
        ),
        (
            "[[watchdog.rules]]",
            "[[watchdog.rules]]\nsustained_seconds = 15",
            "sustained_seconds",
        ),
        (
            "[watchdog.rules.cpu]",
            "[watchdog.rules.cpu]\ncomparison = \"at_or_below\"",
            "comparison",
        ),
        (
            "memory_unit = \"percent\"",
            "memory_unit = \"private_commit_mb\"",
            "private_commit_mb",
        ),
    ] {
        let unsupported = raw.replacen(original, unsupported, 1);
        assert_ne!(unsupported, raw);
        let error = parse_toml_settings(&path, &unsupported).unwrap_err();
        assert!(error.contains(field), "{error}");
    }
    let mismatched_unit = raw.replace("memory_unit = \"megabytes\"", "memory_unit = \"percent\"");
    assert!(parse_toml_settings(&path, &mismatched_unit).is_err());
    for seconds in [0, 3601] {
        settings.resource_thresholds.sustained_seconds = seconds;
        settings.sync_shared_settings_to_battery();
        let raw = toml::to_string(&settings).unwrap();
        assert!(parse_toml_settings(&path, &raw).is_err());
        assert!(write_toml_settings(&path, &settings).is_err());
    }
    settings = saved.clone();
    settings.resource_thresholds.rules[1].cpu.critical.action =
        crate::config::ResourceThresholdsAction::Restart;
    settings.sync_shared_settings_to_battery();
    let raw = toml::to_string(&settings).unwrap();
    assert_eq!(parse_toml_settings(&path, &raw).unwrap(), settings);
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);
    fs::remove_file(path).unwrap();
}

#[test]
fn resource_thresholds_name_patterns_round_trip_with_actions() {
    use crate::config::{
        ExecutableNamePattern, ResourceThresholdsAction, ResourceThresholdsRule,
        ResourceThresholdsSelector,
    };

    let path = Path::new("test.toml");
    let pattern = "abc*def.exe";
    let mut settings = Settings::default();
    settings
        .resource_thresholds
        .rules
        .push(ResourceThresholdsRule::with_selector(
            ResourceThresholdsSelector::NamePattern {
                executable_name_pattern: ExecutableNamePattern::try_from(pattern.to_owned())
                    .unwrap(),
            },
        ));
    let raw = toml::to_string(&settings).unwrap();
    let field = "executable_name_pattern = \"abc*def.exe\"";
    assert!(raw.contains(field));
    assert_eq!(parse_toml_settings(path, &raw).unwrap(), settings);

    for invalid in [
        "executable_name = 'abc*def.exe'",
        "executable_name_pattern = 'Apps/abc*def.exe'",
        "executable_name_pattern = 'abc*def.exe'\nexecutable_name = 'abcdef.exe'",
    ] {
        assert!(parse_toml_settings(path, &raw.replace(field, invalid)).is_err());
    }

    for action in [
        ResourceThresholdsAction::Restart,
        ResourceThresholdsAction::Terminate,
    ] {
        settings.resource_thresholds.rules[0].cpu.critical.action = action;
        let raw = toml::to_string(&settings).unwrap();
        assert_eq!(parse_toml_settings(path, &raw).unwrap(), settings);
    }
}

#[test]
fn process_power_plan_rules_keep_flat_selectors_on_both_power_profiles() {
    let path = Path::new("power-plan-rules.toml");
    let path_rule = "executable_path = 'C:/Apps/game.exe'\npower_plan_guid = 'gaming-guid'";
    let name_rule = "executable_name = 'Game Tool.exe'\npower_plan_guid = 'gaming-guid'";
    for mode in ["By Focus", "By Running App"] {
        let mut settings = Settings::default();
        if mode == "By Focus" {
            settings.by_focus.rules = vec![toml::from_str(path_rule).unwrap()];
            settings.battery_profile_mut().by_focus.rules =
                vec![toml::from_str(name_rule).unwrap()];
        } else {
            settings.by_running_app.rules = vec![toml::from_str(path_rule).unwrap()];
            settings.battery_profile_mut().by_running_app.rules =
                vec![toml::from_str(name_rule).unwrap()];
        }

        let raw = toml::to_string(&settings).unwrap();
        assert!(raw.contains("executable_path = \"C:/Apps/game.exe\""));
        assert!(raw.contains("executable_name = \"Game Tool.exe\""));
        assert_eq!(parse_toml_settings(path, &raw).unwrap(), settings);

        for (changed, expected_error) in [
            (
                raw.replace(
                    "executable_name = \"Game Tool.exe\"",
                    "executable_name = \"Game Tool.exe\"\nexecutable_path = \"C:/Apps/game.exe\"",
                ),
                "exactly one executable path, name, or name pattern".to_owned(),
            ),
            (
                raw.replace("executable_name = \"Game Tool.exe\"\n", ""),
                "exactly one executable path, name, or name pattern".to_owned(),
            ),
            (
                raw.replace(
                    "executable_name = \"Game Tool.exe\"",
                    "executable_name = \"*.exe\"",
                ),
                format!("{mode} requires an exact executable filename"),
            ),
        ] {
            let error = parse_toml_settings(path, &changed).unwrap_err();
            assert!(error.contains(&expected_error), "{error}");
        }
    }
}

#[test]
fn adaptive_custom_rules_keep_flat_selectors_for_profiles_and_presets() {
    let path = Path::new("adaptive-custom-rules.toml");
    let old_row =
        "executable_path = 'C:/Apps/game.exe'\nprocess_background_priority = 'below_normal'";
    let path_rule: AdaptiveEngineExclusionRule = toml::from_str(old_row).unwrap();
    assert_eq!(
        path_rule,
        AdaptiveEngineExclusionRule::exact_path("C:/Apps/game.exe")
    );
    let name_rule = AdaptiveEngineExclusionRule::exact_name("Game Tool.exe");
    let pattern_rule = toml::from_str("executable_name_pattern = 'Game-?.exe'").unwrap();

    let mut settings = Settings::default();
    settings
        .battery_profile_mut()
        .adaptive_engine_process
        .custom_rules = vec![name_rule.clone(), pattern_rule];
    settings.adaptive_engine_process.custom_rules = vec![path_rule, name_rule.clone()];
    settings.adaptive_engine_presets.push(AdaptiveEnginePreset {
        name: "Saved tuning".into(),
        adaptive_engine_process: AdaptiveEngineProcessSettings {
            custom_rules: vec![name_rule],
            ..Default::default()
        },
    });

    let raw = toml::to_string(&settings).unwrap();
    assert!(raw.contains("executable_path = \"C:/Apps/game.exe\""));
    assert!(raw.contains("executable_name = \"Game Tool.exe\""));
    assert!(raw.contains("executable_name_pattern = \"Game-?.exe\""));
    assert_eq!(parse_toml_settings(path, &raw).unwrap(), settings);
    let historical = raw.replace("executable_path = \"C:/Apps/game.exe\"", old_row);
    assert_eq!(parse_toml_settings(path, &historical).unwrap(), settings);

    let saved: toml::Value = toml::from_str(&raw).unwrap();
    let invalid_name = rust_i18n::t!("adaptive_engine_process.custom_rule_name_invalid");
    let invalid_pattern = rust_i18n::t!("common.executable_name_pattern_invalid");
    for (invalid, error) in [
        (
            "executable_path = 'C:/Apps/game.exe'\nexecutable_name = 'Game Tool.exe'",
            "exactly one executable path, name, or name pattern",
        ),
        (
            "enabled = true",
            "exactly one executable path, name, or name pattern",
        ),
        ("executable_name = '*.exe'", invalid_name.as_ref()),
        (
            "executable_name = 'game.exe'\nexecutable_name_pattern = 'g*.exe'",
            "exactly one executable path, name, or name pattern",
        ),
        (
            "executable_name_pattern = 'C:/Apps/*.exe'",
            invalid_pattern.as_ref(),
        ),
        (
            "executable_name = 'C:/Apps/game.exe'",
            invalid_name.as_ref(),
        ),
    ] {
        let invalid = toml::from_str::<toml::Value>(invalid).unwrap();
        let mut ac = saved.clone();
        ac["adaptive_engine_process"]["custom_rules"][0] = invalid.clone();
        let mut battery = saved.clone();
        battery["on_battery"]["adaptive_engine_process"]["custom_rules"][0] = invalid.clone();
        let mut preset = saved.clone();
        preset["adaptive_engine_presets"][0]["adaptive_engine_process"]["custom_rules"][0] =
            invalid;
        for variant in [ac, battery, preset] {
            let raw = toml::to_string(&variant).unwrap();
            assert!(parse_toml_settings(path, &raw).unwrap_err().contains(error));
        }
    }
}

#[test]
fn invalid_by_time_clock_values_fail_load_and_import_without_rewriting() {
    let mut settings = Settings::default();
    settings.battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-by-time-clock-{}.toml",
        std::process::id()
    ));
    for battery in [false, true] {
        for field in ["start_time", "end_time"] {
            for invalid in ["", "25:00", "12:60", "12:30:00"] {
                let mut value = toml::Value::try_from(&settings).unwrap();
                let profile = if battery {
                    &mut value["on_battery"]
                } else {
                    &mut value
                };
                profile["by_time"]["rules"][0][field] = invalid.into();
                let raw = toml::to_string(&value).unwrap();
                fs::write(&path, &raw).unwrap();
                for result in [load_from_path(&path), import_toml_from(&path)] {
                    assert!(result.unwrap_err().contains(field));
                }
                assert_eq!(fs::read_to_string(&path).unwrap(), raw);
            }
        }
    }
    fs::remove_file(path).unwrap();
}

use crate::config::settings::{
    AdvancedSettings, ByActivitySettings, ADAPTIVE_AFFINITY_REMOVAL_MAX,
};
use crate::config::{
    AccentSettings, ActionLogMode, AdaptiveEngineExclusionRule, AdaptiveEnginePreset,
    AdaptiveEngineProcessSettings, AdaptiveEngineSettings, AdaptivePressureSource,
    AdaptiveRestraintIoPriority, AdaptiveRestraintPriority, AdvancedPowerPlanTuningPreset,
    AppLanguage, AppSuspensionRule, AppSuspensionSettings, AppThemeMode,
    BackgroundProcessorSelection, ByCpuLoadRule, ByCpuLoadSettings, ByFocusRule, ByFocusSettings,
    ByRunningAppRule, ByRunningAppSettings, ByTimeRule, ByTimeSettings, CpuAllocationMethod,
    CpuAllocationPreset, CpuAllocationRule, CpuAllocationSettings, CpuLimiterRule,
    CpuLimiterSettings, CpuUsageComparison, DynamicPriorityBoostSettings, EfficiencyModeRule,
    EfficiencyModeSettings, GeneralSettings, GpuPrioritySettings, InputDetectionSettings,
    IoPrioritySettings, MemoryPrioritySettings, MemoryTrimSettings, NetworkThresholdUnit,
    PowerPlanSettings, ProcessDynamicPriorityBoostSetting, ProcessExclusionRule,
    ProcessGpuPrioritySetting, ProcessIoPrioritySetting, ProcessMemoryPrioritySetting,
    ProcessPrioritySetting, ProcessPrioritySettings, ProcessRuleMode, ProcessThreadPrioritySetting,
    ThreadPrioritySettings, TimerResolutionRule, TimerResolutionSettings, WeekdaySetting,
};

fn set_cpu_allocation_selections(settings: &mut Settings, mask: u64) {
    let rule = CpuAllocationRule {
        enabled: true,
        selector: r"C:\Apps\test.exe".into(),
        focus_selection: crate::cpu_topology::test_selection(mask),
        visible_window_selection: crate::cpu_topology::test_selection(mask),
        background_selection: crate::cpu_topology::test_selection(mask),
    };
    settings.cpu_sets_soft.rules = vec![rule.clone()];
    settings.processor_affinity_hard.rules = vec![rule];
    settings.cpu_allocation_presets = vec![CpuAllocationPreset {
        name: "Selected processors".into(),
        selection: crate::cpu_topology::test_selection(mask),
    }];
}

#[test]
fn bound_cpu_selections_survive_save_export_load_and_import() {
    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-selections-save-{}.toml",
        std::process::id()
    ));
    let export_path = path.with_extension("export.toml");
    let masks = [0, 1 << 63, u64::MAX];
    for (index, root_mask) in masks.into_iter().enumerate() {
        let mut settings = Settings::default();
        set_cpu_allocation_selections(&mut settings, root_mask);
        settings.adaptive_engine_process.specific_processors =
            crate::cpu_topology::test_selection(root_mask);
        settings
            .adaptive_engine_process
            .dynamic_resource_zone_settings
            .specific_processors = crate::cpu_topology::test_selection(root_mask);
        let battery_mask = masks[(index + 1) % masks.len()];
        set_cpu_allocation_selections(settings.battery_profile_mut(), battery_mask);
        settings
            .battery_profile_mut()
            .adaptive_engine_process
            .specific_processors = crate::cpu_topology::test_selection(battery_mask);
        settings
            .battery_profile_mut()
            .adaptive_engine_process
            .dynamic_resource_zone_settings
            .specific_processors = crate::cpu_topology::test_selection(battery_mask);
        write_toml_settings(&path, &settings).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(load_from_path(&path).unwrap(), settings);
        export_toml_to(&export_path, &settings).unwrap();
        assert_eq!(fs::read_to_string(&export_path).unwrap(), raw);
        assert_eq!(import_toml_from(&export_path).unwrap(), settings);
    }
    fs::remove_file(path).unwrap();
    fs::remove_file(export_path).unwrap();
}

#[test]
fn malformed_cpu_selections_fail_load_and_import_without_rewriting() {
    let mut settings = Settings::default();
    set_cpu_allocation_selections(&mut settings, u64::MAX);
    settings.battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-selections-invalid-{}.toml",
        std::process::id()
    ));
    for battery in [false, true] {
        for (section, field) in [
            ("cpu_sets_soft", "focus_selection"),
            ("cpu_sets_soft", "visible_window_selection"),
            ("cpu_sets_soft", "background_selection"),
            ("processor_affinity_hard", "focus_selection"),
            ("processor_affinity_hard", "visible_window_selection"),
            ("processor_affinity_hard", "background_selection"),
            ("cpu_allocation_presets", "selection"),
        ] {
            for invalid in [
                "value = 0",
                "value = '0xffffffffffffffff'",
                "value = { processors = [{ group = 0, number = 64 }] }",
                "value = { processors = [{ group = 0, number = 1 }, { group = 0, number = 1 }] }",
            ] {
                let mut value = toml::Value::try_from(&settings).unwrap();
                let profile = if battery {
                    &mut value["on_battery"]
                } else {
                    &mut value
                };
                let rules = if section == "cpu_allocation_presets" {
                    &mut profile[section]
                } else {
                    &mut profile[section]["rules"]
                };
                rules[0][field] = toml::from_str::<toml::Value>(invalid).unwrap()["value"].clone();
                let raw = toml::to_string(&value).unwrap();
                fs::write(&path, &raw).unwrap();
                assert!(
                    load_from_path(&path).is_err(),
                    "{battery}/{section}/{field}"
                );
                assert!(
                    import_toml_from(&path).is_err(),
                    "{battery}/{section}/{field}"
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), raw);
            }
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn unresolved_cpu_selections_are_preserved_across_profiles_and_presets() {
    use crate::cpu_topology::{CpuSelection, ProcessorId};
    let unresolved = CpuSelection::new(
        vec![ProcessorId {
            group: 1,
            number: 63,
        }],
        None,
    )
    .unwrap();
    let mut settings = Settings::default();
    set_cpu_allocation_selections(&mut settings, 1);
    settings.cpu_sets_soft.rules[0].focus_selection = unresolved.clone();
    settings.cpu_allocation_presets[0].selection = unresolved.clone();
    settings.adaptive_engine_process.specific_processors = unresolved.clone();
    settings
        .adaptive_engine_process
        .dynamic_resource_zone_settings
        .specific_processors = unresolved.clone();
    settings.adaptive_engine_presets.push(AdaptiveEnginePreset {
        name: "Review selection".into(),
        adaptive_engine_process: settings.adaptive_engine_process.clone(),
    });
    settings.battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-unresolved-selections-{}.toml",
        std::process::id()
    ));
    write_toml_settings(&path, &settings).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    for parsed in [
        load_from_path(&path).unwrap(),
        import_toml_from(&path).unwrap(),
    ] {
        assert_eq!(parsed, settings);
        assert!(parsed
            .adaptive_engine_process
            .specific_processors
            .resolve_group_zero(&crate::cpu_topology::test_topology())
            .is_err());
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    fs::remove_file(path).unwrap();
}

#[test]
fn invalid_cpu_load_thresholds_fail_load_and_import_without_rewriting() {
    let mut settings = Settings::default();
    settings.battery_profile_mut();
    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-load-thresholds-{}.toml",
        std::process::id()
    ));
    for battery in [false, true] {
        for (lower, upper) in [(101, 100), (20, 255), (80, 20)] {
            let mut value = toml::Value::try_from(&settings).unwrap();
            let profile = if battery {
                &mut value["on_battery"]
            } else {
                &mut value
            };
            let rule = &mut profile["by_cpu_load"]["rules"][0];
            rule["comparison"] = "between".into();
            rule["threshold_percent"] = lower.into();
            rule.as_table_mut()
                .unwrap()
                .insert("upper_threshold_percent".into(), upper.into());
            let raw = toml::to_string(&value).unwrap();
            fs::write(&path, &raw).unwrap();
            assert!(load_from_path(&path).is_err());
            assert!(import_toml_from(&path).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn reversed_cpu_load_ranges_fail_export_without_overwriting() {
    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-load-export-{}.toml",
        std::process::id()
    ));
    fs::write(&path, "original settings").unwrap();
    for battery in [false, true] {
        let mut settings = Settings::default();
        let profile = if battery {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        let rule = &mut profile.by_cpu_load.rules[0];
        rule.comparison = CpuUsageComparison::Between;
        rule.threshold_percent = crate::config::CpuLoadPercent::new(80).unwrap();
        rule.upper_threshold_percent = Some(crate::config::CpuLoadPercent::new(20).unwrap());
        assert!(export_toml_to(&path, &settings)
            .unwrap_err()
            .contains("upper threshold"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "original settings");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn cpu_load_stability_validates_both_profiles_without_overwriting_invalid_settings() {
    use crate::config::{ByCpuLoadStability, CpuLoadPercent};

    let path = std::env::temp_dir().join(format!(
        "winderust-cpu-load-stability-{}.toml",
        std::process::id()
    ));
    for battery in [false, true] {
        let mut settings = Settings::default();
        let profile = if battery {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.by_cpu_load.rules[0].stability = Some(ByCpuLoadStability {
            exit_threshold_percent: CpuLoadPercent::new(20).unwrap(),
            exit_upper_threshold_percent: None,
            minimum_hold_seconds: 30,
        });
        export_toml_to(&path, &settings).unwrap();
        assert_eq!(import_toml_from(&path).unwrap(), settings);
        for (field, invalid) in [
            ("exit_threshold_percent", 14),
            ("exit_threshold_percent", 101),
            ("exit_upper_threshold_percent", 80),
            ("minimum_hold_seconds", -1),
        ] {
            let mut value = toml::Value::try_from(&settings).unwrap();
            let profile = if battery {
                &mut value["on_battery"]
            } else {
                &mut value
            };
            profile["by_cpu_load"]["rules"][0]["stability"]
                .as_table_mut()
                .unwrap()
                .insert(field.into(), invalid.into());
            let raw = toml::to_string(&value).unwrap();
            fs::write(&path, &raw).unwrap();
            assert!(load_from_path(&path).is_err(), "{battery}/{field}");
            assert!(import_toml_from(&path).is_err(), "{battery}/{field}");
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
        let profile = if battery {
            settings.battery_profile_mut()
        } else {
            &mut settings
        };
        profile.by_cpu_load.rules[0]
            .stability
            .as_mut()
            .unwrap()
            .minimum_hold_seconds = u64::MAX;
        fs::write(&path, "existing settings").unwrap();
        assert!(export_toml_to(&path, &settings)
            .unwrap_err()
            .contains("minimum hold"));
        assert!(write_toml_settings(&path, &settings).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "existing settings");
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn independent_zone_settings_validate_root_battery_and_presets_without_rewriting() {
    let mut settings = Settings::default();
    settings.adaptive_engine_process.processor_limit_percent = 40;
    settings.adaptive_engine_process.specific_processors = crate::cpu_topology::test_selection(1);
    settings
        .adaptive_engine_process
        .dynamic_resource_zone_settings
        .foreground_share_percent = 80;
    settings
        .adaptive_engine_process
        .dynamic_resource_zone_settings
        .specific_processors = crate::cpu_topology::test_selection(2);
    let raw = toml::to_string(&settings).unwrap();
    assert_eq!(toml::from_str::<Settings>(&raw).unwrap(), settings);
    let mut value = toml::Value::try_from(&settings).unwrap();
    value["adaptive_engine_process"]
        .as_table_mut()
        .unwrap()
        .remove("dynamic_resource_zone_settings");
    let path = std::env::temp_dir().join(format!(
        "winderust-zone-cutover-{}.toml",
        std::process::id()
    ));
    for enabled in [false, true] {
        value["adaptive_engine_process"]["dynamic_resource_zones_enabled"] =
            toml::Value::Boolean(enabled);
        let raw = toml::to_string(&value).unwrap();
        fs::write(&path, &raw).unwrap();
        for result in [load_from_path(&path), import_toml_from(&path)] {
            if enabled {
                assert!(result
                    .unwrap_err()
                    .contains("explicit dynamic_resource_zone_settings block"));
            } else {
                let parsed = result.unwrap();
                assert_eq!(parsed.adaptive_engine_process.processor_limit_percent, 40);
                assert_eq!(
                    parsed.adaptive_engine_process.specific_processors,
                    crate::cpu_topology::test_selection(1)
                );
                assert_eq!(
                    parsed
                        .adaptive_engine_process
                        .dynamic_resource_zone_settings,
                    Default::default()
                );
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
        assert_eq!(toml::from_str::<Settings>(&raw).is_err(), enabled);
    }
    fs::remove_file(path).unwrap();
    let invalid_process = value["adaptive_engine_process"].clone();
    let mut battery = toml::Value::try_from(&settings).unwrap();
    battery["adaptive_engine_process"] = invalid_process.clone();
    value = toml::Value::try_from(&settings).unwrap();
    value
        .as_table_mut()
        .unwrap()
        .insert("on_battery".into(), battery);
    assert!(value.try_into::<Settings>().is_err());
    let preset = AdaptiveEnginePreset {
        name: "invalid zone".into(),
        adaptive_engine_process: settings.adaptive_engine_process.clone(),
    };
    let mut preset = toml::Value::try_from(preset).unwrap();
    preset["adaptive_engine_process"] = invalid_process;
    value = toml::Value::try_from(&settings).unwrap();
    value["adaptive_engine_presets"] = toml::Value::Array(vec![preset]);
    assert!(value.try_into::<Settings>().is_err());
}

#[test]
fn invalid_zone_configuration_is_rejected_before_save_or_deserialization() {
    for (share, enabled) in [(0, false), (100, false), (75, true)] {
        let mut settings = Settings::default();
        let process = &mut settings.adaptive_engine_process;
        process.dynamic_resource_zones_enabled = enabled;
        process
            .dynamic_resource_zone_settings
            .foreground_share_percent = share;
        process
            .dynamic_resource_zone_settings
            .background_processor_selection = BackgroundProcessorSelection::Custom;
        process.dynamic_resource_zone_settings.specific_processors =
            crate::cpu_topology::CpuSelection::default();
        assert!(settings.validate_dynamic_resource_zones().is_err());
        assert!(toml::from_str::<Settings>(&toml::to_string(&settings).unwrap()).is_err());
    }
}

#[test]
fn omitted_cpu_behaviour_settings_use_defaults_independent_of_sampling_interval() {
    let process = AdaptiveEngineProcessSettings {
        foreground_cpu_threshold_percent: Some(35),
        limit_background_processors_enabled: true,
        limit_background_processors_during_restraint: true,
        restore_child_affinity: true,
        restore_affinity_before_managed_restart: true,
        protect_focused_app: false,
        protect_focused_children: false,
        protect_non_normal_priority: false,
        ..Default::default()
    };
    let mut settings = toml::Value::try_from(process).unwrap();
    let fields = settings.as_table_mut().unwrap();
    fields.insert("reaction_time_ms".into(), toml::Value::Integer(750));
    for key in [
        "pressure_source",
        "foreground_cpu_threshold_percent",
        "exclude_service_hosts",
        "limit_background_processors_during_restraint",
        "preserve_custom_affinity",
        "restore_child_affinity",
        "restore_affinity_before_managed_restart",
        "processors_to_remove",
        "restraint_trigger_time_ms",
        "pause_restraint_when_idle",
        "restraint_idle_timeout_seconds",
        "restraint_priority",
        "restraint_io_priority",
        "restraint_energy_efficient_scheduling",
        "protect_focused_app",
        "protect_focused_children",
        "protect_non_normal_priority",
        "maximum_restraint_time_seconds",
    ] {
        assert!(fields.remove(key).is_some());
    }
    assert_eq!(
        settings
            .try_into::<AdaptiveEngineProcessSettings>()
            .unwrap(),
        AdaptiveEngineProcessSettings {
            reaction_time_ms: 750,
            limit_background_processors_enabled: true,
            limit_background_processors_during_restraint: false,
            ..Default::default()
        }
    );
}

#[test]
fn invalid_cpu_behaviour_values_are_rejected_for_live_profiles_and_presets() {
    let maximum_error = rust_i18n::t!("adaptive_engine_process.maximum_restraint_time_invalid");
    let removal_error = rust_i18n::t!("adaptive_engine_process.processors_to_remove_invalid");
    let threshold_error = rust_i18n::t!("adaptive_engine_process.foreground_cpu_threshold_invalid");
    for (trigger, idle, minimum, maximum, remove, foreground, field) in [
        (249, 300, 3_000, 0, 1, None, "time above threshold"),
        (60_001, 300, 3_000, 0, 1, None, "time above threshold"),
        (1_000, 0, 3_000, 0, 1, None, "idle timeout"),
        (1_000, 3_601, 3_000, 0, 1, None, "idle timeout"),
        (1_000, 300, 2_100, 2_099, 1, None, maximum_error.as_ref()),
        (
            1_000,
            300,
            3_601_000,
            3_600_000,
            1,
            None,
            maximum_error.as_ref(),
        ),
        (
            1_000,
            300,
            3_000,
            3_600_001,
            1,
            None,
            maximum_error.as_ref(),
        ),
        (1_000, 300, 3_000, 0, 0, None, removal_error.as_ref()),
        (1_000, 300, 3_000, 0, 64, None, removal_error.as_ref()),
        (1_000, 300, 3_000, 0, 1, Some(0), threshold_error.as_ref()),
        (1_000, 300, 3_000, 0, 1, Some(101), threshold_error.as_ref()),
    ] {
        let process = AdaptiveEngineProcessSettings {
            restraint_trigger_time_ms: trigger,
            restraint_idle_timeout_seconds: idle,
            minimum_restraint_time_ms: minimum,
            maximum_restraint_time_ms: maximum,
            processors_to_remove: remove,
            foreground_cpu_threshold_percent: foreground,
            ..Default::default()
        };
        let root = Settings {
            adaptive_engine_process: process.clone(),
            ..Default::default()
        };
        let mut battery = Settings::default();
        battery.battery_profile_mut().adaptive_engine_process = process.clone();
        let mut preset = Settings::default();
        preset.adaptive_engine_presets.push(AdaptiveEnginePreset {
            name: "Invalid tuning".into(),
            adaptive_engine_process: process,
        });
        for settings in [root, battery, preset] {
            assert!(settings
                .validate(&WindowsIdentity)
                .unwrap_err()
                .contains(field));
            let raw = toml::to_string(&settings).unwrap();
            assert!(toml::from_str::<Settings>(&raw)
                .unwrap_err()
                .to_string()
                .contains(field));
        }
    }
}

#[test]
fn restraint_hold_times_round_trip_as_seconds_for_live_profiles_and_presets() {
    let mut settings = Settings::default();
    settings.adaptive_engine_process.minimum_restraint_time_ms = 2_100;
    let battery = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery.minimum_restraint_time_ms = 0;
    battery.maximum_restraint_time_ms = 4_501;
    settings.adaptive_engine_presets.push(AdaptiveEnginePreset {
        name: "Hold time tuning".into(),
        adaptive_engine_process: AdaptiveEngineProcessSettings {
            minimum_restraint_time_ms: 3_601_000,
            ..Default::default()
        },
    });

    let raw = toml::to_string(&settings).unwrap();
    let saved: toml::Value = toml::from_str(&raw).unwrap();
    let ac = &saved["adaptive_engine_process"];
    let battery = &saved["on_battery"]["adaptive_engine_process"];
    let preset = &saved["adaptive_engine_presets"][0]["adaptive_engine_process"];
    assert_eq!(ac["cpu_restraint_time_seconds"].as_float(), Some(2.1));
    assert_eq!(ac["maximum_restraint_time_seconds"].as_integer(), Some(0));
    assert_eq!(battery["cpu_restraint_time_seconds"].as_integer(), Some(0));
    assert_eq!(
        battery["maximum_restraint_time_seconds"].as_float(),
        Some(4.501)
    );
    assert_eq!(
        preset["cpu_restraint_time_seconds"].as_integer(),
        Some(3_601)
    );
    assert_eq!(
        preset["maximum_restraint_time_seconds"].as_integer(),
        Some(0)
    );
    assert_eq!(toml::from_str::<Settings>(&raw).unwrap(), settings);
}

#[test]
fn invalid_saved_restraint_hold_times_fail_to_parse() {
    let settings = toml::Value::try_from(AdaptiveEngineProcessSettings::default()).unwrap();
    for key in [
        "cpu_restraint_time_seconds",
        "maximum_restraint_time_seconds",
    ] {
        for value in [
            toml::Value::Integer(-1),
            toml::Value::Float(-0.001),
            toml::Value::Float(3.1001),
            toml::Value::Float(f64::NAN),
            toml::Value::Float(f64::INFINITY),
        ] {
            let mut saved = settings.clone();
            saved.as_table_mut().unwrap().insert(key.to_owned(), value);
            let raw = toml::to_string(&saved).unwrap();
            assert!(toml::from_str::<AdaptiveEngineProcessSettings>(&raw)
                .unwrap_err()
                .to_string()
                .contains("nonnegative seconds with millisecond precision"));
        }
    }
}

#[test]
fn load_and_import_normalize_saved_colors_without_rewriting_the_file() {
    let path = std::env::temp_dir().join(format!("winderust-palette-{}.toml", std::process::id()));
    let mut settings = Settings::default();
    settings.general.accent.source = crate::config::AccentColorSource::Custom;
    settings.general.accent.custom_color = 0xabcdef;
    settings.general.accent.adjust_for_contrast = false;
    settings.general.accent.custom_colors = vec![0xabcdef, 0xabcdef, 0x112233, 0xabcdef, 0x112233];
    let raw = toml::to_string_pretty(&settings).unwrap();
    fs::write(&path, &raw).unwrap();
    for parsed in [
        load_from_path(&path).unwrap(),
        import_toml_from(&path).unwrap(),
    ] {
        assert_eq!(
            parsed.general.accent.custom_colors,
            vec![0xabcdef, 0x112233]
        );
        assert_eq!(parsed.general.accent.custom_color, 0xabcdef);
        assert!(!parsed.general.accent.adjust_for_contrast);
        assert_eq!(
            parsed.general.accent.source,
            crate::config::AccentColorSource::Custom
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    fs::remove_file(path).unwrap();
    let empty: AccentSettings = toml::from_str("").unwrap();
    assert!(empty.adjust_for_contrast);
    assert!(empty.custom_colors.is_empty());
    assert!(toml::from_str::<AccentSettings>("custom_colors = [1, 'invalid']").is_err());
}

#[test]
fn omitted_adaptive_priority_options_use_behavior_preserving_defaults() {
    let defaults = AdaptiveEngineProcessSettings::default();
    let raw = toml::to_string(&defaults).unwrap();
    let raw = raw
        .lines()
        .filter(|line| {
            ![
                "process_priority_foreground_detection_enabled",
                "process_priority_visible_window_detection_enabled",
                "process_priority_preserve_",
                "memory_priority_foreground_detection_enabled",
                "memory_priority_visible_window_detection_enabled",
                "memory_priority_preserve_",
            ]
            .iter()
            .any(|key| line.starts_with(key))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let parsed: AdaptiveEngineProcessSettings = toml::from_str(&raw).unwrap();
    assert_eq!(parsed, defaults);
}

#[test]
fn efficiency_mode_rule_without_tiers_remains_an_exclusion() {
    let rule: EfficiencyModeRule = toml::from_str(
        r#"
            executable_path = "C:\\Apps\\legacy.exe"
        "#,
    )
    .expect("existing Efficiency Mode rule should parse");

    assert!(rule.enabled);
    assert_eq!(rule.focus_efficiency_mode, ProcessRuleMode::Disabled);
    assert_eq!(
        rule.visible_window_efficiency_mode,
        ProcessRuleMode::Disabled
    );
    assert_eq!(rule.background_efficiency_mode, ProcessRuleMode::Disabled);
}

#[test]
fn efficiency_mode_reads_only_its_current_section_on_both_profiles() {
    let mut settings = Settings::default();
    settings.efficiency_mode.enabled = true;
    settings
        .efficiency_mode
        .custom_rules
        .push(EfficiencyModeRule {
            enabled: true,
            selector: r"C:\Apps\worker.exe".into(),
            focus_efficiency_mode: ProcessRuleMode::Disabled,
            visible_window_efficiency_mode: ProcessRuleMode::Disabled,
            background_efficiency_mode: ProcessRuleMode::Enabled,
        });
    settings
        .battery_profile_mut()
        .efficiency_mode
        .background_efficiency_mode = false;
    let raw = toml::to_string_pretty(&settings).unwrap();
    assert!(raw.contains("[efficiency_mode]"));
    assert!(raw.contains("[on_battery.efficiency_mode]"));
    assert_eq!(toml::from_str::<Settings>(&raw).unwrap(), settings);

    let legacy = raw
        .replace("[efficiency_mode", "[background_efficiency")
        .replace(
            "[on_battery.efficiency_mode",
            "[on_battery.background_efficiency",
        );
    let parsed: Settings = toml::from_str(&legacy).unwrap();
    let mut defaults = settings;
    defaults.efficiency_mode = EfficiencyModeSettings::default();
    defaults.battery_profile_mut().efficiency_mode = EfficiencyModeSettings::default();
    assert_eq!(parsed, defaults);
}

#[test]
fn cpu_limiter_schema_defaults_rules_to_the_page_policy() {
    let defaults =
        toml::to_string_pretty(&Settings::default()).expect("default settings should serialize");
    assert!(defaults.contains("focus_allowed_cpu_time_percent = 100"));
    let raw = defaults.replace(
        "background_allowed_cpu_time_percent = 50\nrules = []",
        "background_allowed_cpu_time_percent = 50",
    );
    let raw = format!("{raw}\n[[cpu_limiter.rules]]\nexecutable_path = \"encoder.exe\"\n");

    let parsed: Settings = toml::from_str(&raw).expect("CPU Limiter settings should parse");
    let round_trip = toml::to_string_pretty(&parsed).expect("settings should serialize");

    assert!(round_trip.contains("[[cpu_limiter.rules]]"));
    assert!(round_trip.contains("focus_allowed_cpu_time_percent = 50"));
    assert!(round_trip.contains("visible_window_allowed_cpu_time_percent = 50"));
    assert!(round_trip.contains("background_allowed_cpu_time_percent = 50"));
    assert!(!round_trip
        .lines()
        .any(|line| line.trim_start().starts_with("allowed_cpu_time_percent =")));
    assert!(round_trip.contains("focus_mode = \"default\""));
    assert!(round_trip.contains("visible_window_mode = \"default\""));
    assert!(round_trip.contains("background_mode = \"default\""));
    assert!(parsed.cpu_limiter.rules[0].affinity_limit.is_none());
}

#[test]
fn cpu_limiter_tier_percentages_round_trip_at_boundaries() {
    let rule = CpuLimiterRule {
        enabled: true,
        selector: r"C:\Apps\encoder.exe".into(),
        focus_mode: ProcessRuleMode::Enabled,
        visible_window_mode: ProcessRuleMode::Enabled,
        background_mode: ProcessRuleMode::Enabled,
        focus_allowed_cpu_time_percent: 1,
        visible_window_allowed_cpu_time_percent: 50,
        background_allowed_cpu_time_percent: 100,
        affinity_limit: None,
    };

    let serialized = toml::to_string_pretty(&rule).expect("CPU Limiter rule should serialize");
    let parsed: CpuLimiterRule =
        toml::from_str(&serialized).expect("CPU Limiter rule should parse");

    assert_eq!(parsed, rule);
}

#[test]
fn cpu_limiter_rejects_invalid_cpu_time_in_both_profiles() {
    let rule: CpuLimiterRule = toml::from_str(r"executable_path = 'C:\Apps\encoder.exe'").unwrap();
    let mut settings = Settings::default();
    settings.cpu_limiter.rules.push(rule);
    settings
        .battery_profile_mut()
        .cpu_limiter
        .focus_allowed_cpu_time_percent = 1;
    let path = std::env::temp_dir().join(format!(
        "winderust-settings-cpu-limiter-{}.toml",
        std::process::id()
    ));
    write_toml_settings(&path, &settings).unwrap();
    assert_eq!(load_from_path(&path).unwrap(), settings);
    let saved = fs::read_to_string(&path).unwrap();
    let messages = ["en", "zh-TW"]
        .map(|locale| rust_i18n::t!("cpu_limiter.invalid_limit", locale = locale).into_owned());

    for (battery, value) in [(false, 0), (true, 101)] {
        for rule_value in [false, true] {
            let mut invalid = settings.clone();
            let profile = if battery {
                invalid.battery_profile_mut()
            } else {
                &mut invalid
            };
            if rule_value {
                profile.cpu_limiter.rules[0].background_allowed_cpu_time_percent = value;
            } else {
                profile.cpu_limiter.focus_allowed_cpu_time_percent = value;
            }

            let raw = toml::to_string(&invalid).unwrap();
            assert!(messages.contains(&parse_toml_settings(&path, &raw).unwrap_err()));
            let error = write_toml_settings(&path, &invalid).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(messages.contains(&error.to_string()));
            assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn cpu_limiter_affinity_limits_round_trip_and_validate_in_both_profiles() {
    use crate::config::CpuLimiterAffinityLimit;
    use crate::cpu_topology::test_selection;

    let mut rule: CpuLimiterRule =
        toml::from_str(r"executable_path = 'C:\Apps\encoder.exe'").unwrap();
    rule.focus_allowed_cpu_time_percent = 0;
    rule.background_allowed_cpu_time_percent = 101;
    rule.affinity_limit = Some(CpuLimiterAffinityLimit {
        trigger_percent: 25,
        sustain_seconds: 5,
        selection: test_selection(1),
    });
    let mut battery = Settings::default();
    battery.cpu_limiter.rules.push(rule);
    let settings = Settings {
        on_battery: Some(Box::new(battery)),
        ..Settings::default()
    };
    assert!(settings.validate(&WindowsIdentity).is_ok());

    let raw = toml::to_string_pretty(&settings).unwrap();
    let mut parsed: Settings = toml::from_str(&raw).unwrap();
    assert_eq!(parsed.on_battery, settings.on_battery);
    let rule = &mut parsed.on_battery.as_mut().unwrap().cpu_limiter.rules[0];
    rule.affinity_limit.as_mut().unwrap().sustain_seconds = 601;
    assert!(parsed.validate(&WindowsIdentity).is_err());
}

#[test]
fn only_missing_settings_use_defaults() {
    let path = std::env::temp_dir().join(format!(
        "winderust-settings-load-test-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);

    assert_eq!(load_from_path(&path).unwrap(), Settings::default());
    fs::write(&path, "invalid = [").unwrap();
    assert!(load_from_path(&path).is_err());

    fs::remove_file(path).unwrap();
}

#[test]
fn atomic_write_replaces_existing_file() {
    let path = std::env::temp_dir().join(format!(
        "winderust-atomic-write-test-{}.txt",
        std::process::id()
    ));
    fs::write(&path, "old").unwrap();

    write_bytes_atomically(&path, b"new").unwrap();

    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    fs::remove_file(path).unwrap();
}

#[test]
fn toml_round_trip_preserves_settings() {
    let mut adaptive_engine = AdaptiveEngineSettings::default();
    adaptive_engine.enabled = true;
    adaptive_engine.adaptive_processor_power_enabled = true;
    let processor_power_preset = crate::config::AdaptiveProcessorPowerPreset::capture(
        "Quiet power".into(),
        &adaptive_engine,
        crate::config::PowerSourceProfile::OnBattery,
    );
    let mut settings = Settings {
        adaptive_game_profiles: vec![crate::config::AdaptiveGameProfile {
            enabled: true,
            name: "Game".into(),
            executable_path: r"C:\Apps\Game.exe".into(),
            background_app_cpu_threshold_percent: 45,
            cpu_recovery_threshold_percent: 15,
        }],
        process_priority_at_launch: crate::config::ProcessPriorityAtLaunchSettings {
            rules: vec![crate::config::ProcessPriorityAtLaunchRule {
                executable_path: r"C:\Apps\Music.exe".into(),
                priority: Some(ProcessPrioritySetting::High),
                io_priority: Some(crate::config::ProcessIoPrioritySetting::VeryLow),
                memory_priority: Some(crate::config::ProcessMemoryPrioritySetting::Medium),
                enabled: true,
            }],
        },
        process_list: crate::config::ProcessListSettings {
            grouped: false,
            memory_percentage: true,
            hidden_columns: vec![crate::config::ProcessListColumn::SharedGpuMemory],
            priority_columns: crate::config::ProcessListColumn::PRIORITY.to_vec(),
            hidden_statuses: vec![crate::config::ProcessListStatus::Suspended],
        },
        general: GeneralSettings {
            enabled: false,
            startup_with_windows: true,
            start_minimized: true,
            hide_to_tray: true,
            allow_cross_session_process_control: false,
            windows_notifications: false,
            keep_running_notifications: false,
            check_for_updates: true,
            update_channel: crate::config::UpdateChannel::PreRelease,
            theme_mode: AppThemeMode::Dark,
            accent: AccentSettings::default(),
            language: AppLanguage::ZhTw,
            show_enabled_feature_counts: false,
            show_feature_status_on_cards: false,
            animation_mode: crate::config::AnimationMode::Off,
            pause_power_plan_switching_while_plugged_in: true,
            restore_previous_power_plan: true,
            search_shortcut: crate::config::SearchShortcut::default(),
            show_winderust_shortcut: None,
            feature_shortcuts: Default::default(),
            workspace_shortcuts: Default::default(),
            check_interval_ms: 2_500,
        },
        advanced: AdvancedSettings {
            action_log_mode: ActionLogMode::Error,
            execution_failure_suppression_threshold: 5,
            expose_all_priority_values: true,
            show_advanced_controls: true,
            process_guard: {
                let mut guard = crate::config::ProcessGuardSettings::default();
                guard.set_enabled("audiodg.exe", false);
                guard.set_enabled("RuntimeBroker.exe", false);
                guard
            },
        },
        adaptive_engine,
        adaptive_engine_presets: vec![AdaptiveEnginePreset {
            name: "Quiet work".to_owned(),
            adaptive_engine_process: AdaptiveEngineProcessSettings {
                limit_background_processors_during_restraint: true,
                ..Default::default()
            },
        }],
        adaptive_processor_power_presets: vec![processor_power_preset],
        by_activity: ByActivitySettings {
            enabled: true,
            idle_timeout_seconds: 12,
            switch_to_performance_on_resume: true,
            input_detection: InputDetectionSettings {
                keyboard: true,
                mouse: false,
                controller: true,
            },
            power_plans: PowerPlanSettings {
                power_save_guid: Some("activity-idle-guid".to_owned()),
                performance_guid: Some("activity-active-guid".to_owned()),
            },
        },
        by_focus: ByFocusSettings {
            enabled: true,
            rules: vec![
                ByFocusRule {
                    enabled: true,
                    name: "Game plan".to_owned(),
                    selector: crate::config::ExecutableSelector::ExactPath {
                        executable_path: "game.exe".to_owned(),
                    },
                    power_plan_guid: Some("gaming-guid".to_owned()),
                },
                ByFocusRule {
                    enabled: false,
                    name: "Backup plan".to_owned(),
                    selector: crate::config::ExecutableSelector::ExactPath {
                        executable_path: "backup\\tool.exe".to_owned(),
                    },
                    power_plan_guid: Some("backup-guid".to_owned()),
                },
            ],
        },
        by_time: ByTimeSettings {
            enabled: true,
            rules: vec![ByTimeRule {
                enabled: true,
                name: "Work hours".to_owned(),
                days: vec![WeekdaySetting::Mon, WeekdaySetting::Fri],
                start_time: "09:00".parse().unwrap(),
                end_time: "17:30".parse().unwrap(),
                power_plan_guid: Some("work-hours-guid".to_owned()),
            }],
        },
        by_cpu_load: ByCpuLoadSettings {
            enabled: true,
            rules: vec![ByCpuLoadRule {
                enabled: true,
                name: "Low CPU".to_owned(),
                comparison: CpuUsageComparison::AtOrBelow,
                threshold_percent: crate::config::CpuLoadPercent::new(18).unwrap(),
                upper_threshold_percent: None,
                duration_seconds: 45,
                stability: None,
                power_plan_guid: Some("low-cpu-guid".to_owned()),
                else_enabled: true,
                else_power_plan_guid: Some("normal-cpu-guid".to_owned()),
            }],
        },
        efficiency_mode: EfficiencyModeSettings {
            enabled: true,
            child_protection: Default::default(),
            foreground_detection_enabled: false,
            visible_window_detection_enabled: true,
            foreground_efficiency_mode: false,
            visible_window_efficiency_mode: false,
            background_efficiency_mode: true,
            custom_rules: vec![
                EfficiencyModeRule {
                    enabled: true,
                    selector: "mouse.exe".to_owned().into(),
                    focus_efficiency_mode: ProcessRuleMode::Disabled,
                    visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                    background_efficiency_mode: ProcessRuleMode::Disabled,
                },
                EfficiencyModeRule {
                    enabled: false,
                    selector: "comma,app.exe".to_owned().into(),
                    focus_efficiency_mode: ProcessRuleMode::Disabled,
                    visible_window_efficiency_mode: ProcessRuleMode::Disabled,
                    background_efficiency_mode: ProcessRuleMode::Disabled,
                },
            ],
        },
        app_suspension: AppSuspensionSettings {
            enabled: true,
            background_delay_seconds: 120,
            suspend_visible_window_apps: true,
            suspend_background_apps: false,
            temporary_thaw_enabled: true,
            temporary_thaw_interval_seconds: 600,
            temporary_thaw_duration_seconds: 15,
            network_wake_enabled: true,
            network_wake_duration_seconds: 20,
            audio_wake_enabled: true,
            audio_wake_duration_seconds: 8,
            suspendable_apps: vec![
                AppSuspensionRule {
                    enabled: true,
                    selector: "chat.exe".to_owned().into(),
                    window_policy: Some(crate::config::AppSuspensionWindowPolicy::default()),
                    network_wake_enabled: true,
                    audio_wake_enabled: true,
                    network_download_threshold_bytes: 1,
                    network_download_threshold_unit: NetworkThresholdUnit::Bytes,
                    network_upload_threshold_bytes: 0,
                    network_upload_threshold_unit: NetworkThresholdUnit::Bytes,
                },
                AppSuspensionRule {
                    enabled: false,
                    selector: "comma,app.exe".to_owned().into(),
                    window_policy: None,
                    network_wake_enabled: false,
                    audio_wake_enabled: false,
                    network_download_threshold_bytes: 1,
                    network_download_threshold_unit: NetworkThresholdUnit::Bytes,
                    network_upload_threshold_bytes: 0,
                    network_upload_threshold_unit: NetworkThresholdUnit::Bytes,
                },
            ],
        },
        cpu_sets_soft: CpuAllocationSettings {
            enabled: true,
            rules: vec![
                CpuAllocationRule {
                    enabled: true,
                    selector: "backup.exe".into(),
                    focus_selection: crate::cpu_topology::test_selection(0b1111),
                    visible_window_selection: crate::cpu_topology::test_selection(0b0111),
                    background_selection: crate::cpu_topology::test_selection(0b0011),
                },
                CpuAllocationRule {
                    enabled: false,
                    selector: "indexer.exe".into(),
                    focus_selection: crate::cpu_topology::test_selection(0b1111),
                    visible_window_selection: crate::cpu_topology::test_selection(0b1100),
                    background_selection: crate::cpu_topology::test_selection(0b1000),
                },
            ],
        },
        processor_affinity_hard: CpuAllocationSettings {
            enabled: true,
            rules: vec![CpuAllocationRule {
                enabled: true,
                selector: "game.exe".into(),
                focus_selection: crate::cpu_topology::test_selection(0b1111),
                visible_window_selection: crate::cpu_topology::test_selection(0b0111),
                background_selection: crate::cpu_topology::test_selection(0b0101),
            }],
        },
        cpu_allocation_presets: vec![CpuAllocationPreset {
            name: "Performance cores".to_owned(),
            selection: crate::cpu_topology::test_selection(0b0101),
        }],
        advanced_power_plan_tuning_presets: vec![AdvancedPowerPlanTuningPreset {
            name: "Plugged in performance".to_owned(),
            values: crate::power::plan::ProcessorPowerValues {
                core_parking_min: 100,
                performance_min: 100,
                performance_max: 100,
                boost_policy: 100,
                boost_mode: crate::power::plan::ProcessorBoostMode::Aggressive,
            }
            .into(),
        }],
        cpu_limiter: CpuLimiterSettings {
            enabled: true,
            focus_allowed_cpu_time_percent: 100,
            visible_window_allowed_cpu_time_percent: 50,
            background_allowed_cpu_time_percent: 50,
            rules: vec![CpuLimiterRule {
                enabled: true,
                selector: "encoder.exe".into(),
                focus_mode: ProcessRuleMode::Disabled,
                visible_window_mode: ProcessRuleMode::Disabled,
                background_mode: ProcessRuleMode::Enabled,
                focus_allowed_cpu_time_percent: 35,
                visible_window_allowed_cpu_time_percent: 35,
                background_allowed_cpu_time_percent: 35,
                affinity_limit: None,
            }],
        },
        by_running_app: ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: "Game performance".to_owned(),
                selector: crate::config::ExecutableSelector::ExactPath {
                    executable_path: "game.exe".into(),
                },
                power_plan_guid: Some("gaming-guid".to_owned()),
            }],
        },
        adaptive_engine_process: AdaptiveEngineProcessSettings {
            process_priority_enabled: true,
            process_priority_foreground_detection_enabled: true,
            process_priority_visible_window_detection_enabled: true,
            process_priority_preserve_foreground: false,
            process_priority_preserve_visible_window: false,
            process_priority_preserve_background: false,
            background_efficiency_enabled: true,
            focus_process_background_efficiency_override_enabled: true,
            visible_window_background_efficiency_override_enabled: true,
            focus_process_background_efficiency_mode: false,
            visible_window_background_efficiency_mode: false,
            background_efficiency_mode: true,
            focus_process_priority: ProcessPrioritySetting::AboveNormal,
            background_priority: ProcessPrioritySetting::BelowNormal,
            visible_window_priority: ProcessPrioritySetting::Normal,
            io_priority: IoPrioritySettings::default(),
            thread_priority: crate::config::ThreadPrioritySettings::default(),
            dynamic_priority_boost: DynamicPriorityBoostSettings::default(),
            gpu_priority: GpuPrioritySettings::default(),
            memory_priority_enabled: true,
            memory_priority_foreground_detection_enabled: true,
            memory_priority_visible_window_detection_enabled: true,
            memory_priority_preserve_foreground: true,
            memory_priority_preserve_visible_window: true,
            memory_priority_preserve_background: true,
            focus_process_memory_priority: ProcessMemoryPrioritySetting::Normal,
            visible_window_memory_priority: ProcessMemoryPrioritySetting::Medium,
            background_memory_priority: ProcessMemoryPrioritySetting::Low,
            cpu_pressure_restraint_enabled: true,
            limit_background_processors_enabled: true,
            limit_background_processors_during_restraint: true,
            dynamic_resource_zones_enabled: true,
            dynamic_resource_zone_settings: Default::default(),
            cpu_allocation_method: CpuAllocationMethod::ReduceAffinity,
            preserve_custom_affinity: true,
            restore_child_affinity: true,
            restore_affinity_before_managed_restart: true,
            processors_to_remove: ADAPTIVE_AFFINITY_REMOVAL_MAX,
            background_processor_selection: BackgroundProcessorSelection::Custom,
            processor_limit_percent: 50,
            specific_processors: crate::cpu_topology::test_selection(0b101),
            pressure_source: AdaptivePressureSource::Both,
            exclude_service_hosts: true,
            foreground_or_system_cpu_threshold_percent: 70,
            foreground_cpu_threshold_percent: Some(35),
            background_app_cpu_threshold_percent: 25,
            cpu_recovery_threshold_percent: 5,
            reaction_time_ms: 750,
            restraint_trigger_time_ms: 2_700,
            pause_restraint_when_idle: true,
            restraint_idle_timeout_seconds: 120,
            restraint_priority: AdaptiveRestraintPriority::Idle,
            restraint_io_priority: AdaptiveRestraintIoPriority::Low,
            restraint_energy_efficient_scheduling: true,
            protect_focused_app: false,
            protect_focused_children: false,
            protect_non_normal_priority: false,
            minimum_restraint_time_ms: 4_000,
            maximum_restraint_time_ms: crate::config::ADAPTIVE_RESTRAINT_MAX_TIME_MS,
            cpu_recovery_time_seconds: 10,
            maximum_restrained_apps: 6,
            custom_rules: vec![AdaptiveEngineExclusionRule::exact_path(
                r"C:\Games\game.exe",
            )],
        },
        process_priority: ProcessPrioritySettings {
            enabled: true,
            child_protection: crate::config::PriorityChildProtectionSettings {
                focused_app_children: false,
                visible_window_app_children: true,
            },
            foreground_detection_enabled: true,
            foreground_priority: ProcessPrioritySetting::Default,
            visible_window_detection_enabled: true,
            visible_window_priority: ProcessPrioritySetting::Normal,
            background_priority: ProcessPrioritySetting::BelowNormal,
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "backup.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        thread_priority: crate::config::ThreadPrioritySettings::default(),
        dynamic_priority_boost: DynamicPriorityBoostSettings {
            enabled: true,
            child_protection: Default::default(),
            foreground_detection_enabled: true,
            foreground_boost: ProcessDynamicPriorityBoostSetting::Default,
            visible_window_detection_enabled: true,
            visible_window_boost: ProcessDynamicPriorityBoostSetting::Enabled,
            background_boost: ProcessDynamicPriorityBoostSetting::Disabled,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "backup.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        io_priority: IoPrioritySettings {
            enabled: true,
            child_protection: Default::default(),
            foreground_detection_enabled: true,
            foreground_priority: ProcessIoPrioritySetting::Normal,
            visible_window_detection_enabled: true,
            visible_window_priority: ProcessIoPrioritySetting::Low,
            background_priority: ProcessIoPrioritySetting::VeryLow,
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "backup.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        gpu_priority: GpuPrioritySettings {
            enabled: true,
            child_protection: Default::default(),
            foreground_detection_enabled: true,
            foreground_priority: ProcessGpuPrioritySetting::AboveNormal,
            visible_window_detection_enabled: true,
            visible_window_priority: ProcessGpuPrioritySetting::Normal,
            background_priority: ProcessGpuPrioritySetting::BelowNormal,
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "render.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        memory_priority: MemoryPrioritySettings {
            enabled: true,
            child_protection: Default::default(),
            foreground_detection_enabled: true,
            foreground_priority: ProcessMemoryPrioritySetting::Default,
            visible_window_detection_enabled: true,
            visible_window_priority: ProcessMemoryPrioritySetting::Medium,
            background_priority: ProcessMemoryPrioritySetting::Low,
            preserve_foreground_priority: true,
            preserve_visible_window_priority: true,
            preserve_background_priority: true,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "backup.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        timer_resolution: TimerResolutionSettings {
            enabled: true,
            desired_100ns: 10_000,
            rules: vec![TimerResolutionRule {
                enabled: true,
                selector: "game.exe".to_owned().into(),
                desired_100ns: 20_000,
            }],
        },
        sleep_prevention: crate::config::SleepPreventionSettings {
            enabled: true,
            rules: vec![crate::config::SleepPreventionRule {
                enabled: true,
                selector: r"C:\Apps\encoder.exe".into(),
                keep_display_on: true,
            }],
        },
        resource_thresholds: crate::config::ResourceThresholdsSettings::default(),
        keep_running: crate::config::KeepRunningSettings {
            enabled: true,
            rules: vec![crate::config::KeepRunningRule {
                enabled: true,
                notify: true,
                selector: r"C:\Apps\keeper.exe".into(),
                launch_path: None,
                arguments: r#"--document "C:\Documents\notes.txt""#.into(),
            }],
        },
        instance_limits: crate::config::InstanceLimitsSettings {
            enabled: true,
            notify: false,
            rules: vec![crate::config::InstanceLimitsRule::new(
                r"C:\Apps\app.exe".into(),
            )],
        },
        instance_balancing: crate::config::InstanceBalancingSettings {
            enabled: true,
            rules: vec![crate::config::InstanceBalancingRule {
                enabled: true,
                selector: r"C:\Apps\app.exe".into(),
            }],
        },
        memory_trim: MemoryTrimSettings {
            enabled: true,
            exclude_foreground: false,
            exclude_visible_windows: true,
            system_memory_load_threshold_percent: 80,
            process_working_set_threshold_mb: 512,
            process_idle_seconds: 300,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: "keep.exe".to_owned().into(),
                ..Default::default()
            }],
        },
        on_battery: None,
    };
    settings
        .battery_profile_mut()
        .memory_trim
        .system_memory_load_threshold_percent = 72;
    settings.battery_profile_mut().sleep_prevention.enabled = false;
    let battery_restraint = &mut settings.battery_profile_mut().adaptive_engine_process;
    battery_restraint.pressure_source = AdaptivePressureSource::System;
    battery_restraint.foreground_cpu_threshold_percent = Some(50);
    battery_restraint.exclude_service_hosts = false;
    battery_restraint.restraint_priority = AdaptiveRestraintPriority::BelowNormal;
    battery_restraint.restraint_io_priority = AdaptiveRestraintIoPriority::VeryLow;
    battery_restraint.restraint_energy_efficient_scheduling = false;
    battery_restraint.maximum_restraint_time_ms = battery_restraint.minimum_restraint_time_ms;
    battery_restraint.cpu_allocation_method = CpuAllocationMethod::ProcessorAffinityHard;
    battery_restraint.preserve_custom_affinity = false;
    battery_restraint.processors_to_remove = 1;

    settings.sync_shared_settings_to_battery();
    for mode in AppThemeMode::ALL {
        settings.general.theme_mode = mode;
        let raw = toml::to_string_pretty(&settings).expect("settings should serialize");
        assert!(raw.contains("show_enabled_feature_counts_in_sidebar = false"));
        let parsed: Settings = toml::from_str(&raw).expect("TOML should parse");

        assert_eq!(parsed, settings);
        let battery = parsed.battery_profile();
        assert_eq!(battery.resource_thresholds, parsed.resource_thresholds);
        assert_eq!(battery.memory_trim, parsed.memory_trim);
        assert_eq!(battery.keep_running, parsed.keep_running);
        assert_eq!(battery.sleep_prevention, parsed.sleep_prevention);
        assert_eq!(battery.instance_limits, parsed.instance_limits);
        assert_eq!(battery.app_suspension, parsed.app_suspension);
    }
}

#[test]
fn adaptive_engine_presets_store_only_process_tuning() {
    let mut settings = Settings::default();
    settings.adaptive_engine_presets.push(AdaptiveEnginePreset {
        name: "Quiet work".into(),
        adaptive_engine_process: AdaptiveEngineProcessSettings::default(),
    });
    let file = toml::Value::try_from(&settings).unwrap();
    let preset = file["adaptive_engine_presets"][0].as_table().unwrap();
    assert_eq!(preset.len(), 2);
    assert_eq!(preset["name"].as_str(), Some("Quiet work"));
    assert!(preset.contains_key("adaptive_engine_process"));
    assert_eq!(file.clone().try_into::<Settings>().unwrap(), settings);

    let live_power = &file["adaptive_engine"];
    for (key, value) in [
        ("processor_power_policy_enabled", true.into()),
        (
            "base_processor_policy",
            live_power["base_processor_policy"].clone(),
        ),
        (
            "background_pressure_profile",
            live_power["background_pressure_profile"].clone(),
        ),
        (
            "focus_and_launch_profile",
            live_power["focus_and_launch_profile"].clone(),
        ),
    ] {
        let mut old_file = file.clone();
        old_file["adaptive_engine_presets"][0]
            .as_table_mut()
            .unwrap()
            .insert(key.into(), value);
        assert!(old_file
            .try_into::<Settings>()
            .unwrap_err()
            .to_string()
            .contains(key));
    }
}

#[test]
fn saved_adaptive_power_tuning_does_not_enable_the_independent_policy() {
    let mut settings = Settings::default();
    settings.adaptive_engine.enabled = true;
    settings
        .adaptive_engine
        .base_processor_policy
        .performance_max = 83;
    settings
        .adaptive_engine
        .background_pressure_profile
        .ac_policy = 61;
    settings
        .battery_profile_mut()
        .adaptive_engine
        .focus_and_launch_profile
        .battery_policy = 38;
    let mut file = toml::Value::try_from(&settings).unwrap();
    let old_adaptive = |source: &mut toml::Value| {
        let table = source["adaptive_engine"].as_table_mut().unwrap();
        table.remove("adaptive_processor_power_enabled");
        table.insert("processor_power_policy_enabled".into(), true.into());
    };
    old_adaptive(&mut file);
    old_adaptive(&mut file["on_battery"]);

    let loaded: Settings = file.try_into().unwrap();
    assert_eq!(loaded, settings);
    let saved = toml::to_string(&loaded).unwrap();
    assert!(!saved.contains("processor_power_policy_enabled"));
}

#[test]
fn priority_default_selections_round_trip() {
    let mut settings = Settings::default();
    settings.io_priority.enabled = true;
    settings.io_priority.background_priority = ProcessIoPrioritySetting::Default;
    settings.gpu_priority.enabled = true;
    settings.gpu_priority.foreground_priority = ProcessGpuPrioritySetting::Default;
    settings.memory_priority.enabled = true;
    settings.memory_priority.foreground_priority = ProcessMemoryPrioritySetting::Default;

    let raw = toml::to_string_pretty(&settings).expect("settings should serialize");
    assert!(raw.contains("background_priority = \"default\""));
    assert!(raw.contains("foreground_priority = \"default\""));

    let parsed: Settings = toml::from_str(&raw).expect("TOML should parse");

    assert_eq!(
        parsed.io_priority.background_priority,
        ProcessIoPrioritySetting::Default
    );
    assert_eq!(
        parsed.gpu_priority.foreground_priority,
        ProcessGpuPrioritySetting::Default
    );
    assert_eq!(
        parsed.memory_priority.foreground_priority,
        ProcessMemoryPrioritySetting::Default
    );
}

#[test]
fn retired_adaptive_engine_schema_is_rejected() {
    let raw =
        toml::to_string_pretty(&Settings::default()).expect("default settings should serialize");

    assert!(raw.contains("[adaptive_engine.base_processor_policy]"));
    assert!(!raw.contains("processor_policy_values"));

    let old_processor_policy = raw.replace(
        "adaptive_engine.base_processor_policy",
        "adaptive_engine.processor_power_policy_values",
    );
    assert!(toml::from_str::<Settings>(&old_processor_policy).is_err());

    let removed_adaptive_engine_process_schema = raw.replacen(
        "[adaptive_engine_process]",
        "[adaptive_engine_process]\nlower_background_io_priority_enabled = true\nlower_background_io_priority = \"very_low\"",
        1,
    );
    assert!(toml::from_str::<Settings>(&removed_adaptive_engine_process_schema).is_err());

    let removed_adaptive_engine_process_gate = raw.replacen(
        "[adaptive_engine_process]",
        "[adaptive_engine_process]\nenabled = true",
        1,
    );
    assert!(toml::from_str::<Settings>(&removed_adaptive_engine_process_gate).is_err());

    let old_restriction_mode = raw.replace(
        "cpu_allocation_method = \"cpu_sets_soft\"",
        concat!("cpu_allocation_method = \"soft", "_cpu_sets\""),
    );
    assert!(toml::from_str::<Settings>(&old_restriction_mode).is_err());

    let old_auto_priority = raw.replace(
        "focus_process_priority = \"above_normal\"",
        "focus_process_priority = \"auto\"",
    );
    assert!(toml::from_str::<Settings>(&old_auto_priority).is_err());

    let old_process_priority_toggle = raw.replace(
        "process_priority_enabled = true",
        "lower_background_apps = true",
    );
    assert!(toml::from_str::<Settings>(&old_process_priority_toggle).is_err());

    let old_pressure_toggle = raw.replace(
        "cpu_pressure_restraint_enabled = false",
        "adaptive_engine_process_enabled = false",
    );
    assert!(toml::from_str::<Settings>(&old_pressure_toggle).is_err());
}

#[test]
fn process_custom_priority_overrides_round_trip_with_their_semantics() {
    let rule = ProcessExclusionRule {
        enabled: true,
        selector: r"C:\Apps\worker.exe".to_owned().into(),
        process_foreground_priority: Some(ProcessPrioritySetting::AboveNormal),
        process_visible_window_priority: Some(ProcessPrioritySetting::Normal),
        process_background_priority: Some(ProcessPrioritySetting::BelowNormal),
        thread_foreground_priority: Some(ProcessThreadPrioritySetting::Highest),
        thread_visible_window_priority: Some(ProcessThreadPrioritySetting::AboveNormal),
        thread_background_priority: Some(ProcessThreadPrioritySetting::Lowest),
        dynamic_priority_boost_foreground: Some(ProcessDynamicPriorityBoostSetting::Enabled),
        dynamic_priority_boost_visible_window: Some(ProcessDynamicPriorityBoostSetting::Default),
        dynamic_priority_boost_background: Some(ProcessDynamicPriorityBoostSetting::Disabled),
        io_foreground_priority: Some(ProcessIoPrioritySetting::Normal),
        io_visible_window_priority: Some(ProcessIoPrioritySetting::Low),
        io_background_priority: Some(ProcessIoPrioritySetting::VeryLow),
        gpu_foreground_priority: Some(ProcessGpuPrioritySetting::AboveNormal),
        gpu_visible_window_priority: Some(ProcessGpuPrioritySetting::Normal),
        gpu_background_priority: Some(ProcessGpuPrioritySetting::Idle),
        memory_foreground_priority: Some(ProcessMemoryPrioritySetting::Normal),
        memory_visible_window_priority: Some(ProcessMemoryPrioritySetting::Medium),
        memory_background_priority: Some(ProcessMemoryPrioritySetting::VeryLow),
    };
    let settings = Settings {
        process_priority: ProcessPrioritySettings {
            exclusions: vec![rule.clone()],
            ..Default::default()
        },
        thread_priority: ThreadPrioritySettings {
            exclusions: vec![rule.clone()],
            ..Default::default()
        },
        dynamic_priority_boost: DynamicPriorityBoostSettings {
            exclusions: vec![rule.clone()],
            ..Default::default()
        },
        io_priority: IoPrioritySettings {
            exclusions: vec![rule.clone()],
            ..Default::default()
        },
        gpu_priority: GpuPrioritySettings {
            exclusions: vec![rule.clone()],
            ..Default::default()
        },
        memory_priority: MemoryPrioritySettings {
            exclusions: vec![rule],
            ..Default::default()
        },
        ..Settings::default()
    };

    let raw = toml::to_string_pretty(&settings).expect("settings should serialize");
    let parsed: Settings = toml::from_str(&raw).expect("TOML should parse");

    assert_eq!(parsed, settings);
    assert_eq!(
        parsed
            .process_priority
            .override_for(r"c:/apps/WORKER.exe", true, false, &WindowsIdentity),
        PriorityOverride::Value(ProcessPrioritySetting::AboveNormal)
    );
    assert_eq!(
        parsed
            .thread_priority
            .override_for(r"c:/apps/WORKER.exe", false, true, &WindowsIdentity),
        PriorityOverride::Value(ProcessThreadPrioritySetting::AboveNormal)
    );
    assert_eq!(
        parsed
            .thread_priority
            .override_for(r"c:/apps/WORKER.exe", false, false, &WindowsIdentity),
        PriorityOverride::Value(ProcessThreadPrioritySetting::Lowest)
    );
    assert_eq!(
        parsed.dynamic_priority_boost.override_for(
            r"c:/apps/WORKER.exe",
            true,
            false,
            &WindowsIdentity
        ),
        PriorityOverride::Value(ProcessDynamicPriorityBoostSetting::Enabled)
    );
    assert_eq!(
        parsed
            .io_priority
            .override_for(r"c:/apps/WORKER.exe", false, false, &WindowsIdentity),
        PriorityOverride::Value(ProcessIoPrioritySetting::VeryLow)
    );
    assert_eq!(
        parsed
            .gpu_priority
            .override_for(r"c:/apps/WORKER.exe", true, false, &WindowsIdentity),
        PriorityOverride::Value(ProcessGpuPrioritySetting::AboveNormal)
    );
    assert_eq!(
        parsed
            .memory_priority
            .override_for(r"c:/apps/WORKER.exe", false, false, &WindowsIdentity),
        PriorityOverride::Value(ProcessMemoryPrioritySetting::VeryLow)
    );
}

#[test]
fn toml_export_uses_toml_extension() {
    let filename = default_export_toml_filename();

    assert!(filename.starts_with(&format!("winderust_{}_", env!("CARGO_PKG_VERSION"))));
    assert!(filename.ends_with(".toml"));
}
