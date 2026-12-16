use cpui::Ui;
use rust_i18n::t;

use crate::{
    application::SettingsEditor,
    config::{ByCpuLoadRule, ByCpuLoadStability, CpuLoadPercent, CpuUsageComparison},
    power::decision::DecisionState,
    power::PowerPlan,
    runtime::automation::RuntimeStatusSnapshot,
    ui::{
        inputs::{restrict_unsigned, slider_stepper},
        widgets::{rule_editor_body_height, rule_editor_tabs, setting_row, toggle_card},
    },
};

use super::{
    plan_field, rule_name_field, schedule_rules, update_number, Editor, RuleInputs, RuleTab,
    RuleTableStatus, ScheduleRuleFields,
};

impl Editor {
    pub(super) fn by_cpu_load(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_cpu_load.enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!("by_cpu_load.enable"),
            Some(&t!("by_cpu_load.enable_help")),
        );
        if enabled != settings.by_cpu_load.enabled {
            settings.by_cpu_load.enabled = enabled;
        }
        schedule_rules(
            ui,
            &mut self.load_rule,
            RuleTableStatus::new(
                settings,
                status,
                DecisionState::ByCpuLoad,
                enabled,
                |s| &s.by_cpu_load.rules,
                |s| &mut s.by_cpu_load.rules,
            ),
            |rule| ScheduleRuleFields {
                name: &rule.name,
                enabled: rule.enabled,
                plans: [
                    rule.power_plan_guid.as_deref(),
                    rule.else_power_plan_guid
                        .as_deref()
                        .filter(|_| rule.else_enabled),
                ],
            },
            |rule| &mut rule.enabled,
            |ui, rule, inputs| load_rule(ui, rule, &self.plans, inputs),
        );
    }
}

fn load_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByCpuLoadRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> bool {
    let height = rule_editor_body_height(ui);
    rule_name_field(ui, &mut rule.name);
    let tabs = [
        (RuleTab::Setup, t!("common.setup")),
        (RuleTab::Stability, t!("by_cpu_load.stability")),
    ];
    let else_only = rule.is_else();
    let tabs = if else_only { &tabs[..1] } else { &tabs[..] };
    let errors = |rule: &ByCpuLoadRule, inputs: &RuleInputs| {
        [condition_error(rule, inputs), stability_error(rule, inputs)]
    };
    let before = errors(rule, inputs);
    let mut tab = inputs.tab;
    rule_editor_tabs(
        ui,
        &mut tab,
        tabs,
        height,
        |tab| before[usize::from(*tab == RuleTab::Stability)].is_some(),
        |ui, tab| {
            let error = if tab == RuleTab::Stability {
                load_stability(ui, rule, inputs);
                stability_error(rule, inputs)
            } else {
                load_setup(ui, rule, plans, inputs);
                condition_error(rule, inputs)
            };
            if let Some(key) = error {
                ui.alert(t!(key, maximum = ByCpuLoadRule::MAX_DURATION_SECONDS))
                    .danger();
            }
        },
    );
    inputs.tab = tab;
    let errors = errors(rule, inputs);
    if errors != before || else_only != rule.is_else() {
        ui.request_repaint();
    }
    errors == [None, None] && rule.validate().is_ok()
}

fn load_setup(
    ui: &mut Ui<'_>,
    rule: &mut ByCpuLoadRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) {
    load_condition(ui, rule, inputs);
    ui.separator();
    plan_field(
        ui,
        "by_cpu_load.target_plan",
        &mut rule.power_plan_guid,
        plans,
        false,
        false,
    );
    if !rule.is_else() {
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
}

fn condition_error(rule: &ByCpuLoadRule, inputs: &RuleInputs) -> Option<&'static str> {
    if rule.is_else() {
        return None;
    }
    if inputs.threshold.is_some() || inputs.upper.is_some() {
        return Some("by_cpu_load.invalid_threshold");
    }
    if inputs.duration.is_some() {
        return Some("by_cpu_load.invalid_duration");
    }
    if rule.upper_threshold_percent.is_some_and(|upper| {
        rule.comparison == CpuUsageComparison::Between && rule.threshold_percent > upper
    }) {
        return Some("by_cpu_load.invalid_range");
    }
    None
}

fn stability_error(rule: &ByCpuLoadRule, inputs: &RuleInputs) -> Option<&'static str> {
    if rule.is_else() {
        return None;
    }
    if inputs.hold.is_some() {
        return Some("by_cpu_load.invalid_duration");
    }
    (inputs.release.is_some()
        || inputs.release_upper.is_some()
        || rule.validate_stability().is_err())
    .then_some("by_cpu_load.invalid_stability")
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
    ui.text(t!("by_cpu_load.stability_help")).w_fill().muted();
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
        percent_field(
            ui,
            "by_cpu_load.release_above",
            upper,
            &mut inputs.release_upper,
        );
    }
    duration_field(
        ui,
        "by_cpu_load.minimum_hold",
        &mut stability.minimum_hold_seconds,
        &mut inputs.hold,
    );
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
            App, Context, Key, Locale, Offscreen, Theme,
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
        for (role, label, typed, expected) in [
            (
                Role::SpinButton,
                "Polling interval",
                "12",
                CHECK_INTERVAL_MIN_MS,
            ),
            (
                Role::SpinButton,
                "Polling interval",
                "60001",
                CHECK_INTERVAL_MAX_MS,
            ),
            (
                Role::TextInput,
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
                    .find(|(_, node)| node.role() == role && node.label() == Some(label))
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
            if expected == CHECK_INTERVAL_MAX_MS && role == Role::SpinButton {
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Focus,
                    target_tree: TreeId::ROOT,
                    target_node: id,
                    data: None,
                }));
                context.frame(&mut surface, &mut app);
                context.input.keys.push(Key::Down);
                context.frame(&mut surface, &mut app);
                assert_eq!(app.polling, CHECK_INTERVAL_MAX_MS - 250);
                context.input.keys.push(Key::Up);
                context.frame(&mut surface, &mut app);
                assert_eq!(app.polling, CHECK_INTERVAL_MAX_MS);
            }
        }

        for locale in [Locale::en(), Locale::zh_tw()] {
            context.set_locale(locale);
            for (label, expected) in [
                (locale.decrease, CHECK_INTERVAL_MAX_MS - 250),
                (locale.increase, CHECK_INTERVAL_MAX_MS),
            ] {
                surface.invalidate();
                context.frame(&mut surface, &mut app);
                let (id, _) = context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
                    .expect("localized step button");
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: id,
                    data: None,
                }));
                context.frame(&mut surface, &mut app);
                assert_eq!(app.polling, expected);
            }
        }
    }
}
