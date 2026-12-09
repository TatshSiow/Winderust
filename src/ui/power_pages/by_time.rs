use cpui::{Time, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{ByTimeRule, RuleTime, WeekdaySetting},
    power::PowerPlan,
    rules::DecisionState,
    runtime::automation::RuntimeStatusSnapshot,
    ui::widgets::{setting_row, settings_card, settings_section, toggle_card},
};

use super::{
    plan_field, rule_title, schedule_rules, Editor, RuleInputs, RuleTableStatus, ScheduleRuleFields,
};

impl Editor {
    pub(super) fn by_time(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_time.enabled;
        toggle_card(ui, &mut enabled, &t!("by_time.enable"), None);
        if enabled != settings.by_time.enabled {
            settings.by_time.enabled = enabled;
        }
        if let Some(rules) = schedule_rules(
            ui,
            &settings.by_time.rules,
            &mut self.time_rule,
            RuleTableStatus::new(settings, status, DecisionState::ByTime, enabled, |s| {
                &s.by_time.rules
            }),
            |rule| {
                let configured = !rule.days.is_empty() && rule.start_time != rule.end_time;
                ScheduleRuleFields {
                    name: &rule.name,
                    enabled: &mut rule.enabled,
                    plans: [rule.power_plan_guid.as_deref().filter(|_| configured), None],
                }
            },
            |ui, rule, inputs| time_rule(ui, rule, &self.plans, inputs),
        ) {
            settings.by_time.rules = rules;
        }
    }
}

fn time_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByTimeRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> Result<(), String> {
    rule_title(ui, &mut rule.enabled, &mut rule.name);
    settings_section(ui, &t!("by_time.schedule"), |ui| {
        settings_card(ui).children(|ui| {
            ui.flow().gap(6).children(|ui| {
                for (day, key) in WeekdaySetting::all().into_iter().zip([
                    "weekday.mon",
                    "weekday.tue",
                    "weekday.wed",
                    "weekday.thu",
                    "weekday.fri",
                    "weekday.sat",
                    "weekday.sun",
                ]) {
                    let mut included = rule.days.contains(&day);
                    if ui.checkbox(&mut included, t!(key)).changed() {
                        if included {
                            rule.days.push(day);
                        } else {
                            rule.days.retain(|present| *present != day);
                        }
                    }
                }
            });
            ui.separator();
            time_field(
                ui,
                "by_time.start",
                &mut rule.start_time,
                &mut inputs.start_missing,
            );
            ui.separator();
            time_field(
                ui,
                "by_time.end",
                &mut rule.end_time,
                &mut inputs.end_missing,
            );
            if rule.days.is_empty() {
                ui.text(t!("by_time.no_days")).muted();
            } else if !inputs.start_missing
                && !inputs.end_missing
                && rule.start_time == rule.end_time
            {
                ui.text(t!("by_time.equal_times")).muted();
            }
        });
    });
    settings_section(ui, &t!("common.power_plan_selection"), |ui| {
        settings_card(ui).children(|ui| {
            plan_field(
                ui,
                "common.power_plan",
                &mut rule.power_plan_guid,
                plans,
                false,
                false,
            );
        });
    });
    if inputs.start_missing || inputs.end_missing {
        return Err(t!("by_time.invalid_time").into_owned());
    }
    Ok(())
}

fn time_field(ui: &mut Ui<'_>, key: &str, time: &mut RuleTime, missing: &mut bool) {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        let current = time.as_time();
        let mut value = if *missing {
            None
        } else {
            Time::new(
                current.hour().cast_unsigned(),
                current.minute().cast_unsigned(),
            )
        };
        ui.time_input(&mut value).aria_label(&label).response();
        *missing = value.is_none();
        if let Some(valid) =
            value.and_then(|time| RuleTime::from_hm(time.hour().into(), time.minute().into()))
        {
            *time = valid;
        }
    });
}
