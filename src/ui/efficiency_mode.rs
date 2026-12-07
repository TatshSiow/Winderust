use super::design;
use super::feature_tabs::{FeatureTab, CONTENT_ID};
use super::priority_control::Tier;
use super::widgets::{self, checkbox, pick_list};
#[cfg(test)]
use crate::application::SettingsEditor;
use crate::config::{ProcessRuleMode, Settings};
use crate::ui::process_rules::{exact_path_input, picked_path_input};
use crate::ui::scrolling::scrollable;
use iced::widget::column;
use iced::{Element, Fill};
use rust_i18n::t;

pub(super) use crate::application::efficiency_mode::*;

impl Editor {
    pub(super) fn view<'a>(
        &'a self,
        settings: &'a Settings,
        candidates: &'a [super::app_picker::Candidate],
        tab: FeatureTab,
    ) -> Element<'a, Message> {
        if tab == FeatureTab::CustomRules {
            return self.rules_view(settings, candidates);
        }
        let settings = &settings.efficiency_mode;
        let mut body = column![widgets::toggle_card(
            "efficiency_mode.enable",
            settings.enabled,
            Some(Message::Enabled),
        )]
        .spacing(widgets::CARD_GAP);
        for (tier, detection, value) in [
            (Tier::Background, true, settings.background_efficiency_mode),
            (
                Tier::Focus,
                settings.foreground_detection_enabled,
                settings.foreground_efficiency_mode,
            ),
            (
                Tier::VisibleWindow,
                settings.visible_window_detection_enabled,
                settings.visible_window_efficiency_mode,
            ),
        ] {
            let detection_row = tier.detection_key().map(|label| {
                widgets::setting_row(
                    label,
                    widgets::switch(
                        detection,
                        Some(move |value| Message::Detection(tier, value)),
                    ),
                )
                .into()
            });
            let choices = [
                widgets::Choice(false, t!("common.disabled").to_string()),
                widgets::Choice(true, t!("common.enabled").to_string()),
            ];
            let selected = choices[usize::from(value)].clone();
            let setting = tier.setting_row(
                "efficiency_mode.tier_setting",
                pick_list(choices, Some(selected), move |v| {
                    Message::Default(tier, v.0)
                })
                .width(design::SELECT_WIDTH),
            );
            let protection = tier.child_protection().map(|protection| {
                protection
                    .row(settings.child_protection, move |value| {
                        Message::ProtectChildren(protection, value)
                    })
                    .into()
            });
            let rows = detection_row
                .into_iter()
                .chain([setting.into()])
                .chain(protection);
            body = body.push(widgets::settings_section(
                tier.label_key(),
                widgets::settings_card(widgets::settings_rows(rows)),
            ));
        }
        scrollable(body).id(CONTENT_ID).height(Fill).into()
    }

    fn rules_view<'a>(
        &'a self,
        settings: &'a Settings,
        candidates: &'a [super::app_picker::Candidate],
    ) -> Element<'a, Message> {
        let picker = column![
            widgets::help_text("efficiency_mode.custom_rules_help"),
            super::app_picker::view_with_guard_path_selection(
                &self.path,
                candidates,
                true,
                (Message::Path, |path| Message::Path(picked_path_input(path))),
                Message::Browse,
                (can_add(settings, exact_path_input(&self.path))).then_some(Message::Add),
                |path| can_add(settings, path).then_some(true),
            ),
        ]
        .spacing(design::space::SMALL);
        let mut rule_cards = Vec::new();
        for (index, rule) in settings.efficiency_mode.custom_rules.iter().enumerate() {
            let mut controls = Vec::new();
            for tier in Tier::ALL {
                let control: Element<'_, Message> = {
                    pick_list(
                        ProcessRuleMode::ALL.map(Mode),
                        Some(Mode(rule_mode(rule, tier))),
                        move |mode| Message::RuleMode(index, tier, mode.0),
                    )
                    .width(Fill)
                    .into()
                };
                controls.push(control);
            }
            rule_cards.push((
                super::widgets::stable_key(&rule.executable_path),
                super::widgets::process_rule_row(
                    &rule.executable_path,
                    candidates,
                    checkbox(rule.enabled)
                        .on_toggle_maybe(Some(move |v| Message::RuleEnabled(index, v)))
                        .into(),
                    controls,
                    Some(Message::Remove(rule.executable_path.clone())),
                ),
            ));
        }
        scrollable(
            column![
                super::widgets::settings_card(picker),
                super::widgets::process_rules_table(
                    Tier::ALL.map(|tier| tier.label()),
                    rule_cards,
                    false,
                ),
            ]
            .spacing(super::widgets::CARD_GAP),
        )
        .id(CONTENT_ID)
        .height(Fill)
        .into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_feature_rules_remain_editable_and_validate_candidates() {
        let mut settings = SettingsEditor::with_settings(Settings::default());
        settings.select_power_source(crate::config::PowerSourceProfile::OnBattery);
        let mut editor = Editor::default();
        editor.update(&mut settings, Message::Enabled(false));
        editor.update(&mut settings, Message::Path(r"C:\Apps\editor.exe".into()));
        assert!(settings.global().on_battery.is_none());
        editor.update(&mut settings, Message::Add);
        assert_eq!(settings.efficiency_mode.custom_rules.len(), 1);
        assert!(settings.global().efficiency_mode.custom_rules.is_empty());
        assert_eq!(
            settings.efficiency_mode.custom_rules[0].background_efficiency_mode,
            ProcessRuleMode::Default
        );
        editor.update(
            &mut settings,
            Message::RuleMode(0, Tier::VisibleWindow, ProcessRuleMode::Disabled),
        );
        assert_eq!(
            settings.efficiency_mode.custom_rules[0].focus_efficiency_mode,
            ProcessRuleMode::Default
        );
        assert_eq!(
            settings.efficiency_mode.custom_rules[0].visible_window_efficiency_mode,
            ProcessRuleMode::Disabled
        );
        editor.update(&mut settings, Message::Path(r"C:\Apps\EDITOR.exe".into()));
        editor.update(&mut settings, Message::Add);
        assert_eq!(settings.efficiency_mode.custom_rules.len(), 1);
        editor.update(&mut settings, Message::Path("relative.exe".into()));
        editor.update(&mut settings, Message::Add);
        assert_eq!(settings.efficiency_mode.custom_rules.len(), 1);
        assert!(!settings.efficiency_mode.enabled);
    }
}
