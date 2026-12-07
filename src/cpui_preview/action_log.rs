const AFFECTED_PROCESSES: &str = "action-log-processes";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(AFFECTED_PROCESSES)
}

use std::sync::Arc;

use cpui::{IconName, Sizing, TableColumn, Ui};
use rust_i18n::t;

use crate::action_log::{ActionLogEntry, ActionLogFeature, ActionLogLevel};
use crate::application::{
    action_log_values::{
        action_log_feature_label, action_log_filtered_entries, action_log_level_label,
        action_log_process_label, action_log_result_label, action_log_time_label, group_entries,
        log_label, FEATURES,
    },
    SettingsEditor,
};
use crate::backend::automation::RuntimeStatusSnapshot;
use crate::config::ActionLogMode;

use super::{
    settings_pages::{settings_card, settings_section},
    table::scroll_table,
};

const TABLE_WIDTH: i32 = 1024;

pub(super) enum Action {
    Clear,
    Export(Arc<Vec<ActionLogEntry>>),
}

pub(super) struct Editor {
    levels: Vec<ActionLogLevel>,
    features: Vec<ActionLogFeature>,
    search: String,
    affected: Vec<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            levels: ActionLogLevel::ALL.to_vec(),
            features: FEATURES.to_vec(),
            search: String::new(),
            affected: Vec::new(),
        }
    }
}

impl Editor {
    pub(super) fn side_panel(
        &mut self,
        ui: &mut Ui<'_>,
        status: &RuntimeStatusSnapshot,
        settings: &mut SettingsEditor,
    ) -> Option<Action> {
        let entries = &status.action_log_entries;
        ui.scroll().w_fill().h_fill().gap(12).children(|ui| {
            settings_card(ui).children(|ui| {
                let mut mode = settings.global().advanced.action_log_mode;
                let label = t!("settings.action_log_mode");
                ui.field(&label)
                    .description(t!("settings.action_log_mode_help"))
                    .children(|ui| {
                        if ui
                            .select(
                                &mut mode,
                                &ActionLogMode::ALL.map(|mode| (mode, log_label(mode))),
                            )
                            .w_fill()
                            .aria_label(&label)
                            .changed()
                        {
                            settings.edit_global(|settings| {
                                settings.advanced.action_log_mode = mode;
                            });
                        }
                    });
            });
            settings_section(ui, &t!("process_list.filter"), |ui| {
                settings_card(ui).children(|ui| {
                    ui.text(t!("action_log.level_filter")).font_semibold();
                    filters(
                        ui,
                        &mut self.levels,
                        &ActionLogLevel::ALL,
                        action_log_level_label,
                    );
                });
                settings_card(ui).children(|ui| {
                    ui.text(t!("action_log.feature_filter")).font_semibold();
                    filters(ui, &mut self.features, &FEATURES, action_log_feature_label);
                });
            });
        });
        ui.separator();
        ui.row().w_fill().gap(8).children(|ui| {
            let clear = ui
                .button(t!("action_log.clear"))
                .w_fill()
                .danger()
                .disabled(entries.is_empty() && status.action_log_summaries.is_empty())
                .clicked();
            let export = ui
                .button(t!("action_log.export_csv"))
                .w_fill()
                .outline()
                .disabled(entries.is_empty())
                .clicked();
            if clear {
                Some(Action::Clear)
            } else if export {
                Some(Action::Export(Arc::clone(entries)))
            } else {
                None
            }
        })
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, status: &RuntimeStatusSnapshot) {
        let entries = &status.action_log_entries;
        let search_label = t!("action_log.search_placeholder");
        ui.text_input(&mut self.search)
            .w(280)
            .placeholder(&search_label)
            .aria_label(&search_label)
            .clearable();
        let groups = group_entries(action_log_filtered_entries(
            entries,
            &self.levels,
            &self.features,
            &self.search,
        ));
        let time = t!("action_log.time");
        let feature = t!("action_log.feature");
        let level = t!("common.level");
        let result = t!("action_log.result");
        let process = t!("action_log.process");
        let reason = t!("action_log.reason");
        let columns = [
            TableColumn::new("#").w(48),
            TableColumn::new(&time).w(80),
            TableColumn::new(&feature).w(148),
            TableColumn::new(&level).w(76),
            TableColumn::new(&result).w(95),
            TableColumn::new(&process).w(192),
            TableColumn::new(&reason),
        ];
        let mut detail = None;
        let mut selected = ui.local("selected-log-row", || None::<usize>);
        selected = selected.filter(|&index| index < groups.len());
        let theme = ui.theme();
        let height = if groups.is_empty() {
            Sizing::Fit
        } else {
            Sizing::FILL
        };
        scroll_table(ui, TABLE_WIDTH as f32, height, !modal_open(ui), |ui| {
            let table = ui
                .table(&columns, groups.len())
                .row_height(36)
                .selected(&mut selected);
            let table = if groups.is_empty() {
                table
            } else {
                table.h_fill()
            };
            table.show(|row, index| {
                let group = &groups[index];
                let entry = group.first;
                let feature = action_log_feature_label(entry.feature);
                let process = action_log_process_label(entry);
                row.text(format!("#{}", groups.len() - index)).text_size(12);
                row.text(action_log_time_label(entry.timestamp_epoch_ms));
                row.text(&feature).truncate().tooltip(&feature);
                let level = entry.result.level();
                let color = match level {
                    ActionLogLevel::Information => theme.foreground,
                    ActionLogLevel::Warning => theme.warning,
                    ActionLogLevel::Error => theme.danger,
                };
                row.text(action_log_level_label(level))
                    .text_color(color)
                    .truncate();
                row.text(action_log_result_label(entry.result)).truncate();
                if group.len() > 1 {
                    let label = t!("action_log.affected_processes", count = group.len());
                    if row.cell(|ui| {
                        ui.button(&label)
                            .icon(IconName::FloatingWindow)
                            .ghost()
                            .small()
                            .tooltip(&label)
                            .clicked()
                    }) {
                        detail = Some(group);
                    }
                } else if entry.process_id.is_none() && entry.process_name.is_empty() {
                    row.text("\u{2014}").muted();
                } else {
                    row.cell(|ui| process_label(ui, &process));
                }
                row.text(&entry.reason).truncate().tooltip(&entry.reason);
            })
        });
        ui.local_mut("selected-log-row", || None, |row| *row = selected);
        if groups.is_empty() {
            settings_card(ui).children(|ui| {
                ui.text(t!(if entries.is_empty() {
                    "action_log.empty"
                } else {
                    "action_log.no_filter_matches"
                }))
                .muted();
            });
        }
        if let Some(group) = detail {
            self.affected = group.iter().map(action_log_process_label).collect();
            ui.open_dialog(AFFECTED_PROCESSES);
        }
        self.affected_dialog(ui);
    }

    fn affected_dialog(&mut self, ui: &mut Ui<'_>) {
        ui.dialog(AFFECTED_PROCESSES)
            .title(t!(
                "action_log.affected_processes",
                count = self.affected.len()
            ))
            .children(|ui| {
                ui.scroll().w_fill().max_h(240).gap(4).children(|ui| {
                    for process in &self.affected {
                        process_label(ui, process);
                    }
                });
                if ui.button(t!("common.close")).outline().clicked() {
                    ui.close_dialog(AFFECTED_PROCESSES);
                }
            });
        if !ui.is_dialog_open(AFFECTED_PROCESSES) {
            self.affected.clear();
        }
    }
}

fn process_label(ui: &mut Ui<'_>, label: &str) {
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.icon(IconName::FloatingWindow).size(16);
        ui.text(label).truncate().tooltip(label);
    });
}

fn filters<T: Copy + PartialEq>(
    ui: &mut Ui<'_>,
    selected: &mut Vec<T>,
    options: &[T],
    label: impl Fn(T) -> String,
) {
    ui.row().gap(8).children(|ui| {
        if ui.button(t!("action_log.check_all")).outline().clicked() {
            *selected = options.to_vec();
        }
        if ui.button(t!("action_log.clear_all")).outline().clicked() {
            selected.clear();
        }
    });
    for &option in options {
        let mut checked = selected.contains(&option);
        if ui.checkbox(&mut checked, label(option)).changed() {
            if checked {
                selected.push(option);
            } else {
                selected.retain(|item| *item != option);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;
    use crate::action_log::ActionLogResult;

    struct Log(Editor, RuntimeStatusSnapshot);

    impl App for Log {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.view(ui, &self.1);
        }
    }

    #[test]
    fn compact_log_can_scroll_to_process_groups_and_open_details() {
        let status = RuntimeStatusSnapshot {
            action_log_entries: Arc::new(
                [("One.exe", 1), ("Two.exe", 2)]
                    .map(|(name, pid)| ActionLogEntry {
                        sequence: pid.into(),
                        batch_id: 1,
                        timestamp_epoch_ms: 0,
                        feature: ActionLogFeature::MemoryTrim,
                        process_id: Some(pid),
                        process_name: name.into(),
                        result: ActionLogResult::Failed,
                        reason: "Fixture result".into(),
                    })
                    .into(),
            ),
            ..RuntimeStatusSnapshot::default()
        };
        let mut log = Log(Editor::default(), status);
        let mut surface = Offscreen::new(560.0, 430.0, 1.0).expect("log surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut log);
        context.input.pointer = Some((300.0, 80.0));
        context.input.scroll_x = TABLE_WIDTH as f32;
        context.frame(&mut surface, &mut log);

        let tree = context.accessibility();
        let label = t!("action_log.affected_processes", count = 2);
        let (id, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&label))
            .expect("group details control");
        assert!(node
            .bounds()
            .is_some_and(|bounds| bounds.x0 >= 0.0 && bounds.x1 <= 560.0));
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        }));
        context.frame(&mut surface, &mut log);
        assert_eq!(log.0.affected, ["Two.exe (2)", "One.exe (1)"]);
    }
}
