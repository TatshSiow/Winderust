mod at_launch;

use super::rule_picker::PathField;
use super::table::{
    app_rule_table, quick_edit_popover, quick_edit_trigger, rule_checkbox_column, rule_enabled,
    rule_remove, rule_toolbar, table_fill_width, ExecutableIcons, TableRows, TableSortKey,
};
use super::widgets::{row_switch, setting_row, settings_card, settings_section, toggle_card};
use crate::application::efficiency_mode;
use crate::application::navigation::{feature_page_enabled, feature_toggle, Page};
use crate::application::priority_control::{Kind, Tier, Value};
use crate::application::SettingsEditor;
use crate::config::{
    ExecutableSelector, ProcessGpuPrioritySetting, ProcessIoPrioritySetting,
    ProcessPrioritySetting, ProcessRuleMode, ProcessThreadPrioritySetting,
};
use cpui::{Align, TableColumn, TableRow, Ui};
use rust_i18n::t;
use std::collections::HashMap;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Setup,
    Rules,
    AtLaunch,
}

#[derive(Default)]
pub(super) struct Editor {
    tabs: HashMap<Page, Tab>,
    path: PathField,
    page: Option<Page>,
    launch_path: Option<String>,
    reveal_added_launch_rule: bool,
}

impl Editor {
    fn tab(&self, page: Page) -> Tab {
        self.tabs.get(&page).copied().unwrap_or_default()
    }

    pub(super) fn at_launch(&self, page: Page) -> bool {
        Self::supports_at_launch(page) && self.tab(page) == Tab::AtLaunch
    }

    fn supports_at_launch(page: Page) -> bool {
        matches!(
            page,
            Page::ProcessPriority | Page::IoPriority | Page::MemoryPriority
        )
    }

    pub(super) fn open_at_launch(&mut self, path: String) {
        self.tabs.insert(Page::ProcessPriority, Tab::AtLaunch);
        self.launch_path = Some(path);
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, compact: bool) {
        let tabs = [
            (Tab::Setup, t!("common.setup")),
            (Tab::Rules, t!("common.rules")),
            (Tab::AtLaunch, t!("process_priority.at_launch")),
        ];
        let tabs = if Self::supports_at_launch(page) {
            &tabs[..]
        } else {
            &tabs[..2]
        };
        super::widgets::editor_tabs(ui, self.tabs.entry(page).or_default(), tabs, compact);
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, page: Page, settings: &mut SettingsEditor) {
        if self.page != Some(page) {
            self.page = Some(page);
            self.reset_drafts();
        }
        let tab = self.tab(page);
        self.path.candidates_for = if self.at_launch(page) {
            super::rule_picker::RuleCandidates::AtLaunch
        } else {
            super::rule_picker::RuleCandidates::Standard
        };
        let kind = match page {
            Page::ProcessPriority => Kind::Process,
            Page::ThreadPriority => Kind::Thread,
            Page::IoPriority => Kind::Io,
            Page::GpuPriority => Kind::Gpu,
            Page::MemoryPriority => Kind::Memory,
            Page::DynamicPriorityBoost => Kind::DynamicBoost,
            Page::EfficiencyMode => {
                if tab == Tab::Rules {
                    self.efficiency_rules(ui, settings);
                } else {
                    setup_toggle(ui, settings, page, "efficiency_mode");
                    Self::efficiency_setup(ui, settings);
                }
                return;
            }
            _ => return,
        };
        match tab {
            Tab::Setup => {
                setup_toggle(ui, settings, page, kind.key());
                Self::priority_setup(ui, kind, settings);
            }
            Tab::Rules => self.priority_rules(ui, kind, settings),
            Tab::AtLaunch => ui.key("process-priority-at-launch", |ui| {
                self.at_launch_rules(ui, settings, kind)
            }),
        }
    }

    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
    }

    fn priority_setup(ui: &mut Ui<'_>, kind: Kind, settings: &mut SettingsEditor) {
        let choices: Vec<_> = kind
            .choices(settings.advanced.expose_all_priority_values)
            .into_iter()
            .map(|value| (value, priority_label(value)))
            .collect();
        let setting = t!(format!("{}.tier_setting", kind.key()));
        for tier in [Tier::Background, Tier::Focus, Tier::VisibleWindow] {
            priority_section(ui, tier, |ui| {
                if let Some(detection_key) = tier.detection_key() {
                    let mut detected = kind.detection(settings, tier);
                    if priority_switch(ui, detection_key, &mut detected) {
                        kind.set_detection(settings, tier, detected);
                    }
                    ui.separator();
                }
                let mut value = kind.value(settings, tier);
                if setting_select(ui, &tier_setting(tier, &setting), &mut value, &choices) {
                    kind.set_value(settings, tier, value);
                }
                if let Some(mut preserve) = kind.preserve(settings, tier) {
                    ui.separator();
                    let key = match tier {
                        Tier::Focus => "common.preserve_foreground_priority",
                        Tier::VisibleWindow => "common.preserve_visible_window_priority",
                        Tier::Background => "common.preserve_background_priority",
                    };
                    if priority_switch(ui, key, &mut preserve) {
                        kind.set_preserve(settings, tier, preserve);
                    }
                }
                if let Some(protection) = tier.child_protection() {
                    ui.separator();
                    let mut current = protection.enabled(kind.child_protection(settings));
                    if priority_switch(ui, "priority_control.protect_child_processes", &mut current)
                    {
                        protection.set(kind.child_protection_mut(settings), current);
                    }
                }
            });
        }
    }

    fn priority_rules(&mut self, ui: &mut Ui<'_>, kind: Kind, settings: &mut SettingsEditor) {
        let choices: Vec<_> = kind
            .choices(settings.advanced.expose_all_priority_values)
            .into_iter()
            .map(|value| (value, priority_label(value)))
            .collect();
        let mut remove = None;
        let default_help = t!("priority_control.rule_default_help");
        let (rows, add) = rule_toolbar(ui, kind.rules(settings), |query, rule| {
            query.matches(rule.selector.value())
        });
        let rows = rows.sorted(ui, |index, column| {
            let rule = &kind.rules(settings)[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::target(&rule.selector),
                2..=4 => {
                    TableSortKey::text(kind.rule_value(rule, Tier::ALL[column - 2]).to_string())
                }
                _ => TableSortKey::Empty,
            }
        });
        policy_table(ui, rows, |row, index, icons| {
            let rule = &kind.rules(settings)[index];
            let mut enabled = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut enabled));
            row.cell(|ui| icons.target(ui, &rule.selector));
            if enabled != rule.enabled {
                kind.rules_mut(settings)[index].enabled = enabled;
            }
            for tier in Tier::ALL {
                let rule = &kind.rules(settings)[index];
                let current = kind.rule_value(rule, tier);
                if let Some(value) = row.cell(|ui| {
                    rule_select(
                        ui,
                        tier.label_key(),
                        (current, &priority_label(current)),
                        &choices,
                        &rule.selector,
                        &default_help,
                    )
                }) {
                    kind.set_rule_value(settings, index, tier, value);
                }
            }
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
        if let Some(index) = remove.filter(|&index| index < kind.rules(settings).len()) {
            kind.rules_mut(settings).remove(index);
        }
        if let Some(target) = self.path.add_rule_dialog(
            ui,
            add,
            false,
            &settings.global().advanced.process_guard,
            |target| kind.can_add(settings, target),
        ) {
            kind.add_rule(settings, target);
        }
    }

    fn efficiency_setup(ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let choices = [(false, t!("common.disabled")), (true, t!("common.enabled"))];
        for tier in [Tier::Background, Tier::Focus, Tier::VisibleWindow] {
            priority_section(ui, tier, |ui| {
                let current = &settings.efficiency_mode;
                let (mut detection, mut value) = match tier {
                    Tier::Focus => (
                        current.foreground_detection_enabled,
                        current.foreground_efficiency_mode,
                    ),
                    Tier::VisibleWindow => (
                        current.visible_window_detection_enabled,
                        current.visible_window_efficiency_mode,
                    ),
                    Tier::Background => (true, current.background_efficiency_mode),
                };
                if let Some(key) = tier.detection_key() {
                    if priority_switch(ui, key, &mut detection) {
                        let mode = &mut settings.efficiency_mode;
                        match tier {
                            Tier::Focus => mode.foreground_detection_enabled = detection,
                            Tier::VisibleWindow => {
                                mode.visible_window_detection_enabled = detection
                            }
                            Tier::Background => unreachable!("Background has no detection switch"),
                        }
                    }
                    ui.separator();
                }
                if setting_select(
                    ui,
                    &tier_setting(tier, &t!("efficiency_mode.tier_setting")),
                    &mut value,
                    &choices,
                ) {
                    let mode = &mut settings.efficiency_mode;
                    match tier {
                        Tier::Focus => mode.foreground_efficiency_mode = value,
                        Tier::VisibleWindow => mode.visible_window_efficiency_mode = value,
                        Tier::Background => mode.background_efficiency_mode = value,
                    }
                }
                if let Some(protection) = tier.child_protection() {
                    ui.separator();
                    let mut protected =
                        protection.enabled(settings.efficiency_mode.child_protection);
                    if priority_switch(
                        ui,
                        "priority_control.protect_child_processes",
                        &mut protected,
                    ) {
                        protection.set(&mut settings.efficiency_mode.child_protection, protected);
                    }
                }
            });
        }
    }

    fn efficiency_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let choices = ProcessRuleMode::ALL.map(|mode| {
            let label = match mode {
                ProcessRuleMode::Default => "common.default",
                ProcessRuleMode::Enabled => "common.enabled",
                ProcessRuleMode::Disabled => "common.disabled",
            };
            (mode, t!(label))
        });
        let mut remove = None;
        let default_help = t!("efficiency_mode.rule_default_help");
        let (rows, add) =
            rule_toolbar(ui, &settings.efficiency_mode.custom_rules, |query, rule| {
                query.matches(rule.selector.value())
            });
        let rows = rows.sorted(ui, |index, column| {
            let rule = &settings.efficiency_mode.custom_rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::target(&rule.selector),
                2..=4 => TableSortKey::text(
                    &choices[efficiency_mode::rule_mode(rule, Tier::ALL[column - 2]) as usize].1,
                ),
                _ => TableSortKey::Empty,
            }
        });
        policy_table(ui, rows, |row, index, icons| {
            let rule = &settings.efficiency_mode.custom_rules[index];
            let mut enabled = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut enabled));
            row.cell(|ui| icons.target(ui, &rule.selector));
            if enabled != rule.enabled {
                settings.efficiency_mode.custom_rules[index].enabled = enabled;
            }
            for tier in Tier::ALL {
                let rule = &settings.efficiency_mode.custom_rules[index];
                let current = efficiency_mode::rule_mode(rule, tier);
                if let Some(value) = row.cell(|ui| {
                    rule_select(
                        ui,
                        tier.label_key(),
                        (current, &choices[current as usize].1),
                        &choices,
                        &rule.selector,
                        &default_help,
                    )
                }) {
                    efficiency_mode::set_rule_mode(settings, index, tier, value);
                }
            }
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
        if let Some(index) =
            remove.filter(|&index| index < settings.efficiency_mode.custom_rules.len())
        {
            settings.efficiency_mode.custom_rules.remove(index);
        }
        if let Some(target) = self.path.add_rule_dialog(
            ui,
            add,
            false,
            &settings.global().advanced.process_guard,
            |target| efficiency_mode::can_add(settings, target),
        ) {
            efficiency_mode::add_rule(settings, target);
        }
    }
}

fn setup_toggle(ui: &mut Ui<'_>, settings: &mut SettingsEditor, page: Page, key: &str) {
    let (Some(current), Some(toggle)) =
        (feature_page_enabled(settings, page), feature_toggle(page))
    else {
        unreachable!("Every Priority Control page has a feature toggle");
    };
    let mut enabled = current;
    toggle_card(
        ui,
        &mut enabled,
        &t!(format!("{key}.enable")),
        Some(&t!(format!("{key}.enable_help"))),
    );
    if enabled != current {
        *toggle(settings) = enabled;
    }
}

fn priority_label(value: Value) -> String {
    let risk = match value {
        Value::Process(ProcessPrioritySetting::High)
        | Value::Io(ProcessIoPrioritySetting::High)
        | Value::Gpu(ProcessGpuPrioritySetting::High) => "priority_control.caution",
        Value::Process(ProcessPrioritySetting::Realtime)
        | Value::Thread(ProcessThreadPrioritySetting::TimeCritical)
        | Value::Io(ProcessIoPrioritySetting::Critical)
        | Value::Gpu(ProcessGpuPrioritySetting::Realtime) => "priority_control.high_risk",
        _ => return value.to_string(),
    };
    format!("{} · {value}", t!(risk))
}

fn priority_section<'a>(ui: &mut Ui<'a>, tier: Tier, rows: impl FnOnce(&mut Ui<'a>)) {
    settings_section(ui, &t!(tier.label_key()), |ui| {
        settings_card(ui).children(rows);
    });
}

fn policy_table<'a>(
    ui: &mut Ui<'a>,
    rows: TableRows,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize, &mut ExecutableIcons),
) {
    let enabled = t!("common.enable");
    let app = t!("process_list.app_name");
    let [focus, window, background] = Tier::ALL.map(Tier::label);
    let actions = t!("common.actions");
    let columns = [
        rule_checkbox_column(&enabled, 64),
        TableColumn::new(&app)
            .sortable()
            .w(table_fill_width(ui, 884.0, 174.0)),
        TableColumn::new(&focus).sortable().w(160),
        TableColumn::new(&window).sortable().w(160),
        TableColumn::new(&background).sortable().w(160),
        TableColumn::new(&actions).w(80).align(Align::Center),
    ];
    app_rule_table(ui, &columns, rows, 50, render);
}

fn rule_select<V: Copy + PartialEq + 'static, L: std::fmt::Display>(
    ui: &mut Ui<'_>,
    label_key: &'static str,
    (current, reading): (V, &str),
    choices: &[(V, L)],
    target: &ExecutableSelector,
    default_help: &str,
) -> Option<V> {
    let label = t!(label_key);
    ui.key((target, label_key), |ui| {
        let trigger = quick_edit_trigger(ui, &label, target.value(), reading);
        quick_edit_popover(ui, &trigger, |ui| {
            let mut value = ui.local("value", || current);
            ui.text(&label).font_medium();
            ui.select(&mut value, choices).w_fill().aria_label(&label);
            ui.text(default_help).muted().w_fill();
            ui.local_mut("value", || current, |draft| *draft = value);
            choices
                .iter()
                .any(|(item, _)| *item == value)
                .then_some(value)
        })
    })
}

fn tier_setting(tier: Tier, setting: &str) -> String {
    let key = match tier {
        Tier::Background => "priority_control.background_process_setting",
        Tier::Focus => "priority_control.focused_process_setting",
        Tier::VisibleWindow => "priority_control.visible_window_process_setting",
    };
    t!(key, setting = setting).into_owned()
}

fn setting_select<V: Clone + PartialEq, L: std::fmt::Display>(
    ui: &mut Ui<'_>,
    label: &str,
    value: &mut V,
    choices: &[(V, L)],
) -> bool {
    setting_row(ui, label, None, |ui| {
        ui.select(value, choices).w(204).aria_label(label).changed()
    })
}

fn priority_switch(ui: &mut Ui<'_>, key: &str, value: &mut bool) -> bool {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| row_switch(ui, value, &label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::process_rules::new_process_exclusion_rule, config::Settings};
    use cpui::{
        accesskit::{Action, ActionRequest, Node, NodeId, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
    };

    fn control(context: &Context, role: Role, label: &str) -> (NodeId, Node) {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {role:?} {label}"))
    }

    fn click(context: &mut Context, role: Role, label: &str) {
        let (target_node, _) = control(context, role, label);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        }));
    }

    #[test]
    fn process_priority_at_launch_edits_exact_path_rules_in_the_global_draft() {
        use crate::config::PowerSourceProfile;
        use cpui::accesskit::ActionData;

        const APP: &str = r"C:\Apps\Wave Mixer.exe";
        const AUDIO: &str = r"C:\Windows\System32\audiodg.exe";
        struct Fixture(Editor, SettingsEditor, Page);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let page = self.2;
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0.tabs(ui, page, ui.window_size().0 < 720.0);
                    self.0.view(ui, page, &mut self.1);
                });
            }
        }
        crate::ui::test_both_languages(|language| {
            for (width, mut theme) in [(560.0, Theme::light()), (1400.0, Theme::dark())] {
                let mut app = Fixture(
                    Editor::default(),
                    SettingsEditor::with_launch_priority_error(
                        Settings::default(),
                        "Test conflict",
                    ),
                    Page::ProcessPriority,
                );
                app.1.select_power_source(PowerSourceProfile::OnBattery);
                app.1
                    .edit_global(|s| s.general.allow_cross_session_process_control = false);
                theme.motion = 0.0;
                let mut context = Context::new(theme);
                context.set_locale(crate::ui::locale(language));
                let mut surface = Offscreen::new(width, 470.0, 1.0).expect("launch rules surface");
                let mut frame = |context: &mut Context, app: &mut Fixture| {
                    context.frame(&mut surface, app);
                    context.frame(&mut surface, app);
                };
                let set_text = |context: &mut Context, label: &str, text: &str| {
                    assert!(context.accessibility_action(ActionRequest {
                        action: Action::SetValue,
                        target_tree: TreeId::ROOT,
                        target_node: control(context, Role::TextInput, label).0,
                        data: Some(ActionData::Value(text.into())),
                    }));
                };
                let has_text = |context: &Context, text: &str| {
                    context
                        .accessibility()
                        .nodes
                        .iter()
                        .any(|(_, n)| n.value() == Some(text) || n.label() == Some(text))
                };
                frame(&mut context, &mut app);
                let tab_role = if width < 720.0 {
                    click(&mut context, Role::ComboBox, &t!("nav.feature_view"));
                    frame(&mut context, &mut app);
                    Role::ListBoxOption
                } else {
                    Role::Tab
                };
                click(&mut context, tab_role, &t!("process_priority.at_launch"));
                frame(&mut context, &mut app);
                assert!(app.0.at_launch(Page::ProcessPriority));
                assert!(has_text(&context, &t!("common.no_custom_rules")));
                let warning = t!(
                    "process_priority.at_launch_reconcile_failed",
                    error = "Test conflict"
                );
                let retry = t!("process_priority.at_launch_retry");
                assert!(has_text(&context, &warning));
                assert!(control(&context, Role::Button, &retry).1.is_disabled());
                app.1.cancel();
                frame(&mut context, &mut app);
                assert!(!control(&context, Role::Button, &retry).1.is_disabled());
                click(&mut context, Role::Button, &retry);
                frame(&mut context, &mut app);
                assert!(!has_text(&context, &warning));
                assert!(app.1.launch_priority_error().is_none());
                app.1
                    .edit_global(|s| s.general.allow_cross_session_process_control = false);
                frame(&mut context, &mut app);
                assert!(has_text(
                    &context,
                    &t!("process_priority.at_launch_session")
                ));
                let add = t!("common.add_rule");
                let path = t!("common.executable_path");
                click(&mut context, Role::Button, &add);
                frame(&mut context, &mut app);
                control(
                    &context,
                    Role::Button,
                    &t!("common.browse_local_executable"),
                );
                assert!(!has_text(&context, &t!("common.executable_name")));
                let own_executable = std::env::current_exe().unwrap();
                for denied in [
                    AUDIO,
                    "wave.exe",
                    r"C:\Apps\*.exe",
                    own_executable.to_str().unwrap(),
                ] {
                    set_text(&mut context, &path, denied);
                    frame(&mut context, &mut app);
                    assert!(
                        control(&context, Role::Button, &add).1.is_disabled(),
                        "{denied}"
                    );
                }
                assert!(has_text(&context, &t!("process_priority.at_launch_self")));
                set_text(&mut context, &path, APP);
                frame(&mut context, &mut app);
                click(&mut context, Role::Button, &add);
                frame(&mut context, &mut app);
                let normal = ProcessPrioritySetting::Normal;
                let toggle_app = format!("{} · {APP}", t!("common.enable"));
                assert!(!app.1.global().process_priority_at_launch.rules[0].enabled);
                assert!(control(&context, Role::CheckBox, &toggle_app)
                    .1
                    .is_disabled());
                app.1
                    .edit_global(|s| s.general.allow_cross_session_process_control = true);
                frame(&mut context, &mut app);
                click(&mut context, Role::CheckBox, &toggle_app);
                frame(&mut context, &mut app);
                let above = ProcessPrioritySetting::AboveNormal;
                let priority = t!("nav.process_priority");
                let reading = format!(
                    "{priority} · {APP} · {}",
                    priority_label(Value::Process(normal))
                );
                click(&mut context, Role::Button, &reading);
                frame(&mut context, &mut app);
                click(&mut context, Role::ComboBox, &priority);
                frame(&mut context, &mut app);
                assert!(!has_text(
                    &context,
                    &priority_label(Value::Process(ProcessPrioritySetting::High))
                ));
                click(
                    &mut context,
                    Role::ListBoxOption,
                    &priority_label(Value::Process(above)),
                );
                frame(&mut context, &mut app);
                click(&mut context, Role::Button, &t!("common.done"));
                frame(&mut context, &mut app);
                let first = &app.1.global().process_priority_at_launch.rules[0];
                assert_eq!(
                    (&*first.executable_path, first.priority),
                    (APP, Some(above))
                );
                assert!(first.enabled);
                assert!(first.io_priority.is_none() && first.memory_priority.is_none());
                let unchanged = t!("process_priority.at_launch_unchanged");
                for (field, value) in [
                    ("nav.io_priority", Value::Io(ProcessIoPrioritySetting::Low)),
                    (
                        "nav.memory_priority",
                        Value::Memory(crate::config::ProcessMemoryPrioritySetting::Medium),
                    ),
                ] {
                    let label = t!(field);
                    click(
                        &mut context,
                        Role::Button,
                        &format!("{label} · {APP} · {unchanged}"),
                    );
                    frame(&mut context, &mut app);
                    click(&mut context, Role::ComboBox, &label);
                    frame(&mut context, &mut app);
                    click(&mut context, Role::ListBoxOption, &priority_label(value));
                    frame(&mut context, &mut app);
                    click(&mut context, Role::Button, &t!("common.done"));
                    frame(&mut context, &mut app);
                }
                let first = &app.1.global().process_priority_at_launch.rules[0];
                assert_eq!(first.priority, Some(above));
                assert_eq!(first.io_priority, Some(ProcessIoPrioritySetting::Low));
                assert_eq!(
                    first.memory_priority,
                    Some(crate::config::ProcessMemoryPrioritySetting::Medium)
                );
                assert!(app
                    .1
                    .persisted()
                    .process_priority_at_launch
                    .rules
                    .is_empty());

                app.1.edit_global(|global| {
                    global
                        .advanced
                        .process_guard
                        .set_enabled("audiodg.exe", false);
                    global.advanced.expose_all_priority_values = true;
                });
                click(&mut context, Role::Button, &add);
                frame(&mut context, &mut app);
                set_text(&mut context, &path, APP);
                frame(&mut context, &mut app);
                assert!(control(&context, Role::Button, &add).1.is_disabled());
                set_text(&mut context, &path, AUDIO);
                frame(&mut context, &mut app);
                click(&mut context, Role::Button, &add);
                frame(&mut context, &mut app);
                let audio_reading = format!(
                    "{priority} · {AUDIO} · {}",
                    priority_label(Value::Process(normal))
                );
                click(&mut context, Role::Button, &audio_reading);
                frame(&mut context, &mut app);
                click(&mut context, Role::ComboBox, &priority);
                frame(&mut context, &mut app);
                assert!(!has_text(
                    &context,
                    &priority_label(Value::Process(ProcessPrioritySetting::Realtime))
                ));
                let high = priority_label(Value::Process(ProcessPrioritySetting::High));
                click(&mut context, Role::ListBoxOption, &high);
                frame(&mut context, &mut app);
                click(&mut context, Role::Button, &t!("common.done"));
                frame(&mut context, &mut app);
                app.1.edit_global(|global| {
                    global
                        .advanced
                        .process_guard
                        .set_enabled("audiodg.exe", true)
                });
                frame(&mut context, &mut app);
                assert!(has_text(
                    &context,
                    &t!("process_priority.at_launch_guarded")
                ));
                if width < 720.0 {
                    let header = control(&context, Role::ColumnHeader, &priority)
                        .1
                        .bounds()
                        .unwrap();
                    context.input.pointer = Some((
                        ((header.x0 + header.x1) * 0.5) as f32,
                        (header.y1 + 12.0) as f32,
                    ));
                    context.input.scroll_x = -800.0;
                    frame(&mut context, &mut app);
                }
                let (_, label) = context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, n)| n.role() == Role::Label && n.value() == Some(APP))
                    .expect("visible executable path");
                let bounds = label.bounds().unwrap();
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width));
                let header = control(&context, Role::ColumnHeader, &priority)
                    .1
                    .bounds()
                    .unwrap();
                for first in [APP, AUDIO] {
                    context.input.pointer = Some((
                        ((header.x0 + header.x1) / 2.0) as f32,
                        ((header.y0 + header.y1) / 2.0) as f32,
                    ));
                    context.input.pressed = true;
                    context.input.down = true;
                    frame(&mut context, &mut app);
                    context.input.released = true;
                    context.input.down = false;
                    frame(&mut context, &mut app);
                    assert_eq!(
                        context
                            .accessibility()
                            .nodes
                            .iter()
                            .filter_map(|(_, n)| n.value())
                            .find(|v| [APP, AUDIO].contains(v)),
                        Some(first)
                    );
                }
                let search = t!("common.search_rules");
                set_text(&mut context, &search, "aUdIo");
                frame(&mut context, &mut app);
                assert!(!has_text(&context, APP));
                let toggle = format!("{} · {AUDIO}", t!("common.enable"));
                click(&mut context, Role::CheckBox, &toggle);
                frame(&mut context, &mut app);
                assert!(!app.1.global().process_priority_at_launch.rules[1].enabled);
                assert!(control(&context, Role::CheckBox, &toggle).1.is_disabled());
                click(&mut context, Role::Button, &t!("common.remove"));
                frame(&mut context, &mut app);
                assert!(has_text(&context, &t!("common.no_matching_rules")));
                assert_eq!(app.1.global().process_priority_at_launch.rules.len(), 1);
                // A Dashboard shortcut to an existing rule selects its saved spelling.
                app.0.open_at_launch(APP.to_lowercase().replace('\\', "/"));
                frame(&mut context, &mut app);
                assert_eq!(
                    control(&context, Role::TextInput, &search).1.value(),
                    Some(APP)
                );
                assert!(has_text(&context, APP));
                // A new Dashboard target opens the ordinary exact-path picker.
                let new_path = r"C:\Apps\Studio.exe";
                app.0.open_at_launch(new_path.to_owned());
                frame(&mut context, &mut app);
                assert_eq!(
                    control(&context, Role::TextInput, &path).1.value(),
                    Some(new_path)
                );
                click(&mut context, Role::Button, &t!("common.cancel"));
                frame(&mut context, &mut app);
                assert_eq!(
                    control(&context, Role::TextInput, &search).1.value(),
                    Some(APP)
                );
                app.0.open_at_launch(new_path.to_owned());
                frame(&mut context, &mut app);
                let edited_path = r"C:\Apps\Edited Studio.exe";
                set_text(&mut context, &path, edited_path);
                frame(&mut context, &mut app);
                click(&mut context, Role::Button, &add);
                frame(&mut context, &mut app);
                assert!(has_text(&context, edited_path));
                assert!(!has_text(&context, APP));
                for page in [Page::IoPriority, Page::MemoryPriority] {
                    app.2 = page;
                    frame(&mut context, &mut app);
                    if width < 720.0 {
                        click(&mut context, Role::ComboBox, &t!("nav.feature_view"));
                        frame(&mut context, &mut app);
                    }
                    click(&mut context, tab_role, &t!("process_priority.at_launch"));
                    frame(&mut context, &mut app);
                    assert!(app.0.at_launch(page));
                }
                assert!(app
                    .1
                    .persisted()
                    .process_priority_at_launch
                    .rules
                    .is_empty());
            }
        });
    }

    #[test]
    fn priority_rule_remove_is_reachable_at_compact_and_wide_sizes() {
        const PATH: &str = r"C:\Apps\example.exe";

        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0.priority_rules(ui, Kind::Process, &mut self.1);
                });
            }
        }

        for width in [560.0, 1_400.0] {
            let mut stored = Settings::default();
            Kind::Process
                .rules_mut(&mut stored)
                .push(new_process_exclusion_rule(PATH));
            let mut fixture = Fixture(Editor::default(), SettingsEditor::with_settings(stored));
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rule test surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            context.frame(&mut surface, &mut fixture);
            let tree = context.accessibility();
            let table = tree
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == Role::Table)
                        .then(|| node.bounds())
                        .flatten()
                })
                .expect("priority rule table is visible");
            assert_eq!(
                tree.nodes
                    .iter()
                    .filter(|(_, node)| {
                        node.role() == Role::Button
                            && node.label().is_some_and(|label| label.contains(PATH))
                    })
                    .count(),
                3,
            );
            let value = |fixture: &Fixture| {
                Kind::Process.rule_value(&Kind::Process.rules(&fixture.1)[0], Tier::Focus)
            };
            let initial = value(&fixture);
            let updated = Value::Process(ProcessPrioritySetting::BelowNormal);
            let focus = Tier::Focus.label();
            let reading = format!("{focus} · {PATH} · {}", priority_label(initial));
            for confirm in [false, true] {
                click(&mut context, Role::Button, &reading);
                context.frame(&mut surface, &mut fixture);
                click(&mut context, Role::ComboBox, &focus);
                context.frame(&mut surface, &mut fixture);
                click(&mut context, Role::ListBoxOption, &priority_label(updated));
                context.frame(&mut surface, &mut fixture);
                assert_eq!(value(&fixture), initial);
                assert!(!fixture.1.has_unsaved_changes());
                if confirm {
                    click(&mut context, Role::Button, &t!("common.done"));
                } else {
                    context.input.push_key(Key::Escape);
                }
                context.frame(&mut surface, &mut fixture);
                assert_eq!(value(&fixture), if confirm { updated } else { initial });
            }
            assert_eq!(
                Kind::Process
                    .rule_value(&Kind::Process.rules(fixture.1.persisted())[0], Tier::Focus),
                initial
            );
            if width < 884.0 {
                context.input.pointer = Some((width * 0.5, ((table.y0 + table.y1) * 0.5) as f32));
                context.input.scroll_x = 884.0;
                context.frame(&mut surface, &mut fixture);
            }
            let remove = t!("common.remove");
            let bounds = context
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.role() == Role::Button && node.label() == Some(remove.as_ref()))
                        .then(|| node.bounds())
                        .flatten()
                })
                .expect("remove action is reachable");
            assert!(bounds.x1 <= f64::from(width));
            assert_eq!(bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
            context.input.pointer = Some((
                ((bounds.x0 + bounds.x1) * 0.5) as f32,
                ((bounds.y0 + bounds.y1) * 0.5) as f32,
            ));
            context.input.pressed = true;
            context.frame(&mut surface, &mut fixture);
            context.input.released = true;
            context.frame(&mut surface, &mut fixture);
            assert!(Kind::Process.rules(&fixture.1).is_empty());
            assert!(fixture.1.has_unsaved_changes());
        }
    }
}
