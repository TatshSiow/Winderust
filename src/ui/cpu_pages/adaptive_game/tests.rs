use super::*;
use crate::{application::navigation::Page, config::Settings, ui::cpu_pages::Tab};
use cpui::{
    accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
    App, Theme,
};
use cpui_test::{Harness, Setup};

struct Profiles(Editor, SettingsEditor);

impl App for Profiles {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.0.adaptive(ui, &mut self.1);
    }
}

fn input(test: &mut Harness<Profiles>, role: Role, label: &str, text: Option<&str>) {
    let target_node = test.get(role, label).id;
    assert!(test.ctx.accessibility_action(ActionRequest {
        action: if text.is_some() {
            Action::SetValue
        } else {
            Action::Click
        },
        target_tree: TreeId::ROOT,
        target_node,
        data: text.map(|value| ActionData::Value(value.into())),
    }));
    test.frame();
    test.frame();
}

#[test]
fn game_profile_editor_stages_valid_source_local_changes_in_both_languages() {
    crate::ui::test_both_languages(|language| {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.adaptive_engine.enabled = true;
        settings
            .adaptive_engine_process
            .cpu_pressure_restraint_enabled = true;
        settings
            .adaptive_engine_process
            .background_app_cpu_threshold_percent = 30;
        settings
            .adaptive_engine_process
            .cpu_recovery_threshold_percent = 7;
        let mut editor = Editor::default();
        editor.tabs.insert(Page::AdaptiveEngine, Tab::Game);
        let mut settings = SettingsEditor::with_memory_storage(settings);
        settings.select_power_source(PowerSourceProfile::OnBattery);
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut test = Harness::with(
            Setup::new()
                .size(960, 700)
                .theme(theme)
                .fonts(cpui::FontSet::default()),
            Profiles(editor, settings),
        );
        test.ctx.set_locale(crate::ui::locale(language));
        test.frame();
        let button =
            |test: &mut Harness<Profiles>, key: &str| input(test, Role::Button, &t!(key), None);
        let disabled = |test: &Harness<Profiles>| {
            test.get(Role::Button, &t!("common.done"))
                .node
                .is_disabled()
        };
        let name = t!("adaptive_game.name");
        let path = t!("common.executable_path");
        let hot = format!("{} (%)", t!(BUSY));
        let recovery = format!("{} (%)", t!(RECOVERY));
        button(&mut test, "common.add_rule");
        assert!(test.app.0.editor_open() && disabled(&test));
        input(&mut test, Role::TextInput, &name, Some("  遊戲  "));
        input(&mut test, Role::TextInput, &path, Some("game.exe"));
        assert!(disabled(&test));
        let executable = r"C:\Games\遊戲.exe";
        input(
            &mut test,
            Role::TextInput,
            &path,
            Some(&format!("\"{executable}\"")),
        );
        input(&mut test, Role::SpinButton, &hot, Some("6"));
        assert!(disabled(&test));
        input(&mut test, Role::SpinButton, &recovery, Some("2"));
        assert!(!disabled(&test));
        test.get(Role::Label, &t!("adaptive_game.profile_off"));
        input(&mut test, Role::CheckBox, &t!("common.enable"), None);
        test.get(
            Role::Label,
            &t!(
                "adaptive_game.preview",
                source = t!("power_source.on_battery")
            ),
        );
        test.get(
            Role::Label,
            &t!(
                "adaptive_game.values",
                hot = 30,
                recovery = 7,
                effective_hot = 6,
                effective_recovery = 2
            ),
        );
        test.get(Role::Label, &t!("adaptive_game.conditional"));
        assert!(!test.app.1.has_unsaved_changes());
        button(&mut test, "common.done");
        assert!(test.app.1.has_unsaved_changes());
        assert!(test.app.1.global().adaptive_game_profiles.is_empty());
        assert!(test
            .app
            .1
            .persisted()
            .battery_profile()
            .adaptive_game_profiles
            .is_empty());
        let game = test.app.1.adaptive_game_profiles[0].clone();
        assert_eq!(game.name, "遊戲");
        assert_eq!(game.executable_path, executable);
        assert!(game.enabled);
        button(&mut test, "common.add_rule");
        input(&mut test, Role::TextInput, &name, Some("Second"));
        input(&mut test, Role::TextInput, &path, Some("c:/games/遊戲.EXE"));
        assert!(disabled(&test));
        button(&mut test, "common.cancel");
        assert_eq!(test.app.1.adaptive_game_profiles, [game]);
        input(&mut test, Role::CheckBox, &t!("common.enable"), None);
        assert!(!test.app.1.adaptive_game_profiles[0].enabled);
        button(&mut test, "common.edit");
        input(&mut test, Role::TextInput, &name, Some("Renamed"));
        button(&mut test, "common.done");
        assert_eq!(test.app.1.adaptive_game_profiles[0].name, "Renamed");
        button(&mut test, "common.remove");
        assert!(test.app.1.adaptive_game_profiles.is_empty());
        test.app.1.cancel();
        assert!(!test.app.1.has_unsaved_changes());
    });
}

#[test]
fn game_profile_editor_rejects_a_replaced_target_or_source() {
    let mut settings = Settings::default();
    settings.adaptive_game_profiles.push(AdaptiveGameProfile {
        enabled: true,
        name: "A".into(),
        executable_path: r"C:\Games\a.exe".into(),
        background_app_cpu_threshold_percent: 20,
        cpu_recovery_threshold_percent: 5,
    });
    let mut editor = SettingsEditor::with_memory_storage(settings);
    let mut draft = Draft::new(&editor, Some(0));
    draft.profile.name = "Edited".into();
    editor.select_power_source(PowerSourceProfile::OnBattery);
    assert!(!draft.stage(&mut editor));
    assert!(!editor.has_unsaved_changes());
    editor.select_power_source(PowerSourceProfile::PluggedIn);
    assert!(draft.stage(&mut editor));
    assert_eq!(editor.adaptive_game_profiles[0].name, "Edited");
    assert_eq!(editor.battery_profile().adaptive_game_profiles[0].name, "A");
    editor.adaptive_game_profiles[0].executable_path = r"C:\Games\b.exe".into();
    assert!(!draft.stage(&mut editor));
    assert_eq!(
        editor.adaptive_game_profiles[0].executable_path,
        r"C:\Games\b.exe"
    );
}

#[test]
fn game_profile_queued_remove_cannot_follow_a_row_or_power_source_change() {
    let mut settings = Settings::default();
    let a = AdaptiveGameProfile {
        enabled: false,
        name: "A".into(),
        executable_path: r"C:\Games\a.exe".into(),
        background_app_cpu_threshold_percent: 20,
        cpu_recovery_threshold_percent: 5,
    };
    let b = AdaptiveGameProfile {
        name: "B".into(),
        executable_path: r"C:\Games\b.exe".into(),
        ..a.clone()
    };
    settings.adaptive_game_profiles = vec![a, b.clone()];
    settings.battery_profile_mut().adaptive_game_profiles = vec![b.clone()];
    let mut editor = Editor::default();
    editor.tabs.insert(Page::AdaptiveEngine, Tab::Game);
    let mut test = Harness::with(
        Setup::new()
            .size(560, 470)
            .theme(Theme::light())
            .fonts(cpui::FontSet::default()),
        Profiles(editor, SettingsEditor::with_memory_storage(settings)),
    );
    let queue = |test: &mut Harness<Profiles>| {
        let remove = test
            .all(Role::Button)
            .into_iter()
            .find(|el| el.name() == Some(t!("common.remove").as_ref()))
            .unwrap();
        assert!(test.ctx.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: remove.id,
            data: None,
        }));
    };
    queue(&mut test);
    queue(&mut test);
    test.frame();
    test.frame();
    assert_eq!(test.app.1.adaptive_game_profiles, std::slice::from_ref(&b));
    queue(&mut test);
    test.app
        .1
        .select_power_source(PowerSourceProfile::OnBattery);
    test.frame();
    assert_eq!(test.app.1.adaptive_game_profiles, std::slice::from_ref(&b));
    input(&mut test, Role::Button, &t!("common.remove"), None);
    assert!(test.app.1.adaptive_game_profiles.is_empty());
    assert_eq!(test.app.1.global().adaptive_game_profiles, [b]);
}
