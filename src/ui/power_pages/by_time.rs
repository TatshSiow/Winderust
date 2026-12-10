use cpui::{Time, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{ByTimeRule, RuleTime, WeekdaySetting},
    power::PowerPlan,
    rules::DecisionState,
    runtime::automation::RuntimeStatusSnapshot,
    ui::widgets::{rule_editor_body_height, rule_editor_tabs, setting_row, toggle_card},
};

use super::{
    plan_field, rule_name_field, schedule_rules, Editor, RuleInputs, RuleTab, RuleTableStatus,
    ScheduleRuleFields,
};

impl Editor {
    pub(super) fn by_time(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_time.enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!("by_time.enable"),
            Some(&t!("by_time.enable_help")),
        );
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
) -> bool {
    let height = rule_editor_body_height(ui);
    rule_name_field(ui, &mut rule.name);
    let invalid = |inputs: &RuleInputs| inputs.start_missing || inputs.end_missing;
    let before = invalid(inputs);
    let mut tab = inputs.tab;
    rule_editor_tabs(
        ui,
        &mut tab,
        &[
            (RuleTab::Setup, t!("by_time.schedule")),
            (RuleTab::Plan, t!("common.power_plan")),
        ],
        height,
        |tab| *tab == RuleTab::Setup && before,
        |ui, tab| {
            if tab == RuleTab::Plan {
                plan_field(
                    ui,
                    "common.power_plan",
                    &mut rule.power_plan_guid,
                    plans,
                    false,
                    false,
                );
            } else {
                schedule_fields(ui, rule, inputs);
            }
        },
    );
    inputs.tab = tab;
    if invalid(inputs) != before {
        ui.request_repaint();
    }
    !invalid(inputs)
}

fn schedule_fields(ui: &mut Ui<'_>, rule: &mut ByTimeRule, inputs: &mut RuleInputs) {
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
    time_field(
        ui,
        "by_time.start",
        &mut rule.start_time,
        &mut inputs.start_missing,
    );
    time_field(
        ui,
        "by_time.end",
        &mut rule.end_time,
        &mut inputs.end_missing,
    );
    if inputs.start_missing || inputs.end_missing {
        ui.alert(t!("by_time.invalid_time")).danger();
    } else if rule.days.is_empty() {
        ui.text(t!("by_time.no_days")).muted();
    } else if rule.start_time == rule.end_time {
        ui.text(t!("by_time.equal_times")).muted();
    }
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
