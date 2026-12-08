use std::collections::HashMap;

use cpui::{Align, IconName, TableColumn, Ui};
use rust_i18n::t;

use crate::{
    application::{
        navigation::Page,
        process_rules::{can_add_timer_resolution_process, new_timer_resolution_rule},
        timer_resolution_values::parse_resolution,
        win32_priority_separation::{format_value, normalize, Win32PriorityField},
        SettingsEditor, Win32PrioritySeparationError, Win32PrioritySeparationService,
    },
    backend::automation::RuntimeFeatureStatus,
    config::{ExecutableSelector, PowerSourceProfile},
    timer_resolution::{format_resolution_ms, TimerResolutionSnapshot},
};

use super::{
    rule_table,
    settings_pages::{setting_row, settings_card, settings_heading, toggle_card},
    table::{rule_search, rule_target},
    watchdog::{remove_rule, rule_enabled, rule_remove, PathField},
};

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    timer_inputs: [HashMap<ExecutableSelector, TimerInput>; 2],
    priority: PrioritySeparation,
}

struct TimerInput {
    text: String,
    valid: bool,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        for inputs in &mut self.timer_inputs {
            inputs.clear();
        }
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.timer_inputs
            .iter()
            .flat_map(HashMap::values)
            .any(|input| !input.valid)
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        status: &RuntimeFeatureStatus,
    ) {
        match page {
            Page::TimerResolution => self.timer_resolution(ui, settings, &status.timer_resolution),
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
        let mut draft = settings.timer_resolution.clone();
        let index = match settings.selected_power_source() {
            PowerSourceProfile::PluggedIn => 0,
            PowerSourceProfile::OnBattery => 1,
        };
        let inputs = &mut self.timer_inputs[index];
        toggle_card(ui, &mut draft.enabled, &t!("timer_resolution.enable"), None);
        settings_heading(ui, &t!("common.rules"));
        settings_card(ui).children(|ui| {
            ui.text(t!("timer_resolution.rules_help")).muted();
            if let Some(target) = self.path.add_target(ui, "common.add_rule", None, |target| {
                can_add_timer_resolution_process(&draft, target)
            }) {
                draft
                    .rules
                    .push(new_timer_resolution_rule(target, draft.desired_100ns));
            }
        });
        let mut remove = None;
        if !draft.rules.is_empty() {
            let enable = t!("common.enable");
            let app = t!("process_list.app_name");
            let requested = format!("{} (ms)", t!("timer_resolution.requested"));
            let actions = t!("common.actions");
            let columns = [
                TableColumn::new(&enable).w(64).align(Align::Center),
                TableColumn::new(&app),
                TableColumn::new(&requested).w(168),
                TableColumn::new(&actions).w(80).align(Align::Center),
            ];
            let invalid_request = t!("timer_resolution.invalid_request");
            let rows = rule_search(ui, &draft.rules, |query, rule| {
                query.matches(rule.selector.value())
            });
            rule_table(ui, &columns, rows, 520, 50, |row, index| {
                let rule = &mut draft.rules[index];
                let target = &rule.selector;
                row.cell(|ui| ui.key(target, |ui| rule_enabled(ui, &mut rule.enabled)));
                row.cell(|ui| rule_target(ui, target));
                row.cell(|ui| {
                    ui.key(target, |ui| {
                        let mut raw = inputs.get(target).map_or_else(
                            || {
                                format_resolution_ms(rule.desired_100ns)
                                    .trim_end_matches(" ms")
                                    .to_owned()
                            },
                            |input| input.text.clone(),
                        );
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            let label = format!("{requested} · {}", target.value());
                            let input =
                                ui.text_input(&mut raw).aria_label(&label).w(112).response();
                            if input.changed() || input.submitted() {
                                let parsed = parse_resolution(
                                    &raw,
                                    status.minimum_100ns.unwrap_or(1_000),
                                    status.maximum_100ns.unwrap_or(10_000_000),
                                );
                                if let Some(value) = parsed {
                                    rule.desired_100ns = value;
                                }
                                if parsed.is_some() && input.submitted() {
                                    inputs.remove(target);
                                } else {
                                    inputs.insert(
                                        target.clone(),
                                        TimerInput {
                                            text: raw,
                                            valid: parsed.is_some(),
                                        },
                                    );
                                }
                            }
                            if inputs.get(target).is_some_and(|input| !input.valid) {
                                let danger = ui.theme().danger;
                                ui.icon(IconName::Warning)
                                    .size(16)
                                    .text_color(danger)
                                    .aria_label(&invalid_request)
                                    .tooltip(&invalid_request);
                            }
                        });
                    });
                });
                if row.cell(|ui| ui.key(target, rule_remove)) {
                    remove = Some(index);
                    inputs.remove(target);
                }
            });
        }
        remove_rule(&mut draft.rules, remove, ui);
        if inputs.values().any(|input| !input.valid) {
            ui.alert(t!("timer_resolution.invalid_request")).danger();
        }
        if let Some(error) = &status.last_error {
            ui.alert(error).danger();
        }
        if draft != settings.timer_resolution {
            settings.timer_resolution = draft;
        }
    }
}

#[derive(Default)]
struct PrioritySeparation {
    service: Win32PrioritySeparationService,
    loaded: bool,
    current: Option<u32>,
    backup: Option<u32>,
    value: u32,
    status: Option<Result<String, String>>,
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

    fn refresh(&mut self) {
        let errors = self.read_values();
        if let Some(current) = self.current {
            self.value = normalize(current);
        }
        self.status = Some(if !errors.is_empty() {
            Err(errors.join("\n"))
        } else if let Some(current) = self.current {
            Ok(t!(
                "settings.win32_priority_separation_loaded",
                value = format_value(current)
            )
            .into_owned())
        } else {
            Err(t!("settings.win32_priority_separation_load_failed").into_owned())
        });
    }

    fn mutation_failure(
        &mut self,
        key: &'static str,
        error: &Win32PrioritySeparationError,
    ) -> Result<String, String> {
        let mut errors = self.read_values();
        errors.insert(0, t!(key, error = error).into_owned());
        Err(errors.join("\n"))
    }

    fn view(&mut self, ui: &mut Ui<'_>) {
        if !self.loaded {
            self.refresh();
        }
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
                &self.backup.map(format_value).unwrap_or_else(|| {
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
                self.refresh();
            }
            if ui
                .button(t!("settings.save_backup"))
                .disabled(self.current.is_none())
                .clicked()
            {
                self.save_backup();
            }
            if ui
                .button(t!("settings.restore_backup"))
                .disabled(self.backup.is_none())
                .clicked()
            {
                self.restore_backup();
            }
            if ui
                .button(t!("settings.apply"))
                .primary()
                .disabled(self.current.is_none())
                .clicked()
            {
                self.apply();
            }
        });
        match &self.status {
            Some(Ok(status)) => {
                ui.text(status).muted();
            }
            Some(Err(error)) => {
                ui.alert(error).danger();
            }
            None => {}
        }
    }

    fn save_backup(&mut self) {
        self.status = Some(match self.service.save_backup() {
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
        });
    }

    fn restore_backup(&mut self) {
        self.status = Some(match self.service.restore_backup() {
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
        });
    }

    fn apply(&mut self) {
        self.status = Some(match self.service.apply(normalize(self.value)) {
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
        });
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
        App, Context, Offscreen, Theme,
    };

    #[test]
    fn compact_timer_rules_keep_numeric_validation_in_the_table() {
        const PATH: &str = r"C:\Apps\timer.exe";

        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0
                        .timer_resolution(ui, &mut self.1, &TimerResolutionSnapshot::default());
                });
            }
        }

        let mut stored = Settings::default();
        stored
            .timer_resolution
            .rules
            .push(new_timer_resolution_rule(PATH.into(), 10_000));
        let mut fixture = Fixture(Editor::default(), SettingsEditor::with_settings(stored));
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create timer rules surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);
        let tree = context.accessibility();
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Table));
        let (input, node) = tree
            .nodes
            .iter()
            .find(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label().is_some_and(|label| label.ends_with(PATH))
            })
            .expect("per-app timer request is editable");
        assert!(node.bounds().is_some_and(|bounds| bounds.x1 <= 560.0));

        for (text, expected, invalid) in [("0", 10_000, true), ("2", 20_000, false)] {
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *input,
                data: Some(ActionData::Value(text.into())),
            }));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.1.timer_resolution.rules[0].desired_100ns, expected);
            assert_eq!(fixture.0.has_invalid_inputs(), invalid);
        }
    }
}
