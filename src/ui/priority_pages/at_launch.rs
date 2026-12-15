use super::{
    app_rule_table, priority_label, rule_remove, rule_select, table_fill_width, Editor,
    TableSortKey,
};
use crate::application::process_rules::executable_identity;
use crate::ui::table::{rule_checkbox_column, rule_toolbar_with_query};
use crate::{
    application::{
        priority_control::{Kind, Value},
        SettingsEditor,
    },
    config::{
        ExecutableSelector, ProcessIoPrioritySetting, ProcessMemoryPrioritySetting,
        ProcessPriorityAtLaunchRule, ProcessPrioritySetting,
    },
};
use cpui::{Align, TableColumn, Ui};
use rust_i18n::t;

impl Editor {
    pub(super) fn at_launch_rules(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        kind: Kind,
    ) {
        if let Some(error) = settings.launch_priority_error() {
            ui.alert(t!(
                "process_priority.at_launch_reconcile_failed",
                error = error
            ))
            .warning();
            if ui
                .button(t!("process_priority.at_launch_retry"))
                .outline()
                .disabled(settings.has_unsaved_changes())
                .clicked()
            {
                settings.retry_launch_priority();
            }
        }
        let global = settings.global();
        if !global.general.allow_cross_session_process_control {
            ui.text(t!("process_priority.at_launch_session"))
                .w_fill()
                .muted();
        }
        let rules = &global.process_priority_at_launch.rules;
        let request = self.launch_path.take();
        let existing = request.as_deref().and_then(|path| {
            rules
                .iter()
                .find(|rule| rule.matches_path(path, &executable_identity()))
        });
        if let Some(path) = request.as_deref().filter(|_| existing.is_none()) {
            self.reveal_added_launch_rule = true;
            self.path
                .open_add_rule(ui, Some(&ExecutableSelector::from(path)));
        }
        let query = existing.map(|rule| rule.executable_path.as_str());
        let (rows, (), add) = rule_toolbar_with_query(
            ui,
            rules,
            |query, rule| query.matches(&rule.executable_path),
            |_| (),
            query,
        );
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::target(&ExecutableSelector::from(rule.executable_path.as_str())),
                2 => priority_rank(rule.priority, &ProcessPrioritySetting::ADVANCED_ALL),
                3 => priority_rank(rule.io_priority, &ProcessIoPrioritySetting::ALL),
                4 => priority_rank(rule.memory_priority, &ProcessMemoryPrioritySetting::ALL),
                _ => TableSortKey::Empty,
            }
        });
        let cpu_choices = launch_choices(
            &ProcessPrioritySetting::ADVANCED_ALL,
            |value| {
                ProcessPriorityAtLaunchRule::supports_priority(value)
                    && (value != ProcessPrioritySetting::High
                        || global.advanced.expose_all_priority_values)
            },
            Value::Process,
        );
        let io_choices = launch_choices(
            &ProcessIoPrioritySetting::ALL,
            ProcessPriorityAtLaunchRule::supports_io_priority,
            Value::Io,
        );
        let memory_choices = launch_choices(
            &ProcessMemoryPrioritySetting::ALL,
            ProcessPriorityAtLaunchRule::supports_memory_priority,
            Value::Memory,
        );
        let enable = t!("common.enable");
        let app = t!("process_list.app_name");
        let priority = t!("nav.process_priority");
        let io = t!("nav.io_priority");
        let memory = t!("nav.memory_priority");
        let actions = t!("common.actions");
        let columns = [
            rule_checkbox_column(&enable, 62),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 680.0, 158.0)),
            TableColumn::new(&priority).sortable().w(144),
            TableColumn::new(&io).sortable().w(108),
            TableColumn::new(&memory).sortable().w(126),
            TableColumn::new(&actions).w(58).align(Align::Center),
        ];
        let mut remove = None;
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &settings.global().process_priority_at_launch.rules[index];
            let target = ExecutableSelector::from(rule.executable_path.as_str());
            let mut draft = ProcessPriorityAtLaunchRule {
                enabled: true,
                ..rule.clone()
            };
            let permitted = draft.is_permitted(settings.global());
            draft.enabled = rule.enabled;
            row.cell(|ui| {
                ui.column().items_center().children(|ui| {
                    ui.checkbox(&mut draft.enabled, "")
                        .aria_label(format!("{enable} · {}", rule.executable_path))
                        .disabled(!rule.enabled && !permitted);
                    if !permitted {
                        let (label, help) = if settings
                            .global()
                            .advanced
                            .process_guard
                            .excludes(&rule.executable_path)
                        {
                            (
                                "process_priority.at_launch_guarded",
                                "process_priority.at_launch_guarded_help",
                            )
                        } else if !settings
                            .global()
                            .general
                            .allow_cross_session_process_control
                        {
                            (
                                "feature_status.paused",
                                "process_priority.at_launch_session",
                            )
                        } else {
                            (
                                "feature_status.paused",
                                "process_priority.at_launch_priority_help",
                            )
                        };
                        ui.text(t!(label)).text_sm().muted().tooltip(t!(help));
                    }
                });
            });
            row.cell(|ui| icons.target(ui, &target));
            let values = [
                rule.priority.is_some(),
                rule.io_priority.is_some(),
                rule.memory_priority.is_some(),
            ]
            .into_iter()
            .filter(|set| *set)
            .count();
            row.cell(|ui| {
                launch_cell(
                    ui,
                    "nav.process_priority",
                    &mut draft.priority,
                    &cpu_choices,
                    Value::Process,
                    &target,
                    values,
                )
            });
            row.cell(|ui| {
                launch_cell(
                    ui,
                    "nav.io_priority",
                    &mut draft.io_priority,
                    &io_choices,
                    Value::Io,
                    &target,
                    values,
                )
            });
            row.cell(|ui| {
                launch_cell(
                    ui,
                    "nav.memory_priority",
                    &mut draft.memory_priority,
                    &memory_choices,
                    Value::Memory,
                    &target,
                    values,
                )
            });
            if draft != *rule {
                settings
                    .edit_global(|global| global.process_priority_at_launch.rules[index] = draft);
            }
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
        if let Some(index) = remove {
            settings.edit_global(|global| global.process_priority_at_launch.rules.remove(index));
        }
        let global = settings.global();
        let selected =
            self.path
                .add_rule_dialog(ui, add, false, &global.advanced.process_guard, |target| {
                    target.exact_path().is_some_and(|path| {
                        ProcessPriorityAtLaunchRule::valid_path(path)
                            && !global
                                .process_priority_at_launch
                                .contains_path(path, &executable_identity())
                    })
                });
        if let Some(ExecutableSelector::ExactPath { executable_path }) = selected {
            if self.reveal_added_launch_rule {
                self.launch_path = Some(executable_path.clone());
            }
            settings.edit_global(|global| {
                global
                    .process_priority_at_launch
                    .rules
                    .push(ProcessPriorityAtLaunchRule {
                        executable_path,
                        enabled: global.general.allow_cross_session_process_control,
                        priority: (kind == Kind::Process).then_some(ProcessPrioritySetting::Normal),
                        io_priority: (kind == Kind::Io).then_some(ProcessIoPrioritySetting::Normal),
                        memory_priority: (kind == Kind::Memory)
                            .then_some(ProcessMemoryPrioritySetting::Normal),
                    })
            });
        }
        if !super::PathField::add_rule_dialog_open(ui) {
            self.reveal_added_launch_rule = false;
        }
    }
}

fn priority_rank<T: PartialEq>(priority: Option<T>, values: &[T]) -> TableSortKey {
    priority
        .and_then(|value| values.iter().position(|item| *item == value))
        .map_or(TableSortKey::Empty, |rank| {
            TableSortKey::number(rank as u64)
        })
}

fn launch_choices<T: Copy>(
    values: &[T],
    supported: impl Fn(T) -> bool,
    label: fn(T) -> Value,
) -> Vec<(Option<T>, String)> {
    std::iter::once((
        None,
        t!("process_priority.at_launch_unchanged").into_owned(),
    ))
    .chain(
        values
            .iter()
            .copied()
            .filter(|value| supported(*value))
            .map(|value| (Some(value), priority_label(label(value)))),
    )
    .collect()
}

fn launch_cell<T: Copy + PartialEq + 'static>(
    ui: &mut Ui<'_>,
    key: &'static str,
    value: &mut Option<T>,
    choices: &[(Option<T>, String)],
    label: fn(T) -> Value,
    target: &ExecutableSelector,
    selected_count: usize,
) {
    let mut reading = value.map_or_else(
        || choices[0].1.clone(),
        |value| priority_label(label(value)),
    );
    if !choices.iter().any(|(choice, _)| choice == value) {
        reading = format!("{} · {}", t!("feature_status.paused"), reading);
    }
    let help = if key == "nav.process_priority" {
        "process_priority.at_launch_priority_help"
    } else {
        "process_priority.at_launch_unchanged_help"
    };
    let choices = if value.is_some() && selected_count == 1 {
        &choices[1..]
    } else {
        choices
    };
    if let Some(next) = rule_select(ui, key, (*value, &reading), choices, target, &t!(help)) {
        *value = next;
    }
}
