use cpui::Ui;
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::PowerSourceProfile,
    ui::widgets::{setting_row, settings_card, settings_section, toggle_card, with_switch_theme},
};

use super::{plan_field, slider_value, Editor};

impl Editor {
    pub(super) fn by_activity(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let mut draft = settings.by_activity.clone();
        let source = usize::from(settings.selected_power_source() == PowerSourceProfile::OnBattery);
        let timeout = &mut self.activity_timeout[source];
        toggle_card(
            ui,
            &mut draft.enabled,
            &t!("by_activity.enable"),
            Some(&t!("by_activity.enable_help")),
        );
        settings_section(ui, &t!("by_activity.power_plans"), |ui| {
            settings_card(ui).children(|ui| {
                plan_field(
                    ui,
                    "by_activity.idle_plan",
                    &mut draft.power_plans.power_save_guid,
                    &self.plans,
                    false,
                    false,
                );
                ui.separator();
                plan_field(
                    ui,
                    "by_activity.active_plan",
                    &mut draft.power_plans.performance_guid,
                    &self.plans,
                    false,
                    false,
                );
            });
        });
        settings_section(ui, &t!("by_activity.input_detection"), |ui| {
            settings_card(ui).children(|ui| {
                let selected = [
                    draft.input_detection.keyboard,
                    draft.input_detection.mouse,
                    draft.input_detection.controller,
                ]
                .into_iter()
                .filter(|selected| *selected)
                .count();
                let inputs = [
                    (
                        "by_activity.keyboard_input",
                        &mut draft.input_detection.keyboard,
                    ),
                    ("by_activity.mouse_input", &mut draft.input_detection.mouse),
                    (
                        "by_activity.controller_input",
                        &mut draft.input_detection.controller,
                    ),
                ];
                for (key, input) in inputs {
                    let label = t!(key);
                    let last = selected == 1 && *input;
                    if setting_row(ui, &label, None, |ui| {
                        with_switch_theme(ui, |ui| {
                            ui.switch(input, "")
                                .aria_label(&label)
                                .disabled(last)
                                .changed()
                        })
                    }) {
                        draft.switch_to_performance_on_resume = true;
                    }
                    ui.separator();
                }
                let label = format!("{} (s)", t!("by_activity.idle_timeout"));
                setting_row(
                    ui,
                    &label,
                    Some(&t!("by_activity.idle_timeout_help")),
                    |ui| {
                        slider_value(
                            ui,
                            &label,
                            &mut draft.idle_timeout_seconds,
                            1..=3600,
                            1,
                            timeout,
                        );
                    },
                );
                if timeout.is_some() {
                    ui.alert(t!("by_activity.invalid_idle_timeout")).danger();
                }
            });
        });
        if draft.enabled && !draft.input_detection.any_enabled() {
            ui.alert(t!("by_activity.input_detection_help")).warning();
        } else if draft != settings.by_activity {
            settings.by_activity = draft;
        }
    }
}
