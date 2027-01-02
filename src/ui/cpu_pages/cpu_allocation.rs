use crate::application::process_rules::executable_identity;
use cpui::{Align, TableColumn, Theme, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        cpu_placement_presets::{
            core_presets, saved_selection_error, selection_text, MappingMembers, SoftMappingPreview,
        },
        process_rules::can_add_process_target,
        SettingsEditor,
    },
    config::{
        CpuAllocationPreset, CpuAllocationRule, CpuAllocationSettings, PowerSourceProfile, Settings,
    },
    cpu_topology::{CpuSelection, CpuTopology},
};

use super::super::{
    table::{
        app_rule_table, preset_table, quick_edit_trigger, rule_actions, rule_checkbox_column,
        rule_enabled, rule_target, rule_toolbar, table_fill_width, PresetAction, TableRows,
        TableSortKey,
    },
    widgets::{
        confirmation_footer, dialog_footer, rule_editor_body_height, rule_editor_buttons,
        rule_editor_tabs, settings_card, settings_heading, stateful_dialog, toggle_card,
    },
};
use super::{
    all_processors, cpu_dialog_body_height, modal_open, processor_grid, processor_picker_view,
    processor_picker_with_open, read_topology, valid_selection, verify_selection, Editor,
    ProcessorPickerLayout,
};

pub(super) const ALLOCATION_PRESET: &str = "cpui-cpu-allocation-preset";
pub(super) const ALLOCATION_EDIT: &str = "cpui-cpu-allocation-rule";
const ALLOCATION_RULES_WIDTH: i32 = 900;
const ALLOCATION_TIERS: [&str; 3] = [
    "cpu_allocation.focus",
    "common.visible_window",
    "common.background_process",
];

pub(super) enum AllocationPresetDialog {
    Preview(CpuAllocationPreset, Option<SoftMappingPreview>),
    Edit {
        index: Option<usize>,
        preset: CpuAllocationPreset,
    },
}

pub(super) struct AllocationEdit {
    source: PowerSourceProfile,
    rule: CpuAllocationRule,
    scope: AllocationEditScope,
    tab: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AllocationEditScope {
    Add,
    Rule,
    Tier(usize),
}

struct AllocationRowEdit {
    index: usize,
    scope: AllocationEditScope,
}

impl Editor {
    pub(super) fn allocation(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        hard: bool,
        exclusions: &[String],
    ) {
        let (label, help) = if hard {
            (
                t!("processor_affinity_hard.enable"),
                t!("processor_affinity_hard.enable_help"),
            )
        } else {
            (t!("cpu_sets_soft.enable"), t!("cpu_sets_soft.enable_help"))
        };
        let help = format!("{help} {}", t!("cpu_allocation.rule_scope"));
        let mut enabled = allocation_settings(settings, hard).enabled;
        toggle_card(ui, &mut enabled, &label, Some(&help));
        if enabled != allocation_settings(settings, hard).enabled {
            allocation_settings_mut(settings, hard).enabled = enabled;
        }
        self.load_topology(ui);
        let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
        settings_heading(ui, &t!("common.rules"));
        let rules = &allocation_settings(settings, hard).rules;
        let (matching_rows, add_rule) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let (edit, remove) =
            allocation_rule_table(ui, settings, matching_rows, exclusions, topology, hard);
        let power_source = settings.selected_power_source();
        if let Some(AllocationRowEdit { index, scope }) = edit {
            self.allocation_edit = Some(AllocationEdit {
                source: power_source,
                rule: allocation_settings(settings, hard).rules[index].clone(),
                scope,
                tab: 0,
            });
            ui.open_dialog(ALLOCATION_EDIT);
        }
        if let Some(index) = remove {
            allocation_settings_mut(settings, hard).rules.remove(index);
        }
        let guard = &settings.global().advanced.process_guard;
        if let Some(selector) = self
            .path
            .add_rule_dialog(ui, add_rule, true, guard, |target| {
                topology.is_some()
                    && can_add_process_target(
                        target,
                        settings
                            .cpu_sets_soft
                            .rules
                            .iter()
                            .chain(&settings.processor_affinity_hard.rules)
                            .map(|rule| &rule.selector),
                        |name| guard.excludes(name),
                    )
            })
        {
            if let Some(selection) = topology.and_then(|topology| all_processors(topology, hard)) {
                self.allocation_edit = Some(AllocationEdit {
                    source: power_source,
                    rule: CpuAllocationRule {
                        enabled: true,
                        selector,
                        focus_selection: selection.clone(),
                        visible_window_selection: selection.clone(),
                        background_selection: selection,
                    },
                    scope: AllocationEditScope::Add,
                    tab: 0,
                });
                ui.open_dialog(ALLOCATION_EDIT);
            }
        }
        if let Some(edit) = &mut self.allocation_edit {
            if edit.source != power_source {
                ui.close_dialog(ALLOCATION_EDIT);
            }
            if allocation_rule_dialog(ui, edit, settings, topology, hard) {
                self.allocation_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
    }
}

fn allocation_rule_table(
    ui: &mut Ui<'_>,
    settings: &mut SettingsEditor,
    rows: TableRows,
    exclusions: &[String],
    topology: Option<&CpuTopology>,
    hard: bool,
) -> (Option<AllocationRowEdit>, Option<usize>) {
    let rules = &allocation_settings(settings, hard).rules;
    let presets = &settings.global().cpu_allocation_presets;
    let [enable, state, app, actions] = [
        "common.enable",
        "common.status",
        "process_list.app_name",
        "common.actions",
    ]
    .map(|key| t!(key));
    let [focus, window, background] = ALLOCATION_TIERS.map(|key| t!(key));
    let columns = [
        rule_checkbox_column(&enable, 64),
        TableColumn::new(&state).sortable().w(114),
        TableColumn::new(&app).sortable().w(table_fill_width(
            ui,
            ALLOCATION_RULES_WIDTH as f32,
            94.0,
        )),
        TableColumn::new(&focus).sortable().w(142),
        TableColumn::new(&window).sortable().w(142),
        TableColumn::new(&background).sortable().w(160),
        TableColumn::new(&actions).w(86).align(Align::Center),
    ];
    let built_in = topology
        .filter(|_| !rules.is_empty())
        .and_then(|topology| {
            let processors = processor_grid::visible_processors(topology, hard);
            core_presets(topology, &processors).ok()
        })
        .unwrap_or_default();
    let unavailable = |rule: &CpuAllocationRule| {
        exclusions.iter().any(|path| {
            rule.selector
                .matches_path(std::path::Path::new(path), &executable_identity())
        })
    };
    let selection_label = |selection: &CpuSelection| {
        if topology.is_some_and(|topology| valid_selection(selection, topology, hard)) {
            built_in
                .iter()
                .map(|(selection, name)| (selection, name))
                .chain(
                    presets
                        .iter()
                        .map(|preset| (&preset.selection, &preset.name)),
                )
                .find(|(preset, _)| *preset == selection)
                .map_or_else(|| t!("common.custom"), |(_, name)| name.as_str().into())
        } else {
            t!("cpu_allocation.unavailable_selection")
        }
    };
    let rows = rows.sorted(ui, |index, column| {
        let rule = &rules[index];
        match column {
            0 => TableSortKey::number(rule.enabled),
            1 => TableSortKey::number(unavailable(rule)),
            2 => TableSortKey::target(&rule.selector),
            3..=5 => {
                let selection = [
                    &rule.focus_selection,
                    &rule.visible_window_selection,
                    &rule.background_selection,
                ][column - 3];
                TableSortKey::text(selection_label(selection))
            }
            _ => TableSortKey::Empty,
        }
    });
    let mut edit = None;
    let mut remove = None;
    let mut toggles = Vec::new();
    app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
        let rule = &rules[index];
        let mut enabled = rule.enabled;
        row.cell(|ui| rule_enabled(ui, &mut enabled));
        if enabled != rule.enabled {
            toggles.push((index, enabled));
        }
        row.cell(|ui| {
            if unavailable(rule) {
                ui.text(t!("common.unavailable")).muted();
            }
        });
        row.cell(|ui| icons.target(ui, &rule.selector));
        for (tier, (key, selection)) in ALLOCATION_TIERS
            .into_iter()
            .zip([
                &rule.focus_selection,
                &rule.visible_window_selection,
                &rule.background_selection,
            ])
            .enumerate()
        {
            if row.cell(|ui| {
                let label = selection_label(selection);
                let detail = format!("{label} · {}", selection_text(selection));
                if topology.is_none() {
                    ui.text(label).truncate().tooltip(detail);
                    return false;
                }
                let trigger = quick_edit_trigger(ui, &t!(key), rule.selector.value(), &label);
                ui.tooltip(&trigger, &detail);
                trigger.clicked()
            }) {
                edit = Some(AllocationRowEdit {
                    index,
                    scope: AllocationEditScope::Tier(tier),
                });
            }
        }
        let (edit_clicked, remove_clicked) = row.cell(rule_actions);
        if edit_clicked {
            edit = Some(AllocationRowEdit {
                index,
                scope: AllocationEditScope::Rule,
            });
        }
        if remove_clicked {
            remove = Some(index);
        }
    });
    for (index, enabled) in toggles {
        allocation_settings_mut(settings, hard).rules[index].enabled = enabled;
    }
    (edit, remove)
}

fn allocation_rule_dialog(
    ui: &mut Ui<'_>,
    edit: &mut AllocationEdit,
    settings: &mut SettingsEditor,
    topology: Option<&CpuTopology>,
    hard: bool,
) -> bool {
    let presets = &settings.global().cpu_allocation_presets;
    let AllocationEdit {
        rule: draft,
        scope,
        tab,
        ..
    } = edit;
    let scope = *scope;
    let title = match scope {
        AllocationEditScope::Add => "common.add_rule",
        AllocationEditScope::Rule => "common.edit_rule",
        AllocationEditScope::Tier(tier) => ALLOCATION_TIERS[tier],
    };
    let (save, finished) = stateful_dialog(ui, ALLOCATION_EDIT, t!(title), |ui, _| {
        rule_target(ui, &draft.selector);
        let mut selections = [
            &mut draft.focus_selection,
            &mut draft.visible_window_selection,
            &mut draft.background_selection,
        ];
        let valid = |selection: &CpuSelection| {
            topology.is_some_and(|topology| valid_selection(selection, topology, hard))
        };
        let AllocationEditScope::Tier(tier) = scope else {
            let invalid = selections.each_ref().map(|selection| !valid(selection));
            let [focus, window, background] = ALLOCATION_TIERS.map(|key| t!(key));
            let height = rule_editor_body_height(ui);
            rule_editor_tabs(
                ui,
                tab,
                &[(0, focus), (1, window), (2, background)],
                height,
                |tier| invalid[*tier],
                |ui, tier| {
                    processor_picker_with_open(ui, selections[tier], topology, hard, presets, true);
                },
            );
            if selections.each_ref().map(|selection| !valid(selection)) != invalid {
                ui.request_repaint();
            }
            let editing = scope == AllocationEditScope::Rule;
            return rule_editor_buttons(
                ui,
                ALLOCATION_EDIT,
                editing || selections.iter().all(|selection| valid(selection)),
                editing,
            );
        };
        let height = cpu_dialog_body_height(ui);
        ui.scroll().w_fill().h(height).gap(8).children(|ui| {
            settings_card(ui).children(|ui| {
                ui.key((tier, "quick"), |ui| {
                    processor_picker_with_open(ui, selections[tier], topology, hard, presets, true);
                });
            });
        });
        let (cancel, done) = confirmation_footer(ui, t!("common.done"), valid(selections[tier]));
        if cancel || done {
            ui.close_dialog(ALLOCATION_EDIT);
        }
        done
    });
    if save == Some(true) {
        if scope == AllocationEditScope::Add {
            allocation_settings_mut(settings, hard)
                .rules
                .push(draft.clone());
        } else if let Some(index) =
            allocation_settings(settings, hard)
                .rules
                .iter()
                .position(|rule| {
                    rule.selector
                        .same_target(&draft.selector, &executable_identity())
                })
        {
            let rule = &allocation_settings(settings, hard).rules[index];
            if rule.focus_selection != draft.focus_selection
                || rule.visible_window_selection != draft.visible_window_selection
                || rule.background_selection != draft.background_selection
            {
                let rule = &mut allocation_settings_mut(settings, hard).rules[index];
                rule.focus_selection.clone_from(&draft.focus_selection);
                rule.visible_window_selection
                    .clone_from(&draft.visible_window_selection);
                rule.background_selection
                    .clone_from(&draft.background_selection);
            }
        }
    }
    finished
}

fn allocation_settings(settings: &Settings, hard: bool) -> &CpuAllocationSettings {
    if hard {
        &settings.processor_affinity_hard
    } else {
        &settings.cpu_sets_soft
    }
}

fn allocation_settings_mut(settings: &mut Settings, hard: bool) -> &mut CpuAllocationSettings {
    if hard {
        &mut settings.processor_affinity_hard
    } else {
        &mut settings.cpu_sets_soft
    }
}

pub(super) fn allocation_presets(
    ui: &mut Ui<'_>,
    dialog: &mut Option<AllocationPresetDialog>,
    settings: &mut SettingsEditor,
    topology: &mut Result<CpuTopology, String>,
    hard: bool,
) {
    let built_in = topology.as_ref().map_or_else(
        |_| Vec::new(),
        |topology| {
            let processors = processor_grid::visible_processors(topology, hard);
            core_presets(topology, &processors).unwrap_or_else(|error| {
                ui.alert(t!("cpu_allocation.topology_unavailable", error = error))
                    .tone(Tone::Warning);
                Vec::new()
            })
        },
    );
    let help = t!("cpu_allocation.cache_domains_help");
    let built_in_names: Vec<_> = built_in
        .iter()
        .map(|(_, name)| (name.as_str(), None))
        .collect();
    let presets = &settings.global().cpu_allocation_presets;
    let custom_names: Vec<_> = presets.iter().map(|preset| preset.name.as_str()).collect();
    let action = ui.column().w_fill().h_fill().gap(8).children(|ui| {
        ui.text(help).muted().w_fill();
        preset_table(ui, &built_in_names, &custom_names, topology.is_ok())
    });
    let add = matches!(action, Some(PresetAction::Add));
    let mut opened = match action {
        Some(PresetAction::PreviewBuiltIn(index)) => {
            let (selection, name) = built_in[index].clone();
            Some(AllocationPresetDialog::Preview(
                CpuAllocationPreset { name, selection },
                None,
            ))
        }
        Some(PresetAction::PreviewCustom(index)) => Some(AllocationPresetDialog::Preview(
            presets[index].clone(),
            None,
        )),
        Some(PresetAction::Edit(index)) => Some(AllocationPresetDialog::Edit {
            index: Some(index),
            preset: presets[index].clone(),
        }),
        Some(PresetAction::Remove(index)) => {
            settings.edit_global(|settings| settings.cpu_allocation_presets.remove(index));
            None
        }
        Some(PresetAction::Add) | None => None,
    };
    if add || opened.is_some() {
        *topology = read_topology(ui, "cpu_allocation.preset_topology_unavailable");
        if add {
            opened = topology
                .as_ref()
                .ok()
                .and_then(|current| all_processors(current, hard))
                .map(|selection| AllocationPresetDialog::Edit {
                    index: None,
                    preset: CpuAllocationPreset {
                        name: String::new(),
                        selection,
                    },
                });
        }
        if let Some(AllocationPresetDialog::Preview(preset, mapping)) = opened.as_mut() {
            *mapping = topology
                .as_ref()
                .ok()
                .filter(|_| !hard)
                .and_then(|layout| SoftMappingPreview::read(&preset.selection, layout));
        }
        if let Some(opened) = opened {
            *dialog = Some(opened);
            ui.open_dialog(ALLOCATION_PRESET);
        }
    }
    let finished = match dialog {
        Some(AllocationPresetDialog::Preview(preset, mapping)) => {
            allocation_preset_preview(ui, preset, topology, hard, mapping.as_ref())
        }
        Some(AllocationPresetDialog::Edit { index, preset }) => {
            allocation_preset_editor(ui, *index, preset, settings, topology, hard)
        }
        None => false,
    };
    if finished {
        *dialog = None;
    }
}

fn soft_mapping_summary(ui: &mut Ui<'_>, mapping: &SoftMappingPreview) {
    let SoftMappingPreview::Checked { missing, allocated } = mapping else {
        ui.alert(t!("cpu_allocation.mapping_unavailable"))
            .tone(Tone::Warning);
        return;
    };
    if missing.count() == 0 {
        ui.text(t!(
            "cpu_allocation.mapping_found",
            allocated = allocated.count()
        ))
        .w_fill()
        .muted();
    } else {
        ui.alert(t!(
            "cpu_allocation.mapping_missing",
            count = missing.count()
        ))
        .tone(Tone::Warning);
    }
    soft_mapping_members(ui, missing, allocated);
}

pub(super) fn soft_mapping_members(
    ui: &mut Ui<'_>,
    missing: &MappingMembers,
    allocated: &MappingMembers,
) {
    if missing.count() != 0 {
        ui.text(t!(
            "cpu_allocation.mapping_missing_members",
            processors = missing.processors.as_str()
        ))
        .w_fill();
    }
    if allocated.count() != 0 {
        ui.text(t!(
            "cpu_allocation.mapping_allocated_members",
            processors = allocated.processors.as_str()
        ))
        .w_fill();
    }
}

fn allocation_preset_preview(
    ui: &mut Ui<'_>,
    preset: &CpuAllocationPreset,
    topology: &Result<CpuTopology, String>,
    hard: bool,
    mapping: Option<&SoftMappingPreview>,
) -> bool {
    let (close, finished) = stateful_dialog(ui, ALLOCATION_PRESET, &preset.name, |ui, _| {
        let height = cpu_dialog_body_height(ui);
        ui.scroll().w_fill().max_h(height).gap(8).children(|ui| {
            match topology {
                Ok(topology) => match verify_selection(&preset.selection, topology, hard) {
                    Ok(()) => {
                        if let Some(mapping) = mapping {
                            soft_mapping_summary(ui, mapping);
                        }
                        let visible = processor_grid::visible_processors(topology, hard);
                        let mut members = preset.selection.processors().to_vec();
                        let theme = Theme {
                            disabled_opacity: 1.0,
                            ..ui.theme()
                        };
                        ui.with_theme(theme, |ui| {
                            processor_grid::selection_grid(
                                ui,
                                topology,
                                &visible,
                                &mut members,
                                true,
                                false,
                            );
                        });
                        return;
                    }
                    Err(error) => {
                        ui.alert(saved_selection_error(
                            error,
                            &preset.selection,
                            topology,
                            hard,
                        ))
                        .tone(Tone::Warning);
                    }
                },
                Err(error) => {
                    ui.alert(t!("cpu_allocation.topology_unavailable", error = error))
                        .tone(Tone::Warning);
                }
            }
            ui.text(selection_text(&preset.selection)).w_fill();
        });
        dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked())
    });
    if close == Some(true) {
        ui.close_dialog(ALLOCATION_PRESET);
    }
    finished
}

fn allocation_preset_editor(
    ui: &mut Ui<'_>,
    index: Option<usize>,
    preset: &mut CpuAllocationPreset,
    settings: &mut SettingsEditor,
    topology: &mut Result<CpuTopology, String>,
    hard: bool,
) -> bool {
    let title = if index.is_some() {
        t!("common.edit_preset")
    } else {
        t!("common.add_preset")
    };
    let (buttons, finished) = stateful_dialog(ui, ALLOCATION_PRESET, title, |ui, open| {
        let height = cpu_dialog_body_height(ui);
        let name = preset.name.trim();
        // A newly saved preset must not conflict with itself while the editor fades out.
        let duplicate = ui.local_mut(
            "duplicate-preset-name",
            || false,
            |duplicate| {
                if open {
                    *duplicate = settings
                        .global()
                        .cpu_allocation_presets
                        .iter()
                        .enumerate()
                        .any(|(i, preset)| {
                            Some(i) != index && preset.name.trim().eq_ignore_ascii_case(name)
                        });
                }
                *duplicate
            },
        );
        ui.scroll().w_fill().h(height).gap(8).children(|ui| {
            let label = t!("cpu_allocation.preset_name");
            let field = ui.field(&label).when(duplicate, |field| {
                field.error(t!("cpu_allocation.duplicate_preset_name"))
            });
            field.children(|ui| {
                ui.text_input(&mut preset.name)
                    .placeholder(t!("cpu_allocation.preset_name_placeholder"))
                    .autofocus()
                    .w_fill();
            });
            match topology {
                Ok(topology) => {
                    processor_picker_view(
                        ui,
                        &mut preset.selection,
                        Some(topology),
                        hard,
                        &[],
                        ProcessorPickerLayout::Preset,
                    );
                }
                Err(error) => {
                    ui.alert(t!("cpu_allocation.topology_unavailable", error = error))
                        .tone(Tone::Warning);
                    ui.text(selection_text(&preset.selection)).w_fill().muted();
                }
            }
        });
        let valid = !preset.name.trim().is_empty()
            && !duplicate
            && topology
                .as_ref()
                .is_ok_and(|topology| valid_selection(&preset.selection, topology, hard));
        confirmation_footer(ui, t!("common.save"), valid)
    });
    let (mut close, save) = buttons.unwrap_or_default();
    if save {
        *topology = read_topology(ui, "cpu_allocation.preset_topology_unavailable");
        if topology
            .as_ref()
            .is_ok_and(|current| valid_selection(&preset.selection, current, hard))
        {
            preset.name = preset.name.trim().to_owned();
            settings.edit_global(|settings| match index {
                Some(index) => settings.cpu_allocation_presets[index] = preset.clone(),
                None => settings.cpu_allocation_presets.push(preset.clone()),
            });
            close = true;
        } else {
            ui.request_repaint();
        }
    }
    if close {
        ui.close_dialog(ALLOCATION_PRESET);
    }
    finished
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigation::Page;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, Toggled, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::super::tests::{compact_dialog_geometry, invoke};

    #[test]
    fn processor_picker_keeps_missing_and_unsupported_members_distinct_in_both_languages() {
        use crate::cpu_topology::{LogicalProcessor, ProcessorGroup, ProcessorId};

        struct Picker {
            selection: CpuSelection,
            topology: Option<CpuTopology>,
            hard: bool,
        }
        impl App for Picker {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                processor_picker_view(
                    ui,
                    &mut self.selection,
                    self.topology.as_ref(),
                    self.hard,
                    &[],
                    ProcessorPickerLayout::Preset,
                );
            }
        }

        let layout = |second_group_has_cpu_zero: bool| {
            let groups = vec![
                ProcessorGroup {
                    number: 0,
                    active_mask: (1 << 63) | 1,
                },
                ProcessorGroup {
                    number: 1,
                    active_mask: (1 << 63) | u64::from(second_group_has_cpu_zero),
                },
            ];
            let mut cpus = Vec::new();
            for group in &groups {
                for number in [0, 63] {
                    if group.active_mask & (1_u64 << number) != 0 {
                        let id = ProcessorId {
                            group: group.number,
                            number,
                        };
                        cpus.push(LogicalProcessor {
                            id,
                            core: id,
                            efficiency_class: 0,
                        });
                    }
                }
            }
            CpuTopology::new(cpus, groups, Vec::new(), Vec::new()).unwrap()
        };
        let original = layout(true);
        let changed = layout(false);
        let selection = all_processors(&original, false).unwrap();
        assert!(valid_selection(&selection, &original, false));
        assert!(!valid_selection(&selection, &original, true));
        assert!(!valid_selection(&selection, &changed, false));

        crate::ui::test_both_languages(|language| {
            let mut surface = Offscreen::new(560.0, 740.0, 1.0).unwrap();
            for (topology, hard) in [
                (Some(&original), false),
                (Some(&original), true),
                (Some(&changed), false),
                (Some(&changed), true),
                (None, false),
            ] {
                let mut picker = Picker {
                    selection: selection.clone(),
                    topology: topology.cloned(),
                    hard,
                };
                let mut context = Context::new(if hard { Theme::dark() } else { Theme::light() });
                context.set_locale(crate::ui::locale(language));
                context.frame(&mut surface, &mut picker);
                let tree = context.accessibility();
                let visible = |text: &str| {
                    tree.nodes
                        .iter()
                        .any(|(_, node)| node.value().is_some_and(|value| value.contains(text)))
                };
                assert_eq!(picker.selection, selection);
                assert!(!tree.nodes.iter().any(|(_, node)| node.label()
                    == Some(t!("cpu_allocation.use_this_selection").as_ref())));
                if topology.is_none() {
                    assert!(visible(&t!("cpu_allocation.layout_unknown")));
                    assert!(visible(&selection_text(&selection)));
                    assert!(!visible(&t!(
                        "cpu_allocation.missing_members",
                        processors = ""
                    )));
                    continue;
                }
                assert!(visible(&t!(if hard {
                    "cpu_allocation.group_zero_hint"
                } else {
                    "cpu_allocation.cross_group_hint"
                })));
                let drift = topology == Some(&changed);
                assert_eq!(
                    visible(&t!("cpu_allocation.selection_topology_changed")),
                    drift
                );
                assert_eq!(
                    visible(&t!(
                        "cpu_allocation.missing_members",
                        processors = "G1:CPU 0"
                    )),
                    drift
                );
                let outside = if drift {
                    "G1:CPU 63"
                } else {
                    "G1:CPU 0, G1:CPU 63"
                };
                assert_eq!(
                    visible(&t!(
                        "cpu_allocation.outside_group_zero",
                        processors = outside
                    )),
                    hard
                );
                let tiles = tree.nodes.iter().filter(|(_, node)| {
                    node.role() == Role::Button
                        && node.label().is_some_and(|label| label.contains(":CPU "))
                });
                let expected = if hard {
                    2
                } else if drift {
                    3
                } else {
                    4
                };
                assert_eq!(tiles.clone().count(), expected);
                for (_, tile) in tiles {
                    assert_eq!(tile.is_disabled(), hard || drift);
                }
            }

            // Render supplied results on the same sparse layout, independent of the host.
            struct Preview(
                CpuAllocationPreset,
                Result<CpuTopology, String>,
                SoftMappingPreview,
            );
            impl App for Preview {
                fn ui(&mut self, ui: &mut Ui<'_>) {
                    ui.open_dialog(ALLOCATION_PRESET);
                    allocation_preset_preview(ui, &self.0, &self.1, false, Some(&self.2));
                }
            }
            let preset = CpuAllocationPreset {
                name: "G0 + G1".into(),
                selection,
            };
            let mut preview = Preview(preset, Ok(original), SoftMappingPreview::Unavailable);
            let members = preview.0.selection.processors();
            let allocated_text = t!(
                "cpu_allocation.mapping_allocated_members",
                processors = "G1:CPU 63"
            );
            for (mapping, expected) in [
                (
                    SoftMappingPreview::Checked {
                        missing: MappingMembers::new([]),
                        allocated: MappingMembers::new(&members[3..]),
                    },
                    vec![
                        t!("cpu_allocation.mapping_found", allocated = 1),
                        allocated_text.clone(),
                    ],
                ),
                (
                    SoftMappingPreview::Checked {
                        missing: MappingMembers::new(&members[1..3]),
                        allocated: MappingMembers::new(&members[3..]),
                    },
                    vec![
                        t!("cpu_allocation.mapping_missing", count = 2),
                        t!(
                            "cpu_allocation.mapping_missing_members",
                            processors = "G0:CPU 63, G1:CPU 0"
                        ),
                        allocated_text,
                    ],
                ),
                (
                    SoftMappingPreview::Unavailable,
                    vec![t!("cpu_allocation.mapping_unavailable")],
                ),
            ] {
                preview.2 = mapping;
                let mut theme = Theme::light();
                theme.motion = 0.0;
                let mut context = Context::new(theme);
                context.set_locale(crate::ui::locale(language));
                context.frame(&mut surface, &mut preview);
                for label in expected {
                    assert!(
                        context.accessibility().nodes.iter().any(|(_, node)| {
                            node.label() == Some(label.as_ref())
                                || node.value() == Some(label.as_ref())
                        }),
                        "missing {label}"
                    );
                }
            }
        });
    }

    #[test]
    fn allocation_rule_table_stages_selection_repairs_only_on_confirmation() {
        struct Fixture(Editor, SettingsEditor, bool);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.allocation(ui, &mut self.1, self.2, &[]);
            }
        }

        for (width, hard) in [(560.0, false), (1400.0, true)] {
            let topology = crate::cpu_topology::test_topology();
            let repaired = CpuSelection::from_group_zero_mask(&topology, 3).unwrap();
            let unbound = CpuSelection::new(repaired.processors().to_vec(), None).unwrap();
            let path = r"C:\Apps\placement.exe";
            let mut settings = Settings::default();
            allocation_settings_mut(&mut settings, hard)
                .rules
                .push(CpuAllocationRule {
                    enabled: true,
                    selector: path.into(),
                    focus_selection: unbound.clone(),
                    visible_window_selection: repaired.clone(),
                    background_selection: repaired.clone(),
                });
            let editor = Editor {
                topology: Some(Ok(topology)),
                ..Editor::default()
            };
            let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings), hard);
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            context.frame(&mut surface, &mut fixture);
            let table = context
                .accessibility()
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Table)
                .and_then(|(_, node)| node.bounds())
                .expect("CPU allocation rules table");
            if width < ALLOCATION_RULES_WIDTH as f32 {
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = ALLOCATION_RULES_WIDTH as f32;
                context.frame(&mut surface, &mut fixture);
            }
            for confirm in [false, true] {
                let command = if confirm {
                    format!(
                        "{} · {path} · {}",
                        t!(ALLOCATION_TIERS[0]),
                        t!("cpu_allocation.unavailable_selection"),
                    )
                } else {
                    t!("common.edit").into_owned()
                };
                invoke(&mut context, Role::Button, &command);
                context.frame(&mut surface, &mut fixture);
                assert!(fixture.0.editor_open());
                let geometry = compact_dialog_geometry(&context);
                let draft = fixture.0.allocation_edit.as_ref().expect("rule draft");
                assert!(
                    draft.scope
                        == if confirm {
                            AllocationEditScope::Tier(0)
                        } else {
                            AllocationEditScope::Rule
                        }
                );
                let choose = t!("cpu_limiter.choose_processors");
                invoke(&mut context, Role::Button, &choose);
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                invoke(&mut context, Role::Button, &choose);
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                invoke(
                    &mut context,
                    Role::Button,
                    &t!("cpu_allocation.use_this_selection"),
                );
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                let draft = fixture.0.allocation_edit.as_ref().expect("rule draft");
                assert_eq!(draft.rule.focus_selection, repaired);
                if !confirm {
                    for key in [ALLOCATION_TIERS[1], ALLOCATION_TIERS[0]] {
                        invoke(&mut context, Role::Tab, &t!(key));
                        context.frame(&mut surface, &mut fixture);
                        assert_eq!(compact_dialog_geometry(&context), geometry);
                    }
                    assert_eq!(
                        fixture
                            .0
                            .allocation_edit
                            .as_ref()
                            .unwrap()
                            .rule
                            .focus_selection,
                        repaired
                    );
                }
                assert_eq!(
                    allocation_settings(&fixture.1, hard).rules[0].focus_selection,
                    unbound
                );
                invoke(
                    &mut context,
                    Role::Button,
                    &t!(if confirm {
                        "common.done"
                    } else {
                        "common.cancel"
                    }),
                );
                context.frame(&mut surface, &mut fixture);
                assert!(!fixture.0.editor_open());
                assert_eq!(fixture.1.has_unsaved_changes(), confirm);
            }
            let staged = &allocation_settings(&fixture.1, hard).rules[0];
            assert_eq!(staged.focus_selection, repaired);
            assert_eq!(staged.visible_window_selection, repaired);
            assert_eq!(staged.background_selection, repaired);
            assert!(staged.enabled);
            assert_eq!(
                allocation_settings(fixture.1.persisted(), hard).rules[0].focus_selection,
                unbound
            );

            invoke(&mut context, Role::Button, &t!("common.add_rule"));
            context.frame(&mut surface, &mut fixture);
            let search = t!("common.search_running_apps");
            let (field, _) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(&search))
                .expect("running-app search field");
            let app = r"C:\Apps\new-placement.exe";
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: field,
                data: Some(ActionData::Value(app.into())),
            }));
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::Button, &t!("common.continue"));
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::Tab, &t!(ALLOCATION_TIERS[2]));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(allocation_settings(&fixture.1, hard).rules.len(), 1);
            invoke(&mut context, Role::Button, &t!("common.add_rule"));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(
                allocation_settings(&fixture.1, hard).rules[1]
                    .selector
                    .value(),
                app
            );
            assert_eq!(
                allocation_settings(fixture.1.persisted(), hard).rules.len(),
                1
            );
        }
    }

    #[test]
    fn allocation_preset_editor_shows_ready_processor_choices_with_a_stable_footer() {
        struct Fixture(
            CpuAllocationPreset,
            SettingsEditor,
            Result<CpuTopology, String>,
        );
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(ALLOCATION_PRESET);
                allocation_preset_editor(ui, None, &mut self.0, &mut self.1, &mut self.2, false);
            }
        }

        let topology = crate::cpu_topology::test_topology();
        let preset = CpuAllocationPreset {
            name: "Test".to_owned(),
            selection: all_processors(&topology, false).expect("fixture processors"),
        };
        let mut fixture = Fixture(
            preset,
            SettingsEditor::with_settings(Settings::default()),
            Ok(topology),
        );
        let mut surface = Offscreen::new(544.0, 470.0, 1.0).expect("create preset surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        let geometry = compact_dialog_geometry(&context);
        let tree = context.accessibility();
        let name = t!("cpu_allocation.preset_name");
        assert!(tree.nodes.iter().any(|(id, node)| {
            *id == tree.focus && node.role() == Role::TextInput && node.label() == Some(&name)
        }));
        let core_presets = t!("cpu_allocation.core_presets");
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::ComboBox && node.label() == Some(&core_presets)
        }));
        let [first, eighth] = [0, 7].map(|number| {
            let prefix = format!("G0:CPU {number} (");
            tree.nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::Button
                        && node.label().is_some_and(|label| label.starts_with(&prefix))
                })
                .and_then(|(_, node)| node.bounds())
                .expect("processor tile in the compact preset editor")
        });
        assert_eq!(first.y0, eighth.y0, "eight CPUs fit on the first row");
        let processor = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .filter(|label| node.role() == Role::Button && label.starts_with("G0:CPU 1 ("))
            })
            .expect("processor toggle visible immediately");
        invoke(&mut context, Role::Button, processor);
        context.frame(&mut surface, &mut fixture);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.selection.processors().len(), 63);
        let count = t!(
            "cpu_allocation.preset_selected_count",
            count = 63,
            total = 64
        );
        let custom = t!("common.custom");
        let tree = context.accessibility();
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(&count) || node.value() == Some(&count)));
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.label() == Some(&core_presets) && node.value() == Some(&custom)
        }));
        assert_eq!(compact_dialog_geometry(&context), geometry);

        invoke(&mut context, Role::ComboBox, &core_presets);
        context.frame(&mut surface, &mut fixture);
        invoke(&mut context, Role::ListBoxOption, &t!("cpu_allocation.all"));
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.0.selection.processors().len(), 64);
        assert!(!fixture.1.has_unsaved_changes());
        assert_eq!(compact_dialog_geometry(&context), geometry);

        let unbound = CpuSelection::new(fixture.0.selection.processors().to_vec(), None).unwrap();
        fixture.0.selection = unbound.clone();
        surface.invalidate();
        context.frame(&mut surface, &mut fixture);
        let save = t!("common.save");
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.label() == Some(&save) && node.is_disabled() }));
        assert_eq!(fixture.0.selection, unbound);
        invoke(
            &mut context,
            Role::Button,
            &t!("cpu_allocation.use_this_selection"),
        );
        context.frame(&mut surface, &mut fixture);
        assert_ne!(fixture.0.selection, unbound);
        assert_eq!(compact_dialog_geometry(&context), geometry);
    }

    #[test]
    fn built_in_and_custom_cpu_presets_open_read_only_dialogs() {
        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.presets(ui, Page::CpuSetsSoft, &mut self.1);
            }
        }

        let custom = CpuAllocationPreset {
            name: "My CPU selection".to_owned(),
            selection: crate::cpu_topology::test_selection(1),
        };
        let stale = CpuAllocationPreset {
            name: "Unverified selection".to_owned(),
            selection: CpuSelection::new(custom.selection.processors().to_vec(), None).unwrap(),
        };
        let settings = Settings {
            cpu_allocation_presets: vec![custom.clone(), stale.clone()],
            ..Settings::default()
        };
        let topology = crate::cpu_topology::test_topology();
        let built_in = all_processors(&topology, false).expect("fixture processors");
        let editor = Editor {
            topology: Some(Ok(topology)),
            ..Editor::default()
        };
        let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings));
        let mut surface = Offscreen::new(640.0, 600.0, 1.0).expect("create presets surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let click =
            |context: &mut Context, surface: &mut Offscreen, fixture: &mut Fixture, label: &str| {
                let bounds = context
                    .accessibility()
                    .nodes
                    .iter()
                    .find_map(|(_, node)| {
                        (node.role() == Role::Button && node.label() == Some(label))
                            .then(|| node.bounds())
                            .flatten()
                    })
                    .unwrap_or_else(|| panic!("missing preset control {label}"));
                context.input.pointer = Some((
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                ));
                (context.input.pressed, context.input.down) = (true, true);
                context.frame(surface, fixture);
                (context.input.released, context.input.down) = (true, false);
                context.frame(surface, fixture);
                // Keep the rendered preview independent of the host's topology refresh.
                fixture.0.topology = Some(Ok(crate::cpu_topology::test_topology()));
                surface.invalidate();
                context.frame(surface, fixture);
            };
        context.frame(&mut surface, &mut fixture);
        for (name, selection, verified) in [
            (t!("cpu_allocation.all").as_ref(), &built_in, true),
            (custom.name.as_str(), &custom.selection, true),
            (stale.name.as_str(), &stale.selection, false),
        ] {
            click(&mut context, &mut surface, &mut fixture, name);
            let editor = fixture.0.allocation_preset.as_ref().expect("preview open");
            let AllocationPresetDialog::Preview(preset, _) = editor else {
                panic!("opened a writable preset editor");
            };
            assert_eq!(&preset.selection, selection);
            let tree = context.accessibility();
            assert!(tree
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Dialog && node.label() == Some(name)));
            let tiles = tree
                .nodes
                .iter()
                .filter_map(|(_, node)| {
                    let label = node.label()?.strip_prefix("G0:CPU ")?;
                    (node.role() == Role::Button).then_some((label, node))
                })
                .collect::<Vec<_>>();
            if verified {
                let count = t!(
                    "cpu_allocation.preset_selected_count",
                    count = selection.processors().len(),
                    total = built_in.processors().len()
                );
                assert!(tree
                    .nodes
                    .iter()
                    .any(|(_, node)| node.value() == Some(count.as_ref())));
                assert_eq!(tiles.len(), built_in.processors().len());
                for (label, node) in tiles {
                    let number: u8 = label.split_once(' ').unwrap().0.parse().unwrap();
                    let selected = selection.processors().iter().any(|id| id.number == number);
                    assert_eq!(
                        node.toggled(),
                        Some(if selected {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                    );
                    assert!(node.is_disabled());
                }
            } else {
                assert!(tiles.is_empty());
                let topology = crate::cpu_topology::test_topology();
                let error = saved_selection_error(
                    verify_selection(selection, &topology, false).unwrap_err(),
                    selection,
                    &topology,
                    false,
                );
                let text = selection_text(selection);
                assert!(tree.nodes.iter().any(|(_, node)| {
                    node.label() == Some(error.as_str()) || node.value() == Some(error.as_str())
                }));
                assert!(tree
                    .nodes
                    .iter()
                    .any(|(_, node)| node.value() == Some(text.as_str())));
            }
            assert!(!tree
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Button
                    && node.label() == Some(t!("common.save").as_ref())));
            click(
                &mut context,
                &mut surface,
                &mut fixture,
                &t!("common.close"),
            );
            assert!(fixture.0.allocation_preset.is_none());
        }
        assert_eq!(
            fixture.1.global().cpu_allocation_presets,
            vec![custom, stale]
        );
        assert!(!fixture.1.has_unsaved_changes());
    }
}
