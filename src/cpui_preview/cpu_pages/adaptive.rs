use cpui::{Align, CursorIcon, IconName, TableColumn, Ui};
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
        process_rules::{can_add_exact_process_candidate, can_add_executable_name},
        SettingsEditor,
    },
    config::{
        same_rule_executable_path, AdaptiveEngineExclusionRule, AdaptiveEngineExclusionSelector,
        AdaptiveEnginePreset, AdaptiveEngineProcessSettings, AdaptivePressureSource,
        AdaptiveRestraintIoPriority, AdaptiveRestraintPriority, BackgroundProcessorSelection,
        CpuAllocationMethod, CpuAllocationPreset, ExecutableNamePattern, ExecutableSelector,
        PowerSourceProfile, Settings, ADAPTIVE_RESTRAINT_IDLE_MAX_SECONDS,
        ADAPTIVE_RESTRAINT_IDLE_MIN_SECONDS, ADAPTIVE_RESTRAINT_MAX_TIME_MS,
        ADAPTIVE_RESTRAINT_TRIGGER_MAX_MS, ADAPTIVE_RESTRAINT_TRIGGER_MIN_MS,
    },
    cpu_topology::{CpuSelection, CpuTopology},
    foreground::{is_builtin_process_excluded, process_list::same_executable_name},
};

use super::{
    numeric_setting, percentage_setting, processor_picker, profile_index, select, Editor,
    ExclusionKind, LimitDrafts, Tab,
};
use crate::cpui_preview::{
    rule_table,
    settings_pages::{setting_row, settings_card, settings_heading, CARD_RADIUS},
    table::rule_search,
    watchdog::{remove_rule, rule_enabled, rule_remove},
};

const PRESET_PREVIEW: &str = "adaptive-engine-preset-preview";
const PRESET_EDIT: &str = "adaptive-engine-preset-edit";
const PRESSURE_THRESHOLD: &str = "adaptive_engine_process.pressure_threshold";
const FOREGROUND_THRESHOLD: &str = "adaptive_engine_process.foreground_cpu_threshold";
const FOREGROUND_ZONE_SHARE: &str = "adaptive_engine_process.foreground_zone_share";
const PROCESSOR_LIMIT: &str = "adaptive_engine_process.processor_limit";
const PROCESSORS_TO_REMOVE: &str = "adaptive_engine_process.processors_to_remove";
const RESTRAINT_IDLE_TIMEOUT: &str = "adaptive_engine_process.restraint_idle_timeout";

pub(in crate::cpui_preview) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(PRESET_PREVIEW) || ui.is_dialog_open(PRESET_EDIT)
}

impl Editor {
    pub(super) fn adaptive(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        match self.tab(Page::AdaptiveEngine) {
            Tab::Setup => {
                let source = profile_index(settings);
                let numbers = &mut self.adaptive_numbers[source];
                settings_card(ui).children(|ui| {
                    let mut enabled = settings.adaptive_engine.enabled;
                    let help = if !enabled && has_default_tuning(&settings.adaptive_engine_process)
                    {
                        t!("adaptive_engine.enable_balanced_help")
                    } else {
                        t!("adaptive_engine.enable_help")
                    };
                    let label = t!("adaptive_engine.enable");
                    let (_, row) = ui.column().w_fill().children_with_response(|ui| {
                        setting_row(ui, &label, Some(&help), |ui| {
                            ui.switch(&mut enabled, "").aria_label(&label);
                        });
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
                    let choices = adaptive_choices(settings);
                    let comparable = comparable_adaptive_engine_process_tuning(
                        &settings.adaptive_engine_process,
                    );
                    let mut selected = choices
                        .iter()
                        .position(|(preset, _)| {
                            preset.as_ref().is_some_and(|preset| *preset == comparable)
                        })
                        .unwrap_or_default();
                    let labels: Vec<_> = choices
                        .iter()
                        .enumerate()
                        .map(|(index, (_, name))| (index, name))
                        .collect();
                    let help_key = selected
                        .checked_sub(1)
                        .and_then(|index| BuiltInAdaptiveEnginePreset::ALL.get(index))
                        .map_or("adaptive_engine.preset_help", |preset| preset.help_key());
                    let label = t!("adaptive_engine.preset");
                    if setting_row(ui, &label, Some(&t!(help_key)), |ui| {
                        ui.select(&mut selected, &labels)
                            .w(204)
                            .aria_label(&label)
                            .changed()
                    }) {
                        if let Some((Some(preset), _)) = choices.get(selected) {
                            numbers.clear();
                            adaptive_profile(settings)
                                .adaptive_engine_process
                                .copy_cpu_behaviour_from(preset);
                        }
                    }
                    if enabled && !settings.adaptive_engine_process.has_enabled_policies() {
                        ui.separator();
                        ui.text(t!("adaptive_engine.no_cpu_policies")).muted();
                    }
                });
                let _ = self.topology();
                let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
                let mut tuning = settings.adaptive_engine_process.clone();
                settings_heading(ui, &t!("common.advanced_settings"));
                if adaptive_tuning(
                    ui,
                    &mut tuning,
                    topology,
                    &settings.global().cpu_allocation_presets,
                    Some(&mut self.adaptive_expanded[0]),
                    Some(&mut self.adaptive_numbers[source]),
                ) {
                    adaptive_profile(settings).adaptive_engine_process = tuning;
                }
                number_errors(ui, &self.adaptive_numbers[source]);
            }
            Tab::Rules => self.adaptive_rules(ui, settings),
            Tab::InterruptTiming => self.interrupt_timing.view(ui),
        }
    }

    pub(super) fn adaptive_preset_panel(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let _ = self.topology();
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
    }

    fn adaptive_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let mut rules = settings.adaptive_engine_process.custom_rules.clone();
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
            ui.separator();
            ui.text(t!("adaptive_engine_process.custom_rules_help")).muted();
            let choices = [
                (ExclusionKind::Path, t!("common.executable_path")),
                (ExclusionKind::Name, t!("common.executable_name")),
                (ExclusionKind::Pattern, t!("common.executable_name_pattern")),
            ];
            if select(ui, "common.match_by", &mut self.exclusion_kind, &choices) {
                self.path.text.clear();
            }
            let rule = match self.exclusion_kind {
                ExclusionKind::Path => {
                    let guard = &settings.global().advanced.process_guard;
                    self.path
                        .add_guarded(ui, "common.add_rule", guard, |path| {
                            can_add_exact_process_candidate(
                                path,
                                |path| {
                                    rules.iter().any(|rule| {
                                        rule.selector.exact_path().is_some_and(|current| {
                                            same_rule_executable_path(current, path)
                                        })
                                    })
                                },
                                |name| guard.excludes(name),
                            )
                        })
                        .map(AdaptiveEngineExclusionRule::exact_path)
                }
                ExclusionKind::Name => {
                    ui.text_input(&mut self.path.text).placeholder(t!("common.executable_name"))
                        .aria_label(t!("common.executable_name"));
                    let name = self.path.text.trim();
                    (!is_builtin_process_excluded(name)
                        && can_add_executable_name(rules.iter().filter_map(|rule| rule.selector.exact()), name))
                        .then(|| AdaptiveEngineExclusionRule::exact_name(name))
                }
                ExclusionKind::Pattern => {
                    ui.text_input(&mut self.path.text).placeholder(t!("common.executable_name_pattern"))
                        .aria_label(t!("common.executable_name_pattern"));
                    let pattern = ExecutableNamePattern::try_from(self.path.text.clone());
                    match &pattern {
                        Err(error) if !self.path.text.is_empty() => ui.text(error.as_str()).muted(),
                        _ => ui.text(t!("adaptive_engine_process.custom_rule_pattern_help")).muted(),
                    };
                    pattern.ok().filter(|pattern| {
                        !rules.iter().any(|rule| matches!(&rule.selector,
                            AdaptiveEngineExclusionSelector::NamePattern { executable_name_pattern }
                            if same_executable_name(pattern.as_str(), executable_name_pattern.as_str())))
                    }).map(|executable_name_pattern| AdaptiveEngineExclusionRule {
                        enabled: true,
                        selector: AdaptiveEngineExclusionSelector::NamePattern { executable_name_pattern },
                    })
                }
            };
            if self.exclusion_kind == ExclusionKind::Path
                || ui.button(t!("common.add_rule")).primary().disabled(rule.is_none()).clicked()
            {
                if let Some(rule) = rule {
                    rules.push(rule);
                    self.path.text.clear();
                }
            }
        });
        exclusion_table(ui, &mut rules);
        if rules != settings.adaptive_engine_process.custom_rules {
            adaptive_profile(settings)
                .adaptive_engine_process
                .custom_rules = rules;
        }
    }
}

fn exclusion_table(ui: &mut Ui<'_>, rules: &mut Vec<AdaptiveEngineExclusionRule>) {
    let mut remove = None;
    if !rules.is_empty() {
        let rows = rule_search(ui, rules, |query, rule| {
            query.matches(match &rule.selector {
                AdaptiveEngineExclusionSelector::Exact(selector) => selector.value(),
                AdaptiveEngineExclusionSelector::NamePattern {
                    executable_name_pattern,
                } => executable_name_pattern.as_str(),
            })
        });
        let [enable, app, details, actions] = [
            "common.enable",
            "process_list.app_name",
            "adaptive_engine_process.rule_match_details",
            "common.actions",
        ]
        .map(|key| t!(key));
        let columns = [
            TableColumn::new(&enable).w(64).align(Align::Center),
            TableColumn::new(&app).w(176),
            TableColumn::new(&details),
            TableColumn::new(&actions).w(86).align(Align::Center),
        ];
        rule_table(ui, &columns, rows, 600, 50, |row, index| {
            let rule = &mut rules[index];
            let (name, kind, target) = match &rule.selector {
                AdaptiveEngineExclusionSelector::Exact(ExecutableSelector::ExactPath {
                    executable_path,
                }) => (
                    std::path::Path::new(executable_path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(executable_path),
                    "common.executable_path",
                    Some(executable_path.as_str().into()),
                ),
                AdaptiveEngineExclusionSelector::Exact(ExecutableSelector::ExactName {
                    executable_name,
                }) => (
                    executable_name.as_str(),
                    "common.executable_name",
                    Some(t!("common.any_path")),
                ),
                AdaptiveEngineExclusionSelector::NamePattern {
                    executable_name_pattern,
                } => (
                    executable_name_pattern.as_str(),
                    "common.executable_name_pattern",
                    None,
                ),
            };
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.icon(IconName::FloatingWindow).size(18);
                    ui.text(name).truncate().tooltip(name);
                });
            });
            row.cell(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    if let Some(target) = target {
                        ui.text(&target).truncate().tooltip(&target);
                    }
                    ui.text(t!(kind)).text_sm().muted().truncate();
                });
            });
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
    }
    remove_rule(rules, remove, ui);
}

fn adaptive_profile(settings: &mut SettingsEditor) -> &mut Settings {
    if settings.selected_power_source() == PowerSourceProfile::PluggedIn
        && settings.global().on_battery.is_none()
    {
        settings.battery_profile_mut();
    }
    settings
}

fn adaptive_choices(
    settings: &SettingsEditor,
) -> Vec<(Option<AdaptiveEngineProcessSettings>, String)> {
    let mut result = vec![(None, t!("adaptive_engine.custom_tuning").into_owned())];
    for preset in BuiltInAdaptiveEnginePreset::ALL {
        let label = built_in_adaptive_engine_preset_label(preset);
        let mut tuning = AdaptiveEngineProcessSettings::default();
        apply_adaptive_engine_process_preset(&mut tuning, preset);
        result.push((Some(tuning), label));
    }
    result.extend(
        settings
            .global()
            .adaptive_engine_presets
            .iter()
            .map(|preset| {
                (
                    Some(preset.adaptive_engine_process.clone()),
                    preset.name.clone(),
                )
            }),
    );
    result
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
    settings_heading(ui, &t!("common.built_in_presets"));
    for preset in BuiltInAdaptiveEnginePreset::ALL {
        let name = built_in_adaptive_engine_preset_label(preset);
        if ui
            .button(&name)
            .ghost()
            .w_fill()
            .tooltip(t!(preset.help_key()))
            .clicked()
        {
            let mut process = settings.adaptive_engine_process.clone();
            apply_adaptive_engine_process_preset(&mut process, preset);
            *preview = Some((source, capture_adaptive_engine_preset(&process, name)));
            ui.open_dialog(PRESET_PREVIEW);
        }
    }
    settings_heading(ui, &t!("common.custom_presets"));
    let presets = settings.global().adaptive_engine_presets.clone();
    if presets.is_empty() {
        ui.text(t!("common.no_custom_presets")).muted();
    }
    let mut remove = None;
    for (index, preset) in presets.into_iter().enumerate() {
        ui.row().w_fill().gap(4).items_center().children(|ui| {
            if ui
                .button(&preset.name)
                .ghost()
                .w_fill()
                .tooltip(&preset.name)
                .clicked()
            {
                *preview = Some((source, preset.clone()));
                ui.open_dialog(PRESET_PREVIEW);
            }
            let edit = t!("common.edit");
            if ui
                .button(&edit)
                .icon(IconName::Edit)
                .icon_only()
                .small()
                .ghost()
                .tooltip(&edit)
                .clicked()
            {
                expanded.fill(false);
                *draft = Some((Some(index), preset));
                ui.open_dialog(PRESET_EDIT);
            }
            if rule_remove(ui) {
                remove = Some(index);
            }
        });
    }
    if let Some(index) = remove {
        settings.edit_global(|settings| settings.adaptive_engine_presets.remove(index));
    }
    if ui.button(t!("common.add_preset")).primary().clicked() {
        expanded.fill(false);
        *draft = Some((
            None,
            capture_adaptive_engine_preset(&settings.adaptive_engine_process, String::new()),
        ));
        ui.open_dialog(PRESET_EDIT);
    }
    if let Some((index, preset)) = draft {
        let mut close = false;
        ui.dialog(PRESET_EDIT)
            .title(t!(if index.is_some() {
                "common.edit_preset"
            } else {
                "common.add_preset"
            }))
            .children(|ui| {
                ui.scroll().w_fill().max_h(400).gap(8).children(|ui| {
                    ui.text_input(&mut preset.name)
                        .w_fill()
                        .placeholder(t!("adaptive_engine.preset_name_placeholder"))
                        .aria_label(t!("adaptive_engine.preset_name"));
                    ui.text(t!("adaptive_engine.preset_name_help")).muted();
                    if ui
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
                    number_errors(ui, numbers);
                });
                let name = preset.name.trim();
                let conflict = settings
                    .global()
                    .adaptive_engine_presets
                    .iter()
                    .enumerate()
                    .any(|(position, other)| {
                        Some(position) != *index && other.name.eq_ignore_ascii_case(name)
                    });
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
                if conflict {
                    ui.alert(t!("adaptive_engine.duplicate_preset_name"))
                        .danger();
                }
                let valid =
                    !name.is_empty() && !conflict && invalid.is_none() && numbers.is_empty();
                let (cancel, save) = ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    let cancel = ui.button(t!("common.cancel")).outline().clicked();
                    let save = ui
                        .button(t!("common.save"))
                        .primary()
                        .disabled(!valid)
                        .clicked();
                    (cancel, save)
                });
                if save {
                    let mut saved = preset.clone();
                    saved.name = name.to_owned();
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
                close = cancel || save;
            });
        if close {
            ui.close_dialog(PRESET_EDIT);
        }
        if !ui.is_dialog_open(PRESET_EDIT) {
            *draft = None;
            numbers.clear();
        }
        return false;
    }
    if let Some((source, preset)) = preview {
        let mut apply = false;
        let mut close = false;
        ui.dialog(PRESET_PREVIEW)
            .title(&preset.name)
            .children(|ui| {
                ui.scroll().w_fill().max_h(400).gap(8).children(|ui| {
                    ui.column().w_fill().disabled(true).children(|ui| {
                        let mut values = preset.adaptive_engine_process.clone();
                        super::super::settings_pages::toggle(
                            ui,
                            &mut values.exclude_service_hosts,
                            "adaptive_engine_process.exclude_service_hosts",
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
                ui.row().gap(8).children(|ui| {
                    close = ui.button(t!("common.close")).outline().clicked();
                    apply = ui
                        .button(t!("common.use_preset"))
                        .primary()
                        .disabled(settings.selected_power_source() != *source)
                        .clicked();
                });
            });
        if apply {
            apply_adaptive_engine_preset(adaptive_profile(settings), preset);
        }
        if close || apply {
            ui.close_dialog(PRESET_PREVIEW);
        }
        if !ui.is_dialog_open(PRESET_PREVIEW) {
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
            ui.text(t!("adaptive_engine_process.app_recovery_help"))
                .muted();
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
            let zoning = &mut tuning.dynamic_resource_zone_settings;
            ui.text(t!("adaptive_engine_process.zone_warning")).muted();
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

fn number_errors(ui: &mut Ui<'_>, numbers: &LimitDrafts) {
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
    let collapsible = expanded.is_some();
    let initially_open = expanded.as_deref().copied().unwrap_or(true);
    let theme = ui.theme();
    settings_card(ui).p(0).gap(0).children(|ui| {
        let ((toggled, reveal), header) = ui
            .column()
            .w_fill()
            .p(16)
            .rounded(CARD_RADIUS)
            .when(collapsible, |row| {
                row.hover(|style| style.bg(theme.muted))
                    .active(|style| style.bg(theme.muted.mix(theme.foreground, 0.06)))
            })
            .children_with_response(|ui| {
                setting_row(ui, &label, Some(&help), |ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        let toggled = match control {
                            SectionControl::Toggle(value) => {
                                ui.switch(value, "").aria_label(&label).changed()
                            }
                            SectionControl::Status(key) => {
                                ui.text(t!(key)).muted();
                                false
                            }
                            SectionControl::None => false,
                        };
                        let reveal = collapsible
                            && ui
                                .button(&label)
                                .icon(if initially_open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                })
                                .icon_only()
                                .ghost()
                                .tooltip(&label)
                                .clicked();
                        (toggled, reveal)
                    })
                })
            });
        let open = expanded.is_none_or(|open| {
            if header.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if reveal || header.clicked() {
                *open = !*open;
            }
            *open
        });
        if open {
            ui.column().w_fill().px(16).children(|ui| ui.separator());
            ui.column().w_fill().p(16).gap(12).children(content);
        }
        toggled
    })
}

fn tuning_switch(ui: &mut Ui<'_>, key: &str, value: &mut bool) -> bool {
    let label = t!(key);
    let help_key = format!("{key}_help");
    let help = t!(help_key.as_str());
    let help = (help != help_key).then_some(help.as_ref());
    setting_row(ui, &label, help, |ui| {
        ui.switch(value, "").aria_label(&label).changed()
    })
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
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
    use cpui::{App, Context, Offscreen, Theme};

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
        let mut fixture = Presets(editor, SettingsEditor::with_settings(Settings::default()));
        let mut surface = Offscreen::new(560.0, 680.0, 1.0).expect("Adaptive Engine presets");
        let mut context = Context::new(Theme::dark());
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
            invoke(
                &mut context,
                Role::TextInput,
                &t!("adaptive_engine.preset_name"),
                Action::SetValue,
                Some(ActionData::Value("Quiet test".into())),
            );
            context.frame(&mut surface, &mut fixture);
            assert!(fixture.1.global().adaptive_engine_presets.is_empty());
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
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "Quiet test");
        assert!(fixture.1.persisted().adaptive_engine_presets.is_empty());
    }

    #[test]
    fn placement_only_and_zone_modes_show_effective_controls_and_keep_numeric_drafts() {
        struct Setup(Editor, SettingsEditor);

        impl App for Setup {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.adaptive(ui, &mut self.1);
            }
        }

        let mut settings = Settings::default();
        let tuning = &mut settings.adaptive_engine_process;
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
        for (raw, valid) in [("101", false), ("67", true)] {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(system.as_str())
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
                if valid { 67 } else { initial },
            );
        }
    }

    #[test]
    fn opening_setup_keeps_a_saved_minimum_restraint_above_the_editor_limit() {
        struct Setup(Editor, SettingsEditor);

        impl App for Setup {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.adaptive(ui, &mut self.1);
            }
        }

        let mut settings = Settings::default();
        settings.adaptive_engine_process.minimum_restraint_time_ms = 3_601_000;
        settings.adaptive_engine_process.maximum_restraint_time_ms = 0;
        settings.validate().unwrap();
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
            ("3602000", true, 3_601_000),
            ("3601000", false, 3_601_000),
            ("3600000", false, 3_600_000),
        ] {
            let tree = context.accessibility();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput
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
