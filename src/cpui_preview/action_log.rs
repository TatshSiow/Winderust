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
    table::{reveal_table_edge, scroll_table},
    widgets::{dialog_footer, setting_row, settings_card, stateful_dialog},
};

const SETTINGS_DIALOG: &str = "action-log-settings";
const CLEAR_DIALOG: &str = "action-log-clear";
const AFFECTED_PROCESSES: &str = "action-log-processes";
const TABLE_WIDTH: i32 = 1024;

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    [SETTINGS_DIALOG, CLEAR_DIALOG, AFFECTED_PROCESSES]
        .into_iter()
        .any(|key| ui.is_dialog_open(key))
}

pub(super) enum Action {
    Clear,
    Export(Arc<[ActionLogEntry]>),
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
    fn toolbar(&mut self, ui: &mut Ui<'_>, status: &RuntimeStatusSnapshot) -> Option<Action> {
        let entries = &status.action_log_entries;
        let filtered =
            self.levels.len() != ActionLogLevel::ALL.len() || self.features.len() != FEATURES.len();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let search_label = t!("action_log.search_placeholder");
            ui.column().w_fill().children(|ui| {
                ui.column().w_fill().max_w(280).children(|ui| {
                    ui.text_input(&mut self.search)
                        .w_fill()
                        .placeholder(&search_label)
                        .aria_label(&search_label)
                        .clearable();
                });
            });
            let export = ui
                .button(t!("action_log.export_csv"))
                .outline()
                .disabled(entries.is_empty())
                .clicked();
            if ui
                .button(t!("action_log.clear"))
                .outline()
                .disabled(entries.is_empty() && status.action_log_summaries.is_empty())
                .clicked()
            {
                ui.open_dialog(CLEAR_DIALOG);
            }
            if ui
                .button(t!(if filtered {
                    "action_log.settings_filtered"
                } else {
                    "action_log.settings"
                }))
                .icon(IconName::Settings)
                .clicked()
            {
                ui.open_dialog(SETTINGS_DIALOG);
            }
            export.then(|| Action::Export(Arc::clone(entries)))
        })
    }

    fn settings_dialog(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        ui.dialog(SETTINGS_DIALOG)
            .title(t!("action_log.settings"))
            .children(|ui| {
                let body_height = (ui.window_size().1 - 152.0).clamp(160.0, 520.0);
                ui.scroll()
                    .w_fill()
                    .max_h(body_height)
                    .gap(10)
                    .children(|ui| {
                        ui.column().w_fill().gap(4).children(|ui| {
                            ui.text(t!("action_log.recording")).font_semibold();
                            let mut mode = settings.global().advanced.action_log_mode;
                            let label = t!("settings.action_log_mode");
                            let help = t!("settings.action_log_mode_help");
                            if setting_row(ui, &label, Some(&help), |ui| {
                                ui.select(
                                    &mut mode,
                                    &ActionLogMode::ALL.map(|mode| (mode, log_label(mode))),
                                )
                                .w(144)
                                .aria_label(&label)
                                .changed()
                            }) {
                                settings.edit_global(|settings| {
                                    settings.advanced.action_log_mode = mode;
                                });
                            }
                        });
                        ui.separator();
                        ui.column().w_fill().gap(8).children(|ui| {
                            ui.text(t!("action_log.filters")).font_semibold();
                            filters(
                                ui,
                                &t!("action_log.level_filter"),
                                &mut self.levels,
                                &ActionLogLevel::ALL,
                                action_log_level_label,
                                3,
                            );
                            filters(
                                ui,
                                &t!("action_log.feature_filter"),
                                &mut self.features,
                                &FEATURES,
                                action_log_feature_label,
                                2,
                            );
                        });
                    });
                if dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked()) {
                    ui.close_dialog(SETTINGS_DIALOG);
                }
            });
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        status: &RuntimeStatusSnapshot,
        settings: &mut SettingsEditor,
    ) -> Option<Action> {
        let action = self.toolbar(ui, status);
        self.settings_dialog(ui, settings);
        self.table(ui, &status.action_log_entries);
        if ui
            .alert_dialog(CLEAR_DIALOG, t!("action_log.clear_confirmation_title"))
            .description(t!("action_log.clear_confirmation_body"))
            .cancel(t!("common.cancel"))
            .confirm(t!("action_log.clear"))
            .danger()
            .confirmed()
        {
            Some(Action::Clear)
        } else {
            action
        }
    }

    fn table(&mut self, ui: &mut Ui<'_>, entries: &[ActionLogEntry]) {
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
        let theme = ui.theme();
        let height = if groups.is_empty() {
            Sizing::Fit
        } else {
            Sizing::FILL
        };
        let keyboard_scroll = !modal_open(ui);
        let (result, _) = scroll_table(ui, TABLE_WIDTH as f32, height, keyboard_scroll, |ui| {
            let table = ui.table(&columns, groups.len()).row_height(36);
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
        if groups.is_empty() {
            settings_card(ui).children(|ui| {
                ui.text(t!(if entries.is_empty() {
                    "action_log.empty"
                } else {
                    "action_log.no_filter_matches"
                }))
                .muted();
            });
        } else if keyboard_scroll {
            reveal_table_edge(ui, &result.response());
        }
        if let Some(group) = detail {
            self.affected = group.iter().map(action_log_process_label).collect();
            ui.open_dialog(AFFECTED_PROCESSES);
        }
        self.affected_dialog(ui);
    }

    fn affected_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.affected.is_empty() {
            return;
        }
        let (_, finished) = stateful_dialog(
            ui,
            AFFECTED_PROCESSES,
            t!("action_log.affected_processes", count = self.affected.len()),
            |ui, open| {
                ui.scroll().w_fill().max_h(240).gap(4).children(|ui| {
                    for process in &self.affected {
                        process_label(ui, process);
                    }
                });
                if dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked()) && open
                {
                    ui.close_dialog(AFFECTED_PROCESSES);
                }
            },
        );
        if finished {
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
    heading: &str,
    selected: &mut Vec<T>,
    options: &[T],
    label: impl Fn(T) -> String,
    columns: u32,
) {
    ui.column().w_fill().gap(4).children(|ui| {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text(heading).w_fill().font_medium();
            let check_all = t!("action_log.check_all");
            if ui
                .button(&check_all)
                .aria_label(format!("{heading} · {check_all}"))
                .small()
                .outline()
                .clicked()
            {
                *selected = options.to_vec();
                ui.request_repaint();
            }
            let clear_all = t!("action_log.clear_all");
            if ui
                .button(&clear_all)
                .aria_label(format!("{heading} · {clear_all}"))
                .small()
                .outline()
                .clicked()
            {
                selected.clear();
                ui.request_repaint();
            }
        });
        ui.grid_cols(columns).w_fill().gap(4).children(|ui| {
            for &option in options {
                let mut checked = selected.contains(&option);
                if ui.checkbox(&mut checked, label(option)).changed() {
                    if checked {
                        selected.push(option);
                    } else {
                        selected.retain(|item| *item != option);
                    }
                    ui.request_repaint();
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;
    use crate::action_log::ActionLogResult;

    struct Log {
        editor: Editor,
        status: RuntimeStatusSnapshot,
        settings: SettingsEditor,
        action: Option<super::Action>,
    }

    impl Log {
        fn new(entries: Arc<[ActionLogEntry]>) -> Self {
            Self {
                editor: Editor::default(),
                status: RuntimeStatusSnapshot {
                    action_log_entries: entries,
                    ..Default::default()
                },
                settings: SettingsEditor::with_settings(crate::config::Settings::default()),
                action: None,
            }
        }
    }

    impl App for Log {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if let Some(action) = self.editor.view(ui, &self.status, &mut self.settings) {
                self.action = Some(action);
            }
        }
    }

    fn entry(pid: u32, name: &str, result: ActionLogResult) -> ActionLogEntry {
        ActionLogEntry {
            sequence: pid.into(),
            batch_id: 1,
            timestamp_epoch_ms: 0,
            feature: ActionLogFeature::MemoryTrim,
            process_id: Some(pid),
            process_name: name.into(),
            result,
            reason: "Fixture result".into(),
        }
    }

    #[test]
    fn log_table_keyboard_reaches_both_ends_with_notice_clearance() {
        use crate::cpui_preview::workspace::settings_notice_clearance;
        use cpui::Key;

        struct Viewport(Log);

        impl App for Viewport {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let clearance = settings_notice_clearance(ui);
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().h(Sizing::Percent(1.0)).children(|ui| {
                        self.0.ui(ui);
                    });
                    ui.column().h(clearance);
                });
            }
        }

        let entries: Arc<[_]> = (1..=30)
            .map(|pid| ActionLogEntry {
                batch_id: pid.into(),
                ..entry(pid, "Example.exe", ActionLogResult::Applied)
            })
            .collect();
        let mut log = Viewport(Log::new(entries));
        let mut theme = Theme::dark().with_text_scale(1.5);
        theme.motion = 0.0;
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("log surface");
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut log);
        let table = |context: &Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find_map(|(id, node)| {
                    (node.role() == Role::Table).then(|| (id, node.bounds().unwrap()))
                })
                .expect("log table")
        };
        let (id, initial) = table(&context);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        }));
        context.frame(&mut surface, &mut log);
        context.input.push_key(Key::End);
        context.frame(&mut surface, &mut log);
        let (_, end) = table(&context);
        assert!(end.y1 < initial.y1);
        assert_eq!(end.height(), initial.height());

        context.input.push_key(Key::Home);
        context.frame(&mut surface, &mut log);
        let (_, home) = table(&context);
        assert!(home.y0 >= 0.0);
        assert_eq!(home.height(), initial.height());
    }

    #[test]
    fn log_settings_filter_the_view_and_stage_recording_changes() {
        let mut log = Log::new(Arc::from([
            entry(1, "One.exe", ActionLogResult::Failed),
            entry(2, "Two.exe", ActionLogResult::Applied),
        ]));
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("log surface");
        let mut activate = |context: &mut Context, log: &mut Log, role, label: &str| {
            context.frame(&mut surface, log);
            let (id, node) = context
                .accessibility()
                .nodes
                .into_iter()
                .rev()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                node.bounds().is_some_and(|bounds| {
                    bounds.x0 >= 0.0 && bounds.x1 <= 560.0 && bounds.y0 >= 0.0 && bounds.y1 <= 470.0
                }),
                "{label}"
            );
            assert!(context.accessibility_action(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: None,
            }));
            context.frame(&mut surface, log);
        };
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.settings"),
        );
        activate(
            &mut context,
            &mut log,
            Role::CheckBox,
            &t!("action_log.error"),
        );
        assert!(!log.editor.levels.contains(&ActionLogLevel::Error));
        assert!(!log.settings.has_unsaved_changes());
        activate(
            &mut context,
            &mut log,
            Role::ComboBox,
            &t!("settings.action_log_mode"),
        );
        activate(
            &mut context,
            &mut log,
            Role::ListBoxOption,
            &t!("settings.action_log_mode_warning"),
        );
        assert_eq!(
            log.settings.global().advanced.action_log_mode,
            ActionLogMode::Warning
        );
        assert_eq!(
            log.settings.persisted().advanced.action_log_mode,
            ActionLogMode::Full
        );
        activate(&mut context, &mut log, Role::Button, &t!("common.close"));
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .filter_map(|(_, node)| node.value())
            .all(|value| !value.contains("One.exe")));
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .filter_map(|(_, node)| node.value())
            .any(|value| value.contains("Two.exe")));
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.settings_filtered"),
        );
        activate(&mut context, &mut log, Role::Button, &t!("common.close"));
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.export_csv"),
        );
        assert!(
            matches!(log.action.take(), Some(super::Action::Export(ref entries)) if Arc::ptr_eq(entries, &log.status.action_log_entries))
        );

        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.clear"),
        );
        assert!(log.action.is_none());
        activate(&mut context, &mut log, Role::Button, &t!("common.cancel"));
        assert!(log.action.is_none());
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.clear"),
        );
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &t!("action_log.clear"),
        );
        assert!(matches!(log.action, Some(super::Action::Clear)));
    }

    #[test]
    fn compact_log_can_scroll_to_process_groups_and_open_details() {
        let mut log = Log::new(Arc::from([
            entry(1, "One.exe", ActionLogResult::Failed),
            entry(2, "Two.exe", ActionLogResult::Failed),
        ]));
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
        assert_eq!(log.editor.affected, ["Two.exe (2)", "One.exe (1)"]);
    }
}
