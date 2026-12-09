use super::rule_picker::PathField;
use super::table::{
    app_rule_table, quick_edit_popover, quick_edit_trigger, rule_enabled, rule_remove,
    rule_toolbar, table_fill_width, ExecutableIcons, TableRows, TableSortKey,
};
use super::widgets::{setting_row, settings_card, settings_section, toggle_card};
use crate::application::efficiency_mode;
use crate::application::navigation::Page;
use crate::application::priority_control::{self, Kind, Message, Tier, Value};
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
}

#[derive(Default)]
pub(super) struct Editor {
    tabs: HashMap<Page, Tab>,
    path: PathField,
    page: Option<Page>,
}

impl Editor {
    fn tab(&self, page: Page) -> Tab {
        self.tabs.get(&page).copied().unwrap_or_default()
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, compact: bool) {
        super::widgets::editor_tabs(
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
        let tab = self.tab(page);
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
            Tab::Setup => Self::priority_setup(ui, kind, settings),
            Tab::Rules => self.priority_rules(ui, kind, settings),
        }
    }

    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
    }

    fn priority_setup(ui: &mut Ui<'_>, kind: Kind, settings: &mut SettingsEditor) {
        let mut enabled = kind.enabled(settings);
        toggle_card(
            ui,
            &mut enabled,
            &t!(format!("{}.enable", kind.key())),
            None,
        );
        if enabled != kind.enabled(settings) {
            priority_control::update(settings, kind, Message::Enabled(enabled));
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
                        priority_control::update(
                            settings,
                            kind,
                            Message::Detection(tier, detected),
                        );
                    }
                    ui.separator();
                }
                let mut value = kind.value(settings, tier);
                if setting_select(ui, &tier_setting(tier, &setting), &mut value, &choices) {
                    priority_control::update(settings, kind, Message::Default(tier, value));
                }
                if let Some(mut preserve) = kind.preserve(settings, tier) {
                    ui.separator();
                    let key = match tier {
                        Tier::Focus => "common.preserve_foreground_priority",
                        Tier::VisibleWindow => "common.preserve_visible_window_priority",
                        Tier::Background => "common.preserve_background_priority",
                    };
                    if priority_switch(ui, key, &mut preserve) {
                        priority_control::update(settings, kind, Message::Preserve(tier, preserve));
                    }
                }
                if let Some(protection) = tier.child_protection() {
                    ui.separator();
                    let mut current = protection.enabled(kind.child_protection(settings));
                    if priority_switch(ui, "priority_control.protect_child_processes", &mut current)
                    {
                        priority_control::update(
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
            let rule = kind.rules(settings)[index].clone();
            let mut enabled = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut enabled));
            if enabled != rule.enabled {
                priority_control::update(settings, kind, Message::RuleEnabled(index, enabled));
            }
            row.cell(|ui| icons.target(ui, &rule.selector));
            for tier in Tier::ALL {
                let current = kind.rule_value(&rule, tier);
                if let Some(value) = row.cell(|ui| {
                    rule_select(
                        ui,
                        tier,
                        (current, &priority_label(current)),
                        &choices,
                        &rule.selector,
                        &default_help,
                    )
                }) {
                    priority_control::update(
                        settings,
                        kind,
                        Message::RuleValue(index, tier, value),
                    );
                }
            }
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
        if let Some(index) = remove {
            priority_control::update(settings, kind, Message::Remove(index));
        }
        if let Some(target) = self.path.add_rule_dialog(
            ui,
            add,
            false,
            Some(&settings.advanced.process_guard),
            |target| kind.can_add(settings, target),
        ) {
            priority_control::update(settings, kind, Message::Add(target));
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
            efficiency_mode::update(settings, Message::Enabled(enabled));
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
                        efficiency_mode::update(settings, Message::Detection(tier, detection));
                    }
                    ui.separator();
                }
                if setting_select(
                    ui,
                    &tier_setting(tier, &t!("efficiency_mode.tier_setting")),
                    &mut value,
                    &choices,
                ) {
                    efficiency_mode::update(settings, Message::Default(tier, value));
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
                        efficiency_mode::update(
                            settings,
                            Message::ProtectChildren(protection, protected),
                        );
                    }
                }
            });
        }
    }

    fn efficiency_rules(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        use efficiency_mode::Message;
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
            let rule = settings.efficiency_mode.custom_rules[index].clone();
            let mut enabled = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut enabled));
            if enabled != rule.enabled {
                efficiency_mode::update(settings, Message::RuleEnabled(index, enabled));
            }
            row.cell(|ui| icons.target(ui, &rule.selector));
            for tier in Tier::ALL {
                let current = efficiency_mode::rule_mode(&rule, tier);
                if let Some(value) = row.cell(|ui| {
                    rule_select(
                        ui,
                        tier,
                        (current, &choices[current as usize].1),
                        &choices,
                        &rule.selector,
                        &default_help,
                    )
                }) {
                    efficiency_mode::update(settings, Message::RuleMode(index, tier, value));
                }
            }
            if row.cell(rule_remove) {
                remove = Some(index);
            }
        });
        if let Some(index) = remove {
            efficiency_mode::update(settings, Message::Remove(index));
        }
        if let Some(target) = self.path.add_rule_dialog(
            ui,
            add,
            false,
            Some(&settings.advanced.process_guard),
            |target| efficiency_mode::can_add(settings, target),
        ) {
            efficiency_mode::update(settings, Message::Add(target));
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
    rows: TableRows,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize, &mut ExecutableIcons),
) {
    let enabled = t!("common.enable");
    let app = t!("process_list.app_name");
    let [focus, window, background] = Tier::ALL.map(Tier::label);
    let actions = t!("common.actions");
    let columns = [
        TableColumn::new(&enabled)
            .sortable()
            .w(64)
            .align(Align::Center),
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
    tier: Tier,
    (current, reading): (V, &str),
    choices: &[(V, L)],
    target: &ExecutableSelector,
    default_help: &str,
) -> Option<V> {
    let label = tier.label();
    ui.key((target, tier.label_key()), |ui| {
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
    setting_row(ui, &label, None, |ui| {
        ui.switch(value, "").aria_label(&label).changed()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{application::process_rules::new_process_exclusion_rule, config::Settings};
    use cpui::{
        accesskit::{Action, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
    };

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
            let click = |context: &mut Context, role, label: &str| {
                let (target_node, _) = context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == role && node.label() == Some(label))
                    .unwrap_or_else(|| panic!("visible {label}"));
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node,
                    data: None,
                }));
            };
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
