use super::priority_control::Tier;
use crate::application::process_rules::can_add_process_target;
use crate::application::SettingsEditor;
use crate::config::{EfficiencyModeRule, ExecutableSelector, ProcessRuleMode, Settings};

pub(crate) fn add_rule(settings: &mut SettingsEditor, selector: ExecutableSelector) {
    if can_add(settings, &selector) {
        settings
            .efficiency_mode
            .custom_rules
            .push(EfficiencyModeRule {
                enabled: true,
                selector,
                focus_efficiency_mode: ProcessRuleMode::Default,
                visible_window_efficiency_mode: ProcessRuleMode::Default,
                background_efficiency_mode: ProcessRuleMode::Default,
            });
    }
}

pub(crate) fn set_rule_mode(
    settings: &mut SettingsEditor,
    index: usize,
    tier: Tier,
    mode: ProcessRuleMode,
) {
    if settings
        .efficiency_mode
        .custom_rules
        .get(index)
        .is_some_and(|rule| rule_mode(rule, tier) != mode)
    {
        let rule = &mut settings.efficiency_mode.custom_rules[index];
        match tier {
            Tier::Focus => rule.focus_efficiency_mode = mode,
            Tier::VisibleWindow => rule.visible_window_efficiency_mode = mode,
            Tier::Background => rule.background_efficiency_mode = mode,
        }
    }
}

pub(crate) fn rule_mode(rule: &EfficiencyModeRule, tier: Tier) -> ProcessRuleMode {
    match tier {
        Tier::Focus => rule.focus_efficiency_mode,
        Tier::VisibleWindow => rule.visible_window_efficiency_mode,
        Tier::Background => rule.background_efficiency_mode,
    }
}

pub(crate) fn can_add(settings: &Settings, target: &ExecutableSelector) -> bool {
    can_add_process_target(
        target,
        settings
            .efficiency_mode
            .custom_rules
            .iter()
            .map(|rule| &rule.selector),
        |name| settings.advanced.process_guard.excludes(name),
    )
}
