use super::{
    app_rule_table, priority_label, rule_remove, rule_select, rule_toolbar, table_fill_width,
    Editor, TableSortKey,
};
use crate::{
    application::{priority_control::Value, SettingsEditor},
    config::{ExecutableSelector, ProcessPriorityAtLaunchRule, ProcessPrioritySetting},
};
use cpui::{Align, TableColumn, Ui};
use rust_i18n::t;

impl Editor {
    pub(super) fn at_launch_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        ui.text(t!("process_priority.at_launch_help"))
            .w_fill()
            .muted();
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
        let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(&rule.executable_path)
        });
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::target(&ExecutableSelector::from(rule.executable_path.as_str())),
                2 => ProcessPrioritySetting::ADVANCED_ALL
                    .iter()
                    .position(|value| *value == rule.priority)
                    .map_or(TableSortKey::Empty, |rank| {
                        TableSortKey::number(rank as u64)
                    }),
                _ => TableSortKey::Empty,
            }
        });
        let choices: Vec<_> = ProcessPrioritySetting::ADVANCED_ALL
            .iter()
            .copied()
            .filter(|value| ProcessPriorityAtLaunchRule::supports_priority(*value))
            .filter(|value| {
                *value != ProcessPrioritySetting::High || global.advanced.expose_all_priority_values
            })
            .map(|value| (value, priority_label(Value::Process(value))))
            .collect();
        let enable = t!("common.enable");
        let app = t!("process_list.app_name");
        let priority = t!("process_priority.at_launch_priority");
        let actions = t!("common.actions");
        let columns = [
            TableColumn::new(&enable)
                .sortable()
                .w(62)
                .align(Align::Center),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 450.0, 150.0)),
            TableColumn::new(&priority).sortable().w(136),
            TableColumn::new(&actions).w(58).align(Align::Center),
        ];
        let priority_help = t!("process_priority.at_launch_priority_help");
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
                                "process_priority.at_launch_help",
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
            if let Some(value) = row.cell(|ui| {
                rule_select(
                    ui,
                    "process_priority.at_launch_priority",
                    (
                        rule.priority,
                        &priority_label(Value::Process(rule.priority)),
                    ),
                    &choices,
                    &target,
                    &priority_help,
                )
            }) {
                draft.priority = value;
            }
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
                            && !global.process_priority_at_launch.contains_path(path)
                    })
                });
        if let Some(ExecutableSelector::ExactPath { executable_path }) = selected {
            settings.edit_global(|global| {
                global
                    .process_priority_at_launch
                    .rules
                    .push(ProcessPriorityAtLaunchRule {
                        executable_path,
                        enabled: global.general.allow_cross_session_process_control,
                        priority: ProcessPrioritySetting::Normal,
                    })
            });
        }
    }
}
