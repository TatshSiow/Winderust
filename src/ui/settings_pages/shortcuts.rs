use cpui::{accesskit::Role, Key, KeyCode, Shortcut, Ui};
use rust_i18n::t;

use super::{
    dialog_footer, notifications, setting_row, settings_card, settings_heading, stateful_dialog,
    Editor, GeneralSettings, Page, SettingsEditor,
};
use crate::config::{KeyboardShortcut, ShortcutAction, ShortcutAssignmentError};
use crate::ui::widgets::editor_tabs;

pub(super) const ASSIGN_SHORTCUT_DIALOG: &str = "assign_shortcut";

#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
pub(in crate::ui) enum ShortcutScope {
    #[default]
    Focused,
    SystemWide,
}

pub(super) struct ShortcutDraft {
    action: ShortcutAction,
    captured: Option<Shortcut>,
}

impl Editor {
    pub(in crate::ui) fn shortcut_scope(&self) -> ShortcutScope {
        self.shortcut_scope
    }

    pub(in crate::ui) fn shortcut_tabs(&mut self, ui: &mut Ui<'_>, compact: bool) {
        editor_tabs(
            ui,
            &mut self.shortcut_scope,
            &[
                (
                    ShortcutScope::Focused,
                    t!("settings.shortcuts_in_winderust"),
                ),
                (
                    ShortcutScope::SystemWide,
                    t!("settings.shortcuts_system_wide"),
                ),
            ],
            compact,
        );
    }

    pub(super) fn keyboard_shortcuts(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let general = &settings.global().general;
        let restore_defaults = dialog_footer(ui, |ui| {
            ui.button(t!("settings.reset_shortcuts"))
                .outline()
                .clicked()
        });
        settings_card(ui).children(|ui| match self.shortcut_scope {
            ShortcutScope::SystemWide => {
                self.shortcut_row(ui, general, ShortcutAction::ShowWinderust);
            }
            ShortcutScope::Focused => {
                self.shortcut_row(ui, general, ShortcutAction::Search);
                ui.separator();
                self.shortcut_row(ui, general, ShortcutAction::MasterAutomation);
                for section in Page::sections() {
                    if section.landing_page == Page::AdvancedControls
                        && !settings.global().advanced.show_advanced_controls
                    {
                        continue;
                    }
                    let mut actions = ShortcutAction::FEATURES.iter().copied().filter(|action| {
                        action
                            .page()
                            .is_some_and(|page| page.section_landing_page() == section.landing_page)
                    });
                    if let Some(first) = actions.next() {
                        ui.separator();
                        settings_heading(ui, &section.landing_page.label());
                        self.shortcut_row(ui, general, first);
                        for action in actions {
                            ui.separator();
                            self.shortcut_row(ui, general, action);
                        }
                    }
                }
            }
        });
        if restore_defaults {
            let mut defaults = general.clone();
            defaults.restore_shortcut_defaults();
            if defaults != *general {
                settings.edit_global(|draft| draft.general = defaults);
            }
        }
        self.shortcut_dialog(ui, settings);
    }

    fn shortcut_row(&mut self, ui: &mut Ui<'_>, general: &GeneralSettings, action: ShortcutAction) {
        let label = action.label();
        let chord = general.shortcut(action).map_or_else(
            || t!("common.none").into_owned(),
            |binding| binding.to_string(),
        );
        let accessible_label = t!(
            "settings.shortcut_binding",
            action = label,
            shortcut = chord
        );
        setting_row(ui, &label, None, |ui| {
            if ui
                .button(&chord)
                .aria_label(accessible_label)
                .outline()
                .clicked()
            {
                self.shortcut_capture = Some(ShortcutDraft {
                    action,
                    captured: None,
                });
                ui.open_dialog(ASSIGN_SHORTCUT_DIALOG);
            }
        });
    }

    fn shortcut_dialog(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let Some(draft) = &mut self.shortcut_capture else {
            return;
        };
        let general = &settings.global().general;
        let action = draft.action;
        let current = general.shortcut(action);
        let (assignment, finished) = stateful_dialog(
            ui,
            ASSIGN_SHORTCUT_DIALOG,
            t!("settings.assign_shortcut"),
            |ui, open| {
                let incoming = ui.input().shortcuts.iter().rev().copied().find(|chord| {
                    !matches!(
                        chord.key,
                        KeyCode::Named(Key::Escape | Key::Tab | Key::Enter | Key::Space)
                    )
                });
                if open && incoming.is_some() {
                    draft.captured = incoming;
                }
                let chord = draft.captured.map(|chord| -> Result<_, String> {
                    let binding = shortcut_binding(chord)
                        .ok_or_else(|| t!("settings.shortcut_unsupported_key").into_owned())?;
                    general.check_shortcut(action, &binding).map_err(|error| {
                        if action == ShortcutAction::ShowWinderust
                            && error == ShortcutAssignmentError::Invalid
                        {
                            t!("settings.show_winderust_shortcut_invalid").into_owned()
                        } else {
                            error.localized()
                        }
                    })?;
                    Ok(binding)
                });
                let display = draft
                    .captured
                    .map(|chord| chord.to_string())
                    .or_else(|| current.as_ref().map(ToString::to_string))
                    .unwrap_or_else(|| t!("common.none").into_owned());
                ui.text(action.label()).w_fill().font_medium();
                ui.text(t!("settings.shortcut_record_prompt"))
                    .w_fill()
                    .muted();
                ui.text(&display).w_fill().font_semibold();
                if let Some(Err(error)) = &chord {
                    let color = ui.theme().danger;
                    ui.text(error)
                        .w_fill()
                        .text_sm()
                        .text_color(color)
                        .aria_role(Role::Alert)
                        .aria_value(error);
                }
                let binding = chord
                    .and_then(Result::ok)
                    .filter(|binding| Some(binding) != current.as_ref());
                dialog_footer(ui, |ui| {
                    let clear = ui
                        .button(t!("settings.clear_shortcut"))
                        .outline()
                        .disabled(current.is_none())
                        .clicked();
                    let cancel = ui.button(t!("common.cancel")).outline().clicked();
                    let assign = ui
                        .button(t!("settings.assign_shortcut_action"))
                        .primary()
                        .disabled(binding.is_none())
                        .clicked();
                    if open && (clear || cancel || assign) {
                        ui.close_dialog(ASSIGN_SHORTCUT_DIALOG);
                    }
                    if !open || cancel {
                        None
                    } else if clear {
                        Some(None)
                    } else {
                        binding.filter(|_| assign).map(Some)
                    }
                })
            },
        );
        if let Some(binding) = assignment.flatten() {
            let mut updated = general.clone();
            match updated.set_shortcut(action, binding) {
                Ok(()) => settings.edit_global(|draft| draft.general = updated),
                Err(error) => notifications::error(ui, error.localized()),
            }
        }
        if finished {
            self.cancel_shortcut_capture();
        }
    }
}

fn shortcut_binding(shortcut: Shortcut) -> Option<KeyboardShortcut> {
    if shortcut.mods.cmd {
        return None;
    }
    let key = match shortcut.key {
        KeyCode::Char(key) if !key.is_whitespace() => key.to_ascii_lowercase().to_string(),
        KeyCode::Named(key) => {
            let label = format!("{key:?}").to_ascii_lowercase();
            label.strip_prefix('f')?.parse::<u8>().ok()?;
            label
        }
        _ => return None,
    };
    Some(KeyboardShortcut {
        key,
        enabled: true,
        ctrl: shortcut.mods.ctrl,
        alt: shortcut.mods.alt,
        shift: shortcut.mods.shift,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::accesskit::{Action, ActionRequest, Node, NodeId, TreeId};
    use cpui::{App, Context, Offscreen, Theme};

    struct Fixture(Editor, SettingsEditor);

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.keyboard_shortcuts(ui, &mut self.1);
        }
    }

    fn control(context: &Context, role: Role, name: &str) -> (NodeId, Node) {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| {
                node.role() == role && (node.label() == Some(name) || node.value() == Some(name))
            })
            .unwrap_or_else(|| panic!("missing {role:?} {name}"))
    }

    fn activate(context: &mut Context, surface: &mut Offscreen, fixture: &mut Fixture, name: &str) {
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: control(context, Role::Button, name).0,
            data: None,
        }));
        context.frame(surface, fixture);
    }

    #[test]
    fn assignment_previews_clashes_and_stages_changes_only_after_confirmation() {
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut fixture = Fixture(
            Editor::default(),
            SettingsEditor::with_settings(crate::config::Settings::default()),
        );
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("shortcut surface");
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        let action = ShortcutAction::MasterAutomation;
        let row = t!(
            "settings.shortcut_binding",
            action = t!(
                "settings.toggle_feature_shortcut",
                feature = t!("settings.master_switch")
            ),
            shortcut = t!("common.none")
        );
        let assign = t!("settings.assign_shortcut_action");
        activate(&mut context, &mut surface, &mut fixture, &row);
        control(&context, Role::Dialog, &t!("settings.assign_shortcut"));

        context.input.shortcuts.push(Shortcut::new('k').ctrl());
        context.frame(&mut surface, &mut fixture);
        control(&context, Role::Label, "Ctrl+K");
        assert!(control(&context, Role::Button, &assign).1.is_disabled());
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Alert));
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut fixture);
        assert!(!fixture.0.recording_shortcut());
        assert!(!fixture.1.has_unsaved_changes());

        activate(&mut context, &mut surface, &mut fixture, &row);
        context
            .input
            .shortcuts
            .push(Shortcut::new('m').ctrl().shift());
        context.frame(&mut surface, &mut fixture);
        control(&context, Role::Label, "Ctrl+Shift+M");
        assert!(fixture.1.global().general.shortcut(action).is_none());
        activate(&mut context, &mut surface, &mut fixture, &assign);
        assert!(fixture.1.has_unsaved_changes());
        assert_eq!(
            fixture
                .1
                .global()
                .general
                .shortcut(action)
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("Ctrl+Shift+M")
        );
        assert!(fixture.1.persisted().general.shortcut(action).is_none());

        context.frame(&mut surface, &mut fixture);
        activate(
            &mut context,
            &mut surface,
            &mut fixture,
            &t!("settings.reset_shortcuts"),
        );
        assert!(fixture.1.global().general.shortcut(action).is_none());
    }
}
