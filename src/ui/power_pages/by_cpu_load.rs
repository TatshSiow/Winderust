use cpui::Ui;
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{ByCpuLoadRule, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison},
    power::PowerPlan,
    rules::DecisionState,
    runtime::automation::RuntimeStatusSnapshot,
    ui::{
        inputs::{restrict_unsigned, slider_stepper},
        widgets::{setting_row, settings_card, settings_section, toggle_card},
    },
};

use super::{
    plan_field, rule_title, schedule_rules, update_number, Editor, RuleInputs, RuleTableStatus,
    ScheduleRuleFields,
};

impl Editor {
    pub(super) fn by_cpu_load(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_cpu_load.enabled;
        toggle_card(ui, &mut enabled, &t!("by_cpu_load.enable"), None);
        if enabled != settings.by_cpu_load.enabled {
            settings.by_cpu_load.enabled = enabled;
        }
        if let Some(rules) = schedule_rules(
            ui,
            &settings.by_cpu_load.rules,
            &mut self.load_rule,
            RuleTableStatus::new(settings, status, DecisionState::ByCpuLoad, enabled, |s| {
                &s.by_cpu_load.rules
            }),
            |rule| ScheduleRuleFields {
                name: &rule.name,
                enabled: &mut rule.enabled,
                plans: [
                    rule.power_plan_guid.as_deref(),
                    rule.else_power_plan_guid
                        .as_deref()
                        .filter(|_| rule.else_enabled),
                ],
            },
            |ui, rule, inputs| load_rule(ui, rule, &self.plans, inputs),
        ) {
            settings.by_cpu_load.rules = rules;
        }
    }
}

fn load_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByCpuLoadRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> Result<(), String> {
    rule_title(ui, &mut rule.enabled, &mut rule.name);
    settings_section(ui, &t!("by_cpu_load.condition"), |ui| {
        settings_card(ui).children(|ui| load_condition(ui, rule, inputs));
    });
    settings_section(ui, &t!("common.power_plan_selection"), |ui| {
        settings_card(ui).children(|ui| {
            plan_field(
                ui,
                "by_cpu_load.target_plan",
                &mut rule.power_plan_guid,
                plans,
                false,
                false,
            );
            if !rule.is_else() {
                ui.separator();
                let mut selected = rule
                    .else_power_plan_guid
                    .clone()
                    .filter(|_| rule.else_enabled);
                if plan_field(
                    ui,
                    "by_cpu_load.else_plan",
                    &mut selected,
                    plans,
                    false,
                    false,
                ) {
                    rule.else_enabled = selected.is_some();
                    rule.else_power_plan_guid = selected;
                }
            }
        });
    });
    load_stability(ui, rule, inputs);
    if rule.is_else() {
        return rule.validate();
    }
    if inputs.threshold.is_some() || inputs.upper.is_some() {
        return Err(t!("by_cpu_load.invalid_threshold").into_owned());
    }
    if inputs.duration.is_some() || inputs.hold.is_some() {
        return Err(t!(
            "by_cpu_load.invalid_duration",
            maximum = ByCpuLoadRule::MAX_DURATION_SECONDS
        )
        .into_owned());
    }
    if rule.upper_threshold_percent.is_some_and(|upper| {
        rule.comparison == CpuUsageComparison::Between && rule.threshold_percent > upper
    }) {
        return Err(t!("by_cpu_load.invalid_range").into_owned());
    }
    if inputs.release.is_some()
        || inputs.release_upper.is_some()
        || rule.validate_stability().is_err()
    {
        return Err(t!("by_cpu_load.invalid_stability").into_owned());
    }
    rule.validate()
}

fn load_condition(ui: &mut Ui<'_>, rule: &mut ByCpuLoadRule, inputs: &mut RuleInputs) {
    let mut comparisons = vec![
        (
            CpuUsageComparison::AtOrBelow,
            t!("by_cpu_load.comparison_at_or_below"),
        ),
        (
            CpuUsageComparison::AtOrAbove,
            t!("by_cpu_load.comparison_at_or_above"),
        ),
        (
            CpuUsageComparison::Between,
            t!("by_cpu_load.comparison_between"),
        ),
    ];
    if rule.is_else() {
        comparisons.push((CpuUsageComparison::Else, t!("by_cpu_load.else")));
    }
    let before = (
        rule.comparison,
        rule.threshold_percent,
        rule.upper_threshold_percent,
    );
    let label = t!("by_cpu_load.when_usage");
    let comparison_changed = setting_row(ui, &label, None, |ui| {
        ui.select(&mut rule.comparison, &comparisons)
            .aria_label(&label)
            .w(216)
            .changed()
    });
    if rule.is_else() {
        return;
    }
    let between = rule.comparison == CpuUsageComparison::Between;
    let mut upper = rule.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX);
    ui.separator();
    percent_field(
        ui,
        if between {
            "by_cpu_load.lower_threshold"
        } else {
            "by_cpu_load.threshold"
        },
        &mut rule.threshold_percent,
        &mut inputs.threshold,
    );
    if between {
        ui.separator();
        percent_field(
            ui,
            "by_cpu_load.upper_threshold",
            &mut upper,
            &mut inputs.upper,
        );
        rule.upper_threshold_percent = Some(upper);
    } else if comparison_changed {
        rule.upper_threshold_percent = None;
        inputs.upper = None;
        inputs.release_upper = None;
    }
    ui.separator();
    duration_field(
        ui,
        "by_cpu_load.duration",
        &mut rule.duration_seconds,
        &mut inputs.duration,
    );
    let entry_changed = before
        != (
            rule.comparison,
            rule.threshold_percent,
            rule.upper_threshold_percent,
        );
    if entry_changed && rule.validate_stability().is_err() {
        if let (Some(saved), Some(automatic)) = (&rule.stability, rule.automatic_stability()) {
            rule.stability = Some(ByCpuLoadStability {
                minimum_hold_seconds: saved.minimum_hold_seconds,
                ..automatic
            });
            inputs.release = None;
            inputs.release_upper = None;
        }
    }
}

fn load_stability(ui: &mut Ui<'_>, rule: &mut ByCpuLoadRule, inputs: &mut RuleInputs) {
    let Some(previous) = rule.effective_stability() else {
        return;
    };
    let mut stability = previous.clone();
    ui.collapsible(t!("by_cpu_load.stability"))
        .open(&mut inputs.show_stability)
        .children(|ui| {
            ui.text(t!("by_cpu_load.stability_help")).w_fill().muted();
            settings_card(ui).children(|ui| {
                percent_field(
                    ui,
                    if rule.comparison == CpuUsageComparison::AtOrBelow {
                        "by_cpu_load.release_above"
                    } else {
                        "by_cpu_load.release_below"
                    },
                    &mut stability.exit_threshold_percent,
                    &mut inputs.release,
                );
                if let Some(upper) = &mut stability.exit_upper_threshold_percent {
                    ui.separator();
                    percent_field(
                        ui,
                        "by_cpu_load.release_above",
                        upper,
                        &mut inputs.release_upper,
                    );
                }
                ui.separator();
                duration_field(
                    ui,
                    "by_cpu_load.minimum_hold",
                    &mut stability.minimum_hold_seconds,
                    &mut inputs.hold,
                );
            });
        });
    if stability != previous {
        rule.stability =
            Some(stability).filter(|value| rule.automatic_stability().as_ref() != Some(value));
    }
}

fn percent_field(
    ui: &mut Ui<'_>,
    key: &str,
    value: &mut CpuLoadPercent,
    invalid: &mut Option<String>,
) {
    let label = format!("{} (%)", t!(key));
    let mut number = u64::from(value.get());
    setting_row(ui, &label, None, |ui| {
        let range = 0..=100;
        let mut raw = invalid.take().unwrap_or_else(|| number.to_string());
        slider_stepper(ui, &mut raw, number, &range, &label);
        update_number(&mut number, &range, invalid, raw);
    });
    if let Some(percent) = u8::try_from(number)
        .ok()
        .and_then(|whole| CpuLoadPercent::new(whole).ok())
    {
        *value = percent;
    }
}

fn duration_field(ui: &mut Ui<'_>, key: &str, value: &mut u64, invalid: &mut Option<String>) {
    let label = format!("{} (s)", t!(key));
    setting_row(ui, &label, None, |ui| {
        let mut raw = invalid.take().unwrap_or_else(|| value.to_string());
        let range = 0..=ByCpuLoadRule::MAX_DURATION_SECONDS;
        restrict_unsigned(ui, &mut raw, &range, |ui, text| {
            ui.text_input(text).w(120).aria_label(&label).response()
        });
        update_number(value, &range, invalid, raw);
    });
}

#[cfg(test)]
mod tests {
    use super::super::slider_value;
    use super::*;
    use crate::config::{CHECK_INTERVAL_MAX_MS, CHECK_INTERVAL_MIN_MS};

    #[test]
    fn power_intervals_bound_edits_before_updating_settings() {
        use cpui::{
            accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
            App, Context, Offscreen, Theme,
        };

        struct Intervals {
            polling: u64,
            duration: u64,
            polling_draft: Option<String>,
            duration_draft: Option<String>,
        }

        impl App for Intervals {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                slider_value(
                    ui,
                    "Polling interval",
                    &mut self.polling,
                    CHECK_INTERVAL_MIN_MS..=CHECK_INTERVAL_MAX_MS,
                    250,
                    &mut self.polling_draft,
                );
                duration_field(
                    ui,
                    "by_cpu_load.duration",
                    &mut self.duration,
                    &mut self.duration_draft,
                );
            }
        }

        let mut app = Intervals {
            polling: CHECK_INTERVAL_MAX_MS + 1,
            duration: 10,
            polling_draft: None,
            duration_draft: None,
        };
        let mut surface = Offscreen::new(560.0, 260.0, 1.0).expect("intervals surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut app);
        assert_eq!(app.polling, CHECK_INTERVAL_MAX_MS + 1);
        assert!(app.polling_draft.is_none());
        let duration = format!("{} (s)", t!("by_cpu_load.duration"));
        for (label, typed, expected) in [
            ("Polling interval", "12", CHECK_INTERVAL_MIN_MS),
            ("Polling interval", "60001", CHECK_INTERVAL_MAX_MS),
            (
                &duration,
                "184467440737095516160",
                ByCpuLoadRule::MAX_DURATION_SECONDS,
            ),
        ] {
            let input = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(label))
                    .expect("interval text field")
            };
            let (id, _) = input(&context);
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: Some(ActionData::Value(typed.into())),
            }));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            if label == "Polling interval" {
                assert_eq!(app.polling, expected);
                assert!(app.polling_draft.is_none());
            } else {
                assert_eq!(app.duration, expected);
                assert!(app.duration_draft.is_none());
            }
            assert_eq!(
                input(&context).1.value(),
                Some(expected.to_string().as_str())
            );
        }
    }
}
