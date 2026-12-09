use std::collections::BTreeSet;

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        cpu_placement_presets::{core_presets, saved_selection_error, selection_text},
        process_rules::can_add_process_target,
        SettingsEditor,
    },
    config::{
        CpuAllocationPreset, CpuAllocationRule, CpuAllocationSettings, PowerSourceProfile, Settings,
    },
    cpu_allocation,
    cpu_topology::{CpuSelection, CpuTopology},
    features::cpu_control::cpu_allocation::CpuAllocationSnapshot,
};

use super::super::{
    table::{
        app_rule_table, rule_actions, rule_enabled, rule_target, rule_toolbar, TableRows,
        TableSortKey,
    },
    watchdog::remove_rule,
    widgets::{
        dialog_footer, preset_panel, rule_editor_buttons, settings_card, settings_heading,
        stateful_dialog, toggle_card,
    },
};
use super::{
    all_processors, cpu_dialog_body_height, modal_open, processor_picker_view,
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
    Preview(CpuAllocationPreset),
    Edit {
        index: Option<usize>,
        preset: CpuAllocationPreset,
    },
}

pub(super) struct AllocationEdit {
    source: PowerSourceProfile,
    rule: CpuAllocationRule,
    tier: Option<&'static str>,
}

struct AllocationRowEdit {
    index: usize,
    tier: Option<&'static str>,
}

impl Editor {
    pub(super) fn allocation(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        hard: bool,
        status: &CpuAllocationSnapshot,
    ) {
        let key = if hard {
            "processor_affinity_hard.enable"
        } else {
            "cpu_sets_soft.enable"
        };
        let mut enabled = allocation_settings(settings, hard).enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!(key),
            Some(&t!("cpu_allocation.rule_scope")),
        );
        if enabled != allocation_settings(settings, hard).enabled {
            allocation_settings_mut(settings, hard).enabled = enabled;
        }
        self.load_topology(ui);
        let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
        settings_heading(ui, &t!("common.rules"));
        let presets = &settings.global().cpu_allocation_presets;
        let mut rules = allocation_settings(settings, hard).rules.clone();
        let (matching_rows, add_rule) = rule_toolbar(ui, &rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let (edit, remove) = allocation_rule_table(
            ui,
            &mut rules,
            matching_rows,
            status,
            topology,
            hard,
            presets,
        );
        let power_source = settings.selected_power_source();
        if let Some(AllocationRowEdit { index, tier }) = edit {
            self.allocation_edit = Some(AllocationEdit {
                source: power_source,
                rule: rules[index].clone(),
                tier,
            });
            ui.open_dialog(ALLOCATION_EDIT);
        }
        remove_rule(&mut rules, remove);
        let guard = &settings.global().advanced.process_guard;
        if let Some(selector) =
            self.path
                .add_rule_dialog(ui, add_rule, false, Some(guard), |target| {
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
                rules.push(CpuAllocationRule {
                    enabled: true,
                    selector,
                    focus_selection: selection.clone(),
                    visible_window_selection: selection.clone(),
                    background_selection: selection,
                });
            }
        }
        if let Some(edit) = &mut self.allocation_edit {
            if edit.source != power_source {
                ui.close_dialog(ALLOCATION_EDIT);
            }
            if allocation_rule_dialog(ui, edit, &mut rules, topology, hard, presets) {
                self.allocation_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        if rules != allocation_settings(settings, hard).rules {
            allocation_settings_mut(settings, hard).rules = rules;
        }
    }
}

fn allocation_rule_table(
    ui: &mut Ui<'_>,
    rules: &mut [CpuAllocationRule],
    rows: TableRows,
    status: &CpuAllocationSnapshot,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> (Option<AllocationRowEdit>, Option<usize>) {
    let [enable, state, app, actions] = [
        "common.enable",
        "common.status",
        "process_list.app_name",
        "common.actions",
    ]
    .map(|key| t!(key));
    let [focus, window, background] = ALLOCATION_TIERS.map(|key| t!(key));
    let columns = [
        TableColumn::new(&enable)
            .sortable()
            .w(64)
            .align(Align::Center),
        TableColumn::new(&state).sortable().w(114),
        TableColumn::new(&app).sortable(),
        TableColumn::new(&focus).sortable().w(142),
        TableColumn::new(&window).sortable().w(142),
        TableColumn::new(&background).sortable().w(160),
        TableColumn::new(&actions).w(86).align(Align::Center),
    ];
    let built_in = topology
        .filter(|_| !rules.is_empty())
        .and_then(|topology| {
            let processors = cpu_allocation::logical_processors_for_topology(topology)
                .into_iter()
                .filter(|(id, _)| !hard || id.group == 0)
                .collect::<Vec<_>>();
            core_presets(topology, &processors).ok()
        })
        .unwrap_or_default();
    let unavailable = |rule: &CpuAllocationRule| {
        status
            .auto_excluded_processes
            .iter()
            .any(|path| rule.selector.matches_path(std::path::Path::new(path)))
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
    app_rule_table(
        ui,
        &columns,
        rows,
        ALLOCATION_RULES_WIDTH,
        50,
        |row, index, icons| {
            let rule = &mut rules[index];
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| {
                if unavailable(rule) {
                    ui.text(t!("common.unavailable")).muted();
                }
            });
            row.cell(|ui| icons.target(ui, &rule.selector));
            for (key, selection) in ALLOCATION_TIERS.into_iter().zip([
                &rule.focus_selection,
                &rule.visible_window_selection,
                &rule.background_selection,
            ]) {
                if row.cell(|ui| {
                    let label = selection_label(selection);
                    let detail = format!("{label} · {}", selection_text(selection));
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        ui.text(label).truncate().tooltip(&detail);
                        ui.button(t!("common.edit"))
                            .ghost()
                            .small()
                            .icon(IconName::Edit)
                            .icon_only()
                            .disabled(topology.is_none())
                            .aria_label(format_args!(
                                "{} · {} · {detail}",
                                t!(key),
                                rule.selector.value()
                            ))
                            .tooltip(&detail)
                            .clicked()
                    })
                }) {
                    edit = Some(AllocationRowEdit {
                        index,
                        tier: Some(key),
                    });
                }
            }
            let (edit_clicked, remove_clicked) = row.cell(rule_actions);
            if edit_clicked {
                edit = Some(AllocationRowEdit { index, tier: None });
            }
            if remove_clicked {
                remove = Some(index);
            }
        },
    );
    (edit, remove)
}

fn allocation_rule_dialog(
    ui: &mut Ui<'_>,
    edit: &mut AllocationEdit,
    rules: &mut [CpuAllocationRule],
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> bool {
    let draft = &mut edit.rule;
    let (save, finished) = stateful_dialog(
        ui,
        ALLOCATION_EDIT,
        t!(edit.tier.unwrap_or("common.edit_rule")),
        |ui, _| {
            rule_target(ui, &draft.selector);
            let height = cpu_dialog_body_height(ui);
            let valid = ui.scroll().w_fill().h(height).gap(8).children(|ui| {
                let mut valid = true;
                for (key, selection) in ALLOCATION_TIERS.into_iter().zip([
                    &mut draft.focus_selection,
                    &mut draft.visible_window_selection,
                    &mut draft.background_selection,
                ]) {
                    if edit.tier.is_none_or(|tier| tier == key) {
                        settings_card(ui).children(|ui| {
                            if edit.tier.is_none() {
                                settings_heading(ui, &t!(key));
                            }
                            ui.key((key, edit.tier), |ui| {
                                processor_picker_with_open(
                                    ui,
                                    selection,
                                    topology,
                                    hard,
                                    presets,
                                    edit.tier.is_some(),
                                );
                            });
                        });
                        if edit.tier.is_some() {
                            valid = topology
                                .is_some_and(|topology| valid_selection(selection, topology, hard));
                        }
                    }
                }
                valid
            });
            rule_editor_buttons(ui, ALLOCATION_EDIT, valid, true)
        },
    );
    if save == Some(true) {
        if let Some(rule) = rules
            .iter_mut()
            .find(|rule| rule.selector.same_target(&draft.selector))
        {
            rule.focus_selection = draft.focus_selection.clone();
            rule.visible_window_selection = draft.visible_window_selection.clone();
            rule.background_selection = draft.background_selection.clone();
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
    let mut opened = None;
    let mut remove = None;
    let add = preset_panel(ui, topology.is_ok(), |ui| {
        settings_heading(ui, &t!("cpu_allocation.core_presets"));
        ui.text(t!("cpu_allocation.cache_domains_help"))
            .muted()
            .w_fill();
        let core_presets = topology.as_ref().ok().map(|topology| {
            let processors = cpu_allocation::logical_processors_for_topology(topology)
                .into_iter()
                .filter(|(id, _)| !hard || id.group == 0)
                .collect::<Vec<_>>();
            core_presets(topology, &processors)
        });
        match core_presets {
            Some(Ok(presets)) => {
                for (selection, name) in presets {
                    if ui.button(&name).ghost().w_fill().tooltip(&name).clicked() {
                        opened = Some(AllocationPresetDialog::Preview(CpuAllocationPreset {
                            name,
                            selection,
                        }));
                    }
                }
            }
            Some(Err(error)) => {
                ui.alert(t!("cpu_allocation.topology_unavailable", error = error))
                    .tone(Tone::Warning);
            }
            None => {
                ui.text(t!("common.unavailable")).muted();
            }
        }

        settings_heading(ui, &t!("common.custom_presets"));
        let presets = &settings.global().cpu_allocation_presets;
        if presets.is_empty() {
            ui.text(t!("common.no_custom_presets")).muted();
        }
        for (index, preset) in presets.iter().enumerate() {
            ui.key((index, preset.name.as_str()), |ui| {
                ui.row().w_fill().gap(4).items_center().children(|ui| {
                    if ui
                        .button(&preset.name)
                        .ghost()
                        .w_fill()
                        .tooltip(&preset.name)
                        .clicked()
                    {
                        opened = Some(AllocationPresetDialog::Preview(preset.clone()));
                    }
                    let edit = t!("common.edit");
                    if ui
                        .button(&edit)
                        .ghost()
                        .small()
                        .icon(IconName::Edit)
                        .icon_only()
                        .tooltip(&edit)
                        .clicked()
                    {
                        opened = Some(AllocationPresetDialog::Edit {
                            index: Some(index),
                            preset: preset.clone(),
                        });
                    }
                    let label = t!("common.remove");
                    if ui
                        .button(&label)
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .icon_only()
                        .tooltip(&label)
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
            });
        }
    });
    if let Some(index) = remove {
        settings.edit_global(|settings| settings.cpu_allocation_presets.remove(index));
    }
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
        if let Some(opened) = opened {
            *dialog = Some(opened);
            ui.open_dialog(ALLOCATION_PRESET);
        }
    }
    let finished = match dialog {
        Some(AllocationPresetDialog::Preview(preset)) => {
            allocation_preset_preview(ui, preset, topology, hard)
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

fn allocation_preset_preview(
    ui: &mut Ui<'_>,
    preset: &CpuAllocationPreset,
    topology: &Result<CpuTopology, String>,
    hard: bool,
) -> bool {
    let (close, finished) = stateful_dialog(ui, ALLOCATION_PRESET, &preset.name, |ui, _| {
        ui.scroll().w_fill().max_h(350).gap(8).children(|ui| {
            settings_heading(ui, &t!("cpu_allocation.selected_logical_cpus"));
            match topology {
                Ok(topology) => {
                    let cores = topology
                        .processors()
                        .iter()
                        .map(|processor| processor.core)
                        .collect::<BTreeSet<_>>();
                    ui.text(t!(
                        "cpu_allocation.topology_summary",
                        processors = topology.processors().len(),
                        cores = cores.len(),
                        groups = topology.groups().len(),
                        numa_nodes = topology.numa_nodes().len()
                    ))
                    .muted()
                    .w_fill();
                    if let Err(error) = verify_selection(&preset.selection, topology, hard) {
                        ui.alert(saved_selection_error(error)).tone(Tone::Warning);
                    }
                }
                Err(_) => {
                    ui.text(t!("common.unavailable")).muted();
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
            let mut field = ui.field(&label);
            if duplicate {
                field = field.error(t!("cpu_allocation.duplicate_preset_name"));
            }
            field.children(|ui| {
                ui.text_input(&mut preset.name)
                    .placeholder(t!("cpu_allocation.preset_name_placeholder"))
                    .aria_label(&label)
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
                }
            }
        });
        dialog_footer(ui, |ui| {
            let cancel = ui.button(t!("common.cancel")).outline().clicked();
            let save = ui
                .button(t!("common.save"))
                .primary()
                .disabled(
                    preset.name.trim().is_empty()
                        || duplicate
                        || !topology.as_ref().is_ok_and(|topology| {
                            valid_selection(&preset.selection, topology, hard)
                        }),
                )
                .clicked();
            (cancel, save)
        })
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
    use cpui::{accesskit::Role, App, Context, Offscreen, Theme};

    use super::super::tests::{compact_dialog_geometry, invoke};

    #[test]
    fn allocation_rule_table_stages_selection_repairs_only_on_confirmation() {
        struct Fixture(Editor, SettingsEditor, bool);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0
                    .allocation(ui, &mut self.1, self.2, &CpuAllocationSnapshot::default());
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
                        "{} · {path} · {} · {}",
                        t!(ALLOCATION_TIERS[0]),
                        t!("cpu_allocation.unavailable_selection"),
                        selection_text(&unbound),
                    )
                } else {
                    t!("common.edit").into_owned()
                };
                invoke(&mut context, Role::Button, &command);
                context.frame(&mut surface, &mut fixture);
                assert!(fixture.0.editor_open());
                let geometry = compact_dialog_geometry(&context);
                let draft = fixture.0.allocation_edit.as_ref().expect("rule draft");
                assert_eq!(draft.tier, confirm.then_some(ALLOCATION_TIERS[0]));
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
                assert_eq!(
                    allocation_settings(&fixture.1, hard).rules[0].focus_selection,
                    unbound
                );
                invoke(
                    &mut context,
                    Role::Button,
                    &t!(if confirm {
                        "common.save"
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
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create preset surface");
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
        let settings = Settings {
            cpu_allocation_presets: vec![custom.clone()],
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
                surface.invalidate();
                context.frame(surface, fixture);
            };
        context.frame(&mut surface, &mut fixture);
        for (name, selection) in [
            (t!("cpu_allocation.all"), built_in),
            (
                std::borrow::Cow::Borrowed(custom.name.as_str()),
                custom.selection.clone(),
            ),
        ] {
            click(&mut context, &mut surface, &mut fixture, &name);
            let editor = fixture.0.allocation_preset.as_ref().expect("preview open");
            let AllocationPresetDialog::Preview(preset) = editor else {
                panic!("opened a writable preset editor");
            };
            assert_eq!(preset.selection, selection);
            let text = selection_text(&selection);
            let tree = context.accessibility();
            assert!(tree.nodes.iter().any(
                |(_, node)| node.role() == Role::Dialog && node.label() == Some(name.as_ref())
            ));
            assert!(tree
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some(text.as_str())));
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
            fixture.0.topology = Some(Ok(crate::cpu_topology::test_topology()));
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
        }
        assert_eq!(fixture.1.global().cpu_allocation_presets, vec![custom]);
        assert!(!fixture.1.has_unsaved_changes());
    }
}
