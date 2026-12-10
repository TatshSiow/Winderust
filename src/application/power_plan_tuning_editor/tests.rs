use super::*;

fn test_settings() -> SettingsEditor {
    SettingsEditor::with_settings(crate::config::Settings::default())
}

fn saved_presets(settings: &SettingsEditor) -> &[AdvancedPowerPlanTuningPreset] {
    &settings.global().advanced_power_plan_tuning_presets
}

#[test]
fn energy_preference_is_reviewed_per_source_and_preset_can_keep_current() {
    let preset = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    let mut readback =
        AdvancedPowerPlanTuningReadback::from(AdvancedPowerPlanTuningSourceValues::same(preset));
    let initial = 45.try_into().unwrap();
    readback.ac.energy_performance_preference = PowerSettingReadback::Known(initial);
    readback.battery.energy_performance_preference = PowerSettingReadback::Missing;
    let mut editor = Editor::default();
    editor.set_readback(Some(readback));
    let mut settings = test_settings();

    editor.update(
        &mut settings,
        &[],
        Message::ValueText(Source::Battery, Field::EnergyPreference, "65".into()),
    );
    assert_eq!(editor.values, Some(readback.writable()));
    editor.update(
        &mut settings,
        &[],
        Message::ValueText(Source::Ac, Field::EnergyPreference, "65".into()),
    );
    assert!(editor.dirty);
    let staged = editor.values.unwrap().ac;
    assert_eq!(preset_values(preset, staged), staged);
    let requested = ApplyReview::request(readback, editor.values.unwrap());
    let actual = readback.with_requested(requested);
    assert_eq!(
        readback_changes(readback, actual, Source::Ac).collect::<Vec<_>>(),
        [(ENERGY_PREFERENCE_LABEL, "45%".into(), "65%".into())]
    );
    assert_eq!(actual.battery, readback.battery);
    assert!(RestorePoint::capture(readback, actual).is_some());

    editor.update(
        &mut settings,
        &[],
        Message::OpenPreset(Source::Ac, PresetTarget::Custom(None)),
    );
    editor.update(
        &mut settings,
        &[],
        Message::PresetValueText(Field::EnergyPreference, String::new()),
    );
    assert!(editor
        .preset
        .as_ref()
        .unwrap()
        .values
        .energy_performance_preference
        .is_none());
}

#[test]
fn inverted_processor_ranges_block_review_until_corrected() {
    for source in [Source::Ac, Source::Battery] {
        let plans = [tuning_retry_plan()];
        let (service, store) = AdvancedPowerPlanTuningService::fake(tuning_retry_baseline());
        let mut editor = Editor {
            service,
            ..Default::default()
        };
        editor.ensure_plan(&plans);
        let mut settings = test_settings();
        for (field, value) in [(Field::Minimum, "90"), (Field::Maximum, "10")] {
            editor.update(
                &mut settings,
                &plans,
                Message::ValueText(source, field, value.into()),
            );
        }
        assert_eq!(
            editor.review_apply(&plans, ApplyOrigin::Save),
            Err(processor_range_error(90))
        );
        for profile in [Source::Ac, Source::Battery] {
            assert_eq!(editor.invalid_profile(profile), profile == source);
        }
        assert!(editor.review.is_none());
        editor.update(
            &mut settings,
            &plans,
            Message::ValueText(source, Field::Maximum, "90".into()),
        );
        assert!(!editor.invalid_profile(source));
        assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_ok());
        assert!(store.requests().is_empty());
    }
}

#[test]
fn power_source_controls_preserve_independent_drafts() {
    let mut editor = Editor::default();
    editor.set_readback(Some(tuning_retry_baseline()));
    let mut settings = test_settings();
    for message in [
        Message::ValueText(Source::Ac, Field::Parking, "43".into()),
        Message::ValueText(Source::Battery, Field::Boost, "101".into()),
    ] {
        editor.update(&mut settings, &[], message);
    }
    assert_eq!(editor.values.unwrap().ac.processor.core_parking_min, 43);
    assert_eq!(
        editor.invalid_percentages[Source::Battery as usize].draft(Field::Boost),
        Some("101")
    );
    assert!(!editor.invalid_percentages[Source::Ac as usize].any());
    assert!(editor.validation_error().is_some());
}

#[test]
fn invalid_percentages_block_review_and_confirmation_until_resolved_or_reset() {
    let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    let current: AdvancedPowerPlanTuningReadback =
        AdvancedPowerPlanTuningSourceValues::same(values).into();
    let mut editor = Editor {
        target: Some("missing-plan".into()),
        readback: Some(current),
        values: Some(current.writable()),
        ..Default::default()
    };
    let mut settings = test_settings();
    editor.update(
        &mut settings,
        &[],
        Message::ValueText(Source::Ac, Field::Parking, "".into()),
    );
    editor.update(
        &mut settings,
        &[],
        Message::ValueText(Source::Battery, Field::Boost, "101".into()),
    );
    editor.ensure_plan(&[]);
    assert!(
        editor.has_invalid_inputs(),
        "navigation must preserve the draft"
    );
    assert!(!editor.dirty);
    assert_eq!(editor.values, Some(current.writable()));
    assert_eq!(
        editor.invalid_percentages[0].draft(Field::Parking),
        Some("")
    );
    let error = t!("processor_power.invalid_percentage").to_string();
    assert_eq!(
        editor.review_apply(&[], ApplyOrigin::Save),
        Err(error.clone())
    );
    editor.review = Some(ApplyReview {
        guid: "missing-plan".into(),
        name: "Fixture".into(),
        current,
        requested: current.writable(),
        origin: ApplyOrigin::Save,
    });
    assert!(!editor.confirm_apply(&[]));
    assert!(editor.review.is_none());
    assert_eq!(editor.status(), error);
    editor.update(
        &mut settings,
        &[],
        Message::ValueText(Source::Ac, Field::Parking, "0".into()),
    );
    assert!(!editor.invalid_percentages[0].any());
    assert!(editor.invalid_percentages[1].any());
    assert!(!editor.invalid_profile(Source::Ac));
    assert!(editor.invalid_profile(Source::Battery));
    editor.update(
        &mut settings,
        &[],
        Message::Load(Source::Battery, PresetChoice("Balanced".into(), values)),
    );
    assert!(!editor.has_invalid_inputs());
    let invalidate = |editor: &mut Editor| {
        editor.update(
            &mut test_settings(),
            &[],
            Message::ValueText(Source::Ac, Field::Parking, "".into()),
        );
    };
    invalidate(&mut editor);
    editor.discard_editor();
    assert!(!editor.has_invalid_inputs());
    invalidate(&mut editor);
    editor.set_readback(Some(current));
    assert!(!editor.has_invalid_inputs());
    invalidate(&mut editor);
    editor.refresh(&[]);
    assert!(editor.has_invalid_inputs());
    assert_eq!(editor.target.as_deref(), Some("missing-plan"));
    assert_eq!(editor.readback, Some(current));
    assert_eq!(editor.values, Some(current.writable()));
    assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
    editor.discard_values(&[]);
    assert!(!editor.has_invalid_inputs());
    assert!(editor.values.is_none());
    assert!(editor.target.is_none());
}

#[test]
fn invalid_preset_values_refuse_save_without_changing_the_page_draft() {
    let mut editor = Editor::default();
    let mut settings = test_settings();
    editor.update(
        &mut settings,
        &[],
        Message::OpenPreset(Source::Ac, PresetTarget::Custom(None)),
    );
    editor.update(&mut settings, &[], Message::PresetName("Fixture".into()));
    editor.invalid_percentages[0].edit(Field::Parking, "".into());
    editor.update(
        &mut settings,
        &[],
        Message::PresetValueText(Field::Boost, "".into()),
    );
    editor.update(&mut settings, &[], Message::SavePreset);
    assert!(saved_presets(&settings).is_empty());
    assert!(editor.preset.is_some());
    for (field, value) in [
        (Field::Boost, "80"),
        (Field::Minimum, "25"),
        (Field::Maximum, "10"),
    ] {
        editor.update(
            &mut settings,
            &[],
            Message::PresetValueText(field, value.into()),
        );
    }
    editor.update(&mut settings, &[], Message::SavePreset);
    assert!(saved_presets(&settings).is_empty());
    assert_eq!(
        editor
            .preset
            .as_ref()
            .unwrap()
            .values
            .processor
            .performance_max,
        10
    );
    editor.update(
        &mut settings,
        &[],
        Message::PresetValueText(Field::Minimum, "10".into()),
    );
    editor.update(&mut settings, &[], Message::SavePreset);
    assert_eq!(
        saved_presets(&settings)[0].values.processor.boost_policy,
        80
    );
    assert_eq!(
        saved_presets(&settings)[0].values.processor.performance_min,
        10
    );
    assert_eq!(
        saved_presets(&settings)[0].values.processor.performance_max,
        10
    );
    assert!(
        editor.has_invalid_inputs(),
        "preset Save must leave the page draft alone"
    );
}

#[test]
fn readback_details_include_requested_values_and_exact_restore_differences() {
    let values = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    let mut previous: AdvancedPowerPlanTuningReadback = values.into();
    previous.ac.scheduling_policy = PowerSettingReadback::Unknown(30);
    let mut actual = previous;
    actual.ac.scheduling_policy = PowerSettingReadback::Unknown(31);
    actual.battery.processor.boost_mode = PowerSettingReadback::Unreadable;

    let battery_difference = t!(
        "processor_power.readback_difference",
        source = t!("power_source.on_battery"),
        setting = t!("processor_power.boost_mode"),
        requested = BoostChoice(ProcessorBoostMode::Enabled).to_string(),
        actual = t!("processor_power.setting_unreadable"),
    );
    let mut apply = String::from("Write failed");
    append_readback_differences(&mut apply, actual.with_requested(values), actual);
    assert_eq!(apply, format!("Write failed\n{battery_difference}"));

    let ac_difference = t!(
        "processor_power.readback_difference",
        source = t!("power_source.plugged_in"),
        setting = t!("processor_power.scheduling_policy"),
        requested = t!("processor_power.setting_unknown", value = 30),
        actual = t!("processor_power.setting_unknown", value = 31),
    );
    let mut restore = t!("processor_power.restore_not_verified").to_string();
    append_readback_differences(&mut restore, previous, actual);
    assert_eq!(
        restore,
        format!(
            "{}\n{ac_difference}\n{battery_difference}",
            t!("processor_power.restore_not_verified")
        ),
    );
}

#[test]
fn review_shows_only_normalized_changes_for_each_power_source() {
    let mut current = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    current.ac.processor.performance_max = 70;
    current.battery.short_scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
    let mut draft = current;
    draft.ac.processor.performance_min = 80;
    draft.ac.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
    draft.battery.processor.boost_policy = 35;
    draft.battery.processor.boost_mode = Some(ProcessorBoostMode::Disabled);
    draft.battery.short_scheduling_policy = Some(ProcessorSchedulingPolicy::AllProcessors);
    let mut current: AdvancedPowerPlanTuningReadback = current.into();
    current.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
    current.ac.processor.boost_mode = PowerSettingReadback::Unreadable;
    let review = ApplyReview {
        guid: "plan".into(),
        name: "Balanced".into(),
        current,
        requested: ApplyReview::request(current, draft),
        origin: ApplyOrigin::Save,
    };
    assert_eq!(
        review.changes(Source::Ac).collect::<Vec<_>>(),
        vec![
            ("processor_power.processor_min", "5%".into(), "80%".into()),
            ("processor_power.processor_max", "70%".into(), "80%".into())
        ]
    );
    assert_eq!(
        review
            .changes(Source::Battery)
            .map(|(label, _, _)| label)
            .collect::<Vec<_>>(),
        vec![
            "processor_power.boost_policy",
            "processor_power.boost_mode",
            "processor_power.short_scheduling_policy"
        ]
    );
}

#[test]
fn recovering_reviewed_edits_keeps_concurrent_changes_to_untouched_values() {
    let current = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    let mut requested = current;
    requested.ac.processor.performance_min = 25;
    requested.ac.processor.boost_mode = Some(ProcessorBoostMode::Disabled);
    let review = ApplyReview {
        guid: "plan".into(),
        name: "Balanced".into(),
        current: current.into(),
        requested,
        origin: ApplyOrigin::Save,
    };
    let mut actual = current;
    actual.ac.processor.performance_min = 25;
    actual.battery.processor.performance_min = 30;

    let draft = review.recover_draft(actual.into());
    assert_eq!(draft.ac, requested.ac);
    assert_eq!(draft.battery, actual.battery);
}

#[test]
fn reverted_tuning_inputs_clear_the_draft_without_review() {
    let balanced = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    let mut editor = Editor::default();
    let current = AdvancedPowerPlanTuningSourceValues::same(balanced);
    editor.set_readback(Some(current.into()));
    let mut settings = test_settings();

    for (value, dirty) in [(99, true), (100, false)] {
        editor.update(
            &mut settings,
            &[],
            Message::ValueText(Source::Ac, Field::Maximum, value.to_string()),
        );
        assert_eq!(editor.dirty, dirty);
    }
    assert_eq!(editor.values, Some(current));
    assert!(editor.review_apply(&[], ApplyOrigin::Save).is_ok());
    assert!(editor.review.is_none());
}

#[test]
fn stale_plan_readback_requires_a_new_review_and_preserves_the_battery_draft() {
    let mut baseline: AdvancedPowerPlanTuningReadback = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    )
    .into();
    baseline.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
    let mut draft = baseline.writable();
    draft.battery.processor.boost_policy = 35;
    let mut editor = Editor {
        target: Some("plan".into()),
        readback: Some(baseline),
        values: Some(draft),
        dirty: true,
        ..Default::default()
    };
    let review = |current, values| ApplyReview {
        guid: "plan".into(),
        name: "Balanced".into(),
        current,
        requested: ApplyReview::request(current, values),
        origin: ApplyOrigin::Save,
    };
    let mut changed_percentage = baseline;
    changed_percentage.ac.processor.core_parking_min = 75;
    let mut changed_unknown_policy = baseline;
    changed_unknown_policy.ac.scheduling_policy = PowerSettingReadback::Unknown(11);
    assert_eq!(baseline.writable(), changed_unknown_policy.writable());
    for current in [changed_percentage, changed_unknown_policy] {
        assert_eq!(
            editor
                .begin_apply_review(review(current, editor.values.unwrap()))
                .unwrap_err(),
            t!("processor_power.review_refresh_required")
        );
        assert!(editor.review.is_none());
        assert!(editor.dirty);
        assert_eq!(editor.readback, Some(current));
        assert_eq!(editor.values.unwrap().ac, current.writable().ac);
        assert_eq!(editor.values.unwrap().battery, draft.battery);
        assert_eq!(editor.target.as_deref(), Some("plan"));
    }

    editor
        .begin_apply_review(review(changed_unknown_policy, editor.values.unwrap()))
        .unwrap();
    let review = editor.review.unwrap();
    assert_eq!(review.origin, ApplyOrigin::Save);
    assert!(review.changes(Source::Ac).next().is_none());
    assert_eq!(
        review
            .changes(Source::Battery)
            .map(|(label, _, _)| label)
            .collect::<Vec<_>>(),
        ["processor_power.boost_policy"]
    );
}

#[test]
fn apply_requires_current_review_and_cancel_keeps_draft() {
    let current = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    let mut draft = current;
    draft.ac.processor.performance_min = 35;
    let mut editor = Editor {
        target: Some("first-plan".into()),
        values: Some(draft),
        dirty: true,
        ..Default::default()
    };
    assert!(!editor.confirm_apply(&[]));
    let review = || ApplyReview {
        guid: "first-plan".into(),
        name: "Balanced".into(),
        current: current.into(),
        requested: draft,
        origin: ApplyOrigin::Save,
    };

    editor.review = Some(review());
    editor.cancel_apply_review();
    assert!(!editor.confirm_apply(&[]));
    assert_eq!(editor.values, Some(draft));
    assert!(editor.dirty);

    editor.review = Some(review());
    editor.target = Some("second-plan".into());
    assert!(!editor.confirm_apply(&[]));
    assert_eq!(editor.status(), t!("processor_power.review_stale"));
    assert_eq!(editor.values, Some(draft));
    assert!(editor.dirty);

    editor.review = Some(review());
    editor.target = Some("first-plan".into());
    editor.values = Some(current);
    assert!(!editor.confirm_apply(&[]));
    assert_eq!(editor.status(), t!("processor_power.review_stale"));
    assert_eq!(editor.values, Some(current));
}

#[test]
fn temporary_adaptive_plan_is_unavailable_for_tuning_even_after_review() {
    let mut plans = [
        PowerPlan {
            guid: "adaptive".into(),
            name: "Winderust Adaptive".into(),
            active: true,
            managed_adaptive: true,
        },
        PowerPlan {
            guid: "saved-plan".into(),
            name: "Saved plan".into(),
            active: false,
            managed_adaptive: false,
        },
    ];
    let mut editor = Editor::default();
    editor.ensure_plan(&plans);
    assert_eq!(editor.selected_plan(&plans), Some(&plans[1]));
    editor.update(
        &mut test_settings(),
        &plans,
        Message::Plan(plans[0].guid.clone()),
    );
    assert_eq!(editor.selected_plan(&plans), Some(&plans[1]));

    let current = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    let mut draft = current;
    draft.ac.processor.core_parking_min = 25;
    let review = ApplyReview {
        guid: plans[1].guid.clone(),
        name: plans[1].name.clone(),
        current: current.into(),
        requested: draft,
        origin: ApplyOrigin::Save,
    };
    editor.dirty = true;
    editor.values = Some(draft);
    editor.review = Some(review);
    plans[1].managed_adaptive = true;
    editor.ensure_plan(&plans);
    assert!(!editor.confirm_apply(&plans));
    assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
    assert!(editor.review.is_none());
    assert_eq!(editor.values, Some(draft));
    assert!(editor.dirty);

    editor.refresh(&plans);
    assert!(editor.target.is_none() && editor.values.is_none() && !editor.dirty);
}

#[test]
fn late_apply_and_restore_failures_can_be_reviewed_and_retried_without_value_writes() {
    for initial_readback_available in [true, false] {
        retry_late_apply_and_restore_failures(initial_readback_available);
    }
}

fn retry_late_apply_and_restore_failures(initial_readback_available: bool) {
    use crate::power::ProcessorPowerApplyStage;

    let readback = |values| {
        if initial_readback_available {
            Ok(values)
        } else {
            Err(AdvancedPowerPlanTuningError::ReadValues(
                "test failure".into(),
            ))
        }
    };
    let mut before = tuning_retry_baseline();
    before.ac.scheduling_policy = PowerSettingReadback::Unknown(10);
    let mut after = before;
    after.battery.processor.performance_max = 80;
    let plans = [tuning_retry_plan()];
    let (service, store) = AdvancedPowerPlanTuningService::fake(before);
    let mut editor = Editor {
        service,
        ..Default::default()
    };
    editor.ensure_plan(&plans);
    assert!(editor.can_refresh_values());
    editor.values = Some(after.writable());
    editor.update_dirty();
    assert!(!editor.can_refresh_values());
    store.set_apply_result(
        Some(ProcessorPowerApplyStage::QueryActivePlan),
        readback(after),
    );
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(!editor.confirm_apply(&plans));
    assert!(editor.dirty);
    assert_eq!(editor.readback, initial_readback_available.then_some(after));
    assert_eq!(editor.can_refresh_values(), !initial_readback_available);
    assert!(editor.restore_point_for(&plans).is_none());
    if !initial_readback_available {
        assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_err());
        store.set_values(after);
    }

    editor.refresh(&plans);
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert_eq!(editor.review_origin(), Some(ApplyOrigin::Save));
    assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
    editor.cancel_apply_review();
    assert!(!editor.confirm_apply(&plans));
    assert_eq!(store.requests(), [(before.writable(), after.writable())]);
    assert!(editor.dirty);

    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(editor.preflight_save(&plans));
    store.set_apply_result(None, Ok(after));
    assert!(editor.confirm_apply(&plans));
    assert!(!editor.dirty);
    let (_, point) = editor.restore_point_for(&plans).unwrap();
    assert_eq!(point.previous, before);
    assert_eq!(point.applied, after);

    store.set_apply_result(
        Some(ProcessorPowerApplyStage::ReactivatePlan),
        readback(before),
    );
    editor.review_restore(&plans).unwrap();
    assert_eq!(editor.review_origin(), Some(ApplyOrigin::Restore));
    assert!(!editor.confirm_apply(&plans));
    assert!(editor.dirty);
    assert_eq!(
        editor.readback,
        initial_readback_available.then_some(before)
    );
    assert_eq!(editor.restore_points.len(), 1);
    if !initial_readback_available {
        assert!(editor.review_apply(&plans, ApplyOrigin::Save).is_err());
        store.set_values(before);
        editor.refresh(&plans);
    }

    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
    store.set_apply_result(None, Ok(before));
    assert!(editor.confirm_apply(&plans));
    assert_eq!(
        editor.status(),
        t!("processor_power.restored_previous", plan = "Balanced")
    );
    assert!(!editor.dirty);
    assert!(editor.restore_points.is_empty());
    assert_eq!(
        store.requests(),
        [
            (before.writable(), after.writable()),
            (after.writable(), after.writable()),
            (after.writable(), before.writable()),
            (before.writable(), before.writable()),
        ]
    );
}

#[test]
fn failed_newer_write_preserves_an_earlier_activation_retry() {
    use crate::power::ProcessorPowerApplyStage::{BatteryPerformanceMaximum, ReactivatePlan};

    let before = tuning_retry_baseline();
    let mut stored = before;
    stored.ac.processor.performance_max = 80;
    let plans = [tuning_retry_plan()];
    let (service, store) = AdvancedPowerPlanTuningService::fake(before);
    let mut editor = Editor {
        service,
        ..Default::default()
    };
    editor.ensure_plan(&plans);
    editor.values = Some(stored.writable());
    editor.update_dirty();
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    store.set_apply_result(Some(ReactivatePlan), Ok(stored));
    assert!(!editor.confirm_apply(&plans));

    let mut newer = stored.writable();
    newer.battery.processor.performance_max = 85;
    editor.values = Some(newer);
    editor.update_dirty();
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    store.set_apply_result(Some(BatteryPerformanceMaximum), Ok(stored));
    assert!(!editor.confirm_apply(&plans));
    assert_eq!(editor.values, Some(newer));

    editor.values = Some(stored.writable());
    editor.update_dirty();
    assert!(editor.dirty);
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(editor.is_activation_retry(editor.review.as_ref().unwrap()));
    store.set_apply_result(None, Ok(stored));
    assert!(editor.confirm_apply(&plans));
    let (_, point) = editor.restore_point_for(&plans).unwrap();
    assert_eq!(point.previous, before);
    assert_eq!(point.applied, stored);
}

#[test]
fn activation_retry_stays_scoped_to_the_reviewed_plan_and_exact_raw_values() {
    use crate::power::ProcessorPowerApplyStage;

    let before = tuning_retry_baseline();
    let mut after = before;
    after.ac.processor.performance_max = 80;
    let mut plans = [tuning_retry_plan()];
    let (service, store) = AdvancedPowerPlanTuningService::fake(before);
    let mut editor = Editor {
        service,
        ..Default::default()
    };
    editor.ensure_plan(&plans);
    editor.values = Some(after.writable());
    editor.update_dirty();
    store.set_apply_result(Some(ProcessorPowerApplyStage::ReactivatePlan), Ok(after));
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(!editor.confirm_apply(&plans));

    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    plans[0].managed_adaptive = true;
    editor.ensure_plan(&plans);
    assert!(!editor.confirm_apply(&plans));
    assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
    assert!(editor.dirty);
    assert!(editor.selected_plan(&plans).is_none());
    plans[0].managed_adaptive = false;

    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    let mut external = after;
    external.ac.short_scheduling_policy = PowerSettingReadback::Unknown(19);
    assert_eq!(external.writable(), after.writable());
    store.set_values(external);
    assert!(!editor.confirm_apply(&plans));
    assert_eq!(
        editor.status(),
        t!("processor_power.review_refresh_required")
    );
    assert_eq!(editor.readback, Some(external));
    assert!(!editor.dirty);
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();
    assert!(editor.review.is_none());
    assert_eq!(store.requests().len(), 1);
    assert!(editor.pending_activation.is_none());
    assert!(editor.restore_points.is_empty());
}

fn tuning_retry_baseline() -> AdvancedPowerPlanTuningReadback {
    AdvancedPowerPlanTuningSourceValues::same(AdvancedPowerPlanTuningValues::for_preset(
        ProcessorPowerPreset::Balanced,
    ))
    .into()
}

fn tuning_retry_plan() -> PowerPlan {
    PowerPlan {
        guid: "saved-plan".into(),
        name: "Balanced".into(),
        active: true,
        managed_adaptive: false,
    }
}

#[test]
fn exact_refresh_verifies_completed_apply_and_restore_after_failed_readback() {
    let previous = tuning_retry_baseline();
    let (service, store) = AdvancedPowerPlanTuningService::fake(previous);
    let plan = tuning_retry_plan();
    let plans = [plan.clone()];
    let mut editor = Editor {
        service,
        ..Default::default()
    };
    editor.ensure_plan(&plans);
    let mut requested = previous.writable();
    requested.ac.processor.performance_max = 85;
    editor.values = Some(requested);
    editor.update_dirty();
    editor.review_apply(&plans, ApplyOrigin::Save).unwrap();

    let unavailable = || AdvancedPowerPlanTuningError::ReadValues("test failure".into());
    store.set_apply_result(None, Err(unavailable()));
    assert!(!editor.confirm_apply(&plans));
    assert!(editor.dirty);
    editor.refresh(&plans);
    assert!(editor.dirty);
    assert!(editor.restore_point_for(&plans).is_none());
    assert_eq!(store.requests().len(), 1);

    let applied = previous.with_requested(requested);
    store.set_values(applied);
    editor.refresh(&plans);
    assert!(!editor.dirty);
    let (_, point) = editor.restore_point_for(&plans).unwrap();
    assert_eq!(point.previous, previous);
    assert_eq!(point.applied, applied);
    assert!(matches!(editor.status, Feedback::Applied(ref name) if name == &plan.name));

    editor.review_restore(&plans).unwrap();
    store.set_apply_result(None, Err(unavailable()));
    assert!(!editor.confirm_apply(&plans));
    assert!(editor.dirty);
    store.set_values(previous);
    editor.refresh(&plans);
    assert!(!editor.dirty);
    assert!(editor.restore_points.is_empty());
    assert!(matches!(editor.status, Feedback::Restored(ref name) if name == &plan.name));
    assert_eq!(
        store.requests(),
        [
            (previous.writable(), requested),
            (requested, previous.writable())
        ]
    );
}

#[test]
fn restore_requires_the_selected_plan_and_exact_values() {
    let mut previous: AdvancedPowerPlanTuningReadback = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    )
    .into();
    previous.ac.short_scheduling_policy = PowerSettingReadback::Unknown(12);
    previous.ac.processor.boost_mode = PowerSettingReadback::Unknown(13);
    let mut applied = previous;
    applied.battery.processor.boost_mode =
        PowerSettingReadback::Known(ProcessorBoostMode::Disabled);
    let mut plans = ["first-plan", "second-plan"].map(|guid| PowerPlan {
        guid: guid.into(),
        name: guid.into(),
        active: false,
        managed_adaptive: false,
    });
    let mut editor = Editor {
        target: Some(plans[0].guid.clone()),
        ..Default::default()
    };
    editor.set_readback(Some(applied));
    let mut review = ApplyReview {
        guid: plans[0].guid.clone(),
        name: plans[0].name.clone(),
        current: previous,
        requested: applied.writable(),
        origin: ApplyOrigin::Save,
    };
    assert!(editor.remember_verified_write(&review, applied));

    // A no-op Apply and a canceled Restore both keep the last changed values.
    review.current = applied;
    assert!(editor.remember_verified_write(&review, applied));
    review.requested = previous.writable();
    review.origin = ApplyOrigin::Restore;
    editor.review = Some(review);
    assert!(editor.restore_point_for(&plans).is_none());
    editor.discard_editor();
    let (_, restore_point) = editor.restore_point_for(&plans).unwrap();
    assert_eq!(restore_point.previous, previous);

    editor.dirty = true;
    assert!(editor.restore_point_for(&plans).is_none());
    editor.dirty = false;
    editor.target = Some(plans[1].guid.clone());
    assert!(editor.restore_point_for(&plans).is_none());
    editor.target = Some(plans[0].guid.clone());
    assert!(editor.restore_point_for(&plans[1..]).is_none());
    plans[0].managed_adaptive = true;
    assert!(editor.restore_point_for(&plans).is_none());
    plans[0].managed_adaptive = false;

    let review = ApplyReview {
        guid: plans[0].guid.clone(),
        name: plans[0].name.clone(),
        current: applied,
        requested: previous.writable(),
        origin: ApplyOrigin::Restore,
    };
    let mut partial = previous;
    partial.ac.processor.boost_mode = PowerSettingReadback::Unknown(14);
    assert!(!editor.remember_verified_write(&review, partial));
    editor.set_readback(Some(partial));
    assert!(editor.restore_point_for(&plans).is_none());
    editor.set_readback(Some(applied));
    assert!(editor.restore_point_for(&plans).is_some());

    assert!(editor.remember_verified_write(&review, previous));
    assert!(editor.restore_points.is_empty());
}

#[test]
fn restore_refuses_previous_values_the_writer_cannot_round_trip() {
    let mut previous = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    );
    let mut applied = previous;
    applied.battery.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
    assert!(RestorePoint::capture(previous.into(), applied.into()).is_none());

    previous.ac.processor.performance_min = 75;
    previous.ac.processor.performance_max = 50;
    assert!(RestorePoint::capture(previous.into(), previous.normalized().into()).is_none());
}

#[test]
fn preset_matching_does_not_normalize_actual_readback() {
    let mut preset = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    preset.processor.performance_min = 75;
    preset.processor.performance_max = 75;
    let editable = preset.with_boost_mode(Some(preset.processor.boost_mode));
    let mut actual = editable;
    actual.processor.performance_max = 50;
    assert!(!preset_matches(preset, actual));
    assert!(preset_matches(preset, editable));
    assert!(preset_matches(preset, editable.with_boost_mode(None)));
}

#[test]
fn scheduling_edits_and_presets_preserve_power_source_and_availability() {
    let mut values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    values.scheduling_policy = Some(ProcessorSchedulingPolicy::Automatic);
    values.short_scheduling_policy = Some(ProcessorSchedulingPolicy::AllProcessors);
    let mut loaded = AdvancedPowerPlanTuningSourceValues::same(values);
    loaded.ac.processor.boost_mode = None;
    let mut editor = Editor {
        values: Some(loaded),
        ..Default::default()
    };
    editor.update(
        &mut test_settings(),
        &[],
        Message::Boost(Source::Ac, ProcessorBoostMode::Disabled),
    );
    assert!(!editor.dirty);
    editor.update(
        &mut test_settings(),
        &[],
        Message::Scheduling(
            Source::Ac,
            SchedulingField::LongRunning,
            ProcessorSchedulingPolicy::PerformanceProcessors,
        ),
    );
    assert_eq!(editor.values.unwrap().battery, loaded.battery);
    assert_eq!(
        editor.values.unwrap().ac.scheduling_policy,
        Some(ProcessorSchedulingPolicy::PerformanceProcessors)
    );
    editor.update(
        &mut test_settings(),
        &[],
        Message::Load(
            Source::Ac,
            PresetChoice(
                "Saver".into(),
                AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver),
            ),
        ),
    );
    assert_eq!(
        editor.values.unwrap().ac.scheduling_policy,
        Some(ProcessorSchedulingPolicy::PerformanceProcessors)
    );
    assert_eq!(
        editor.values.unwrap().ac.short_scheduling_policy,
        values.short_scheduling_policy
    );
    assert_eq!(editor.values.unwrap().ac.processor.boost_mode, None);
    let mut settings = test_settings();
    editor.update(
        &mut settings,
        &[],
        Message::OpenPreset(Source::Ac, PresetTarget::Custom(None)),
    );
    editor.update(&mut settings, &[], Message::PresetName("Scheduling".into()));
    editor.update(
        &mut settings,
        &[],
        Message::PresetScheduling(
            SchedulingField::ShortRunning,
            Some(ProcessorSchedulingPolicy::PreferEfficiencyProcessors),
        ),
    );
    editor.update(&mut settings, &[], Message::SavePreset);
    assert_eq!(
        saved_presets(&settings)[0].values.short_scheduling_policy,
        Some(ProcessorSchedulingPolicy::PreferEfficiencyProcessors)
    );
    let choice = PresetChoice("Scheduling".into(), saved_presets(&settings)[0].values);
    editor.update(
        &mut settings,
        &[],
        Message::Load(Source::Battery, choice.clone()),
    );
    assert_eq!(
        editor.values.unwrap().battery.short_scheduling_policy,
        saved_presets(&settings)[0].values.short_scheduling_policy
    );
    editor.values.as_mut().unwrap().battery.scheduling_policy = None;
    editor.dirty = false;
    editor.update(
        &mut settings,
        &[],
        Message::Scheduling(
            Source::Battery,
            SchedulingField::LongRunning,
            ProcessorSchedulingPolicy::Automatic,
        ),
    );
    assert!(!editor.dirty);
    editor.update(
        &mut settings,
        &[],
        Message::Load(Source::Battery, choice.clone()),
    );
    let battery = editor.values.unwrap().battery;
    let choices = std::slice::from_ref(&choice);
    assert_eq!(battery.scheduling_policy, None);
    assert_eq!(
        editor.selected_preset(Source::Battery, battery, choices),
        Some(choice.clone())
    );
    editor.update(
        &mut settings,
        &[],
        Message::Scheduling(
            Source::Battery,
            SchedulingField::ShortRunning,
            ProcessorSchedulingPolicy::Automatic,
        ),
    );
    assert!(editor
        .selected_preset(Source::Battery, editor.values.unwrap().battery, choices)
        .is_none());
    editor.update(
        &mut settings,
        &[],
        Message::OpenPreset(
            Source::Ac,
            PresetTarget::BuiltIn(ProcessorPowerPreset::Balanced),
        ),
    );
    editor.update(
        &mut settings,
        &[],
        Message::PresetScheduling(
            SchedulingField::LongRunning,
            Some(ProcessorSchedulingPolicy::EfficiencyProcessors),
        ),
    );
    assert_eq!(
        editor.preset.as_ref().unwrap().values.scheduling_policy,
        None
    );
}

#[test]
fn failed_refresh_keeps_same_plan_edits_until_discarded() {
    let plan = PowerPlan {
        guid: "invalid-refresh-guid".into(),
        name: "Selected Plan".into(),
        active: true,
        managed_adaptive: false,
    };
    let plans = [plan.clone()];
    let current: AdvancedPowerPlanTuningReadback = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    )
    .into();
    let mut editor = Editor {
        target: Some(plan.guid.clone()),
        ..Default::default()
    };
    editor.set_readback(Some(current));
    let mut settings = test_settings();
    editor.update(
        &mut settings,
        &plans,
        Message::ValueText(Source::Ac, Field::Minimum, "33".into()),
    );
    editor.update(
        &mut settings,
        &plans,
        Message::ValueText(Source::Battery, Field::Maximum, String::new()),
    );
    let draft = editor.values.unwrap();
    editor.review = Some(ApplyReview {
        guid: plan.guid,
        name: plan.name,
        current,
        requested: draft,
        origin: ApplyOrigin::Save,
    });

    editor.refresh(&plans);

    assert_eq!(editor.readback, Some(current));
    assert_eq!(editor.values, Some(draft));
    assert!(editor.dirty);
    assert_eq!(
        editor.invalid_percentages[Source::Battery as usize].0[Field::Maximum as usize].as_deref(),
        Some("")
    );
    assert_eq!(editor.review_origin(), Some(ApplyOrigin::Save));
    assert_eq!(
        editor.status(),
        t!(
            "processor_power.read_values_failed",
            detail = "Invalid power plan GUID."
        )
    );

    editor.discard_values(&plans);
    assert!(editor.readback.is_none() && editor.values.is_none());
    assert!(!editor.dirty && !editor.has_invalid_inputs() && editor.review.is_none());
}

#[test]
fn refresh_preserves_pending_edits_when_the_target_plan_is_missing() {
    let plans = [PowerPlan {
        guid: "invalid-replacement-guid".into(),
        name: "Replacement".into(),
        active: true,
        managed_adaptive: false,
    }];
    let current = AdvancedPowerPlanTuningSourceValues::same(
        AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced),
    )
    .into();
    let mut settings = test_settings();
    for (dirty, invalid) in [(true, false), (false, true), (false, false)] {
        let mut editor = Editor {
            target: Some("missing-plan".into()),
            ..Default::default()
        };
        editor.set_readback(Some(current));
        if dirty {
            editor.update(
                &mut settings,
                &plans,
                Message::ValueText(Source::Ac, Field::Minimum, "33".into()),
            );
        }
        if invalid {
            editor.update(
                &mut settings,
                &plans,
                Message::ValueText(Source::Battery, Field::Maximum, String::new()),
            );
        }
        let draft = editor.values;

        let returning_plan = [PowerPlan {
            guid: "MISSING-PLAN".into(),
            name: "Original plan".into(),
            ..plans[0].clone()
        }];
        assert_eq!(
            editor.status_for_plan(editor.selected_plan(&plans)),
            t!("common.selected_plan_unavailable")
        );
        assert!(editor.selected_plan(&returning_plan).is_some());
        assert_eq!(
            editor.status_for_plan(editor.selected_plan(&returning_plan)),
            editor.status()
        );

        editor.refresh(&plans);

        if dirty || invalid {
            assert_eq!(editor.target.as_deref(), Some("missing-plan"));
            assert_eq!(editor.readback, Some(current));
            assert_eq!(editor.values, draft);
            assert_eq!(editor.dirty, dirty);
            assert_eq!(editor.has_invalid_inputs(), invalid);
            assert_eq!(editor.status(), t!("common.selected_plan_unavailable"));
            editor.discard_values(&plans);
        }
        assert_eq!(editor.target.as_deref(), Some(plans[0].guid.as_str()));
        assert!(!editor.dirty && !editor.has_invalid_inputs());
        assert!(editor.readback.is_none() && editor.values.is_none());
    }
}

#[test]
fn retarget_read_failure_cannot_reuse_previous_plan_values() {
    let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Performance);
    let replacement = PowerPlan {
        guid: "invalid-replacement-guid".into(),
        name: "Replacement".into(),
        active: true,
        managed_adaptive: false,
    };
    for automatic in [true, false] {
        let mut editor = Editor {
            target: Some("previous-plan".into()),
            values: Some(AdvancedPowerPlanTuningSourceValues::same(values)),
            personality: Some(PowerPlanPersonality::HighPerformance),
            selected_presets: [Some(PresetChoice("Old selection".into(), values)), None],
            ..Default::default()
        };
        let plans = [replacement.clone()];
        if automatic {
            editor.ensure_plan(&plans);
        } else {
            editor.update(
                &mut test_settings(),
                &plans,
                Message::Plan(replacement.guid.clone()),
            );
        }
        assert_eq!(editor.target.as_deref(), Some(replacement.guid.as_str()));
        assert!(editor.values.is_none());
        assert!(editor.personality.is_none());
        assert_eq!(editor.selected_presets, [None, None]);
        editor.update(
            &mut test_settings(),
            &plans,
            Message::ValueText(Source::Ac, Field::Minimum, "25".into()),
        );
        assert!(!editor.dirty);
        assert!(!editor.confirm_apply(&plans));
    }
}

#[test]
fn identical_presets_keep_explicit_selection_for_each_source() {
    let mut editor = Editor::default();
    let values = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    let loaded = AdvancedPowerPlanTuningSourceValues::same(values);
    editor.values = Some(loaded);
    let options = vec![
        PresetChoice("Balanced".into(), values),
        PresetChoice("Mine".into(), values),
    ];
    editor.update(
        &mut test_settings(),
        &[],
        Message::Load(Source::Ac, options[0].clone()),
    );
    editor.update(
        &mut test_settings(),
        &[],
        Message::Load(Source::Battery, options[1].clone()),
    );
    assert_eq!(
        editor.selected_preset(Source::Ac, loaded.ac, &options),
        Some(options[0].clone())
    );
    assert_eq!(
        editor.selected_preset(Source::Battery, loaded.battery, &options),
        Some(options[1].clone())
    );
    editor.update(
        &mut test_settings(),
        &[],
        Message::Load(Source::Ac, options[1].clone()),
    );
    editor.discard_editor();
    assert_eq!(
        editor.selected_preset(Source::Ac, loaded.ac, &options),
        Some(options[1].clone())
    );
    assert_eq!(
        editor.selected_preset(Source::Ac, loaded.ac, &options[..1]),
        Some(options[0].clone())
    );
    let changed = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver);
    assert_eq!(
        editor.selected_preset(
            Source::Ac,
            changed.with_boost_mode(Some(changed.processor.boost_mode)),
            &options
        ),
        None
    );
}

#[test]
fn presets_are_unique_readonly_and_change_only_requested_source() {
    let mut e = Editor::default();
    let mut settings = test_settings();
    settings.select_power_source(crate::config::PowerSourceProfile::OnBattery);
    let balanced = AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Balanced);
    let loaded = AdvancedPowerPlanTuningSourceValues::same(balanced);
    e.values = Some(loaded);
    e.update(
        &mut settings,
        &[],
        Message::Load(
            Source::Ac,
            PresetChoice(
                "Saver".into(),
                AdvancedPowerPlanTuningValues::for_preset(ProcessorPowerPreset::Saver),
            ),
        ),
    );
    assert_ne!(e.values.unwrap().ac, loaded.ac);
    assert_eq!(e.values.unwrap().battery, loaded.battery);
    e.update(
        &mut settings,
        &[],
        Message::OpenPreset(Source::Battery, PresetTarget::Custom(None)),
    );
    assert_eq!(e.preset.as_ref().unwrap().values, balanced);
    e.update(&mut settings, &[], Message::PresetName(" Custom ".into()));
    e.update(&mut settings, &[], Message::SavePreset);
    assert_eq!(saved_presets(&settings)[0].name, "Custom");
    assert!(settings.global().on_battery.is_none());
    assert!(!valid_name(saved_presets(&settings), None, "CUSTOM"));
    e.update(
        &mut settings,
        &[],
        Message::OpenPreset(
            Source::Battery,
            PresetTarget::BuiltIn(ProcessorPowerPreset::Balanced),
        ),
    );
    e.update(
        &mut settings,
        &[],
        Message::PresetValueText(Field::Parking, "99".into()),
    );
    assert_eq!(e.preset.as_ref().unwrap().values, balanced);
    let saved = saved_presets(&settings)[0].clone();
    e.update(
        &mut settings,
        &[],
        Message::OpenPreset(Source::Battery, PresetTarget::CustomPreview(0)),
    );
    e.update(&mut settings, &[], Message::PresetName("Changed".into()));
    e.update(&mut settings, &[], Message::SavePreset);
    let preview = e.preset.as_ref().unwrap();
    assert_eq!(preview.name, saved.name);
    assert_eq!(preview.values, saved.values);
    assert!(!e.has_pending_editor());
    assert_eq!(saved_presets(&settings), &[saved]);
}
