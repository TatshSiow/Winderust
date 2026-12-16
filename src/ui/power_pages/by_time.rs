use cpui::{Time, Ui};
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{ByTimeRule, RuleTime, WeekdaySetting},
    power::decision::DecisionState,
    power::PowerPlan,
    runtime::automation::RuntimeStatusSnapshot,
    ui::widgets::{rule_editor_tabs, setting_row, settings_card, toggle_card},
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
        schedule_rules(
            ui,
            &mut self.time_rule,
            RuleTableStatus::new(
                settings,
                status,
                DecisionState::ByTime,
                enabled,
                |s| &s.by_time.rules,
                |s| &mut s.by_time.rules,
            ),
            |rule| {
                let configured = !rule.days.is_empty() && rule.start_time != rule.end_time;
                ScheduleRuleFields {
                    name: &rule.name,
                    enabled: rule.enabled,
                    plans: [rule.power_plan_guid.as_deref().filter(|_| configured), None],
                }
            },
            |rule| &mut rule.enabled,
            |ui, rule, inputs| time_rule(ui, rule, &self.plans, inputs),
        );
    }
}

fn time_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByTimeRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> bool {
    let scale = ui.theme().text_scale;
    // Reserve space for the title, rule name, tabs, footer, and dialog margins.
    let chrome_height = 186.0 + 96.0 * scale;
    let height = (ui.window_size().1 - chrome_height).clamp(72.0, 226.0 * scale);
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
                settings_card(ui).p(12).children(|ui| {
                    plan_field(
                        ui,
                        "common.power_plan",
                        &mut rule.power_plan_guid,
                        plans,
                        false,
                        false,
                    );
                });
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
    settings_card(ui).p(12).gap(6).children(|ui| {
        weekday_field(ui, &mut rule.days);
        ui.separator();
        time_field(
            ui,
            "by_time.start",
            None,
            &mut rule.start_time,
            &mut inputs.start_missing,
        );
        let overnight = !inputs.start_missing
            && !inputs.end_missing
            && rule.end_time.as_time() < rule.start_time.as_time();
        let end_help = overnight.then(|| t!("by_time.ends_next_day"));
        time_field(
            ui,
            "by_time.end",
            end_help.as_deref(),
            &mut rule.end_time,
            &mut inputs.end_missing,
        );
    });
    if inputs.start_missing || inputs.end_missing {
        ui.alert(t!("by_time.invalid_time")).danger();
    } else if rule.days.is_empty() {
        ui.text(t!("by_time.no_days")).muted();
    } else if rule.start_time == rule.end_time {
        ui.text(t!("by_time.equal_times")).muted();
    }
}

fn weekday_field(ui: &mut Ui<'_>, days: &mut Vec<WeekdaySetting>) {
    let theme = ui.theme();
    let width = 48.0 * theme.text_scale;
    ui.field(t!("by_time.repeat_on")).children(|ui| {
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
                let mut included = days.contains(&day);
                let day_theme = cpui::Theme {
                    secondary: theme.surface.mix(theme.accent, 0.16),
                    border_strong: if included {
                        theme.border.mix(theme.accent, 0.5)
                    } else {
                        theme.border
                    },
                    ..theme
                };
                let changed = ui.column().w(width).items_stretch().children(|ui| {
                    ui.with_theme(day_theme, |ui| {
                        ui.toggle(&mut included, t!(key)).outline().changed()
                    })
                });
                if changed {
                    if included {
                        days.push(day);
                    } else {
                        days.retain(|present| *present != day);
                    }
                    ui.request_repaint();
                }
            }
        });
    });
}

fn time_field(
    ui: &mut Ui<'_>,
    key: &str,
    help: Option<&str>,
    time: &mut RuleTime,
    missing: &mut bool,
) {
    let label = t!(key);
    setting_row(ui, &label, help, |ui| {
        let current = time.as_time();
        let mut value = if *missing {
            None
        } else {
            Time::new(
                current.hour().cast_unsigned(),
                current.minute().cast_unsigned(),
            )
        };
        if ui.time_input(&mut value).aria_label(&label).changed() {
            ui.request_repaint();
        }
        *missing = value.is_none();
        if let Some(valid) =
            value.and_then(|time| RuleTime::from_hm(time.hour().into(), time.minute().into()))
        {
            *time = valid;
        }
    });
}
