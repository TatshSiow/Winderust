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
use crate::ui::widgets::{dialog_footer, editor_tabs};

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

    pub(in crate::ui) fn shortcut_tabs(&mut self, ui: &mut Ui<'_>, compact: bool) {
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
            compact,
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
        let mut fixture = Fixture(
            Editor {
                shortcut_scope: ShortcutScope::SystemWide,
                ..Editor::default()
            },
            SettingsEditor::with_settings(settings),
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
        fixture.0.capture_registered_shortcut(registered);
        surface.invalidate();
        context.frame(&mut surface, &mut fixture);
        control(&context, Role::Label, "Ctrl+Shift+F24");
        assert!(control(&context, Role::Button, &assign).1.is_disabled());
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

    #[test]
    fn workspace_defaults_can_be_reassigned_cleared_and_restored() {
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut fixture = Fixture(
            Editor::default(),
            SettingsEditor::with_settings(crate::config::Settings::default()),
        );
        let mut surface = Offscreen::new(560.0, 600.0, 1.0).expect("shortcut surface");
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);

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

        activate(&mut context, &mut surface, &mut fixture, &row("1"));
        let assign = t!("settings.assign_shortcut_action");
        context.input.shortcuts.push(Shortcut::new('2'));
        context.frame(&mut surface, &mut fixture);
        assert!(control(&context, Role::Button, &assign).1.is_disabled());

        context.input.shortcuts.push(Shortcut::new('1').ctrl());
        context.frame(&mut surface, &mut fixture);
        activate(&mut context, &mut surface, &mut fixture, &assign);
        assert_eq!(assigned(&fixture).as_deref(), Some("Ctrl+1"));
        assert!(fixture.1.has_unsaved_changes());

        context.frame(&mut surface, &mut fixture);
        activate(&mut context, &mut surface, &mut fixture, &row("Ctrl+1"));
        activate(
            &mut context,
            &mut surface,
            &mut fixture,
            &t!("settings.clear_shortcut"),
        );
        assert_eq!(assigned(&fixture), None);

        context.frame(&mut surface, &mut fixture);
        activate(
            &mut context,
            &mut surface,
            &mut fixture,
            &t!("settings.reset_shortcuts"),
        );
        assert_eq!(assigned(&fixture).as_deref(), Some("1"));
        assert!(!fixture.1.has_unsaved_changes());
    }
}
