use cpui::{accesskit::Role, Key, KeyCode, Shortcut, Ui};
use rust_i18n::t;

use super::{
    notifications, setting_row, settings_card, settings_section, stateful_dialog, Editor,
    GeneralSettings, SettingsEditor,
};
use crate::application::navigation::{workspace_sections, workspace_shortcut_defaults};
use crate::config::{
    KeyboardShortcut, ShortcutAction, ShortcutAssignmentError, SystemWideShortcut,
    WorkspaceShortcut,
};
use crate::ui::widgets::{dialog_footer, editor_tabs, TabLayout};

pub(super) const ASSIGN_SHORTCUT_DIALOG: &str = "assign_shortcut";

#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
pub(in crate::ui) enum ShortcutScope {
    #[default]
    InApp,
    SystemWide,
}

pub(super) struct ShortcutDraft {
    action: ShortcutAction,
    captured: Option<RecordedShortcut>,
}

struct RecordedShortcut {
    display: String,
    binding: Option<KeyboardShortcut>,
}

impl Editor {
    pub(in crate::ui) fn shortcut_scope(&self) -> ShortcutScope {
        self.shortcut_scope
    }

    pub(in crate::ui) fn shortcut_tabs(&mut self, ui: &mut Ui<'_>, layout: TabLayout) {
        editor_tabs(
            ui,
            &mut self.shortcut_scope,
            &[
                (ShortcutScope::InApp, t!("settings.shortcuts_in_winderust")),
                (
                    ShortcutScope::SystemWide,
                    t!("settings.shortcuts_system_wide"),
                ),
            ],
            layout,
        );
    }

    pub(super) fn keyboard_shortcuts(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let general = &settings.global().general;
        let show_advanced = settings.global().advanced.show_advanced_controls;
        let workspace_defaults = workspace_shortcut_defaults(show_advanced);
        let restore_defaults = dialog_footer(ui, |ui| {
            ui.button(t!("settings.reset_shortcuts"))
                .outline()
                .clicked()
        });
        match self.shortcut_scope {
            ShortcutScope::SystemWide => {
                self.shortcut_group(
                    ui,
                    general,
                    &workspace_defaults,
                    &t!("app.name"),
                    [
                        ShortcutAction::ShowWinderust,
                        ShortcutAction::MasterAutomation,
                    ],
                );
                for section in workspace_sections(show_advanced) {
                    let actions = ShortcutAction::FEATURES.into_iter().filter(|action| {
                        action
                            .page()
                            .is_some_and(|page| page.section_landing_page() == section.landing_page)
                    });
                    self.shortcut_group(
                        ui,
                        general,
                        &workspace_defaults,
                        &section.landing_page.label(),
                        actions,
                    );
                }
            }
            ShortcutScope::InApp => {
                settings_card(ui).children(|ui| {
                    self.shortcut_row(ui, general, &workspace_defaults, ShortcutAction::Search);
                });
                let actions = workspace_defaults
                    .iter()
                    .map(|&(workspace, _)| ShortcutAction::Workspace(workspace));
                self.shortcut_group(
                    ui,
                    general,
                    &workspace_defaults,
                    &t!("settings.workspace_shortcuts"),
                    actions,
                );
            }
        }
        if restore_defaults {
            let mut defaults = general.clone();
            defaults.restore_shortcut_defaults();
            if defaults != *general {
                settings.edit_global(|draft| draft.general = defaults);
            }
        }
        self.shortcut_dialog(ui, settings, &workspace_defaults);
    }

    fn shortcut_group(
        &mut self,
        ui: &mut Ui<'_>,
        general: &GeneralSettings,
        workspace_defaults: &[(WorkspaceShortcut, char)],
        title: &str,
        actions: impl IntoIterator<Item = ShortcutAction>,
    ) {
        let mut actions = actions.into_iter();
        let Some(first) = actions.next() else { return };
        settings_section(ui, title, |ui| {
            settings_card(ui).children(|ui| {
                self.shortcut_row(ui, general, workspace_defaults, first);
                for action in actions {
                    ui.separator();
                    self.shortcut_row(ui, general, workspace_defaults, action);
                }
            });
        });
    }

    fn shortcut_row(
        &mut self,
        ui: &mut Ui<'_>,
        general: &GeneralSettings,
        workspace_defaults: &[(WorkspaceShortcut, char)],
        action: ShortcutAction,
    ) {
        let label = action.label();
        let chord = general
            .shortcut_for_workspace(action, workspace_defaults)
            .map_or_else(
                || t!("common.none").into_owned(),
                |binding| {
                    if action.is_system_wide() && SystemWideShortcut::try_from(&binding).is_err() {
                        t!("settings.shortcut_needs_reassignment", shortcut = binding).into_owned()
                    } else {
                        binding.to_string()
                    }
                },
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

    pub(in crate::ui) fn capture_registered_shortcut(&mut self, binding: KeyboardShortcut) {
        if let Some(draft) = &mut self.shortcut_capture {
            draft.captured = Some(RecordedShortcut {
                display: binding.to_string(),
                binding: Some(binding),
            });
        }
    }

    fn shortcut_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        workspace_defaults: &[(WorkspaceShortcut, char)],
    ) {
        let Some(draft) = &mut self.shortcut_capture else {
            return;
        };
        let general = &settings.global().general;
        let action = draft.action;
        let current = general.shortcut_for_workspace(action, workspace_defaults);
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
                if let Some(chord) = incoming.filter(|_| open) {
                    draft.captured = Some(RecordedShortcut {
                        display: chord.to_string(),
                        binding: shortcut_binding(chord),
                    });
                }
                let chord = draft.captured.as_ref().map(|chord| -> Result<_, String> {
                    let binding = chord
                        .binding
                        .as_ref()
                        .ok_or_else(|| t!("settings.shortcut_unsupported_key").into_owned())?;
                    general
                        .check_shortcut(action, binding, workspace_defaults)
                        .map_err(|error| match (action, error) {
                            (ShortcutAction::ShowWinderust, ShortcutAssignmentError::Invalid) => {
                                t!("settings.show_winderust_shortcut_invalid").into_owned()
                            }
                            (action, ShortcutAssignmentError::Invalid)
                                if action.is_system_wide() =>
                            {
                                t!("settings.feature_shortcut_invalid").into_owned()
                            }
                            _ => error.localized(),
                        })?;
                    Ok(binding.clone())
                });
                let display = draft
                    .captured
                    .as_ref()
                    .map(|chord| chord.display.clone())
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
            match updated.set_shortcut(action, binding, workspace_defaults) {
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
    let key = Shortcut::new(shortcut.key).to_text()?;
    if matches!(shortcut.key, KeyCode::Named(_)) {
        key.strip_prefix('f')?.parse::<u8>().ok()?;
    }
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
    use cpui::accesskit::{Action, ActionRequest, TreeId};
    use cpui::{App, Theme};
    use cpui_test::{Harness, Setup};

    struct Fixture(Editor, SettingsEditor);

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.0.keyboard_shortcuts(ui, &mut self.1);
        }
    }

    fn shortcuts(
        scope: ShortcutScope,
        height: i32,
        settings: crate::config::Settings,
    ) -> Harness<Fixture> {
        Harness::with(
            Setup::new()
                .size(560, height)
                .theme(Theme::dark())
                .fonts(cpui::FontSet::default()),
            Fixture(
                Editor {
                    shortcut_scope: scope,
                    ..Editor::default()
                },
                SettingsEditor::with_settings(settings),
            ),
        )
    }

    fn activate(test: &mut Harness<Fixture>, name: &str) {
        let target_node = test.get(Role::Button, name).id;
        assert!(test.ctx.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        }));
        test.frame();
    }

    #[test]
    fn recorded_shortcuts_store_the_key_separately_from_modifiers() {
        let binding = shortcut_binding(Shortcut::new(Key::F12).ctrl().shift()).unwrap();
        assert_eq!(binding.key, "f12");
        assert!(binding.ctrl && binding.shift && !binding.alt);
        assert!(shortcut_binding(Shortcut::new(Key::Left)).is_none());
    }

    #[test]
    fn assignment_previews_clashes_and_stages_changes_only_after_confirmation() {
        let registered = KeyboardShortcut {
            key: "f24".to_owned(),
            enabled: true,
            ctrl: true,
            alt: false,
            shift: true,
        };
        let mut settings = crate::config::Settings::default();
        settings
            .general
            .set_shortcut(
                ShortcutAction::KeepRunning,
                Some(registered.clone()),
                &workspace_shortcut_defaults(false),
            )
            .expect("valid system-wide shortcut");
        let mut test = shortcuts(ShortcutScope::SystemWide, 470, settings);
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
        activate(&mut test, &row);
        assert!(test
            .find(Role::Dialog, &t!("settings.assign_shortcut"))
            .is_some());

        test.shortcut(Shortcut::new('k').ctrl());
        assert!(test.find(Role::Label, "Ctrl+K").is_some());
        assert!(test.get(Role::Button, &assign).node.is_disabled());
        assert!(!test.all(Role::Alert).is_empty());
        test.app.0.capture_registered_shortcut(registered);
        test.frame();
        assert!(test.find(Role::Label, "Ctrl+Shift+F24").is_some());
        assert!(test.get(Role::Button, &assign).node.is_disabled());
        test.key(Key::Escape);
        assert!(!test.app.0.recording_shortcut());
        assert!(!test.app.1.has_unsaved_changes());

        activate(&mut test, &row);
        test.shortcut(Shortcut::new('m').ctrl().shift());
        assert!(test.find(Role::Label, "Ctrl+Shift+M").is_some());
        assert!(test.app.1.global().general.shortcut(action).is_none());
        activate(&mut test, &assign);
        assert!(test.app.1.has_unsaved_changes());
        assert_eq!(
            test.app
                .1
                .global()
                .general
                .shortcut(action)
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("Ctrl+Shift+M")
        );
        assert!(test.app.1.persisted().general.shortcut(action).is_none());

        test.frame();
        activate(&mut test, &t!("settings.reset_shortcuts"));
        assert!(test.app.1.global().general.shortcut(action).is_none());
    }

    #[test]
    fn workspace_defaults_can_be_reassigned_cleared_and_restored() {
        let mut test = shortcuts(
            ShortcutScope::InApp,
            600,
            crate::config::Settings::default(),
        );

        let action = ShortcutAction::Workspace(WorkspaceShortcut::Dashboard);
        let row = |shortcut: &str| {
            t!(
                "settings.shortcut_binding",
                action = action.label(),
                shortcut = shortcut
            )
        };
        let defaults = workspace_shortcut_defaults(false);
        let assigned = |fixture: &Fixture| {
            fixture
                .1
                .global()
                .general
                .shortcut_for_workspace(action, &defaults)
                .map(|binding| binding.to_string())
        };

        activate(&mut test, &row("1"));
        let assign = t!("settings.assign_shortcut_action");
        test.shortcut(Shortcut::new('2'));
        assert!(test.get(Role::Button, &assign).node.is_disabled());

        test.shortcut(Shortcut::new('1').ctrl());
        activate(&mut test, &assign);
        assert_eq!(assigned(&test.app).as_deref(), Some("Ctrl+1"));
        assert!(test.app.1.has_unsaved_changes());

        test.frame();
        activate(&mut test, &row("Ctrl+1"));
        activate(&mut test, &t!("settings.clear_shortcut"));
        assert_eq!(assigned(&test.app), None);

        test.frame();
        activate(&mut test, &t!("settings.reset_shortcuts"));
        assert_eq!(assigned(&test.app).as_deref(), Some("1"));
        assert!(!test.app.1.has_unsaved_changes());
    }
}
