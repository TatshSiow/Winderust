use cpui::{Align, CursorIcon, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::{
        adaptive_presets::{
            apply_adaptive_engine_preset, apply_adaptive_engine_process_preset,
            background_processor_selection_label, built_in_adaptive_engine_preset_label,
            capture_adaptive_engine_preset, comparable_adaptive_engine_process_tuning,
            has_default_tuning, set_enabled, BuiltInAdaptiveEnginePreset,
        },
        navigation::Page,
        process_rules::can_add_process_target,
        SettingsEditor,
    },
    config::{
        AdaptiveEngineExclusionRule, AdaptiveEnginePreset, AdaptiveEngineProcessSettings,
        AdaptivePressureSource, AdaptiveRestraintIoPriority, AdaptiveRestraintPriority,
        BackgroundProcessorSelection, CpuAllocationMethod, CpuAllocationPreset, PowerSourceProfile,
        Settings, ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS, ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS,
        ADAPTIVE_RESTRAINT_MAX_TIME_MS, ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS,
        ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS,
    },
    cpu_topology::{CpuSelection, CpuTopology},
};

use super::{
    numeric_setting, percentage_setting, processor_picker, profile_index, select, Editor,
    LimitDrafts, Tab,
};
use crate::ui::{
    rule_picker::RuleCandidates,
    table::{
        app_rule_table, preset_table, rule_checkbox_column, rule_enabled, rule_remove,
        rule_toolbar, table_fill_width, PresetAction, TableRows, TableSortKey,
    },
    widgets::{
        confirmation_footer, dialog_footer, preset_select, row_switch, setting_row, settings_card,
        settings_heading, stateful_dialog, toggle, CardDisclosure, CARD_RADIUS,
    },
};

const PRESET_PREVIEW: &str = "adaptive-engine-preset-preview";
const PRESET_EDIT: &str = "adaptive-engine-preset-edit";
const PRESSURE_THRESHOLD: &str = "adaptive_engine_process.pressure_threshold";
const FOREGROUND_THRESHOLD: &str = "adaptive_engine_process.foreground_cpu_threshold";
const FOREGROUND_ZONE_SHARE: &str = "adaptive_engine_process.foreground_zone_share";
const PROCESSOR_LIMIT: &str = "adaptive_engine_process.processor_limit";
const PROCESSORS_TO_REMOVE: &str = "adaptive_engine_process.processors_to_remove";
const RESTRAINT_IDLE_TIMEOUT: &str = "adaptive_engine_process.restraint_idle_timeout";

pub(in crate::ui) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(PRESET_PREVIEW) || ui.is_dialog_open(PRESET_EDIT)
}

impl Editor {
    pub(super) fn adaptive(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        match self.tab(Page::AdaptiveEngine) {
            Tab::Setup => {
                let source = profile_index(settings);
                let numbers = &mut self.adaptive_numbers[source];
                let mut tuning = settings_card(ui).children(|ui| {
                    let mut enabled = settings.adaptive_engine.enabled;
                    let (_, row) = ui.column().w_fill().children_with_response(|ui| {
                        toggle(
                            ui,
                            &mut enabled,
                            "adaptive_engine.enable",
                            Some("adaptive_engine.enable_help"),
                        );
                    });
                    if row.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if row.clicked() {
                        enabled = !enabled;
                    }
                    if enabled != settings.adaptive_engine.enabled {
                        if enabled && has_default_tuning(&settings.adaptive_engine_process) {
                            numbers.clear();
                        }
                        set_enabled(adaptive_profile(settings), enabled);
                    }
                    ui.separator();
                    let built_in = BuiltInAdaptiveEnginePreset::ALL.map(|preset| {
                        let mut process = AdaptiveEngineProcessSettings::default();
                        apply_adaptive_engine_process_preset(&mut process, preset);
                        (process, built_in_adaptive_engine_preset_label(preset))
                    });
                    let mut choices = built_in.iter().map(|(preset, name)| (preset, name)).chain(
                        settings
                            .global()
                            .adaptive_engine_presets
                            .iter()
                            .map(|preset| (&preset.adaptive_engine_process, &preset.name)),
                    );
                    let mut tuning = comparable_adaptive_engine_process_tuning(
                        &settings.adaptive_engine_process,
                    );
                    let selected = choices.clone().position(|(preset, _)| *preset == tuning);
                    let labels: Vec<_> = choices
                        .clone()
                        .enumerate()
                        .map(|(index, (_, name))| (Some(index), name))
                        .collect();
                    let label = t!("adaptive_engine.preset");
                    let next = setting_row(ui, &label, None, |ui| {
                        preset_select(
                            ui,
                            &label,
                            &t!("adaptive_engine.custom_tuning"),
                            204,
                            selected,
                            &labels,
                        )
                    });
                    if let Some((preset, _)) = next.and_then(|index| choices.nth(index)) {
                        numbers.clear();
                        tuning.copy_cpu_behaviour_from(preset);
                        adaptive_profile(settings)
                            .adaptive_engine_process
                            .copy_cpu_behaviour_from(&tuning);
                    }
                    if enabled && !settings.adaptive_engine_process.has_enabled_policies() {
                        ui.separator();
                        ui.text(t!("adaptive_engine.no_cpu_policies")).muted();
                    }
                    tuning
                });
                self.load_topology(ui);
                let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
                settings_heading(ui, &t!("common.advanced_settings"));
                if adaptive_tuning(
                    ui,
                    &mut tuning,
                    topology,
                    &settings.global().cpu_allocation_presets,
                    Some(&mut self.adaptive_expanded[0]),
                    Some(&mut self.adaptive_numbers[source]),
                ) {
                    adaptive_profile(settings)
                        .adaptive_engine_process
                        .copy_cpu_behaviour_from(&tuning);
                }
                number_errors(ui, &self.adaptive_numbers[source]);
            }
            Tab::Game => self.game_profiles(ui, settings),
            Tab::Rules => self.adaptive_rules(ui, settings),
            Tab::Presets | Tab::Status => unreachable!("workspace renders this tab"),
        }
    }

    pub(super) fn adaptive_preset_panel(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        self.load_topology(ui);
        let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
        if adaptive_presets(
            ui,
            settings,
            topology,
            &mut self.adaptive_preset,
            &mut self.adaptive_preview,
            &mut self.adaptive_expanded[1],
            &mut self.adaptive_preset_numbers,
        ) {
            self.adaptive_numbers[profile_index(settings)].clear();
        }
        self.editor_open = ui.is_dialog_open(PRESET_EDIT);
    }

    fn adaptive_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        settings_card(ui).children(|ui| {
            let mut exclude = settings.adaptive_engine_process.exclude_service_hosts;
            tuning_switch(
                ui,
                "adaptive_engine_process.exclude_service_hosts",
                &mut exclude,
            );
            if exclude != settings.adaptive_engine_process.exclude_service_hosts {
                adaptive_profile(settings)
                    .adaptive_engine_process
                    .exclude_service_hosts = exclude;
            }
        });
        let (rows, add_rule) = rule_toolbar(
            ui,
            &settings.adaptive_engine_process.custom_rules,
            |query, rule| query.matches(rule.selector.value()),
        );
        exclusion_table(ui, settings, rows);
        let rules = &settings.adaptive_engine_process.custom_rules;
        self.path.candidates_for = RuleCandidates::Exclusion;
        if let Some(selector) = self.path.add_rule_dialog(
            ui,
            add_rule,
            false,
            &settings.global().advanced.process_guard,
            |target| {
                can_add_process_target(target, rules.iter().map(|rule| &rule.selector), |_| false)
            },
        ) {
            adaptive_profile(settings)
                .adaptive_engine_process
                .custom_rules
                .push(AdaptiveEngineExclusionRule {
                    enabled: true,
                    selector,
                });
        }
    }
}

fn exclusion_table(ui: &mut Ui<'_>, settings: &mut SettingsEditor, rows: TableRows) {
    let mut remove = None;
    let [enable, app, actions] =
        ["common.enable", "process_list.app_name", "common.actions"].map(|key| t!(key));
    let columns = [
        rule_checkbox_column(&enable, 64),
        TableColumn::new(&app)
            .sortable()
            .w(table_fill_width(ui, 600.0, 400.0)),
        TableColumn::new(&actions).w(86).align(Align::Center),
    ];
    let rows = rows.sorted(ui, |index, column| {
        let rule = &settings.adaptive_engine_process.custom_rules[index];
        match column {
            0 => TableSortKey::number(rule.enabled),
            1 => TableSortKey::target(&rule.selector),
            _ => TableSortKey::Empty,
        }
    });
    app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
        let rule = &settings.adaptive_engine_process.custom_rules[index];
        let mut enabled = rule.enabled;
        row.cell(|ui| rule_enabled(ui, &mut enabled));
        row.cell(|ui| icons.target(ui, &rule.selector));
        if enabled != rule.enabled {
            adaptive_profile(settings)
                .adaptive_engine_process
                .custom_rules[index]
                .enabled = enabled;
        }
        if row.cell(rule_remove) {
            remove = Some(index);
        }
    });
    if let Some(index) = remove {
        adaptive_profile(settings)
            .adaptive_engine_process
            .custom_rules
            .remove(index);
    }
}

pub(super) fn adaptive_profile(settings: &mut SettingsEditor) -> &mut Settings {
    if settings.selected_power_source() == PowerSourceProfile::PluggedIn
        && settings.global().on_battery.is_none()
    {
        settings.battery_profile_mut();
    }
    settings
}

fn adaptive_presets(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    topology: Option<&CpuTopology>,
    draft: &mut Option<(Option<usize>, AdaptiveEnginePreset)>,
    preview: &mut Option<(PowerSourceProfile, AdaptiveEnginePreset)>,
    expanded: &mut [bool; 4],
    numbers: &mut LimitDrafts,
) -> bool {
    let source = settings.selected_power_source();
    let built_in = BuiltInAdaptiveEnginePreset::ALL.map(|preset| {
        (
            built_in_adaptive_engine_preset_label(preset),
            t!(preset.help_key()),
        )
    });
    let names = built_in
        .each_ref()
        .map(|(name, help)| (name.as_str(), Some(help.as_ref())));
    let presets = &settings.global().adaptive_engine_presets;
    let custom_names: Vec<_> = presets.iter().map(|preset| preset.name.as_str()).collect();
    let editing = match preset_table(ui, &names, &custom_names, true) {
        Some(PresetAction::PreviewBuiltIn(index)) => {
            let mut process =
                comparable_adaptive_engine_process_tuning(&settings.adaptive_engine_process);
            apply_adaptive_engine_process_preset(
                &mut process,
                BuiltInAdaptiveEnginePreset::ALL[index],
            );
            *preview = Some((
                source,
                capture_adaptive_engine_preset(&process, built_in[index].0.clone()),
            ));
            ui.open_dialog(PRESET_PREVIEW);
            None
        }
        Some(PresetAction::PreviewCustom(index)) => {
            *preview = Some((source, presets[index].clone()));
            ui.open_dialog(PRESET_PREVIEW);
            None
        }
        Some(PresetAction::Edit(index)) => Some((Some(index), presets[index].clone())),
        Some(PresetAction::Remove(index)) => {
            settings.edit_global(|settings| settings.adaptive_engine_presets.remove(index));
            None
        }
        Some(PresetAction::Add) => Some((
            None,
            capture_adaptive_engine_preset(&settings.adaptive_engine_process, String::new()),
        )),
        None => None,
    };
    if let Some(editing) = editing {
        expanded.fill(false);
        numbers.clear();
        *draft = Some(editing);
        ui.open_dialog(PRESET_EDIT);
    }
    if let Some((index, preset)) = draft {
        let body_height = (ui.window_size().1 - 152.0).clamp(100.0, 260.0);
        let title = t!(if index.is_some() {
            "common.edit_preset"
        } else {
            "common.add_preset"
        });
        let (buttons, finished) = stateful_dialog(ui, PRESET_EDIT, title, |ui, open| {
            let conflicts = |name: &str| {
                settings
                    .global()
                    .adaptive_engine_presets
                    .iter()
                    .enumerate()
                    .any(|(position, other)| {
                        Some(position) != *index && other.name.eq_ignore_ascii_case(name.trim())
                    })
            };
            // Keep the previous error during the fade so a just-saved name never conflicts with itself.
            let conflict = ui.local_mut(
                "duplicate-preset-name",
                || false,
                |conflict| {
                    if open {
                        *conflict = conflicts(&preset.name);
                    }
                    *conflict
                },
            );
            let valid = ui.scroll().w_fill().h(body_height).gap(8).children(|ui| {
                let label = t!("adaptive_engine.preset_name");
                let field = ui.field(&label).when(conflict, |field| {
                    field.error(t!("adaptive_engine.duplicate_preset_name"))
                });
                let name_changed = field.children(|ui| {
                    ui.text_input(&mut preset.name)
                        .w_fill()
                        .placeholder(t!("adaptive_engine.preset_name_placeholder"))
                        .autofocus()
                        .changed()
                });
                let conflict = if name_changed {
                    ui.request_repaint();
                    conflicts(&preset.name)
                } else {
                    conflict
                };
                if index.is_none() {
                    let source_label = match source {
                        PowerSourceProfile::PluggedIn => t!("power_source.plugged_in"),
                        PowerSourceProfile::OnBattery => t!("power_source.on_battery"),
                    };
                    ui.text(t!(
                        "adaptive_engine.preset_capture_source",
                        source = source_label
                    ))
                    .w_fill()
                    .muted();
                } else if ui
                    .button(t!("adaptive_engine.use_current_settings"))
                    .outline()
                    .clicked()
                {
                    *preset = capture_adaptive_engine_preset(
                        &settings.adaptive_engine_process,
                        preset.name.clone(),
                    );
                    numbers.clear();
                }
                ui.collapsible(t!("adaptive_engine.preset_adjust_tuning"))
                    .children(|ui| {
                        tuning_switch(
                            ui,
                            "adaptive_engine_process.exclude_service_hosts",
                            &mut preset.adaptive_engine_process.exclude_service_hosts,
                        );
                        adaptive_tuning(
                            ui,
                            &mut preset.adaptive_engine_process,
                            topology,
                            &settings.global().cpu_allocation_presets,
                            Some(expanded),
                            Some(numbers),
                        );
                    });
                number_errors(ui, numbers);
                let tuning = &preset.adaptive_engine_process;
                let invalid = tuning
                    .validate_cpu_behaviour()
                    .and_then(|()| {
                        tuning
                            .dynamic_resource_zone_settings
                            .validate(tuning.dynamic_resource_zones_enabled)
                    })
                    .err();
                if let Some(error) = &invalid {
                    ui.alert(error).danger();
                }
                !preset.name.trim().is_empty()
                    && !conflict
                    && invalid.is_none()
                    && numbers.is_empty()
            });
            confirmation_footer(ui, t!("common.save"), valid)
        });
        let (cancel, save) = buttons.unwrap_or_default();
        if save {
            let mut saved = preset.clone();
            saved.name = preset.name.trim().to_owned();
            settings.edit_global(|settings| {
                if let Some(existing) =
                    index.and_then(|index| settings.adaptive_engine_presets.get_mut(index))
                {
                    *existing = saved;
                } else {
                    settings.adaptive_engine_presets.push(saved);
                }
            });
        }
        if cancel || save {
            ui.close_dialog(PRESET_EDIT);
        }
        if finished {
            *draft = None;
            numbers.clear();
        }
    }
    if let Some((source, preset)) = preview {
        let (buttons, finished) = stateful_dialog(ui, PRESET_PREVIEW, &preset.name, |ui, _| {
            ui.scroll().w_fill().max_h(400).gap(8).children(|ui| {
                ui.column().w_fill().disabled(true).children(|ui| {
                    let mut values =
                        comparable_adaptive_engine_process_tuning(&preset.adaptive_engine_process);
                    toggle(
                        ui,
                        &mut values.exclude_service_hosts,
                        "adaptive_engine_process.exclude_service_hosts",
                        Some("adaptive_engine_process.exclude_service_hosts_help"),
                    );
                    adaptive_tuning(
                        ui,
                        &mut values,
                        topology,
                        &settings.global().cpu_allocation_presets,
                        None,
                        None,
                    );
                });
            });
            dialog_footer(ui, |ui| {
                let close = ui.button(t!("common.close")).outline().clicked();
                let apply = ui
                    .button(t!("common.use_preset"))
                    .primary()
                    .disabled(settings.selected_power_source() != *source)
                    .clicked();
                (close, apply)
            })
        });
        let (close, apply) = buttons.unwrap_or_default();
        if apply {
            apply_adaptive_engine_preset(adaptive_profile(settings), preset);
        }
        if close || apply {
            ui.close_dialog(PRESET_PREVIEW);
        }
        if finished {
            *preview = None;
        }
        return apply;
    }
    false
}

fn adaptive_tuning(
    ui: &mut Ui<'_>,
    tuning: &mut AdaptiveEngineProcessSettings,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
    expanded: Option<&mut [bool; 4]>,
    mut numbers: Option<&mut LimitDrafts>,
) -> bool {
    let [triggers, restraint, processors, zones] = match expanded {
        Some([triggers, restraint, processors, zones]) => [
            Some(triggers),
            Some(restraint),
            Some(processors),
            Some(zones),
        ],
        None => [None, None, None, None],
    };
    let mut changed = false;
    tuning_section(
        ui,
        "adaptive_engine_process.cpu_triggers",
        triggers,
        SectionControl::None,
        |ui| {
            let sources = [
                (
                    AdaptivePressureSource::Either,
                    t!("adaptive_engine_process.pressure_source_either"),
                ),
                (
                    AdaptivePressureSource::System,
                    t!("adaptive_engine_process.pressure_source_system"),
                ),
                (
                    AdaptivePressureSource::Foreground,
                    t!("adaptive_engine_process.pressure_source_foreground"),
                ),
                (
                    AdaptivePressureSource::Both,
                    t!("adaptive_engine_process.pressure_source_both"),
                ),
            ];
            changed |= select(
                ui,
                "adaptive_engine_process.pressure_source",
                &mut tuning.pressure_source,
                &sources,
            );
            if tuning
                .pressure_source
                .supports_separate_foreground_threshold()
            {
                let mut separate = tuning.foreground_cpu_threshold_percent.is_some();
                if tuning_switch(
                    ui,
                    "adaptive_engine_process.separate_foreground_cpu_threshold",
                    &mut separate,
                ) {
                    tuning.foreground_cpu_threshold_percent =
                        separate.then_some(tuning.foreground_or_system_cpu_threshold_percent);
                    changed = true;
                }
            }
            let split_threshold = tuning.active_foreground_cpu_threshold().is_some();
            changed |= percentage_setting(
                ui,
                PRESSURE_THRESHOLD,
                &t!(if split_threshold {
                    "adaptive_engine_process.system_cpu_threshold"
                } else {
                    PRESSURE_THRESHOLD
                }),
                &mut tuning.foreground_or_system_cpu_threshold_percent,
                1..=100,
                numbers.as_deref_mut(),
            );
            if let Some(value) = tuning
                .foreground_cpu_threshold_percent
                .as_mut()
                .filter(|_| split_threshold)
            {
                changed |= percentage_setting(
                    ui,
                    FOREGROUND_THRESHOLD,
                    &t!(FOREGROUND_THRESHOLD),
                    value,
                    1..=100,
                    numbers.as_deref_mut(),
                );
            }
            let label = "adaptive_engine_process.background_app_cpu_threshold";
            changed |= percentage_setting(
                ui,
                label,
                &t!(label),
                &mut tuning.background_app_cpu_threshold_percent,
                1..=100,
                numbers.as_deref_mut(),
            );
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.reaction_time",
                &mut tuning.reaction_time_ms,
                250..=5_000,
                numbers.as_deref_mut(),
            );
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.restraint_candidate_limit",
                &mut tuning.maximum_restrained_apps,
                1..=64,
                numbers.as_deref_mut(),
            );
            ui.separator();
            ui.text(t!("adaptive_engine_process.app_recovery"))
                .font_semibold();
            let label = "adaptive_engine_process.cpu_recovery_threshold";
            changed |= percentage_setting(
                ui,
                label,
                &t!(label),
                &mut tuning.cpu_recovery_threshold_percent,
                1..=100,
                numbers.as_deref_mut(),
            );
            if tuning.cpu_recovery_threshold_percent >= tuning.background_app_cpu_threshold_percent
            {
                ui.text(t!(
                    "adaptive_engine_process.cpu_recovery_threshold_effective",
                    threshold = tuning.background_app_cpu_threshold_percent
                ))
                .muted();
            }
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.minimum_restraint_time",
                &mut tuning.minimum_restraint_time_ms,
                0..=ADAPTIVE_RESTRAINT_MAX_TIME_MS,
                numbers.as_deref_mut(),
            );
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.cpu_recovery_time",
                &mut tuning.cpu_recovery_time_seconds,
                1..=3_600,
                numbers.as_deref_mut(),
            );
        },
    );
    let restraint_toggled = tuning_section(
        ui,
        "adaptive_engine.cpu_pressure",
        restraint,
        SectionControl::Toggle(&mut tuning.cpu_pressure_restraint_enabled),
        |ui| {
            let actions = [
                (
                    AdaptiveRestraintPriority::BelowNormal,
                    t!("adaptive_engine_process.restraint_action_below_normal"),
                ),
                (
                    AdaptiveRestraintPriority::Idle,
                    t!("adaptive_engine_process.restraint_action_idle"),
                ),
                (
                    AdaptiveRestraintPriority::ProcessorPlacementOnly,
                    t!("adaptive_engine_process.restraint_action_placement_only"),
                ),
            ];
            changed |= select(
                ui,
                "adaptive_engine_process.restraint_action",
                &mut tuning.restraint_priority,
                &actions,
            );
            if !tuning.restraint_priority.is_placement_only() {
                let io = [
                    (
                        AdaptiveRestraintIoPriority::Unchanged,
                        t!("adaptive_engine_process.restraint_io_priority_unchanged"),
                    ),
                    (
                        AdaptiveRestraintIoPriority::Low,
                        t!("io_priority.priority_low"),
                    ),
                    (
                        AdaptiveRestraintIoPriority::VeryLow,
                        t!("io_priority.priority_very_low"),
                    ),
                ];
                changed |= select(
                    ui,
                    "adaptive_engine_process.restraint_io_priority",
                    &mut tuning.restraint_io_priority,
                    &io,
                );
                changed |= tuning_switch(
                    ui,
                    "adaptive_engine_process.restraint_energy_efficient_scheduling",
                    &mut tuning.restraint_energy_efficient_scheduling,
                );
            }
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.restraint_trigger_time",
                &mut tuning.restraint_trigger_time_ms,
                ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS..=ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS,
                numbers.as_deref_mut(),
            );
            changed |= numeric_setting(
                ui,
                "adaptive_engine_process.maximum_restraint_time",
                &mut tuning.maximum_restraint_time_ms,
                0..=ADAPTIVE_RESTRAINT_MAX_TIME_MS,
                numbers.as_deref_mut(),
            );
            changed |= tuning_switch(
                ui,
                "adaptive_engine_process.pause_restraint_when_idle",
                &mut tuning.pause_restraint_when_idle,
            );
            if tuning.pause_restraint_when_idle {
                changed |= numeric_setting(
                    ui,
                    RESTRAINT_IDLE_TIMEOUT,
                    &mut tuning.restraint_idle_timeout_seconds,
                    ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS..=ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS,
                    numbers.as_deref_mut(),
                );
            }
            for (key, value) in [
                (
                    "adaptive_engine_process.protect_focused_app",
                    &mut tuning.protect_focused_app,
                ),
                (
                    "adaptive_engine_process.protect_focused_children",
                    &mut tuning.protect_focused_children,
                ),
                (
                    "adaptive_engine_process.protect_non_normal_priority",
                    &mut tuning.protect_non_normal_priority,
                ),
            ] {
                changed |= tuning_switch(ui, key, value);
            }
        },
    );
    changed |= restraint_toggled;
    let placement_only = tuning.restraint_priority.is_placement_only();
    let processor_limit_enabled = tuning.limit_background_processors_enabled;
    let scope = if tuning.cpu_pressure_restraint_enabled {
        "adaptive_engine_process.placement_only_scope"
    } else {
        "adaptive_engine_process.restraint_scope_disabled"
    };
    let processors_toggled = tuning_section(
        ui,
        "adaptive_engine_process.limit_background_processors",
        processors,
        if placement_only {
            SectionControl::Status(scope)
        } else {
            SectionControl::Toggle(&mut tuning.limit_background_processors_enabled)
        },
        |ui| {
            if !placement_only {
                changed |= tuning_switch(
                    ui,
                    "adaptive_engine_process.limit_background_processors_during_restraint",
                    &mut tuning.limit_background_processors_during_restraint,
                );
                if processor_limit_enabled
                    && tuning.limit_background_processors_during_restraint
                    && !tuning.cpu_pressure_restraint_enabled
                {
                    ui.text(t!(scope)).muted();
                }
            }
            let methods = CpuAllocationMethod::ALL.map(|method| {
                let label = match method {
                    CpuAllocationMethod::CpuSetsSoft => "nav.cpu_sets_soft",
                    CpuAllocationMethod::ProcessorAffinityHard => "nav.processor_affinity_hard",
                    CpuAllocationMethod::ReduceAffinity => {
                        "adaptive_engine_process.reduce_affinity"
                    }
                };
                (method, t!(label))
            });
            changed |= select(
                ui,
                "adaptive_engine_process.cpu_allocation_method",
                &mut tuning.cpu_allocation_method,
                &methods,
            );
            if tuning.cpu_allocation_method.uses_processor_selection() {
                changed |= adaptive_processors(
                    ui,
                    false,
                    &mut tuning.background_processor_selection,
                    &mut tuning.specific_processors,
                    topology,
                    presets,
                );
                if tuning.background_processor_selection.uses_percentage() {
                    changed |= percentage_setting(
                        ui,
                        PROCESSOR_LIMIT,
                        &t!(PROCESSOR_LIMIT),
                        &mut tuning.processor_limit_percent,
                        1..=100,
                        numbers.as_deref_mut(),
                    );
                }
            } else {
                single_group_notice(ui, topology);
                changed |= numeric_setting(
                    ui,
                    PROCESSORS_TO_REMOVE,
                    &mut tuning.processors_to_remove,
                    1..=63,
                    numbers.as_deref_mut(),
                );
            }
            if tuning.cpu_allocation_method.is_hard_affinity() {
                changed |= tuning_switch(
                    ui,
                    "adaptive_engine_process.preserve_custom_affinity",
                    &mut tuning.preserve_custom_affinity,
                );
                changed |= tuning_switch(
                    ui,
                    "adaptive_engine_process.restore_child_affinity",
                    &mut tuning.restore_child_affinity,
                );
                changed |= tuning_switch(
                    ui,
                    "adaptive_engine_process.restore_affinity_before_managed_restart",
                    &mut tuning.restore_affinity_before_managed_restart,
                );
            }
        },
    );
    changed |= processors_toggled;
    let zones_toggled = tuning_section(
        ui,
        "adaptive_engine_process.dynamic_resource_zones",
        zones,
        SectionControl::Toggle(&mut tuning.dynamic_resource_zones_enabled),
        |ui| {
            single_group_notice(ui, topology);
            let zoning = &mut tuning.dynamic_resource_zone_settings;
            changed |= adaptive_processors(
                ui,
                true,
                &mut zoning.background_processor_selection,
                &mut zoning.specific_processors,
                topology,
                presets,
            );
            if zoning.background_processor_selection.uses_percentage() {
                changed |= percentage_setting(
                    ui,
                    FOREGROUND_ZONE_SHARE,
                    &t!(FOREGROUND_ZONE_SHARE),
                    &mut zoning.foreground_share_percent,
                    1..=99,
                    numbers.as_deref_mut(),
                );
            }
        },
    );
    if let Some(numbers) = numbers {
        let uses_selection = tuning.cpu_allocation_method.uses_processor_selection();
        for (key, visible) in [
            (
                FOREGROUND_THRESHOLD,
                tuning.active_foreground_cpu_threshold().is_some(),
            ),
            (RESTRAINT_IDLE_TIMEOUT, tuning.pause_restraint_when_idle),
            (PROCESSORS_TO_REMOVE, !uses_selection),
            (
                PROCESSOR_LIMIT,
                uses_selection && tuning.background_processor_selection.uses_percentage(),
            ),
            (
                FOREGROUND_ZONE_SHARE,
                tuning
                    .dynamic_resource_zone_settings
                    .background_processor_selection
                    .uses_percentage(),
            ),
        ] {
            if !visible {
                numbers.remove(key);
            }
        }
    }
    changed || zones_toggled
}

pub(super) fn number_errors(ui: &mut Ui<'_>, numbers: &LimitDrafts) {
    for draft in numbers.values() {
        ui.alert(&draft.message).danger();
    }
}

enum SectionControl<'a> {
    None,
    Toggle(&'a mut bool),
    Status(&'static str),
}

fn tuning_section(
    ui: &mut Ui<'_>,
    key: &str,
    expanded: Option<&mut bool>,
    control: SectionControl<'_>,
    content: impl FnOnce(&mut Ui<'_>),
) -> bool {
    let label = t!(key);
    let help_key = format!("{key}_help");
    let help = t!(help_key.as_str());
    let help = (help != help_key).then_some(help.as_ref());
    let theme = ui.theme();
    settings_card(ui).p(0).gap(0).children(|ui| {
        let disclosure = expanded.map(|open| {
            let disclosure = CardDisclosure::new(ui, key, *open);
            (open, disclosure)
        });
        let ((toggled, reveal), header) = ui
            .column()
            .w_fill()
            .p(16)
            .rounded(CARD_RADIUS)
            .when(disclosure.is_some(), |row| {
                row.hover(|style| style.bg(theme.muted))
                    .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
            })
            .children_with_response(|ui| {
                setting_row(ui, &label, help, |ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        let toggled = match control {
                            SectionControl::Toggle(value) => row_switch(ui, value, &label, help),
                            SectionControl::Status(key) => {
                                ui.text(t!(key)).muted();
                                false
                            }
                            SectionControl::None => false,
                        };
                        let reveal = disclosure
                            .as_ref()
                            .is_some_and(|(_, disclosure)| disclosure.button(ui, &label).clicked());
                        (toggled, reveal)
                    })
                })
            });
        let body = |ui: &mut Ui<'_>| {
            ui.column().w_fill().px(16).children(|ui| ui.separator());
            ui.column().w_fill().p(16).gap(12).children(content);
        };
        if let Some((open, disclosure)) = disclosure {
            if header.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if reveal || header.clicked() {
                *open = !*open;
            }
            disclosure.body(ui, *open, body);
        } else {
            body(ui);
        }
        toggled
    })
}

fn tuning_switch(ui: &mut Ui<'_>, key: &str, value: &mut bool) -> bool {
    let label = t!(key);
    let help_key = format!("{key}_help");
    let help = t!(help_key.as_str());
    let help = (help != help_key).then_some(help.as_ref());
    setting_row(ui, &label, help, |ui| row_switch(ui, value, &label, help))
}

fn single_group_notice(ui: &mut Ui<'_>, topology: Option<&CpuTopology>) {
    if topology.is_some_and(|layout| {
        !matches!(layout.groups(), [group] if group.number == 0 && layout.processors().len() >= 2)
    }) {
        ui.text(t!("cpu_allocation.single_group_required")).w_fill().muted();
    }
}

fn adaptive_processors(
    ui: &mut Ui<'_>,
    zoning: bool,
    selected: &mut BackgroundProcessorSelection,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
) -> bool {
    let choices = BackgroundProcessorSelection::ALL
        .map(|value| (value, background_processor_selection_label(value)));
    let key = if zoning {
        "adaptive_engine_process.zone_selection"
    } else {
        "adaptive_engine_process.processor_selection"
    };
    let mut changed = select(ui, key, selected, &choices);
    if *selected == BackgroundProcessorSelection::Custom {
        changed |= processor_picker(ui, selection, topology, true, presets);
    } else if selected.uses_percentage()
        && topology.is_some_and(|layout| {
            !layout.supports_indexed_loads() && (!zoning || layout.groups().len() == 1)
        })
    {
        ui.text(t!("cpu_allocation.indexed_load_required"))
            .w_fill()
            .muted();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    use cpui::{App, Context, Offscreen, Theme};

    struct Setup(Editor, SettingsEditor);

    #[test]
    fn least_used_notice_follows_the_current_layout_and_selection_in_both_languages() {
        use crate::cpu_topology::{test_multi_group_topology, test_topology};
        struct Picker(CpuTopology, BackgroundProcessorSelection);
        impl App for Picker {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().children(|ui| {
                    adaptive_processors(
                        ui,
                        false,
                        &mut self.1,
                        &mut CpuSelection::default(),
                        Some(&self.0),
                        &[],
                    );
                });
            }
        }
        crate::ui::test_both_languages(|language| {
            let mut page = cpui_test::Harness::new(Picker(
                test_multi_group_topology(),
                BackgroundProcessorSelection::LeastUsed,
            ));
            page.ctx.set_locale(crate::ui::locale(language));
            let warning = t!("cpu_allocation.indexed_load_required");
            page.frame();
            page.get(Role::Label, &warning);
            page.app.1 = BackgroundProcessorSelection::PerformanceCores;
            page.frame();
            assert!(page.find(Role::Label, &warning).is_none());
            page.app = Picker(test_topology(), BackgroundProcessorSelection::LeastUsed);
            page.frame();
            assert!(page.find(Role::Label, &warning).is_none());
        });
    }

    impl App for Setup {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.adaptive(ui, &mut self.1);
        }
    }

    #[test]
    fn preset_editor_dialog_stages_only_confirmed_changes() {
        struct Presets(Editor, SettingsEditor);
        impl App for Presets {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.adaptive_preset_panel(ui, &mut self.1);
            }
        }

        let editor = Editor {
            topology: Some(Ok(crate::cpu_topology::test_topology())),
            ..Editor::default()
        };
        let mut settings = Settings::default();
        settings
            .battery_profile_mut()
            .adaptive_engine_process
            .foreground_cpu_threshold_percent = Some(42);
        settings
            .adaptive_engine_presets
            .push(capture_adaptive_engine_preset(
                &settings.adaptive_engine_process,
                "Existing preset".into(),
            ));
        let mut fixture = Presets(editor, SettingsEditor::with_settings(settings));
        fixture.1.select_power_source(PowerSourceProfile::OnBattery);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("Adaptive Engine presets");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let invoke = |context: &mut Context, role, label: &str, action, data| {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing preset control {label}"));
            assert!(context.accessibility_action(ActionRequest {
                target_tree: TreeId::ROOT,
                target_node: *id,
                action,
                data,
            }));
        };
        let footer = |context: &Context| {
            context
                .accessibility()
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::Button && node.label() == Some(&t!("common.save"))
                })
                .and_then(|(_, node)| node.bounds())
                .expect("visible Save button")
        };
        let contains_label = |context: &Context, label: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Label && node.value() == Some(label))
        };
        let adjust = t!("adaptive_engine.preset_adjust_tuning");
        let name = t!("adaptive_engine.preset_name");
        let capture = t!(
            "adaptive_engine.preset_capture_source",
            source = t!("power_source.on_battery")
        );
        context.frame(&mut surface, &mut fixture);
        for save in [false, true] {
            invoke(
                &mut context,
                Role::Button,
                &t!("common.add_preset"),
                Action::Click,
                None,
            );
            context.frame(&mut surface, &mut fixture);
            assert!(fixture.0.editor_open());
            assert!(contains_label(&context, &capture));
            let tree = context.accessibility();
            assert!(tree.nodes.iter().any(|(id, node)| {
                *id == tree.focus && node.role() == Role::TextInput && node.label() == Some(&name)
            }));
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.label() == Some(&adjust) && node.is_expanded() == Some(false)
            }));
            let initial_footer = footer(&context);
            assert!(initial_footer.y1 <= 454.0);
            invoke(&mut context, Role::Button, &adjust, Action::Click, None);
            context.frame(&mut surface, &mut fixture);
            assert_eq!(footer(&context), initial_footer);
            invoke(
                &mut context,
                Role::Button,
                &t!("adaptive_engine_process.cpu_triggers"),
                Action::Click,
                None,
            );
            context.frame(&mut surface, &mut fixture);
            assert_eq!(footer(&context), initial_footer);
            invoke(
                &mut context,
                Role::TextInput,
                &name,
                Action::SetValue,
                Some(ActionData::Value("Existing preset".into())),
            );
            context.frame(&mut surface, &mut fixture);
            assert_eq!(footer(&context), initial_footer);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(t!("common.save").as_ref())
                    && node.is_disabled()
            }));
            context.frame(&mut surface, &mut fixture);
            assert!(contains_label(
                &context,
                &t!("adaptive_engine.duplicate_preset_name")
            ));
            invoke(
                &mut context,
                Role::TextInput,
                &name,
                Action::SetValue,
                Some(ActionData::Value("Quiet test".into())),
            );
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.1.global().adaptive_engine_presets.len(), 1);
            invoke(
                &mut context,
                Role::Button,
                &t!(if save { "common.save" } else { "common.cancel" }),
                Action::Click,
                None,
            );
            context.frame(&mut surface, &mut fixture);
            assert!(!fixture.0.editor_open());
            assert_eq!(fixture.1.has_unsaved_changes(), save);
        }
        let presets = &fixture.1.global().adaptive_engine_presets;
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[1].name, "Quiet test");
        assert_eq!(
            presets[1]
                .adaptive_engine_process
                .foreground_cpu_threshold_percent,
            Some(42)
        );
        assert_eq!(fixture.1.persisted().adaptive_engine_presets.len(), 1);
    }

    #[test]
    fn placement_only_and_zone_modes_show_effective_controls_and_keep_numeric_drafts() {
        let mut settings = Settings::default();
        let tuning = &mut settings.adaptive_engine_process;
        let exclusion = AdaptiveEngineExclusionRule::exact_path(r"C:\Apps\worker.exe");
        tuning.custom_rules.push(exclusion.clone());
        tuning.restraint_priority = AdaptiveRestraintPriority::ProcessorPlacementOnly;
        tuning.cpu_pressure_restraint_enabled = false;
        tuning.foreground_cpu_threshold_percent = Some(40);
        tuning.pressure_source = AdaptivePressureSource::Either;
        tuning.cpu_recovery_threshold_percent = 35;
        tuning.background_app_cpu_threshold_percent = 30;
        tuning
            .dynamic_resource_zone_settings
            .background_processor_selection = BackgroundProcessorSelection::PerformanceCores;
        let editor = Editor {
            adaptive_expanded: [[true, false, true, true], [false; 4]],
            topology: Some(Ok(crate::cpu_topology::test_topology())),
            ..Editor::default()
        };
        let mut fixture = Setup(editor, SettingsEditor::with_settings(settings));
        let mut surface = Offscreen::new(960.0, 1560.0, 1.0).expect("Adaptive Engine setup");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);

        let tree = context.accessibility();
        let label = |key: &str| {
            let text = t!(key);
            tree.nodes.iter().any(|(_, node)| {
                node.label() == Some(text.as_ref()) || node.value() == Some(text.as_ref())
            })
        };
        assert!(label("adaptive_engine_process.restraint_scope_disabled"));
        assert!(!label(
            "adaptive_engine_process.limit_background_processors_during_restraint"
        ));
        assert!(!label(FOREGROUND_ZONE_SHARE));
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.value()
                == Some(&*t!(
                    "adaptive_engine_process.cpu_recovery_threshold_effective",
                    threshold = 30
                ))
        }));
        let system = format!("{} (%)", t!("adaptive_engine_process.system_cpu_threshold"));
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::Slider && node.label() == Some(system.as_str())
        }));
        let initial = fixture
            .1
            .adaptive_engine_process
            .foreground_or_system_cpu_threshold_percent;
        for (raw, expected, valid) in [("", initial, false), ("0", 1, true), ("67", 67, true)] {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::SpinButton && node.label() == Some(system.as_str())
                })
                .expect("System CPU threshold entry");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: Some(ActionData::Value(raw.into())),
            }));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.0.has_invalid_inputs(), !valid);
            assert_eq!(
                fixture
                    .1
                    .adaptive_engine_process
                    .foreground_or_system_cpu_threshold_percent,
                expected,
            );
        }
        assert_eq!(fixture.1.adaptive_engine_process.custom_rules, [exclusion]);
    }

    #[test]
    fn opening_setup_keeps_a_saved_minimum_restraint_above_the_editor_limit() {
        let mut settings = Settings::default();
        settings.adaptive_engine_process.minimum_restraint_time_ms = 3_601_000;
        settings.adaptive_engine_process.maximum_restraint_time_ms = 0;
        settings
            .validate(&crate::application::process_rules::executable_identity())
            .unwrap();
        let editor = Editor {
            adaptive_expanded: [[true, false, false, false], [false; 4]],
            topology: Some(Ok(crate::cpu_topology::test_topology())),
            ..Editor::default()
        };
        let mut fixture = Setup(editor, SettingsEditor::with_settings(settings));
        let mut surface = Offscreen::new(960.0, 1560.0, 1.0).expect("Adaptive Engine setup");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);
        assert!(!fixture.0.has_invalid_inputs());
        assert!(!fixture.1.has_unsaved_changes());

        let labels = ["en", "zh-TW"].map(|locale| {
            t!(
                "adaptive_engine_process.minimum_restraint_time",
                locale = locale
            )
        });
        for (text, invalid, expected_value) in [
            ("", true, 3_601_000),
            ("3602000", false, 3_600_000),
            ("2500", false, 2_500),
        ] {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::SpinButton
                        && labels
                            .iter()
                            .any(|label| node.label() == Some(label.as_ref()))
                })
                .expect("Minimum restraint time entry");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: Some(ActionData::Value(text.into())),
            }));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.0.has_invalid_inputs(), invalid);
            assert_eq!(
                fixture.1.adaptive_engine_process.minimum_restraint_time_ms,
                expected_value
            );
            assert_eq!(fixture.1.has_unsaved_changes(), expected_value != 3_601_000);
        }
    }

    #[test]
    fn restraint_header_expands_independently_of_its_switch() {
        struct Tuning {
            process: AdaptiveEngineProcessSettings,
            expanded: [bool; 4],
        }

        impl App for Tuning {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                adaptive_tuning(
                    ui,
                    &mut self.process,
                    None,
                    &[],
                    Some(&mut self.expanded),
                    None,
                );
            }
        }

        let mut fixture = Tuning {
            process: AdaptiveEngineProcessSettings {
                cpu_pressure_restraint_enabled: false,
                ..AdaptiveEngineProcessSettings::default()
            },
            expanded: [false; 4],
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 720.0, 1.0).expect("Adaptive Engine setup");
        context.frame(&mut surface, &mut fixture);
        let label = t!("adaptive_engine.cpu_pressure");
        let tree = context.accessibility();
        let (switch, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Switch && node.label() == Some(label.as_ref()))
            .expect("restraint switch");
        let bounds = node.bounds().expect("right-aligned switch bounds");
        assert!(bounds.x0 > 280.0);

        context.input.pointer = Some((30.0, ((bounds.y0 + bounds.y1) / 2.0) as f32));
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut fixture);
        (context.input.released, context.input.down) = (true, false);
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.expanded[1]);
        assert!(!fixture.process.cpu_pressure_restraint_enabled);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.label() == Some(&*t!("adaptive_engine_process.restraint_action"))
                && !node.is_disabled()
        }));

        assert!(context.accessibility_action(ActionRequest {
            target_tree: TreeId::ROOT,
            target_node: *switch,
            action: Action::Click,
            data: None,
        }));
        context.frame(&mut surface, &mut fixture);
        assert!(fixture.process.cpu_pressure_restraint_enabled);
        assert!(fixture.expanded[1]);

        let tree = context.accessibility();
        let (chevron, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label.as_ref()))
            .expect("keyboard disclosure control");
        assert!(context.accessibility_action(ActionRequest {
            target_tree: TreeId::ROOT,
            target_node: *chevron,
            action: Action::Click,
            data: None,
        }));
        context.frame(&mut surface, &mut fixture);
        assert!(!fixture.expanded[1]);
        assert!(fixture.process.cpu_pressure_restraint_enabled);
    }
}
