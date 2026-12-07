use super::priority_control::{ChildProtection, Tier};
use crate::application::process_rules::{can_add_exact_process_candidate, exact_path_input};
use crate::application::SettingsEditor;
use crate::config::{EfficiencyModeRule, ProcessRuleMode, Settings};
use crate::foreground::process_list::normalize_path_slashes;
#[cfg(feature = "iced-ui")]
use rust_i18n::t;

#[derive(Default)]
pub(crate) struct Editor {
    pub(crate) path: String,
}
#[derive(Debug, Clone)]
pub(crate) enum Message {
    Enabled(bool),
    Detection(Tier, bool),
    ProtectChildren(ChildProtection, bool),
    Default(Tier, bool),
    #[cfg(feature = "iced-ui")]
    Path(String),
    #[cfg(feature = "iced-ui")]
    Browse,
    Add,
    RuleEnabled(usize, bool),
    RuleMode(usize, Tier, ProcessRuleMode),
    Remove(String),
}
impl Editor {
    pub(crate) fn update(&mut self, settings: &mut SettingsEditor, message: Message) {
        let current = &settings.efficiency_mode;
        match message {
            Message::Enabled(value) if current.enabled != value => {
                settings.efficiency_mode.enabled = value;
            }
            Message::Detection(Tier::Focus, value)
                if current.foreground_detection_enabled != value =>
            {
                settings.efficiency_mode.foreground_detection_enabled = value;
            }
            Message::Detection(Tier::VisibleWindow, value)
                if current.visible_window_detection_enabled != value =>
            {
                settings.efficiency_mode.visible_window_detection_enabled = value;
            }
            Message::ProtectChildren(protection, value) => {
                if protection.enabled(current.child_protection) != value {
                    protection.set(&mut settings.efficiency_mode.child_protection, value);
                }
            }
            Message::Default(Tier::Focus, value) if current.foreground_efficiency_mode != value => {
                settings.efficiency_mode.foreground_efficiency_mode = value;
            }
            Message::Default(Tier::VisibleWindow, value)
                if current.visible_window_efficiency_mode != value =>
            {
                settings.efficiency_mode.visible_window_efficiency_mode = value;
            }
            Message::Default(Tier::Background, value)
                if current.background_efficiency_mode != value =>
            {
                settings.efficiency_mode.background_efficiency_mode = value;
            }
            #[cfg(feature = "iced-ui")]
            Message::Path(value) => self.path = value,
            #[cfg(feature = "iced-ui")]
            Message::Browse => {} // The application owns the native executable picker.
            Message::Add => {
                let path = exact_path_input(&self.path);
                if can_add(settings, path) {
                    settings
                        .efficiency_mode
                        .custom_rules
                        .push(EfficiencyModeRule {
                            enabled: true,
                            executable_path: normalize_path_slashes(path).into_owned(),
                            focus_efficiency_mode: ProcessRuleMode::Default,
                            visible_window_efficiency_mode: ProcessRuleMode::Default,
                            background_efficiency_mode: ProcessRuleMode::Default,
                        });
                    self.path.clear();
                }
            }
            Message::RuleEnabled(index, value) => {
                if current
                    .custom_rules
                    .get(index)
                    .is_some_and(|rule| rule.enabled != value)
                {
                    settings.efficiency_mode.custom_rules[index].enabled = value;
                }
            }
            Message::RuleMode(index, tier, mode) => {
                if current
                    .custom_rules
                    .get(index)
                    .is_some_and(|rule| rule_mode(rule, tier) != mode)
                {
                    let rule = &mut settings.efficiency_mode.custom_rules[index];
                    *match tier {
                        Tier::Focus => &mut rule.focus_efficiency_mode,
                        Tier::VisibleWindow => &mut rule.visible_window_efficiency_mode,
                        Tier::Background => &mut rule.background_efficiency_mode,
                    } = mode;
                }
            }
            Message::Remove(path) => {
                if current
                    .custom_rules
                    .iter()
                    .any(|rule| rule.executable_path == path)
                {
                    settings
                        .efficiency_mode
                        .custom_rules
                        .retain(|rule| rule.executable_path != path);
                }
            }
            Message::Enabled(_) | Message::Detection(..) | Message::Default(..) => {}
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
pub(crate) fn can_add(settings: &Settings, path: &str) -> bool {
    can_add_exact_process_candidate(
        path,
        |path| settings.efficiency_mode.contains_custom_rule(path),
        |name| settings.advanced.process_guard.excludes(name),
    )
}
#[cfg(feature = "iced-ui")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mode(pub(crate) ProcessRuleMode);
#[cfg(feature = "iced-ui")]
impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&match self.0 {
            ProcessRuleMode::Default => t!("common.default"),
            ProcessRuleMode::Enabled => t!("common.enabled"),
            ProcessRuleMode::Disabled => t!("common.disabled"),
        })
    }
}
