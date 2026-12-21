use cpui::{Align, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        navigation::Page,
        process_rules::{can_add_timer_resolution_process, new_timer_resolution_rule},
        timer_resolution_values::parse_resolution,
        win32_priority_separation::{format_value, normalize, Win32PriorityField},
        SettingsEditor, Win32PrioritySeparationError, Win32PrioritySeparationService,
    },
    config::PowerSourceProfile,
    metric_values::timer_resolution::{format_resolution_ms, TimerResolutionSnapshot},
    ui::inputs::{restrict, InputFormat},
};

use super::{
    notifications::{self, Observed},
    rule_picker::PathField,
    table::{
        app_rule_table, quick_edit_popover, quick_edit_trigger, rule_checkbox_column, rule_enabled,
        rule_remove, rule_toolbar, table_fill_width, TableSortKey,
    },
    widgets::{setting_row, settings_card, settings_heading, toggle_card},
};

pub(super) struct Editor {
    path: PathField,
    timer_error: Observed,
    priority: PrioritySeparation,
}

impl Editor {
    pub(super) fn new(service: Win32PrioritySeparationService) -> Self {
        Self {
            path: PathField::default(),
            timer_error: Observed::default(),
            priority: PrioritySeparation {
                service,
                loaded: false,
                current: None,
                backup: None,
                value: 0,
            },
        }
    }

    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        status: &TimerResolutionSnapshot,
    ) {
        match page {
            Page::TimerResolution => self.timer_resolution(ui, settings, status),
            Page::Win32PrioritySeparation => self.priority.view(ui),
            _ => unreachable!("only Advanced Controls feature pages reach the editor"),
        }
    }

    fn timer_resolution(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &TimerResolutionSnapshot,
    ) {
        let mut enabled = settings.timer_resolution.enabled;
        let source = match settings.selected_power_source() {
            PowerSourceProfile::PluggedIn => 0,
            PowerSourceProfile::OnBattery => 1,
        };
        toggle_card(
            ui,
            &mut enabled,
            &t!("timer_resolution.enable"),
            Some(&t!("timer_resolution.enable_help")),
        );
        if enabled != settings.timer_resolution.enabled {
            settings.timer_resolution.enabled = enabled;
        }
        settings_heading(ui, &t!("common.rules"));
        let rules = &settings.timer_resolution.rules;
        let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let mut remove = None;
        let enable = t!("common.enable");
        let app = t!("process_list.app_name");
        let requested = format!("{} (ms)", t!("timer_resolution.requested"));
        let actions = t!("common.actions");
        let columns = [
            rule_checkbox_column(&enable, 64),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 520.0, 146.0)),
            TableColumn::new(&requested).sortable().w(168),
            TableColumn::new(&actions).w(80).align(Align::Center),
        ];
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::target(&rule.selector),
                2 => TableSortKey::number(rule.desired_100ns),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &settings.timer_resolution.rules[index];
            let target = &rule.selector;
            let mut enabled = rule.enabled;
            row.cell(|ui| ui.key(target, |ui| rule_enabled(ui, &mut enabled)));
            row.cell(|ui| icons.target(ui, target));
            let selected = row.cell(|ui| {
                ui.key((source, target, rule.desired_100ns), |ui| {
                    let reading = format_resolution_ms(rule.desired_100ns);
                    let trigger = quick_edit_trigger(ui, &requested, target.value(), &reading);
                    quick_edit_popover(ui, &trigger, |ui| {
                        let original = reading.trim_end_matches(" ms");
                        let mut raw = ui.local("request", || original.to_owned());
                        let input = setting_row(ui, &requested, None, |ui| {
                            restrict(ui, &mut raw, InputFormat::TimerResolution, |ui, text| {
                                ui.text_input(text)
                                    .aria_label(&requested)
                                    .tooltip(t!("timer_resolution.requested_help"))
                                    .w(112)
                                    .response()
                            })
                            .0
                        });
                        let parsed = parse_resolution(
                            &raw,
                            status.minimum_100ns.unwrap_or(1_000),
                            status.maximum_100ns.unwrap_or(10_000_000),
                        );
                        let desired = if raw == original {
                            Some(rule.desired_100ns)
                        } else if let Some(value) = &parsed {
                            // A nonnegative prefix can grow into a valid fraction.
                            let prefix = input.focused()
                                && !input.submitted()
                                && (0.0..value.bounded_ms).contains(&value.entered_ms);
                            if !prefix && value.entered_ms != value.bounded_ms {
                                raw = value.bounded_ms.to_string();
                                ui.request_repaint();
                            }
                            Some(value.desired_100ns)
                        } else {
                            ui.alert(t!("timer_resolution.invalid_request")).danger();
                            None
                        };
                        ui.local_mut("request", String::new, |stored| *stored = raw);
                        desired
                    })
                })
            });
            if row.cell(|ui| ui.key(target, rule_remove)) {
                remove = Some(index);
            }
            let desired = selected.unwrap_or(rule.desired_100ns);
            if enabled != rule.enabled || desired != rule.desired_100ns {
                let rule = &mut settings.timer_resolution.rules[index];
                rule.enabled = enabled;
                rule.desired_100ns = desired;
            }
        });
        if let Some(index) = remove {
            settings.timer_resolution.rules.remove(index);
        }
        if let Some(target) = self.path.add_rule_dialog(
            ui,
            add,
            false,
            &settings.global().advanced.process_guard,
            |target| can_add_timer_resolution_process(&settings.timer_resolution, target),
        ) {
            let rule = new_timer_resolution_rule(target, settings.timer_resolution.desired_100ns);
            settings.timer_resolution.rules.push(rule);
        }
        self.timer_error.update(
            ui,
            "timer-resolution-error",
            status.last_error.as_deref(),
            Tone::Danger,
        );
    }
}

struct PrioritySeparation {
    service: Win32PrioritySeparationService,
    loaded: bool,
    current: Option<u32>,
    backup: Option<u32>,
    value: u32,
}

impl PrioritySeparation {
    fn read_values(&mut self) -> Vec<String> {
        let snapshot = self.service.snapshot();
        let mut errors = Vec::new();
        self.current = snapshot.current.unwrap_or_else(|error| {
            errors.push(error.to_string());
            None
        });
        self.backup = snapshot.backup.unwrap_or_else(|error| {
            errors.push(error.to_string());
            None
        });
        self.loaded = true;
        errors
    }

    fn refresh(&mut self) -> Result<String, String> {
        let errors = self.read_values();
        if let Some(current) = self.current {
            self.value = normalize(current);
        }
        if !errors.is_empty() {
            Err(errors.join("\n"))
        } else if let Some(current) = self.current {
            Ok(t!(
                "settings.win32_priority_separation_loaded",
                value = format_value(current)
            )
            .into_owned())
        } else {
            Err(t!("settings.win32_priority_separation_load_failed").into_owned())
        }
    }

    fn mutation_failure(
        &mut self,
        key: &'static str,
        error: &Win32PrioritySeparationError,
    ) -> Result<String, String> {
        let mut errors = self.read_values();
        let message = match error {
            Win32PrioritySeparationError::BackupChanged => {
                t!("settings.win32_priority_separation_backup_changed")
            }
            _ => t!(key, error = error),
        };
        errors.insert(0, message.into_owned());
        Err(errors.join("\n"))
    }

    fn view(&mut self, ui: &mut Ui<'_>) {
        let mut result = (!self.loaded).then(|| self.refresh());
        let shown_backup = self.backup;
        ui.text(t!("settings.win32_priority_separation_saved_values"))
            .font_semibold();
        settings_card(ui).children(|ui| {
            value_row(
                ui,
                "settings.win32_priority_separation_current",
                &self.current.map(format_value).unwrap_or_else(|| {
                    t!("settings.win32_priority_separation_unavailable").into_owned()
                }),
            );
            ui.separator();
            value_row(
                ui,
                "settings.win32_priority_separation_backup",
                &shown_backup.map(format_value).unwrap_or_else(|| {
                    t!("settings.win32_priority_separation_no_backup").into_owned()
                }),
            );
        });
        ui.text(t!("settings.win32_priority_separation_scheduler_policy"))
            .font_semibold();
        settings_card(ui).children(|ui| {
            ui.text(t!("settings.win32_priority_separation_warning"))
                .muted();
            for (index, field) in Win32PriorityField::ALL.into_iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let (key, mask, choices) = field.descriptor();
                let mut bits = normalize(self.value) & mask;
                let options: Vec<_> = choices
                    .iter()
                    .map(|choice| (choice.0, t!(choice.1)))
                    .collect();
                ui.key(index, |ui| {
                    let label = t!(key);
                    setting_row(ui, &label, None, |ui| {
                        if ui
                            .select(&mut bits, &options)
                            .w(204)
                            .aria_label(&label)
                            .changed()
                        {
                            self.value = (normalize(self.value) & !mask) | bits;
                        }
                    });
                });
            }
            ui.separator();
            value_row(
                ui,
                "settings.win32_priority_separation_resulting_value",
                &format_value(normalize(self.value)),
            );
        });
        ui.flow().w_fill().gap(8).justify_end().children(|ui| {
            if ui.button(t!("settings.refresh")).clicked() {
                result = Some(self.refresh());
            }
            if ui
                .button(t!("settings.save_backup"))
                .disabled(self.current.is_none())
                .clicked()
            {
                result = Some(self.save_backup());
            }
            let restore = ui.key(("restore-backup", shown_backup), |ui| {
                ui.button(t!("settings.restore_backup"))
                    .disabled(shown_backup.is_none())
                    .clicked()
            });
            if let Some(reviewed) = shown_backup.filter(|_| restore) {
                result = Some(self.restore_backup(reviewed));
            }
            if ui
                .button(t!("settings.apply"))
                .primary()
                .disabled(self.current.is_none())
                .clicked()
            {
                result = Some(self.apply());
            }
        });
        if let Some(result) = result {
            match result {
                Ok(status) => notifications::success(ui, &status),
                Err(error) => notifications::error(ui, error),
            }
        }
    }

    fn save_backup(&mut self) -> Result<String, String> {
        match self.service.save_backup() {
            Ok(value) => {
                self.backup = Some(value);
                Ok(t!(
                    "settings.win32_priority_separation_backup_saved",
                    value = format_value(value)
                )
                .into_owned())
            }
            Err(error) => {
                self.mutation_failure("settings.win32_priority_separation_backup_failed", &error)
            }
        }
    }

    fn restore_backup(&mut self, reviewed: u32) -> Result<String, String> {
        match self.service.restore_backup(reviewed) {
            Ok(value) => {
                self.current = Some(value);
                self.value = normalize(value);
                Ok(t!(
                    "settings.win32_priority_separation_restored",
                    value = format_value(value)
                )
                .into_owned())
            }
            Err(Win32PrioritySeparationError::BackupUnavailable) => {
                self.backup = None;
                Err(t!("settings.win32_priority_separation_no_backup").into_owned())
            }
            Err(error) => {
                self.mutation_failure("settings.win32_priority_separation_restore_failed", &error)
            }
        }
    }

    fn apply(&mut self) -> Result<String, String> {
        match self.service.apply(normalize(self.value)) {
            Ok(outcome) => {
                self.current = Some(outcome.value);
                self.value = outcome.value;
                self.backup = Some(outcome.backup);
                Ok(t!(
                    "settings.win32_priority_separation_saved",
                    value = format_value(outcome.value)
                )
                .into_owned())
            }
            Err(error) => {
                self.mutation_failure("settings.win32_priority_separation_save_failed", &error)
            }
        }
    }
}

fn value_row(ui: &mut Ui<'_>, key: &str, value: &str) {
    setting_row(ui, &t!(key), None, |ui| {
        ui.text(value);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
    };

    #[test]
    fn restore_changed_backup_requires_a_fresh_review() {
        struct Page(PrioritySeparation);
        impl App for Page {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().fill().children(|ui| self.0.view(ui));
            }
        }

        crate::ui::test_both_languages(|_| {
            const SHOWN: u32 = 0x26;
            const REPLACEMENT: u32 = 0x1000_0026;
            let (service, registry) = Win32PrioritySeparationService::fake(0x2a, SHOWN);
            let mut page = Page(Editor::new(service).priority);
            let mut context = Context::new(Theme::dark());
            let mut surface = Offscreen::new(900.0, 760.0, 1.0).expect("priority settings surface");
            let restore = |context: &mut Context| {
                let label = t!("settings.restore_backup");
                let id = context
                    .accessibility()
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&label))
                    .map(|(id, _)| *id)
                    .expect("accessible Restore backup button");
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: id,
                    data: None,
                }));
            };
            context.frame(&mut surface, &mut page);
            assert_eq!(page.0.backup, Some(SHOWN));
            page.0.value = 0x18;
            registry.replace_backup(REPLACEMENT);
            restore(&mut context);
            context.frame(&mut surface, &mut page);
            assert_eq!(registry.current_writes(), Vec::<u32>::new());
            assert_eq!(page.0.current, Some(0x2a));
            assert_eq!(page.0.backup, Some(REPLACEMENT));
            assert_eq!(page.0.value, 0x18);

            context.frame(&mut surface, &mut page);
            assert!(registry.current_writes().is_empty());
            restore(&mut context);
            context.frame(&mut surface, &mut page);
            assert_eq!(registry.current_writes(), [REPLACEMENT]);
            assert_eq!(page.0.current, Some(REPLACEMENT));
        });
    }

    #[test]
    fn compact_timer_quick_edit_stages_only_confirmed_requests() {
        const PATH: &str = r"C:\Apps\timer.exe";

        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0.timer_resolution(
                        ui,
                        &mut self.1,
                        &TimerResolutionSnapshot {
                            minimum_100ns: Some(5_000),
                            maximum_100ns: Some(160_000),
                            ..TimerResolutionSnapshot::default()
                        },
                    );
                });
            }
        }

        let mut stored = Settings::default();
        stored
            .timer_resolution
            .rules
            .push(new_timer_resolution_rule(PATH.into(), 10_000));
        let mut fixture = Fixture(
            Editor::new(Win32PrioritySeparationService::default()),
            SettingsEditor::with_settings(stored),
        );
        fixture.1.select_power_source(PowerSourceProfile::OnBattery);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create timer rules surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Table));
        let requested = format!("{} (ms)", t!("timer_resolution.requested"));
        let label = format!("{requested} · {PATH} · 1.00 ms");
        let interact = |context: &mut Context, role, label: &str, text: Option<&str>| {
            let tree = context.accessibility();
            let (id, node) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("{label} is reachable"));
            assert!(node.bounds().is_some_and(|bounds| bounds.x1 <= 560.0));
            assert!(context.accessibility_action(ActionRequest {
                action: if text.is_some() {
                    Action::SetValue
                } else {
                    Action::Click
                },
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: text.map(|text| ActionData::Value(text.into())),
            }));
        };
        let value = |context: &Context, expected: &str| {
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(&requested)
                    && node.value() == Some(expected)
            }));
        };
        interact(&mut context, Role::Button, &label, None);
        context.frame(&mut surface, &mut fixture);
        value(&context, "1.00");
        interact(&mut context, Role::TextInput, &requested, Some("1e-"));
        context.frame(&mut surface, &mut fixture);
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Button
                && node.label() == Some(&t!("common.done"))
                && node.is_disabled()
        }));
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.1.timer_resolution.rules[0].desired_100ns, 10_000);

        interact(&mut context, Role::Button, &label, None);
        context.frame(&mut surface, &mut fixture);
        value(&context, "1.00");
        interact(&mut context, Role::TextInput, &requested, Some("1e999"));
        context.frame(&mut surface, &mut fixture);
        context.frame(&mut surface, &mut fixture);
        value(&context, "16");
        assert_eq!(fixture.1.timer_resolution.rules[0].desired_100ns, 10_000);
        assert!(fixture.1.global().on_battery.is_none());
        interact(&mut context, Role::Button, &t!("common.done"), None);
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.1.timer_resolution.rules[0].desired_100ns, 160_000);
        assert_eq!(
            fixture.1.global().timer_resolution.rules[0].desired_100ns,
            10_000
        );
        assert_eq!(
            fixture.1.persisted().timer_resolution.rules[0].desired_100ns,
            10_000
        );
    }
}
