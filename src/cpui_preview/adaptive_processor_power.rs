use cpui::{IconName, Ui};
use rust_i18n::t;
use std::ops::RangeInclusive;

use crate::{
    application::{adaptive_processor_power_presets::BuiltInPreset, SettingsEditor},
    config::{AdaptiveEngineSettings, AdaptiveProcessorPowerPreset, PowerSourceProfile},
    power::{AdaptivePowerBoostValues, ProcessorBoostMode},
};

use super::{
    inputs::percentage_number_input,
    widgets::{
        dialog_footer, preset_select, setting_row, settings_card, settings_heading,
        settings_section, stateful_dialog, toggle_card,
    },
};

const PREVIEW: &str = "cpui-processor-power-preset-preview";
const EDIT: &str = "cpui-processor-power-preset-edit";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(PREVIEW) || ui.is_dialog_open(EDIT)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    BasePolicy,
    DemandProfiles,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preset {
    BuiltIn(BuiltInPreset),
    Saved(usize),
}

struct PresetEdit {
    index: Option<usize>,
    name: String,
    use_current: bool,
    duplicate: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    tab: Tab,
    preview: Option<AdaptiveProcessorPowerPreset>,
    editing: Option<PresetEdit>,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.preview = None;
        self.editing = None;
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, compact: bool) {
        super::widgets::editor_tabs(
            ui,
            &mut self.tab,
            &[
                (
                    Tab::BasePolicy,
                    t!("adaptive_processor_power.base_processor_policy"),
                ),
                (
                    Tab::DemandProfiles,
                    t!("adaptive_processor_power.demand_profiles"),
                ),
            ],
            compact,
        );
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let source = settings.selected_power_source();
        let mut draft = settings.adaptive_engine.clone();
        let selected = active_preset(settings, source);
        let mut choices = Vec::from(
            BuiltInPreset::ALL.map(|preset| (Some(Preset::BuiltIn(preset)), preset.label())),
        );
        choices.extend(
            settings
                .global()
                .adaptive_processor_power_presets
                .iter()
                .enumerate()
                .map(|(index, preset)| {
                    (
                        Some(Preset::Saved(index)),
                        t!(
                            "adaptive_processor_power.custom_preset_option",
                            name = preset.name
                        )
                        .into_owned(),
                    )
                }),
        );
        toggle_card(
            ui,
            &mut draft.adaptive_processor_power_enabled,
            &t!("adaptive_processor_power.enable"),
            None,
        );
        settings_section(ui, &t!("common.presets"), |ui| {
            settings_card(ui).children(|ui| {
                let label = t!("adaptive_processor_power.preset");
                let picked = setting_row(ui, &label, None, |ui| {
                    preset_select(ui, &label, &t!("common.custom"), 204, selected, &choices)
                });
                if let Some(preset) =
                    picked.and_then(|preset| preset_values(settings, preset, source))
                {
                    preset.apply(&mut draft, source);
                }
            });
        });

        match self.tab {
            Tab::BasePolicy => base_policy(ui, &mut draft),
            Tab::DemandProfiles => {
                ui.text(t!("adaptive_processor_power.demand_profiles_help"))
                    .muted();
                boost_profile(
                    ui,
                    "adaptive_processor_power.background_pressure_profile",
                    &mut draft.background_pressure_profile,
                    source,
                );
                boost_profile(
                    ui,
                    "adaptive_processor_power.focus_and_launch_profile",
                    &mut draft.focus_and_launch_profile,
                    source,
                );
            }
        }
        if draft != settings.adaptive_engine {
            settings.adaptive_engine = draft;
        }
    }

    pub(super) fn presets(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let source = settings.selected_power_source();
        settings_section(ui, &t!("common.built_in_presets"), |ui| {
            for preset in BuiltInPreset::ALL {
                let label = preset.label();
                if ui.button(&label).ghost().w_fill().tooltip(&label).clicked() {
                    self.preview = preset_values(settings, Preset::BuiltIn(preset), source);
                    ui.open_dialog(PREVIEW);
                }
            }
        });
        let mut delete = None;
        settings_section(ui, &t!("common.custom_presets"), |ui| {
            let presets = &settings.global().adaptive_processor_power_presets;
            if presets.is_empty() {
                ui.text(t!("common.no_custom_presets")).muted();
            }
            for (index, preset) in presets.iter().enumerate() {
                ui.row().gap(8).items_center().children(|ui| {
                    if ui
                        .button(&preset.name)
                        .ghost()
                        .w_fill()
                        .tooltip(&preset.name)
                        .clicked()
                    {
                        self.preview = Some(preset.clone());
                        ui.open_dialog(PREVIEW);
                    }
                    let edit = t!("common.edit_preset");
                    if ui
                        .button("")
                        .ghost()
                        .icon(IconName::Edit)
                        .icon_only()
                        .tooltip(&edit)
                        .aria_label(&edit)
                        .clicked()
                    {
                        self.editing = Some(PresetEdit {
                            index: Some(index),
                            name: preset.name.clone(),
                            duplicate: false,
                            use_current: false,
                        });
                        ui.open_dialog(EDIT);
                    }
                    let remove = t!("common.remove");
                    if ui
                        .button("")
                        .ghost()
                        .icon(IconName::Trash)
                        .icon_only()
                        .tooltip(&remove)
                        .aria_label(&remove)
                        .clicked()
                    {
                        delete = Some(index);
                    }
                });
            }
        });
        ui.separator();
        if ui
            .button(t!("common.add_preset"))
            .primary()
            .icon(IconName::Plus)
            .w_fill()
            .clicked()
        {
            self.editing = Some(PresetEdit {
                index: None,
                name: String::new(),
                duplicate: false,
                use_current: true,
            });
            ui.open_dialog(EDIT);
        }
        if let Some(index) = delete {
            settings.edit_global(|settings| {
                settings.adaptive_processor_power_presets.remove(index);
            });
        }
    }

    pub(super) fn dialogs(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let source = settings.selected_power_source();
        if let Some(preset) = &self.preview {
            let preview_height = (ui.window_size().1 - 152.0).max(100.0);
            let (apply, finished) = stateful_dialog(
                ui,
                PREVIEW,
                t!("adaptive_processor_power.preset_preview"),
                |ui, open| {
                    let mut values = settings.adaptive_engine.clone();
                    preset.apply(&mut values, source);
                    ui.scroll()
                        .w_fill()
                        .max_h(preview_height)
                        .gap(8)
                        .children(|ui| {
                            settings_heading(ui, &preset.name);
                            preset_preview(ui, &values, source);
                        });
                    dialog_footer(ui, |ui| {
                        let cancel = ui.button(t!("common.cancel")).outline().clicked();
                        let apply = ui.button(t!("common.use_preset")).primary().clicked();
                        if open && (cancel || apply) {
                            ui.close_dialog(PREVIEW);
                        }
                        apply
                    })
                },
            );
            if apply == Some(true) {
                preset.apply(&mut settings.adaptive_engine, source);
            }
            if finished {
                self.preview = None;
            }
        }
        if let Some(draft) = &mut self.editing {
            let title = t!(if draft.index.is_some() {
                "common.edit_preset"
            } else {
                "common.add_preset"
            });
            let (save, finished) = stateful_dialog(ui, EDIT, title, |ui, open| {
                ui.scroll().w_fill().h(160).gap(8).children(|ui| {
                    ui.field(t!("adaptive_processor_power.preset_name"))
                        .children(|ui| {
                            ui.text_input(&mut draft.name);
                        });
                    if draft.index.is_some() {
                        ui.switch(
                            &mut draft.use_current,
                            t!("adaptive_processor_power.use_current_settings"),
                        );
                    } else {
                        ui.text(t!("adaptive_processor_power.preset_creator_help"))
                            .muted();
                    }
                    if open {
                        let name = draft.name.trim();
                        let presets = &settings.global().adaptive_processor_power_presets;
                        draft.duplicate = presets.iter().enumerate().any(|(index, preset)| {
                            draft.index != Some(index)
                                && preset.name.trim().to_lowercase() == name.to_lowercase()
                        });
                    }
                    if draft.duplicate {
                        ui.alert(t!("adaptive_processor_power.duplicate_preset_name"))
                            .warning();
                    }
                });
                dialog_footer(ui, |ui| {
                    let cancel = ui.button(t!("common.cancel")).outline().clicked();
                    let save = ui
                        .button(t!("common.save"))
                        .primary()
                        .disabled(draft.name.trim().is_empty() || draft.duplicate)
                        .clicked();
                    if open && (cancel || save) {
                        ui.close_dialog(EDIT);
                    }
                    save
                })
            });
            if save == Some(true) {
                let name = draft.name.trim().to_owned();
                let captured = draft.use_current.then(|| {
                    AdaptiveProcessorPowerPreset::capture(
                        name.clone(),
                        &settings.adaptive_engine,
                        source,
                    )
                });
                settings.edit_global(|settings| {
                    let presets = &mut settings.adaptive_processor_power_presets;
                    match (draft.index, captured) {
                        (Some(index), Some(preset)) => {
                            if let Some(existing) = presets.get_mut(index) {
                                *existing = preset;
                            }
                        }
                        (Some(index), None) => {
                            if let Some(existing) = presets.get_mut(index) {
                                existing.name = name;
                            }
                        }
                        (None, Some(preset)) => presets.push(preset),
                        (None, None) => {}
                    }
                });
            }
            if finished {
                self.editing = None;
            }
        }
    }
}

fn preset_preview(ui: &mut Ui<'_>, values: &AdaptiveEngineSettings, source: PowerSourceProfile) {
    let base = values.base_processor_policy;
    let source_label = match source {
        PowerSourceProfile::PluggedIn => t!("power_source.plugged_in"),
        PowerSourceProfile::OnBattery => t!("power_source.on_battery"),
    };
    ui.text(source_label).muted();
    preview_section(
        ui,
        "adaptive_processor_power.base_processor_policy",
        [
            (
                "processor_power.core_parking_min",
                format!("{}%", base.core_parking_min),
            ),
            (
                "adaptive_processor_power.restraint_core_parking_min",
                parking_floor_label(values.restraint_core_parking_min),
            ),
            (
                "adaptive_processor_power.restraint_core_parking_min_class1",
                parking_floor_label(values.restraint_core_parking_min_class1),
            ),
            (
                "processor_power.processor_min",
                format!("{}%", base.performance_min),
            ),
            (
                "processor_power.processor_max",
                format!("{}%", base.performance_max),
            ),
            (
                "processor_power.boost_policy",
                format!("{}%", base.boost_policy),
            ),
            ("processor_power.boost_mode", boost_label(base.boost_mode)),
        ],
    );
    for (key, profile) in [
        (
            "adaptive_processor_power.background_pressure_profile",
            values.background_pressure_profile,
        ),
        (
            "adaptive_processor_power.focus_and_launch_profile",
            values.focus_and_launch_profile,
        ),
    ] {
        let (policy, mode) = match source {
            PowerSourceProfile::PluggedIn => (profile.ac_policy, profile.ac_mode),
            PowerSourceProfile::OnBattery => (profile.battery_policy, profile.battery_mode),
        };
        preview_section(
            ui,
            key,
            [
                ("processor_power.boost_policy", format!("{policy}%")),
                ("processor_power.boost_mode", boost_label(mode)),
            ],
        );
    }
}

fn preview_section<const N: usize>(ui: &mut Ui<'_>, label: &str, rows: [(&str, String); N]) {
    settings_section(ui, &t!(label), |ui| {
        settings_card(ui).children(|ui| {
            for (index, (key, value)) in rows.into_iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                setting_row(ui, &t!(key), None, |ui| {
                    ui.text(value);
                });
            }
        });
    });
}

fn parking_floor_label(percent: u8) -> String {
    if percent == 0 {
        t!("adaptive_processor_power.restraint_core_parking_min_normal").into_owned()
    } else {
        format!("{percent}%")
    }
}

fn active_preset(settings: &SettingsEditor, source: PowerSourceProfile) -> Option<Preset> {
    if let Some(index) = settings
        .global()
        .adaptive_processor_power_presets
        .iter()
        .position(|preset| preset.matches(&settings.adaptive_engine, source))
    {
        return Some(Preset::Saved(index));
    }
    BuiltInPreset::ALL
        .into_iter()
        .find(|preset| preset.matches(&settings.adaptive_engine, source))
        .map(Preset::BuiltIn)
}

fn preset_values(
    settings: &SettingsEditor,
    preset: Preset,
    source: PowerSourceProfile,
) -> Option<AdaptiveProcessorPowerPreset> {
    match preset {
        Preset::Saved(index) => settings
            .global()
            .adaptive_processor_power_presets
            .get(index)
            .cloned(),
        Preset::BuiltIn(preset) => {
            let mut values = settings.adaptive_engine.clone();
            preset.apply(&mut values, source);
            Some(AdaptiveProcessorPowerPreset::capture(
                preset.label(),
                &values,
                source,
            ))
        }
    }
}

fn base_policy(ui: &mut Ui<'_>, draft: &mut AdaptiveEngineSettings) {
    let base = &mut draft.base_processor_policy;
    let effective = base.normalized();
    let mut performance_min = effective.performance_min;
    let mut performance_max = effective.performance_max;
    ui.text(t!("adaptive_processor_power.base_processor_policy_help"))
        .muted();
    let mut restraint = u32::from(draft.restraint_core_parking_min);
    let mut class_1 = u32::from(draft.restraint_core_parking_min_class1);
    settings_section(
        ui,
        &t!("adaptive_processor_power.core_parking_section"),
        |ui| {
            settings_card(ui).children(|ui| {
                percent(
                    ui,
                    "processor_power.core_parking_min",
                    Some("adaptive_processor_power.core_parking_min_help"),
                    &mut base.core_parking_min,
                    0..=100,
                );
                ui.separator();
                percent(
                    ui,
                    "adaptive_processor_power.restraint_core_parking_min",
                    None,
                    &mut restraint,
                    0..=100,
                );
                ui.separator();
                percent(
                    ui,
                    "adaptive_processor_power.restraint_core_parking_min_class1",
                    None,
                    &mut class_1,
                    0..=100,
                );
            });
        },
    );
    draft.restraint_core_parking_min = restraint as u8;
    draft.restraint_core_parking_min_class1 = class_1 as u8;
    settings_section(
        ui,
        &t!("adaptive_processor_power.processor_performance_section"),
        |ui| {
            settings_card(ui).children(|ui| {
                percent(
                    ui,
                    "processor_power.processor_min",
                    Some("adaptive_processor_power.processor_min_help"),
                    &mut performance_min,
                    0..=performance_max,
                );
                ui.separator();
                percent(
                    ui,
                    "processor_power.processor_max",
                    Some("adaptive_processor_power.processor_max_help"),
                    &mut performance_max,
                    performance_min..=100,
                );
            });
        },
    );
    if (performance_min, performance_max) != (effective.performance_min, effective.performance_max)
    {
        base.performance_min = performance_min;
        base.performance_max = performance_max;
    }
    settings_section(
        ui,
        &t!("adaptive_processor_power.processor_boost_section"),
        |ui| {
            boost_card(
                ui,
                &mut base.boost_policy,
                &mut base.boost_mode,
                "adaptive_processor_power.base_boost_policy_help",
            );
        },
    );
}

fn boost_profile(
    ui: &mut Ui<'_>,
    key: &str,
    boost: &mut AdaptivePowerBoostValues,
    source: PowerSourceProfile,
) {
    let (policy, mode) = match source {
        PowerSourceProfile::PluggedIn => (&mut boost.ac_policy, &mut boost.ac_mode),
        PowerSourceProfile::OnBattery => (&mut boost.battery_policy, &mut boost.battery_mode),
    };
    settings_section(ui, &t!(key), |ui| {
        boost_card(
            ui,
            policy,
            mode,
            "adaptive_processor_power.profile_boost_policy_help",
        );
    });
}

fn boost_card(ui: &mut Ui<'_>, policy: &mut u32, mode: &mut ProcessorBoostMode, policy_help: &str) {
    settings_card(ui).children(|ui| {
        percent(
            ui,
            "processor_power.boost_policy",
            Some(policy_help),
            policy,
            0..=100,
        );
        ui.separator();
        let label = t!("processor_power.boost_mode");
        setting_row(ui, &label, None, |ui| {
            ui.select(
                mode,
                &ProcessorBoostMode::ALL.map(|mode| (mode, boost_label(mode))),
            )
            .w(204)
            .aria_label(&label);
        });
    });
}

fn percent(
    ui: &mut Ui<'_>,
    key: &str,
    help: Option<&str>,
    value: &mut u32,
    range: RangeInclusive<u32>,
) {
    let label = format!("{} (%)", t!(key));
    let help = help.map(|key| t!(key));
    let effective = (*value).clamp(*range.start(), *range.end());
    let mut edited = effective;
    setting_row(ui, &label, help.as_deref(), |ui| {
        ui.row()
            .w_fill()
            .max_w(320)
            .gap(8)
            .items_center()
            .children(|ui| {
                ui.slider(&mut edited, range.clone()).aria_label(&label);
                percentage_number_input(ui, &mut edited, &range, &label);
            });
    });
    if edited != effective {
        *value = edited;
    }
}

fn boost_label(mode: ProcessorBoostMode) -> String {
    let key = match mode {
        ProcessorBoostMode::Disabled => "processor_power.boost_disabled",
        ProcessorBoostMode::Enabled => "processor_power.boost_enabled",
        ProcessorBoostMode::Aggressive => "processor_power.boost_aggressive",
        ProcessorBoostMode::EfficientEnabled => "processor_power.boost_efficient_enabled",
        ProcessorBoostMode::EfficientAggressive => "processor_power.boost_efficient_aggressive",
        ProcessorBoostMode::AggressiveAtGuaranteed => {
            "processor_power.boost_aggressive_at_guaranteed"
        }
        ProcessorBoostMode::EfficientAggressiveAtGuaranteed => {
            "processor_power.boost_efficient_aggressive_at_guaranteed"
        }
    };
    t!(key).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::Settings;
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    use cpui::{App, Context, Offscreen, Theme};

    struct Fixture {
        editor: Editor,
        settings: SettingsEditor,
        show_presets: bool,
    }

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if self.show_presets {
                self.editor.presets(ui, &mut self.settings);
            } else {
                self.editor.view(ui, &mut self.settings);
            }
            self.editor.dialogs(ui, &mut self.settings);
        }
    }

    impl Fixture {
        fn new(settings: Settings, source: PowerSourceProfile) -> Self {
            let mut settings = SettingsEditor::with_settings(settings);
            settings.select_power_source(source);
            Self {
                editor: Editor::default(),
                settings,
                show_presets: false,
            }
        }
    }

    fn invoke(context: &mut Context, role: Role, label: &str, value: Option<f64>) {
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {role:?} for {label}"));
        assert!(context.accessibility_action(ActionRequest {
            action: if value.is_some() {
                Action::SetValue
            } else {
                Action::Click
            },
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: value.map(ActionData::NumericValue),
        }));
    }

    #[test]
    fn processor_power_controls_normalize_display_and_commit_only_edited_values() {
        let mut saved = Settings::default();
        let battery = saved.battery_profile_mut();
        battery
            .adaptive_engine
            .base_processor_policy
            .performance_min = 80;
        battery
            .adaptive_engine
            .base_processor_policy
            .performance_max = 35;
        battery
            .adaptive_engine
            .background_pressure_profile
            .battery_policy = 177;
        saved.adaptive_engine.base_processor_policy.performance_min = 90;
        saved.adaptive_engine.base_processor_policy.performance_max = 40;
        saved.adaptive_engine.base_processor_policy.boost_policy = 145;
        saved.adaptive_engine.background_pressure_profile.ac_policy = 167;

        for (source, minimum) in [
            (PowerSourceProfile::PluggedIn, 90),
            (PowerSourceProfile::OnBattery, 80),
        ] {
            let mut fixture = Fixture::new(saved.clone(), source);
            let mut expected = fixture.settings.adaptive_engine.clone();
            let mut surface = Offscreen::new(760.0, 1200.0, 1.0).expect("processor power settings");
            let mut context = Context::new(Theme::dark());
            let minimum_label = format!("{} (%)", t!("processor_power.processor_min"));
            let maximum_label = format!("{} (%)", t!("processor_power.processor_max"));
            let boost_label = format!("{} (%)", t!("processor_power.boost_policy"));

            context.frame(&mut surface, &mut fixture);
            let tree = context.accessibility();
            for role in [Role::Slider, Role::SpinButton] {
                for (label, value, min, max) in [
                    (&minimum_label, minimum, 0, minimum),
                    (&maximum_label, minimum, minimum, 100),
                    (
                        &boost_label,
                        expected.base_processor_policy.boost_policy.min(100),
                        0,
                        100,
                    ),
                ] {
                    let (_, field) = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| node.role() == role && node.label() == Some(label))
                        .expect("base processor power control");
                    assert_eq!(field.numeric_value(), Some(f64::from(value)));
                    assert_eq!(field.min_numeric_value(), Some(f64::from(min)));
                    assert_eq!(field.max_numeric_value(), Some(f64::from(max)));
                }
            }
            assert!(!fixture.settings.has_unsaved_changes());

            invoke(
                &mut context,
                Role::Switch,
                &t!("adaptive_processor_power.enable"),
                None,
            );
            context.frame(&mut surface, &mut fixture);
            expected.adaptive_processor_power_enabled = true;
            assert_eq!(fixture.settings.adaptive_engine, expected);

            let raw =
                toml::to_string(fixture.settings.global()).expect("serialize the editor draft");
            let reloaded: Settings = toml::from_str(&raw).expect("reload the saved values");
            reloaded
                .validate()
                .expect("keep the accepted portable settings");
            fixture = Fixture::new(reloaded, source);
            fixture.editor.tab = Tab::DemandProfiles;
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.settings.adaptive_engine, expected);
            assert!(!fixture.settings.has_unsaved_changes());

            invoke(&mut context, Role::SpinButton, &boost_label, Some(73.0));
            context.frame(&mut surface, &mut fixture);
            match source {
                PowerSourceProfile::PluggedIn => {
                    expected.background_pressure_profile.ac_policy = 73
                }
                PowerSourceProfile::OnBattery => {
                    expected.background_pressure_profile.battery_policy = 73;
                }
            }
            assert_eq!(fixture.settings.adaptive_engine, expected);

            fixture.editor.tab = Tab::BasePolicy;
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::SpinButton, &maximum_label, Some(95.0));
            context.frame(&mut surface, &mut fixture);
            expected.base_processor_policy.performance_min = minimum;
            expected.base_processor_policy.performance_max = 95;
            assert_eq!(fixture.settings.adaptive_engine, expected);
            match source {
                PowerSourceProfile::PluggedIn => assert_eq!(
                    &fixture.settings.global().battery_profile().adaptive_engine,
                    &saved.battery_profile().adaptive_engine
                ),
                PowerSourceProfile::OnBattery => assert_eq!(
                    fixture.settings.global().adaptive_engine,
                    saved.adaptive_engine
                ),
            }
        }
    }

    #[test]
    fn using_a_preset_explicitly_restores_its_values_and_is_repeatable() {
        let mut saved = Settings::default();
        let name = "Quiet workload";
        let preset = AdaptiveProcessorPowerPreset::capture(
            name.to_owned(),
            &saved.adaptive_engine,
            PowerSourceProfile::PluggedIn,
        );
        let expected = saved.adaptive_engine.clone();
        saved.adaptive_processor_power_presets.push(preset);
        saved.adaptive_engine.base_processor_policy.performance_max = 120;
        let mut fixture = Fixture::new(saved, PowerSourceProfile::PluggedIn);
        assert!(active_preset(&fixture.settings, PowerSourceProfile::PluggedIn).is_none());
        fixture.show_presets = true;
        let mut surface = Offscreen::new(760.0, 1200.0, 1.0).expect("processor power presets");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);

        for _ in 0..2 {
            invoke(&mut context, Role::Button, name, None);
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::Button, &t!("common.use_preset"), None);
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.settings.adaptive_engine, expected);
            assert!(
                active_preset(&fixture.settings, PowerSourceProfile::PluggedIn)
                    == Some(Preset::Saved(0))
            );
        }
    }

    #[test]
    fn preset_name_warning_keeps_save_in_place() {
        let mut saved = Settings::default();
        saved
            .adaptive_processor_power_presets
            .push(AdaptiveProcessorPowerPreset::capture(
                "Existing preset".into(),
                &saved.adaptive_engine,
                PowerSourceProfile::PluggedIn,
            ));
        let mut fixture = Fixture::new(saved, PowerSourceProfile::PluggedIn);
        fixture.show_presets = true;
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("preset editor surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::Button, &t!("common.add_preset"), None);

        let footer = |context: &Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == Role::Button && node.label() == Some(&t!("common.save"))
                })
                .map(|(_, node)| {
                    (
                        node.bounds().expect("visible Save button"),
                        node.is_disabled(),
                    )
                })
                .expect("Save button")
        };
        let mut initial = None;
        for (name, duplicate) in [("New preset", false), ("Existing preset", true)] {
            context.frame(&mut surface, &mut fixture);
            fixture.editor.editing.as_mut().expect("preset draft").name = name.into();
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
            let (bounds, disabled) = footer(&context);
            assert_eq!(disabled, duplicate);
            assert_eq!(bounds, *initial.get_or_insert(bounds));
        }
    }

    #[test]
    fn preset_preview_names_each_parking_floor_and_the_selected_source() {
        struct Fixture(AdaptiveEngineSettings);
        impl cpui::App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                preset_preview(ui, &self.0, PowerSourceProfile::OnBattery);
            }
        }

        let mut fixture = Fixture(AdaptiveEngineSettings::default());
        fixture.0.restraint_core_parking_min = 43;
        fixture.0.restraint_core_parking_min_class1 = 0;
        fixture.0.background_pressure_profile.ac_policy = 73;
        fixture.0.background_pressure_profile.battery_policy = 63;
        let mut surface = cpui::Offscreen::new(640.0, 1200.0, 1.0).expect("preset surface");
        let mut context = cpui::Context::new(cpui::Theme::dark());
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        let shows = |text: &str| {
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
        };
        for label in [
            "power_source.on_battery",
            "adaptive_processor_power.restraint_core_parking_min",
            "adaptive_processor_power.restraint_core_parking_min_class1",
            "adaptive_processor_power.restraint_core_parking_min_normal",
            "adaptive_processor_power.background_pressure_profile",
            "adaptive_processor_power.focus_and_launch_profile",
        ] {
            assert!(shows(&t!(label)), "missing {label}");
        }
        assert!(shows("43%"));
        assert!(shows("63%"));
        assert!(!shows("73%"));
    }
}
