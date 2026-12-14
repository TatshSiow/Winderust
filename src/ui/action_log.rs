use std::sync::Arc;

use cpui::{IconName, TableColumn, Ui};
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
use crate::config::ActionLogMode;
use crate::runtime::automation::RuntimeStatusSnapshot;

use super::{
    table::{table_empty_state, table_fill_width, TableRows, TableSortKey},
    widgets::{
        dialog_footer, setting_row, settings_section, stateful_dialog, table_settings_bulk_heading,
        table_settings_dialog, table_settings_grid, table_settings_select_width, BulkSelection,
    },
};

const SETTINGS_DIALOG: &str = "action-log-settings";
const CLEAR_DIALOG: &str = "action-log-clear";
const AFFECTED_PROCESSES: &str = "action-log-processes";
const TABLE_WIDTH: f32 = 1024.0;
const TABLE_ROW_HEIGHT: f32 = 36.0;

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
    filter_revision: u64,
    affected: Vec<String>,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            levels: ActionLogLevel::ALL.to_vec(),
            features: FEATURES.to_vec(),
            search: String::new(),
            filter_revision: 0,
            affected: Vec::new(),
        }
    }
}

impl Editor {
    pub(super) fn open_from_status(&mut self, feature: Option<ActionLogFeature>) {
        self.levels.clear();
        self.levels.extend(ActionLogLevel::ALL);
        self.features.clear();
        match feature {
            Some(feature) => self.features.push(feature),
            None => self.features.extend(FEATURES),
        }
        self.search.clear();
        self.reset_table_position();
    }

    fn reset_table_position(&mut self) {
        self.filter_revision = self.filter_revision.wrapping_add(1);
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, status: &RuntimeStatusSnapshot) -> Option<Action> {
        let entries = &status.action_log_entries;
        let filtered =
            self.levels.len() != ActionLogLevel::ALL.len() || self.features.len() != FEATURES.len();
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let search_label = t!("action_log.search_placeholder");
            let search_changed = ui.column().w_fill().children(|ui| {
                ui.column().w_fill().max_w(280).children(|ui| {
                    ui.text_input(&mut self.search)
                        .w_fill()
                        .placeholder(&search_label)
                        .aria_label(&search_label)
                        .clearable()
                        .changed()
                })
            });
            if search_changed {
                self.reset_table_position();
            }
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
        table_settings_dialog(ui, SETTINGS_DIALOG, t!("action_log.settings"), |ui| {
            settings_section(ui, &t!("action_log.recording"), |ui| {
                let mut mode = settings.global().advanced.action_log_mode;
                let label = t!("settings.action_log_mode");
                let mode_changed = setting_row(ui, &label, None, |ui| {
                    let width = table_settings_select_width(ui);
                    ui.select(
                        &mut mode,
                        &ActionLogMode::ALL.map(|mode| (mode, log_label(mode))),
                    )
                    .w(width)
                    .aria_label(&label)
                    .changed()
                });
                if mode_changed {
                    settings.edit_global(|settings| {
                        settings.advanced.action_log_mode = mode;
                    });
                }
            });
            ui.separator();
            let filter_changed = settings_section(ui, &t!("action_log.filters"), |ui| {
                let levels_changed = filters(
                    ui,
                    &t!("action_log.level_filter"),
                    &mut self.levels,
                    &ActionLogLevel::ALL,
                    action_log_level_label,
                );
                let features_changed = filters(
                    ui,
                    &t!("action_log.feature_filter"),
                    &mut self.features,
                    &FEATURES,
                    action_log_feature_label,
                );
                levels_changed || features_changed
            });
            if filter_changed {
                self.reset_table_position();
                ui.request_repaint();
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
            TableColumn::new("#").sortable().w(54),
            TableColumn::new(&time).sortable().w(80),
            TableColumn::new(&feature).sortable().w(148),
            TableColumn::new(&level).sortable().w(76),
            TableColumn::new(&result).sortable().w(95),
            TableColumn::new(&process).sortable().w(192),
            TableColumn::new(&reason)
                .sortable()
                .w(table_fill_width(ui, TABLE_WIDTH, 281.0)),
        ];
        let rows = TableRows::all(groups.len()).sorted(ui, |index, column| {
            let group = &groups[index];
            let entry = group.first;
            match column {
                0 => TableSortKey::Number((groups.len() - index) as u128),
                1 => TableSortKey::number(entry.timestamp_epoch_ms),
                2 => TableSortKey::text(action_log_feature_label(entry.feature)),
                3 => TableSortKey::text(action_log_level_label(entry.result.level())),
                4 => TableSortKey::text(action_log_result_label(entry.result)),
                5 if group.len() > 1 => {
                    TableSortKey::text(t!("action_log.affected_processes", count = group.len()))
                }
                5 => TableSortKey::text(action_log_process_label(entry)),
                6 => TableSortKey::text(&entry.reason),
                _ => TableSortKey::Empty,
            }
        });
        let mut sort = rows.sort();
        let mut detail = None;
        let theme = ui.theme();
        let mut render_table = |ui: &mut Ui<'_>| {
            let table = ui
                .table(&columns, groups.len())
                .row_height(TABLE_ROW_HEIGHT)
                .sort(&mut sort)
                .scrollbar_gutter()
                .h_fill();
            table.show(|row, visible| {
                let index = rows.index(visible);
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
        };
        ui.key(self.filter_revision, |ui| {
            ui.stack().w_fill().h_fill().children(|ui| {
                render_table(ui);
                if groups.is_empty() {
                    let message = t!(if entries.is_empty() {
                        "action_log.empty"
                    } else {
                        "action_log.no_filter_matches"
                    });
                    table_empty_state(ui, TABLE_ROW_HEIGHT, message);
                }
            });
        });
        rows.remember_sort(ui, sort);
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
                let height = ui.theme().row_height * self.affected.len() as f32;
                let list = ui.list(self.affected.len());
                let list = if height > 240.0 {
                    list.h(240).scrollbar_gutter()
                } else {
                    list.h(height)
                };
                list.show(|ui, row| process_label(ui, &self.affected[row]));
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
) -> bool {
    ui.column().w_fill().gap(4).children(|ui| {
        let bulk_selection =
            table_settings_bulk_heading(ui, heading, selected.len(), options.len());
        match bulk_selection {
            Some(BulkSelection::All) => *selected = options.to_vec(),
            Some(BulkSelection::None) => selected.clear(),
            None => {}
        }
        let mut changed = bulk_selection.is_some();
        table_settings_grid(ui).children(|ui| {
            for &option in options {
                let mut checked = selected.contains(&option);
                if ui.checkbox(&mut checked, label(option)).changed() {
                    if checked {
                        selected.push(option);
                    } else {
                        selected.retain(|item| *item != option);
                    }
                    changed = true;
                }
            }
        });
        changed
    })
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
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
    fn informational_skips_use_the_info_filter_and_skipped_label_in_both_languages() {
        crate::ui::test_both_languages(|language| {
            let mut log = Log::new(Arc::from([
                entry(1, "Informational.exe", ActionLogResult::SkippedInfo),
                entry(2, "Warning.exe", ActionLogResult::Skipped),
            ]));
            let mut context = Context::new(Theme::dark());
            context.set_locale(crate::ui::locale(language));
            let mut surface = Offscreen::new(1080.0, 430.0, 1.0).expect("log surface");
            let visible = |context: &Context, text: &str| {
                context
                    .accessibility()
                    .nodes
                    .iter()
                    .any(|(_, node)| node.value().is_some_and(|value| value.contains(text)))
            };
            log.editor.levels = vec![ActionLogLevel::Information];
            context.frame(&mut surface, &mut log);
            assert!(visible(&context, "Informational.exe"));
            assert!(visible(&context, "INFO"));
            assert!(visible(&context, &t!("action_log.skipped")));
            assert!(!visible(&context, "Warning.exe"));
        });
    }

    #[test]
    fn feature_link_opens_matching_history_from_the_first_row() {
        let mut entries = (1..=30)
            .map(|pid| ActionLogEntry {
                batch_id: pid.into(),
                ..entry(pid, "Older.exe", ActionLogResult::Applied)
            })
            .collect::<Vec<_>>();
        entries.extend([
            entry(31, "Newest.exe", ActionLogResult::Applied),
            entry(32, "Failed.exe", ActionLogResult::Failed),
            ActionLogEntry {
                feature: ActionLogFeature::CpuLimiter,
                ..entry(33, "Unrelated.exe", ActionLogResult::Failed)
            },
        ]);
        let mut log = Log::new(entries.into());
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(1080.0, 430.0, 1.0).expect("log surface");
        let visible = |context: &Context, text: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.value().is_some_and(|value| value.contains(text)))
        };
        context.frame(&mut surface, &mut log);
        assert!(visible(&context, "Unrelated.exe"));
        context.input.pointer = Some((300.0, 100.0));
        context.input.scroll = 700.0;
        context.frame(&mut surface, &mut log);
        assert!(
            !visible(&context, "Newest.exe"),
            "log scrolled past the latest rows"
        );

        log.editor.levels = vec![ActionLogLevel::Error];
        log.editor.search = "unrelated".into();
        log.editor
            .open_from_status(Some(ActionLogFeature::MemoryTrim));
        surface.invalidate();
        context.frame(&mut surface, &mut log);

        assert!(visible(&context, "Newest.exe"));
        assert!(visible(&context, "Failed.exe"));
        assert!(!visible(&context, "Unrelated.exe"));
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button && node.label() == Some(&t!("action_log.settings_filtered"))
        }));
        assert!(!log.settings.has_unsaved_changes());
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
        let levels = t!("action_log.level_filter");
        let features = log.editor.features.clone();
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &format!("{levels} · {}", t!("common.deselect_all")),
        );
        assert!(log.editor.levels.is_empty());
        activate(
            &mut context,
            &mut log,
            Role::Button,
            &format!("{levels} · {}", t!("common.select_all")),
        );
        assert_eq!(log.editor.levels, ActionLogLevel::ALL);
        assert_eq!(log.editor.features, features);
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
    fn log_search_keeps_the_table_and_headers_when_no_entries_match() {
        let mut log = Log::new(Arc::from([entry(1, "One.exe", ActionLogResult::Applied)]));
        let mut surface = Offscreen::new(560.0, 430.0, 1.0).expect("compact log surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut log);

        let bounds = |context: &Context, role, value: Option<&str>| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find_map(|(_, node)| {
                    (node.role() == role && node.label().or(node.value()) == value)
                        .then(|| node.bounds())
                        .flatten()
                })
                .expect("visible log node")
        };
        let table = bounds(&context, Role::Table, None);
        let time = t!("action_log.time");
        let header = bounds(&context, Role::ColumnHeader, Some(&time));
        let search = t!("action_log.search_placeholder");
        let (id, _) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(&search))
            .expect("log search field");
        assert!(context.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: Some(ActionData::Value("no-such-process.exe".into())),
        }));
        context.frame(&mut surface, &mut log);

        for (key, entries) in [
            (
                "action_log.no_filter_matches",
                Arc::clone(&log.status.action_log_entries),
            ),
            ("action_log.empty", Arc::from([])),
        ] {
            log.status.action_log_entries = entries;
            surface.invalidate();
            context.frame(&mut surface, &mut log);
            assert_eq!(bounds(&context, Role::Table, None), table);
            assert_eq!(bounds(&context, Role::ColumnHeader, Some(&time)), header);
            let message = bounds(&context, Role::Label, Some(&t!(key)));
            assert!(message.y0 >= header.y1 && message.y1 <= table.y1);
        }
    }

    #[test]
    fn compact_log_can_scroll_to_process_groups_and_open_details() {
        use cpui_test::{Harness, Setup};

        for count in [2, 512] {
            let entries = (1..=count)
                .map(|pid| entry(pid, "Worker.exe", ActionLogResult::Failed))
                .collect();
            let mut test = Harness::with(Setup::new().size(560, 430), Log::new(entries));
            test.scroll_at((300.0, 80.0), TABLE_WIDTH, 0.0);
            let label = t!("action_log.affected_processes", count = count);
            let button = test.get(Role::Button, &label).rect();
            assert!(button.x >= 0.0 && button.x + button.w <= 560.0);
            test.click(Role::Button, &label);
            let first = test.get(Role::Label, &format!("Worker.exe ({count})"));
            let close = t!("common.close");
            let footer = test.get(Role::Button, &close).rect();
            let last = "Worker.exe (1)";
            if count > 2 {
                assert!(test.find(Role::Label, last).is_none());
                test.scroll_at(first.center(), 0.0, 100_000.0);
                assert_eq!(test.get(Role::Button, &close).rect(), footer);
            }
            let row = test.get(Role::Label, last).rect();
            assert!(row.y + row.h <= footer.y);
            test.click(Role::Button, &close);
            assert!(test.find(Role::Dialog, &label).is_none());
        }
    }
}
