use super::rule_table;
use super::settings_pages::{setting_row, settings_card, settings_section, toggle_card};
use super::watchdog::{rule_enabled, rule_identity, rule_remove, PathField};
use crate::application::efficiency_mode;
use crate::application::navigation::Page;
use crate::application::priority_control::{self, Kind, Message, Tier, Value};
use crate::application::process_rules::picked_path_input;
use crate::application::SettingsEditor;
use crate::config::{
    ProcessGpuPrioritySetting, ProcessIoPrioritySetting, ProcessPrioritySetting, ProcessRuleMode,
    ProcessThreadPrioritySetting,
};
use cpui::{Align, TableColumn, TableRow, Ui};
use rust_i18n::t;
use std::collections::HashMap;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Setup,
    Rules,
}

#[derive(Default)]
pub(super) struct Editor {
    tabs: HashMap<Page, Tab>,
    priority: priority_control::Editor,
    efficiency: efficiency_mode::Editor,
    path: PathField,
    page: Option<Page>,
}

impl Editor {
    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, compact: bool) {
        super::editor_tabs(
            ui,
            self.tabs.entry(page).or_default(),
            &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Rules, t!("common.rules")),
            ],
            compact,
        );
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, page: Page, settings: &mut SettingsEditor) {
        if self.page != Some(page) {
            self.page = Some(page);
            self.reset_drafts();
        }
        let tab = self.tabs.get(&page).copied().unwrap_or_default();
        let kind = match page {
            Page::ProcessPriority => Kind::Process,
            Page::ThreadPriority => Kind::Thread,
            Page::IoPriority => Kind::Io,
            Page::GpuPriority => Kind::Gpu,
            Page::MemoryPriority => Kind::Memory,
            Page::DynamicPriorityBoost => Kind::DynamicBoost,
            Page::EfficiencyMode => {
                self.efficiency_view(ui, settings, tab);
                return;
            }
            _ => return,
        };
        match tab {
            Tab::Setup => self.priority_setup(ui, kind, settings),
            Tab::Rules => self.priority_rules(ui, kind, settings),
        }
    }

    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
    }

    fn priority_setup(&mut self, ui: &mut Ui<'_>, kind: Kind, settings: &mut SettingsEditor) {
        let mut enabled = kind.enabled(settings);
        toggle_card(
            ui,
            &mut enabled,
            &t!(format!("{}.enable", kind.key())),
            None,
        );
        if enabled != kind.enabled(settings) {
            self.priority
                .update(settings, kind, Message::Enabled(enabled));
        }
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
                        self.priority
                            .update(settings, kind, Message::Detection(tier, detected));
                    }
                    ui.separator();
                }
                let mut value = kind.value(settings, tier);
                if setting_select(ui, &tier_setting(tier, &setting), &mut value, &choices) {
                    self.priority
                        .update(settings, kind, Message::Default(tier, value));
                }
                if let Some(mut preserve) = kind.preserve(settings, tier) {
                    ui.separator();
                    let key = match tier {
                        Tier::Focus => "common.preserve_foreground_priority",
                        Tier::VisibleWindow => "common.preserve_visible_window_priority",
                        Tier::Background => "common.preserve_background_priority",
                    };
                    if priority_switch(ui, key, &mut preserve) {
                        self.priority
                            .update(settings, kind, Message::Preserve(tier, preserve));
                    }
                }
                if let Some(protection) = tier.child_protection() {
                    ui.separator();
                    let mut current = protection.enabled(kind.child_protection(settings));
                    if priority_switch(ui, "priority_control.protect_child_processes", &mut current)
                    {
                        self.priority.update(
                            settings,
                            kind,
                            Message::ProtectChildren(protection, current),
                        );
                    }
                }
            });
        }
    }

    fn priority_rules(&mut self, ui: &mut Ui<'_>, kind: Kind, settings: &mut SettingsEditor) {
        settings_card(ui).children(|ui| {
            ui.text(t!("priority_control.custom_rules_help")).muted();
            if let Some(path) = self.path.add_guarded(
                ui,
                "common.add_rule",
                &settings.advanced.process_guard,
                |path| kind.can_add(settings, path),
            ) {
                self.priority.path = picked_path_input(path);
                self.priority.update(settings, kind, Message::Add);
                self.path.text.clear();
            }
        });
        let choices: Vec<_> = kind
            .choices(settings.advanced.expose_all_priority_values)
            .into_iter()
            .map(|value| (value, priority_label(value)))
            .collect();
        let mut remove = None;
        policy_table(ui, kind.rules(settings).len(), |row, index| {
            let rule = kind.rules(settings)[index].clone();
            let mut enabled = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut enabled));
            if enabled != rule.enabled {
                self.priority
                    .update(settings, kind, Message::RuleEnabled(index, enabled));
            }
            row.cell(|ui| rule_identity(ui, &rule.executable_path));
            for tier in Tier::ALL {
                let mut value = kind.rule_value(&rule, tier);
                if row.cell(|ui| rule_select(ui, tier, &mut value, &choices, &rule.executable_path))
                {
                    self.priority
                        .update(settings, kind, Message::RuleValue(index, tier, value));
                }
            }
            if row.cell(rule_remove) {
                remove = Some(rule.executable_path);
            }
        });
        if let Some(path) = remove {
            self.priority.update(settings, kind, Message::Remove(path));
        }
    }

    fn efficiency_view(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor, tab: Tab) {
        use efficiency_mode::Message;
        if tab == Tab::Rules {
            self.efficiency_rules(ui, settings);
            return;
        }
        let mut enabled = settings.efficiency_mode.enabled;
        toggle_card(ui, &mut enabled, &t!("efficiency_mode.enable"), None);
        if enabled != settings.efficiency_mode.enabled {
            self.efficiency.update(settings, Message::Enabled(enabled));
        }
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
                        self.efficiency
                            .update(settings, Message::Detection(tier, detection));
                    }
                    ui.separator();
                }
                if setting_select(
                    ui,
                    &tier_setting(tier, &t!("efficiency_mode.tier_setting")),
                    &mut value,
                    &choices,
                ) {
                    self.efficiency
                        .update(settings, Message::Default(tier, value));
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
                        self.efficiency
                            .update(settings, Message::ProtectChildren(protection, protected));
                    }
                }
            });
        }
    }

    fn efficiency_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        use efficiency_mode::Message;
        settings_card(ui).children(|ui| {
            ui.text(t!("efficiency_mode.custom_rules_help")).muted();
            if let Some(path) = self.path.add_guarded(
                ui,
                "common.add_rule",
                &settings.advanced.process_guard,
                |path| efficiency_mode::can_add(settings, path),
            ) {
                self.efficiency.path = picked_path_input(path);
                self.efficiency.update(settings, Message::Add);
                self.path.text.clear();
            }
        });
        let choices = ProcessRuleMode::ALL.map(|mode| {
            let label = match mode {
                ProcessRuleMode::Default => "common.default",
                ProcessRuleMode::Enabled => "common.enabled",
                ProcessRuleMode::Disabled => "common.disabled",
            };
            (mode, t!(label))
        });
        let mut remove = None;
        policy_table(
            ui,
            settings.efficiency_mode.custom_rules.len(),
            |row, index| {
                let rule = settings.efficiency_mode.custom_rules[index].clone();
                let mut enabled = rule.enabled;
                row.cell(|ui| rule_enabled(ui, &mut enabled));
                if enabled != rule.enabled {
                    self.efficiency
                        .update(settings, Message::RuleEnabled(index, enabled));
                }
                row.cell(|ui| rule_identity(ui, &rule.executable_path));
                for tier in Tier::ALL {
                    let mut value = efficiency_mode::rule_mode(&rule, tier);
                    if row.cell(|ui| {
                        rule_select(ui, tier, &mut value, &choices, &rule.executable_path)
                    }) {
                        self.efficiency
                            .update(settings, Message::RuleMode(index, tier, value));
                    }
                }
                if row.cell(rule_remove) {
                    remove = Some(rule.executable_path);
                }
            },
        );
        if let Some(path) = remove {
            self.efficiency.update(settings, Message::Remove(path));
        }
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
    rows: usize,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    if rows == 0 {
        ui.text(t!("common.no_custom_rules")).muted();
        return;
    }
    let enabled = t!("common.enable");
    let app = t!("process_list.app_name");
    let [focus, window, background] = Tier::ALL.map(Tier::label);
    let actions = t!("common.actions");
    let columns = [
        TableColumn::new(&enabled).w(64).align(Align::Center),
        TableColumn::new(&app),
        TableColumn::new(&focus).w(160),
        TableColumn::new(&window).w(160),
        TableColumn::new(&background).w(160),
        TableColumn::new(&actions).w(80).align(Align::Center),
    ];
    rule_table(ui, &columns, rows, 884, 50, render);
}

fn rule_select<V: Clone + PartialEq, L: std::fmt::Display>(
    ui: &mut Ui<'_>,
    tier: Tier,
    value: &mut V,
    choices: &[(V, L)],
    path: &str,
) -> bool {
    ui.select(value, choices)
        .w_fill()
        .aria_label(format!("{} · {path}", t!(tier.label_key())))
        .changed()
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
    setting_row(ui, &label, None, |ui| {
        ui.switch(value, "").aria_label(&label).changed()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::process_rules::new_process_exclusion_rule, config::Settings};
    use cpui::{accesskit::Role, App, Context, Offscreen, Theme};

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
            let mut context = Context::new(Theme::dark());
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
                        node.role() == Role::ComboBox
                            && node.label().is_some_and(|label| label.contains(PATH))
                    })
                    .count(),
                3,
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
