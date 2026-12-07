use super::design;
use super::feature_tabs::{self, FeatureTab};
use super::widgets::{self, checkbox, pick_list};
#[cfg(test)]
use crate::application::SettingsEditor;
use crate::config::*;
use crate::ui::process_rules::{exact_path_input, picked_path_input};
use iced::widget::{column, Column};
use iced::{Element, Fill};
use rust_i18n::t;
use std::rc::Rc;

pub(super) use crate::application::priority_control::*;

impl Tier {
    pub(super) fn setting_row<'a, M: 'a>(
        self,
        setting_key: &str,
        action: impl Into<Element<'a, M>>,
    ) -> iced::widget::Row<'a, M> {
        let context = match self {
            Self::Background => "priority_control.background_process_setting",
            Self::Focus => "priority_control.focused_process_setting",
            Self::VisibleWindow => "priority_control.visible_window_process_setting",
        };
        let label = t!(context, setting = t!(setting_key)).into_owned();
        let title = widgets::heading(label, design::typography::BODY)
            .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
            .width(Fill);
        widgets::setting_row_with_title(column![title].width(Fill), action)
    }
}

impl ChildProtection {
    pub(super) fn row<'a, M: Clone + 'a>(
        self,
        settings: PriorityChildProtectionSettings,
        on_toggle: impl Fn(bool) -> M + 'a,
    ) -> iced::widget::Row<'a, M> {
        super::widgets::setting_row(
            "priority_control.protect_child_processes",
            super::widgets::switch(self.enabled(settings), Some(on_toggle)),
        )
    }
}

impl Value {
    pub(super) fn color(&self, theme: &iced::Theme) -> Option<iced::Color> {
        match self {
            Self::Process(ProcessPrioritySetting::High)
            | Self::Io(ProcessIoPrioritySetting::High)
            | Self::Gpu(ProcessGpuPrioritySetting::High) => Some(theme.palette().warning),
            Self::Process(ProcessPrioritySetting::Realtime)
            | Self::Thread(ProcessThreadPrioritySetting::TimeCritical)
            | Self::Io(ProcessIoPrioritySetting::Critical)
            | Self::Gpu(ProcessGpuPrioritySetting::Realtime) => Some(theme.palette().danger),
            _ => None,
        }
    }
}

impl Editor {
    pub(super) fn view<'a>(
        &'a self,
        settings: &'a Settings,
        kind: Kind,
        candidates: &'a [super::app_picker::Candidate],
        tab: FeatureTab,
        scroll_clearance: f32,
    ) -> Element<'a, Message> {
        let choices: Rc<[_]> = kind
            .choices(settings.advanced.expose_all_priority_values)
            .into();
        let body = if tab == FeatureTab::CustomRules {
            self.rules_view(settings, kind, candidates, choices)
        } else {
            Self::setup(settings, kind, choices)
        };
        feature_tabs::scroll_content(body, scroll_clearance)
    }

    fn setup(settings: &Settings, kind: Kind, choices: Rc<[Value]>) -> Column<'_, Message> {
        let enable_key = format!("{}.enable", kind.key());
        let setting_key = format!("{}.tier_setting", kind.key());
        let mut body = column![widgets::toggle_card(
            &enable_key,
            kind.enabled(settings),
            Some(Message::Enabled),
        )]
        .spacing(widgets::CARD_GAP);
        for tier in [Tier::Background, Tier::Focus, Tier::VisibleWindow] {
            let detection = tier.detection_key().map(|label| {
                widgets::setting_row(
                    label,
                    widgets::switch(
                        kind.detection(settings, tier),
                        Some(move |value| Message::Detection(tier, value)),
                    ),
                )
                .into()
            });
            let control: Element<'_, Message> = {
                pick_list(
                    Rc::clone(&choices),
                    Some(kind.value(settings, tier)),
                    move |value| Message::Default(tier, value),
                )
                .option_color(Value::color)
                .width(design::SELECT_WIDTH)
                .into()
            };
            let setting = tier.setting_row(&setting_key, control);
            let preserve = kind.preserve(settings, tier).map(|preserve| {
                let label = match tier {
                    Tier::Focus => "common.preserve_foreground_priority",
                    Tier::VisibleWindow => "common.preserve_visible_window_priority",
                    Tier::Background => "common.preserve_background_priority",
                };
                widgets::setting_row(
                    label,
                    widgets::switch(preserve, Some(move |value| Message::Preserve(tier, value))),
                )
                .into()
            });
            let children = tier.child_protection().map(|protection| {
                protection
                    .row(kind.child_protection(settings), move |value| {
                        Message::ProtectChildren(protection, value)
                    })
                    .into()
            });
            let rows = detection
                .into_iter()
                .chain([setting.into()])
                .chain(preserve)
                .chain(children);
            body = body.push(widgets::settings_section(
                tier.label_key(),
                widgets::settings_card(widgets::settings_rows(rows)),
            ));
        }
        body
    }

    fn rules_view<'a>(
        &'a self,
        settings: &'a Settings,
        kind: Kind,
        candidates: &'a [super::app_picker::Candidate],
        choices: Rc<[Value]>,
    ) -> Column<'a, Message> {
        let picker = column![
            widgets::help_text("priority_control.custom_rules_help"),
            super::app_picker::view_with_guard_path_selection(
                &self.path,
                candidates,
                true,
                (Message::Path, |path| Message::Path(picked_path_input(path))),
                Message::Browse,
                (kind.can_add(settings, exact_path_input(&self.path))).then_some(Message::Add),
                |path| kind.can_add(settings, path).then_some(true),
            ),
        ]
        .spacing(design::space::SMALL);
        let mut rule_cards = Vec::new();
        for (index, rule) in kind.rules(settings).iter().enumerate() {
            let mut controls = Vec::new();
            for tier in Tier::ALL {
                let control: Element<'_, Message> = {
                    pick_list(
                        Rc::clone(&choices),
                        Some(kind.rule_value(rule, tier)),
                        move |value| Message::RuleValue(index, tier, value),
                    )
                    .option_color(Value::color)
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
        column![
            super::widgets::settings_card(picker),
            super::widgets::process_rules_table(
                Tier::ALL.map(|tier| tier.label()),
                rule_cards,
                false,
            ),
        ]
        .spacing(super::widgets::CARD_GAP)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn priority_warning_colors_match_the_original_risk_mapping() {
        for theme in [iced::Theme::Dark, iced::Theme::Light] {
            let caution = [
                Value::Process(ProcessPrioritySetting::High),
                Value::Io(ProcessIoPrioritySetting::High),
                Value::Gpu(ProcessGpuPrioritySetting::High),
            ];
            let danger = [
                Value::Process(ProcessPrioritySetting::Realtime),
                Value::Thread(ProcessThreadPrioritySetting::TimeCritical),
                Value::Io(ProcessIoPrioritySetting::Critical),
                Value::Gpu(ProcessGpuPrioritySetting::Realtime),
            ];
            for kind in [
                Kind::Process,
                Kind::Thread,
                Kind::Io,
                Kind::Gpu,
                Kind::Memory,
                Kind::DynamicBoost,
            ] {
                for value in kind.choices(true) {
                    let expected = if caution.contains(&value) {
                        Some(theme.palette().warning)
                    } else if danger.contains(&value) {
                        Some(theme.palette().danger)
                    } else {
                        None
                    };
                    assert_eq!(value.color(&theme), expected, "{value:?}");
                }
            }
        }
    }

    #[test]
    fn priority_edits_preserve_tiers_and_enforce_advanced_values() {
        let mut settings = SettingsEditor::with_settings(Settings::default());
        let mut editor = Editor::default();
        editor.update(&mut settings, Kind::Process, Message::Enabled(true));
        editor.update(
            &mut settings,
            Kind::Process,
            Message::Path(r"C:\Apps\editor.exe".into()),
        );
        editor.update(&mut settings, Kind::Process, Message::Add);
        assert_eq!(settings.process_priority.exclusions.len(), 1);
        editor.update(
            &mut settings,
            Kind::Process,
            Message::RuleValue(
                0,
                Tier::VisibleWindow,
                Value::Process(ProcessPrioritySetting::BelowNormal),
            ),
        );
        assert_eq!(
            settings.process_priority.exclusions[0].process_visible_window_priority,
            Some(ProcessPrioritySetting::BelowNormal)
        );
        assert_eq!(
            settings.process_priority.exclusions[0].process_foreground_priority,
            None
        );
        let previous = settings.process_priority.foreground_priority;
        editor.update(
            &mut settings,
            Kind::Process,
            Message::Default(
                Tier::Focus,
                Value::Process(ProcessPrioritySetting::Realtime),
            ),
        );
        assert_eq!(settings.process_priority.foreground_priority, previous);
        settings.advanced.expose_all_priority_values = true;
        editor.update(
            &mut settings,
            Kind::Process,
            Message::Default(
                Tier::Focus,
                Value::Process(ProcessPrioritySetting::Realtime),
            ),
        );
        assert_eq!(
            settings.process_priority.foreground_priority,
            ProcessPrioritySetting::Realtime
        );
        editor.update(
            &mut settings,
            Kind::Process,
            Message::Remove(settings_path()),
        );
        assert!(settings.process_priority.exclusions.is_empty());
    }
    #[test]
    fn every_priority_page_updates_only_its_own_defaults_and_rule_tier() {
        for kind in [
            Kind::Process,
            Kind::Thread,
            Kind::Io,
            Kind::Gpu,
            Kind::Memory,
            Kind::DynamicBoost,
        ] {
            let mut settings = SettingsEditor::with_settings(Settings::default());
            let mut editor = Editor::default();
            editor.update(&mut settings, kind, Message::Enabled(true));
            editor.update(&mut settings, kind, Message::Path(settings_path()));
            editor.update(&mut settings, kind, Message::Add);
            let literal = format!("{}\u{3000}", settings_path());
            editor.update(
                &mut settings,
                kind,
                Message::Path(picked_path_input(literal.clone())),
            );
            editor.update(&mut settings, kind, Message::Add);
            assert_eq!(kind.rules(&settings)[0].executable_path, settings_path());
            assert_eq!(kind.rules(&settings)[1].executable_path, literal);
            assert!(!kind.can_add(&settings, &literal));
            assert!(!kind.can_add(&settings, r"C:\Apps\csrss.exe"));
            assert!(!kind.can_add(&settings, r"C:\Apps\SystemSettings.EXE"));
            settings
                .advanced
                .process_guard
                .set_enabled("systemsettings.exe", false);
            assert!(kind.can_add(&settings, r"C:\Apps\SystemSettings.EXE"));
            let selected = kind.choices(false)[1];
            let background = kind.value(&settings, Tier::Background);
            editor.update(
                &mut settings,
                kind,
                Message::Default(Tier::VisibleWindow, selected),
            );
            assert_eq!(kind.value(&settings, Tier::VisibleWindow), selected);
            assert_eq!(kind.value(&settings, Tier::Background), background);
            editor.update(
                &mut settings,
                kind,
                Message::RuleValue(0, Tier::Focus, selected),
            );
            assert_eq!(
                kind.rule_value(&kind.rules(&settings)[0], Tier::Focus),
                selected
            );
            assert_eq!(
                kind.rule_value(&kind.rules(&settings)[0], Tier::VisibleWindow),
                kind.choices(false)[0]
            );
            for (tier, other_tier) in [
                (Tier::Focus, Tier::VisibleWindow),
                (Tier::VisibleWindow, Tier::Focus),
            ] {
                let other_detection = kind.detection(&settings, other_tier);
                for value in [false, true] {
                    editor.update(&mut settings, kind, Message::Detection(tier, value));
                    assert_eq!(kind.detection(&settings, tier), value);
                    assert_eq!(kind.detection(&settings, other_tier), other_detection);
                }
            }
            let before_background_detection = settings.global().clone();
            editor.update(
                &mut settings,
                kind,
                Message::Detection(Tier::Background, false),
            );
            assert!(kind.detection(&settings, Tier::Background));
            assert_eq!(settings.global(), &before_background_detection);
            if kind != Kind::DynamicBoost {
                editor.update(
                    &mut settings,
                    kind,
                    Message::Preserve(Tier::VisibleWindow, false),
                );
                assert_eq!(kind.preserve(&settings, Tier::VisibleWindow), Some(false));
                assert_eq!(kind.preserve(&settings, Tier::Background), Some(true));
            }
        }
    }
    #[test]
    fn confirmed_removal_changes_settings_without_waiting_for_a_visible_widget() {
        let mut settings = SettingsEditor::with_settings(Settings::default());
        let mut editor = Editor::default();
        settings
            .process_priority
            .exclusions
            .push(ProcessExclusionRule {
                executable_path: settings_path(),
                ..Default::default()
            });
        editor.update(
            &mut settings,
            Kind::Process,
            Message::Remove(settings_path()),
        );
        assert!(settings.process_priority.exclusions.is_empty());
    }

    #[test]
    fn editing_rule_path_preserves_battery_inheritance_until_add() {
        let mut settings = SettingsEditor::with_settings(Settings::default());
        settings.select_power_source(PowerSourceProfile::OnBattery);
        let mut editor = Editor::default();
        let kind = Kind::Process;
        editor.update(&mut settings, kind, Message::Path(settings_path()));
        assert!(settings.global().on_battery.is_none());

        editor.update(&mut settings, kind, Message::Add);
        assert_eq!(kind.rules(&settings).len(), 1);
        assert!(settings.global().process_priority.exclusions.is_empty());
    }

    fn settings_path() -> String {
        r"C:\Apps\editor.exe".into()
    }
}
