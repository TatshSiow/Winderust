use crate::application::process_rules::executable_identity;
use cpui::{Align, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        cpu_limiter_status::{active_affinity_label, active_limit_label, rule_status},
        navigation::Page,
        process_rules::{can_add_cpu_limiter_target, new_cpu_limiter_rule},
        SettingsEditor,
    },
    config::{
        CpuAllocationPreset, CpuLimiterAffinityLimit, CpuLimiterRule, CpuLimiterSettings,
        ExecutableSelector, PowerSourceProfile, ProcessRuleMode,
    },
    cpu_topology::CpuTopology,
    features::cpu_control::cpu_limiter::CpuLimiterSnapshot,
};

use super::super::{
    inputs::restrict_unsigned,
    table::{
        app_rule_table, quick_edit_popover, quick_edit_trigger, rule_actions, rule_checkbox_column,
        rule_enabled, rule_target, rule_toolbar, table_fill_width, TableSortKey,
    },
    widgets::{
        confirmation_footer, rule_editor_body_height, rule_editor_buttons, rule_editor_tabs,
        setting_row, settings_card, settings_heading, stateful_dialog, toggle_card,
    },
};
use super::{
    all_processors, cpu_dialog_body_height, modal_open, numeric_setting, percentage_setting,
    processor_picker_with_open, profile_index, select, status_badge, switch, valid_selection,
    Editor, LimitDrafts, Tab,
};

pub(super) const LIMITER_EDIT: &str = "cpui-cpu-limiter-rule";
const LIMITER_RULES_WIDTH: i32 = 1198;

pub(super) struct LimiterEdit {
    rule: CpuLimiterRule,
    numbers: LimitDrafts,
    scope: LimiterEditScope,
    tab: LimiterTab,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LimiterEditScope {
    Add,
    Rule,
    Affinity,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LimiterTab {
    Settings,
    Limits,
}

impl LimiterEdit {
    fn new(rule: CpuLimiterRule, scope: LimiterEditScope) -> Self {
        Self {
            rule,
            scope,
            numbers: LimitDrafts::new(),
            tab: LimiterTab::Settings,
        }
    }
}

impl Editor {
    pub(super) fn limiter(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &CpuLimiterSnapshot,
    ) {
        if self.tab(Page::CpuLimiter) == Tab::Setup {
            let mut enabled = settings.cpu_limiter.enabled;
            toggle_card(
                ui,
                &mut enabled,
                &t!("cpu_limiter.enable"),
                Some(&t!("cpu_limiter.enable_help")),
            );
            if enabled != settings.cpu_limiter.enabled {
                settings.cpu_limiter.enabled = enabled;
            }
            settings_heading(ui, &t!("cpu_limiter.cpu_time"));
            ui.text(t!("cpu_limiter.cpu_time_defaults_help")).muted();
            let mut limits = [
                settings.cpu_limiter.focus_allowed_cpu_time_percent,
                settings.cpu_limiter.visible_window_allowed_cpu_time_percent,
                settings.cpu_limiter.background_allowed_cpu_time_percent,
            ];
            let mut changed = false;
            let drafts = &mut self.limiter_numbers[profile_index(settings)];
            for (key, limit) in LIMIT_LABELS.into_iter().zip(&mut limits) {
                changed |=
                    settings_card(ui).children(|ui| cpu_time_limit(ui, key, limit, Some(drafts)));
            }
            if changed {
                [
                    settings.cpu_limiter.focus_allowed_cpu_time_percent,
                    settings.cpu_limiter.visible_window_allowed_cpu_time_percent,
                    settings.cpu_limiter.background_allowed_cpu_time_percent,
                ] = limits;
            }
            if !drafts.is_empty() {
                ui.alert(t!("cpu_limiter.invalid_limit")).danger();
            }
            return;
        }
        let saved = settings.persisted();
        let source = settings.selected_power_source();
        let saved_profile = if source == PowerSourceProfile::OnBattery {
            saved.battery_profile()
        } else {
            saved
        };
        let enabled = saved.general.enabled && saved_profile.cpu_limiter.enabled;
        let current_status =
            (status.source == Some(source) || status.waiting_for_power_source).then_some(status);
        let rules = &settings.cpu_limiter.rules;
        let (matching_rows, add_rule) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let saved_rule = |rule: &CpuLimiterRule| {
            saved_profile.cpu_limiter.rules.iter().find(|saved| {
                saved
                    .selector
                    .same_target(&rule.selector, &executable_identity())
            })
        };
        let mut remove = None;
        let mut edit_rule = None;
        let mut updates = Vec::new();
        let [enable, status, app, method, focus, window, background, actions] = [
            "common.enable",
            "common.status",
            "process_list.app_name",
            "cpu_limiter.limit_method",
            "cpu_allocation.focus",
            "common.visible_window",
            "common.background_process",
            "common.actions",
        ]
        .map(|key| t!(key));
        let columns = [
            rule_checkbox_column(&enable, 64),
            TableColumn::new(&status).sortable().w(192),
            TableColumn::new(&app).sortable().w(table_fill_width(
                ui,
                LIMITER_RULES_WIDTH as f32,
                106.0,
            )),
            TableColumn::new(&method).sortable().w(160),
            TableColumn::new(&focus).sortable().w(160),
            TableColumn::new(&window).sortable().w(160),
            TableColumn::new(&background).sortable().w(160),
            TableColumn::new(&actions).w(86).align(Align::Center),
        ];
        let modes = limiter_modes();
        let state_key = |rule: &CpuLimiterRule| {
            saved_rule(rule).map_or("common.unknown", |rule| {
                rule_status(&saved_profile.cpu_limiter, rule, enabled, current_status)
            })
        };
        let matching_rows = matching_rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::text(t!(state_key(rule))),
                2 => TableSortKey::target(&rule.selector),
                3 => TableSortKey::number(rule.affinity_limit.is_some()),
                4..=6 if rule.affinity_limit.is_none() => {
                    let (mode, limit) = limiter_time_tiers(rule)[column - 4];
                    let cap = if mode == ProcessRuleMode::Enabled {
                        u64::from(limit)
                    } else {
                        0
                    };
                    TableSortKey::Numbers(mode as u64, cap, 0)
                }
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, matching_rows, 50, |row, index, icons| {
            let rule = &rules[index];
            let key = state_key(rule);
            let mut checked = rule.enabled;
            row.cell(|ui| rule_enabled(ui, &mut checked));
            row.cell(|ui| status_badge(ui, key, ""));
            row.cell(|ui| icons.target(ui, &rule.selector));
            let uses_affinity = rule.affinity_limit.is_some();
            let scope = row
                .cell(|ui| {
                    if uses_affinity {
                        quick_edit_trigger(
                            ui,
                            &method,
                            rule.selector.value(),
                            &t!("cpu_limiter.load_triggered_affinity"),
                        )
                        .clicked()
                    } else {
                        ui.text(t!("cpu_limiter.cpu_time")).truncate();
                        false
                    }
                })
                .then_some(LimiterEditScope::Affinity);
            let mut tiers = limiter_time_tiers(rule);
            for (key, tier) in LIMIT_LABELS.into_iter().zip(&mut tiers) {
                if let Some(next) = row.cell(|ui| {
                    if uses_affinity {
                        ui.text("—").muted();
                        return None;
                    }
                    cpu_time_quick_edit(ui, &rule.selector, key, source, *tier, &modes)
                }) {
                    *tier = next;
                }
            }
            if checked != rule.enabled || tiers != limiter_time_tiers(rule) {
                updates.push((index, checked, tiers));
            }
            let (edit, delete) = row.cell(rule_actions);
            if let Some(scope) = edit.then_some(LimiterEditScope::Rule).or(scope) {
                edit_rule = Some((rule.clone(), scope));
            }
            if delete {
                remove = Some(index);
            }
        });
        if let Some((rule, scope)) = edit_rule {
            self.load_topology(ui);
            self.limiter_edit = Some(LimiterEdit::new(rule, scope));
            ui.open_dialog(LIMITER_EDIT);
        }
        let guard = &settings.global().advanced.process_guard;
        if let Some(target) = self
            .path
            .add_rule_dialog(ui, add_rule, true, guard, |target| {
                can_add_cpu_limiter_target(&settings.cpu_limiter, guard, target)
            })
        {
            self.load_topology(ui);
            self.limiter_edit = Some(LimiterEdit::new(
                new_cpu_limiter_rule(target),
                LimiterEditScope::Add,
            ));
            ui.open_dialog(LIMITER_EDIT);
        }
        if let Some(LimiterEdit {
            rule: draft,
            numbers,
            scope,
            tab,
        }) = &mut self.limiter_edit
        {
            let topology = self
                .topology
                .as_ref()
                .and_then(|topology| topology.as_ref().ok());
            let presets = &settings.global().cpu_allocation_presets;
            let title = t!(match *scope {
                LimiterEditScope::Add => "common.add_rule",
                LimiterEditScope::Rule => "common.edit_rule",
                LimiterEditScope::Affinity => "cpu_limiter.load_triggered_affinity",
            });
            let (save, finished) = stateful_dialog(ui, LIMITER_EDIT, title, |ui, _| {
                rule_target(ui, &draft.selector);
                if *scope != LimiterEditScope::Affinity {
                    let affinity = draft.affinity_limit.is_some();
                    let tabs = [
                        (LimiterTab::Settings, t!("nav.settings")),
                        (LimiterTab::Limits, t!(limiter_method_label(affinity))),
                    ];
                    let height = rule_editor_body_height(ui);
                    let before_valid = limiter_valid(draft, topology, numbers);
                    rule_editor_tabs(
                        ui,
                        tab,
                        &tabs,
                        height,
                        |tab| *tab == LimiterTab::Limits && !before_valid,
                        |ui, tab| match tab {
                            LimiterTab::Settings => {
                                if *scope == LimiterEditScope::Rule {
                                    limiter_status(
                                        ui,
                                        &saved_profile.cpu_limiter,
                                        saved_rule(draft),
                                        enabled,
                                        current_status,
                                    );
                                }
                                switch(ui, "common.enabled", &mut draft.enabled);
                                if limiter_method(ui, draft, topology) {
                                    numbers.clear();
                                }
                            }
                            LimiterTab::Limits => {
                                ui.key(affinity, |ui| {
                                    limiter_values(
                                        ui,
                                        draft,
                                        topology,
                                        presets,
                                        Some(numbers),
                                        true,
                                    );
                                });
                            }
                        },
                    );
                    let valid = limiter_valid(draft, topology, numbers);
                    if valid != before_valid || affinity != draft.affinity_limit.is_some() {
                        ui.request_repaint();
                    }
                    return rule_editor_buttons(
                        ui,
                        LIMITER_EDIT,
                        valid,
                        *scope == LimiterEditScope::Rule,
                    );
                }
                let height = cpu_dialog_body_height(ui);
                ui.scroll().w_fill().h(height).gap(8).children(|ui| {
                    if draft.affinity_limit.is_some() {
                        settings_card(ui).children(|ui| {
                            limiter_values(ui, draft, topology, presets, Some(numbers), true);
                        });
                    }
                });
                let valid =
                    draft.affinity_limit.is_some() && limiter_valid(draft, topology, numbers);
                let (cancel, done) = confirmation_footer(ui, t!("common.done"), valid);
                if cancel || done {
                    ui.close_dialog(LIMITER_EDIT);
                }
                done
            });
            if save == Some(true) {
                if *scope == LimiterEditScope::Add {
                    settings.cpu_limiter.rules.push(draft.clone());
                } else if let Some(index) = rules.iter().position(|rule| {
                    rule.selector
                        .same_target(&draft.selector, &executable_identity())
                }) {
                    match *scope {
                        LimiterEditScope::Rule if rules[index] != *draft => {
                            settings.cpu_limiter.rules[index].clone_from(draft);
                        }
                        LimiterEditScope::Affinity
                            if rules[index].affinity_limit != draft.affinity_limit =>
                        {
                            settings.cpu_limiter.rules[index]
                                .affinity_limit
                                .clone_from(&draft.affinity_limit);
                        }
                        _ => {}
                    }
                }
            }
            if finished {
                self.limiter_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        for (index, checked, tiers) in updates {
            let rule = &mut settings.cpu_limiter.rules[index];
            rule.enabled = checked;
            for ((mode, limit), tier) in limiter_time_tiers_mut(rule).into_iter().zip(tiers) {
                (*mode, *limit) = tier;
            }
        }
        if let Some(index) = remove {
            settings.cpu_limiter.rules.remove(index);
        }
    }
}

const LIMIT_LABELS: [&str; 3] = [
    "cpu_limiter.focus_allowed_cpu_time",
    "cpu_limiter.visible_window_allowed_cpu_time",
    "cpu_limiter.background_allowed_cpu_time",
];

fn limiter_time_tiers(rule: &CpuLimiterRule) -> [(ProcessRuleMode, u8); 3] {
    [
        (rule.focus_mode, rule.focus_allowed_cpu_time_percent),
        (
            rule.visible_window_mode,
            rule.visible_window_allowed_cpu_time_percent,
        ),
        (
            rule.background_mode,
            rule.background_allowed_cpu_time_percent,
        ),
    ]
}

fn limiter_time_tiers_mut(rule: &mut CpuLimiterRule) -> [(&mut ProcessRuleMode, &mut u8); 3] {
    [
        (
            &mut rule.focus_mode,
            &mut rule.focus_allowed_cpu_time_percent,
        ),
        (
            &mut rule.visible_window_mode,
            &mut rule.visible_window_allowed_cpu_time_percent,
        ),
        (
            &mut rule.background_mode,
            &mut rule.background_allowed_cpu_time_percent,
        ),
    ]
}

fn limiter_modes() -> [(ProcessRuleMode, std::borrow::Cow<'static, str>); 3] {
    ProcessRuleMode::ALL.map(|mode| {
        let label = match mode {
            ProcessRuleMode::Default => "cpu_limiter.profile_limit",
            ProcessRuleMode::Enabled => "cpu_limiter.custom",
            ProcessRuleMode::Disabled => "cpu_limiter.no_time_cap",
        };
        (mode, t!(label))
    })
}

fn cpu_time_quick_edit(
    ui: &mut Ui<'_>,
    selector: &ExecutableSelector,
    key: &'static str,
    source: PowerSourceProfile,
    (mode, limit): (ProcessRuleMode, u8),
    modes: &[(ProcessRuleMode, std::borrow::Cow<'static, str>); 3],
) -> Option<(ProcessRuleMode, u8)> {
    ui.key((selector, key, source as u8), |ui| {
        let label = t!(key);
        let reading = if mode == ProcessRuleMode::Enabled {
            format!("{limit}%").into()
        } else {
            modes[mode as usize].1.clone()
        };
        let trigger = quick_edit_trigger(ui, &label, selector.value(), &reading);
        quick_edit_popover(ui, &trigger, |ui| {
            let initial = || (mode, limit.to_string());
            let (mut mode, mut text) = ui.local("limit", initial);
            ui.text(&label).font_medium();
            ui.select(&mut mode, modes).w_fill().aria_label(&label);
            let limit = if mode == ProcessRuleMode::Enabled {
                let label = format!("{label} (%)");
                let range = 1..=100;
                setting_row(ui, &label, None, |ui| {
                    restrict_unsigned(ui, &mut text, &range, |ui, raw| {
                        ui.text_input(raw).w(90).aria_label(&label).response()
                    });
                });
                let value = text.parse().ok().filter(|number| range.contains(number));
                if value.is_none() {
                    ui.alert(t!("cpu_limiter.invalid_limit")).danger();
                }
                value
            } else {
                Some(limit)
            };
            ui.local_mut("limit", initial, |draft| *draft = (mode, text));
            limit.map(|limit| (mode, limit))
        })
    })
}

fn limiter_status(
    ui: &mut Ui<'_>,
    settings: &CpuLimiterSettings,
    rule: Option<&CpuLimiterRule>,
    enabled: bool,
    status: Option<&CpuLimiterSnapshot>,
) {
    let key = rule.map_or("common.unknown", |rule| {
        rule_status(settings, rule, enabled, status)
    });
    ui.text(t!(key)).muted();
    let Some((rule, status)) = rule.zip(status).filter(|_| key == "common.applied") else {
        return;
    };
    let (label, value) = if rule.affinity_limit.is_some() {
        (
            "cpu_limiter.active_processors",
            active_affinity_label(settings, rule, status),
        )
    } else {
        (
            "cpu_limiter.active_target",
            active_limit_label(settings, rule, status),
        )
    };
    if let Some(value) = value {
        ui.text(format!("{} · {value}", t!(label))).muted();
    }
}

pub(in crate::ui) fn limiter_rule(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
) -> bool {
    let mut changed = switch(ui, "common.enabled", &mut rule.enabled);
    changed |= limiter_method(ui, rule, topology);
    changed |= limiter_values(ui, rule, topology, presets, None, false);
    changed
}

fn limiter_method_label(affinity: bool) -> &'static str {
    if affinity {
        "cpu_limiter.load_triggered_affinity"
    } else {
        "cpu_limiter.cpu_time"
    }
}

fn limiter_method(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    topology: Option<&CpuTopology>,
) -> bool {
    let had_affinity = rule.affinity_limit.is_some();
    let mut affinity = had_affinity;
    let methods = [false, true].map(|affinity| (affinity, t!(limiter_method_label(affinity))));
    if select(ui, "cpu_limiter.limit_method", &mut affinity, &methods) {
        if affinity {
            if let Some(selection) = topology.and_then(|topology| all_processors(topology, true)) {
                rule.affinity_limit = Some(CpuLimiterAffinityLimit {
                    selection,
                    ..CpuLimiterAffinityLimit::default()
                });
            }
        } else {
            rule.affinity_limit = None;
        }
    }
    ui.text(t!("cpu_limiter.limit_method_help"))
        .muted()
        .w_fill();
    had_affinity != rule.affinity_limit.is_some()
}

fn limiter_time_fields(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    mut numbers: Option<&mut LimitDrafts>,
) -> bool {
    ui.text(t!("cpu_limiter.cpu_time_scope_help")).muted();
    let choices = limiter_modes();
    let mut changed = false;
    for (key, (mode, limit)) in LIMIT_LABELS.into_iter().zip(limiter_time_tiers_mut(rule)) {
        changed |= select(ui, key, mode, &choices);
        if *mode == ProcessRuleMode::Enabled {
            changed |= cpu_time_limit(ui, key, limit, numbers.as_deref_mut());
        } else if let Some(numbers) = numbers.as_mut() {
            numbers.remove(key);
        }
    }
    changed
}

fn limiter_valid(
    rule: &CpuLimiterRule,
    topology: Option<&CpuTopology>,
    numbers: &LimitDrafts,
) -> bool {
    numbers.is_empty()
        && rule.affinity_limit.as_ref().map_or_else(
            || rule.has_valid_allowed_cpu_time(),
            |limit| {
                limit.is_valid()
                    && topology
                        .is_some_and(|topology| valid_selection(&limit.selection, topology, true))
            },
        )
}

fn limiter_values(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
    mut numbers: Option<&mut LimitDrafts>,
    initially_open: bool,
) -> bool {
    let affinity = rule.affinity_limit.is_some();
    let changed = if let Some(limit) = &mut rule.affinity_limit {
        limiter_affinity_fields(
            ui,
            limit,
            topology,
            presets,
            numbers.as_deref_mut(),
            initially_open,
        )
    } else {
        limiter_time_fields(ui, rule, numbers.as_deref_mut())
    };
    if numbers.is_some_and(|numbers| !numbers.is_empty()) {
        ui.alert(t!(if affinity {
            "cpu_limiter.invalid_affinity_trigger"
        } else {
            "cpu_limiter.invalid_limit"
        }))
        .danger();
    }
    changed
}

fn limiter_affinity_fields(
    ui: &mut Ui<'_>,
    limit: &mut CpuLimiterAffinityLimit,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
    mut numbers: Option<&mut LimitDrafts>,
    initially_open: bool,
) -> bool {
    let mut changed = percentage_setting(
        ui,
        "cpu_limiter.affinity_trigger",
        &t!("cpu_limiter.affinity_trigger"),
        &mut limit.trigger_percent,
        CpuLimiterAffinityLimit::TRIGGER_RANGE,
        numbers.as_deref_mut(),
    );
    ui.text(t!("cpu_limiter.affinity_trigger_help")).muted();
    changed |= numeric_setting(
        ui,
        "cpu_limiter.affinity_sustain",
        &mut limit.sustain_seconds,
        CpuLimiterAffinityLimit::SUSTAIN_RANGE,
        numbers,
    );
    ui.text(t!("cpu_limiter.affinity_processors_help")).muted();
    changed |= processor_picker_with_open(
        ui,
        &mut limit.selection,
        topology,
        true,
        presets,
        initially_open,
    );
    if let Some(topology) =
        topology.filter(|topology| valid_selection(&limit.selection, topology, true))
    {
        let count = limit.selection.processors().len();
        let total = topology
            .processors()
            .iter()
            .filter(|processor| processor.id.group == 0)
            .count();
        ui.text(t!(
            "cpu_limiter.affinity_selected_count",
            count = count,
            total = total
        ))
        .muted();
        if count == total {
            ui.alert(t!("cpu_limiter.affinity_all_selected"))
                .tone(Tone::Warning);
        } else {
            ui.text(t!(
                "cpu_limiter.affinity_preview",
                trigger = limit.trigger_percent,
                duration = limit.sustain_seconds,
                count = count,
                total = total
            ))
            .muted()
            .w_fill();
        }
    }
    changed
}

fn cpu_time_limit(
    ui: &mut Ui<'_>,
    key: &'static str,
    value: &mut u8,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    percentage_setting(ui, key, &t!(key), value, 1..=100, numbers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Settings, cpu_topology::CpuSelection};
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::super::tests::{compact_dialog_geometry, invoke};

    #[test]
    fn limiter_rule_toolbar_and_table_keep_dialog_edits_isolated() {
        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0
                    .limiter(ui, &mut self.1, &CpuLimiterSnapshot::default());
            }
        }

        for width in [560.0, 1400.0] {
            let mut settings = Settings::default();
            let other = new_cpu_limiter_rule(r"C:\Apps\other.exe".into());
            let path = r"C:\Apps\limit.exe";
            let mut rule = new_cpu_limiter_rule(path.into());
            rule.focus_mode = ProcessRuleMode::Enabled;
            rule.focus_allowed_cpu_time_percent = 90;
            settings.cpu_limiter.rules = vec![other.clone(), rule];
            let mut editor = Editor::default();
            editor.tabs.insert(Page::CpuLimiter, Tab::Rules);
            editor.topology = Some(Ok(crate::cpu_topology::test_topology()));
            let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings));
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            context.frame(&mut surface, &mut fixture);
            let search = t!("common.search_rules");
            let add = t!("common.add_rule");
            let tree = context.accessibility();
            let bounds = |role, label: &str| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.role() == role && node.label() == Some(label))
                    .and_then(|(_, node)| node.bounds())
                    .unwrap_or_else(|| panic!("visible {label}"))
            };
            let search_bounds = bounds(Role::TextInput, &search);
            let add_bounds = bounds(Role::Button, &add);
            assert!(search_bounds.x1 < add_bounds.x0);
            assert!(search_bounds.y0 < add_bounds.y1 && add_bounds.y0 < search_bounds.y1);
            let path_search = t!("common.search_running_apps");
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(path_search.as_ref())
            }));

            invoke(&mut context, Role::Button, &add);
            context.frame(&mut surface, &mut fixture);
            let (field, _) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(path_search.as_ref())
                })
                .expect("running-app search field");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: field,
                data: Some(ActionData::Value(r"C:\Apps\untitled.exe".into())),
            }));
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::Button, &t!("common.continue"));
            context.frame(&mut surface, &mut fixture);
            assert!(matches!(
                fixture.0.limiter_edit.as_ref().unwrap().scope,
                LimiterEditScope::Add
            ));
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Tab && node.label() == Some(&t!("cpu_limiter.cpu_time"))
            }));
            assert_eq!(fixture.1.cpu_limiter.rules.len(), 2);
            invoke(&mut context, Role::Button, &t!("common.cancel"));
            context.frame(&mut surface, &mut fixture);
            assert!(!fixture.1.has_unsaved_changes());

            let tree = context.accessibility();
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(path_search.as_ref())
            }));
            let (search_id, _) = tree
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(search.as_ref())
                })
                .expect("rule search field");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: search_id,
                data: Some(ActionData::Value("LIMIT.EXE".into())),
            }));
            context.frame(&mut surface, &mut fixture);
            let table = context
                .accessibility()
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Table)
                .and_then(|(_, node)| node.bounds())
                .expect("CPU Limiter rules table");
            if width < LIMITER_RULES_WIDTH as f32 {
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = LIMITER_RULES_WIDTH as f32;
                context.frame(&mut surface, &mut fixture);
            }
            for save in [false, true] {
                invoke(&mut context, Role::Button, &t!("common.edit"));
                context.frame(&mut surface, &mut fixture);
                assert!(fixture.0.editor_open());
                let geometry = compact_dialog_geometry(&context);
                let draft = fixture
                    .0
                    .limiter_edit
                    .as_ref()
                    .expect("CPU Limiter rule draft");
                assert_eq!(draft.rule.selector.value(), path);
                invoke(&mut context, Role::Switch, &t!("common.enabled"));
                context.frame(&mut surface, &mut fixture);
                assert!(!fixture.0.limiter_edit.as_ref().unwrap().rule.enabled);
                assert!(fixture.1.cpu_limiter.rules[1].enabled);
                if !save {
                    for (label, affinity) in [
                        ("cpu_limiter.load_triggered_affinity", true),
                        ("cpu_limiter.cpu_time", false),
                    ] {
                        invoke(
                            &mut context,
                            Role::ComboBox,
                            &t!("cpu_limiter.limit_method"),
                        );
                        context.frame(&mut surface, &mut fixture);
                        invoke(&mut context, Role::ListBoxOption, &t!(label));
                        context.frame(&mut surface, &mut fixture);
                        assert_eq!(
                            fixture
                                .0
                                .limiter_edit
                                .as_ref()
                                .unwrap()
                                .rule
                                .affinity_limit
                                .is_some(),
                            affinity
                        );
                        assert_eq!(compact_dialog_geometry(&context), geometry);
                    }
                }
                let label = format!("{} (%)", t!("cpu_limiter.focus_allowed_cpu_time"));
                invoke(&mut context, Role::Tab, &t!("cpu_limiter.cpu_time"));
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                for (raw, displayed, valid) in [
                    ("abc", "90", true),
                    ("0", "1", true),
                    ("", "", false),
                    ("101", "100", true),
                    ("57", "57", true),
                ] {
                    let tree = context.accessibility();
                    let (id, _) = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::SpinButton && node.label() == Some(&label)
                        })
                        .expect("CPU time draft input");
                    assert!(context.accessibility_action(ActionRequest {
                        action: Action::SetValue,
                        target_tree: TreeId::ROOT,
                        target_node: *id,
                        data: Some(ActionData::Value(raw.into())),
                    }));
                    context.frame(&mut surface, &mut fixture);
                    if raw != displayed {
                        context.frame(&mut surface, &mut fixture);
                    }
                    let tree = context.accessibility();
                    let save_label = t!("common.save");
                    let (_, save_button) = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::Button && node.label() == Some(save_label.as_ref())
                        })
                        .expect("CPU Limiter rule Save button");
                    assert_eq!(save_button.is_disabled(), !valid);
                    assert_eq!(compact_dialog_geometry(&context), geometry);
                    assert!(tree.nodes.iter().any(|(_, node)| {
                        node.role() == Role::SpinButton
                            && node.label() == Some(&label)
                            && node.value() == Some(displayed)
                    }));
                    assert_eq!(
                        fixture.1.cpu_limiter.rules[1].focus_allowed_cpu_time_percent,
                        90
                    );
                    if !valid {
                        invoke(&mut context, Role::Tab, &t!("nav.settings"));
                        context.frame(&mut surface, &mut fixture);
                        assert_eq!(compact_dialog_geometry(&context), geometry);
                        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                            node.role() == Role::Button
                                && node.label() == Some(&save_label)
                                && node.is_disabled()
                        }));
                        let limit_tab =
                            crate::ui::widgets::tab_label(t!("cpu_limiter.cpu_time"), true);
                        invoke(&mut context, Role::Tab, &limit_tab);
                        context.frame(&mut surface, &mut fixture);
                    }
                }
                let command = if save {
                    t!("common.save")
                } else {
                    t!("common.cancel")
                };
                invoke(&mut context, Role::Button, &command);
                context.frame(&mut surface, &mut fixture);
                assert!(!fixture.0.editor_open());
                assert_eq!(fixture.1.cpu_limiter.rules[1].enabled, !save);
                assert_eq!(
                    fixture.1.cpu_limiter.rules[1].focus_allowed_cpu_time_percent,
                    if save { 57 } else { 90 }
                );
            }
            let label = format!("{} · {path} · 57%", t!(LIMIT_LABELS[0]));
            invoke(&mut context, Role::Button, &label);
            context.frame(&mut surface, &mut fixture);
            assert!(!fixture.0.editor_open());
            let field_label = format!("{} (%)", t!(LIMIT_LABELS[0]));
            let enter = |context: &mut Context, raw: &str| {
                let tree = context.accessibility();
                let (field, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() == Role::TextInput && node.label() == Some(field_label.as_str())
                    })
                    .expect("focused Custom CPU time input");
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::SetValue,
                    target_tree: TreeId::ROOT,
                    target_node: *field,
                    data: Some(ActionData::Value(raw.into())),
                }));
            };
            enter(&mut context, "");
            context.frame(&mut surface, &mut fixture);
            let done = t!("common.done");
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(done.as_ref())
                    && node.is_disabled()
            }));
            invoke(&mut context, Role::Button, &t!("common.cancel"));
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::Button, &label);
            context.frame(&mut surface, &mut fixture);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(field_label.as_str())
                    && node.value() == Some("57")
            }));

            enter(&mut context, "61");
            context.frame(&mut surface, &mut fixture);
            let mut updated = fixture.1.cpu_limiter.rules[1].clone();
            assert_eq!(updated.focus_allowed_cpu_time_percent, 57);
            updated.focus_allowed_cpu_time_percent = 61;
            invoke(&mut context, Role::Button, &done);
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.1.cpu_limiter.rules[1], updated);

            let tier = t!(LIMIT_LABELS[0]);
            invoke(
                &mut context,
                Role::Button,
                &format!("{tier} · {path} · 61%"),
            );
            context.frame(&mut surface, &mut fixture);
            invoke(&mut context, Role::ComboBox, &tier);
            context.frame(&mut surface, &mut fixture);
            invoke(
                &mut context,
                Role::ListBoxOption,
                &t!("cpu_limiter.no_time_cap"),
            );
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.1.cpu_limiter.rules[1], updated);
            invoke(&mut context, Role::Button, &done);
            context.frame(&mut surface, &mut fixture);
            updated.focus_mode = ProcessRuleMode::Disabled;
            assert_eq!(fixture.1.cpu_limiter.rules[1], updated);
            assert_eq!(
                fixture.1.persisted().cpu_limiter.rules[1].focus_allowed_cpu_time_percent,
                90
            );
            invoke(&mut context, Role::Button, &t!("common.remove"));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(fixture.1.cpu_limiter.rules, [other]);
        }
    }

    #[test]
    fn limiter_method_cell_edits_only_the_affinity_limit() {
        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0
                    .limiter(ui, &mut self.1, &CpuLimiterSnapshot::default());
            }
        }

        let topology = crate::cpu_topology::test_topology();
        let path = r"C:\Apps\restrict.exe";
        let mut rule = new_cpu_limiter_rule(path.into());
        rule.affinity_limit = Some(CpuLimiterAffinityLimit {
            selection: CpuSelection::from_group_zero_mask(&topology, 3).unwrap(),
            ..CpuLimiterAffinityLimit::default()
        });
        let mut updated = rule.clone();
        updated.affinity_limit.as_mut().unwrap().trigger_percent = 81;
        for width in [560.0, 1400.0] {
            let mut settings = Settings::default();
            settings.cpu_limiter.rules.push(rule.clone());
            let mut editor = Editor::default();
            editor.tabs.insert(Page::CpuLimiter, Tab::Rules);
            editor.topology = Some(Ok(topology.clone()));
            let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings));
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            context.frame(&mut surface, &mut fixture);
            if width < LIMITER_RULES_WIDTH as f32 {
                let table = context
                    .accessibility()
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Table)
                    .and_then(|(_, node)| node.bounds())
                    .expect("CPU Limiter rules table");
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = (LIMITER_RULES_WIDTH as f32 - width) / 2.0;
                context.frame(&mut surface, &mut fixture);
            }

            let label = format!(
                "{} · {path} · {}",
                t!("cpu_limiter.limit_method"),
                t!("cpu_limiter.load_triggered_affinity")
            );
            invoke(&mut context, Role::Button, &label);
            context.frame(&mut surface, &mut fixture);
            assert!(matches!(
                fixture.0.limiter_edit.as_ref().unwrap().scope,
                LimiterEditScope::Affinity
            ));
            let geometry = compact_dialog_geometry(&context);
            let label = format!("{} (%)", t!("cpu_limiter.affinity_trigger"));
            let tree = context.accessibility();
            let (trigger, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::SpinButton && node.label() == Some(label.as_str())
                })
                .expect("affinity trigger input");
            assert!(!tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::ComboBox
                    && node.label() == Some(&*t!("cpu_limiter.limit_method"))
            }));
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *trigger,
                data: Some(ActionData::Value("81".into())),
            }));
            context.frame(&mut surface, &mut fixture);
            assert_eq!(compact_dialog_geometry(&context), geometry);
            assert_eq!(fixture.1.cpu_limiter.rules[0], rule);

            invoke(&mut context, Role::Button, &t!("common.done"));
            context.frame(&mut surface, &mut fixture);
            assert!(!fixture.0.editor_open());
            assert!(fixture.1.has_unsaved_changes());
            assert_eq!(fixture.1.persisted().cpu_limiter.rules[0], rule);
            assert_eq!(fixture.1.cpu_limiter.rules[0], updated);
        }
    }

    #[test]
    fn limiter_setup_keeps_all_three_cpu_time_sliders_visible() {
        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0
                        .limiter(ui, &mut self.1, &CpuLimiterSnapshot::default());
                });
            }
        }

        let mut fixture = Fixture(
            Editor::default(),
            SettingsEditor::with_settings(Settings::default()),
        );
        for width in [560.0, 1_400.0] {
            let mut surface = Offscreen::new(width, 600.0, 1.0).expect("create limiter surface");
            let mut context = Context::new(Theme::dark());
            context.frame(&mut surface, &mut fixture);
            let tree = context.accessibility();
            let sliders: Vec<_> = LIMIT_LABELS
                .into_iter()
                .map(|key| {
                    let label = format!("{} (%)", t!(key));
                    tree.nodes
                        .iter()
                        .find_map(|(_, node)| {
                            (node.role() == Role::Slider && node.label() == Some(label.as_str()))
                                .then(|| node.bounds())
                                .flatten()
                        })
                        .expect("CPU time slider is visible")
                })
                .collect();
            assert!(sliders
                .iter()
                .all(|slider| slider.x1 <= f64::from(width) && slider.x1 > slider.x0));
            assert!(sliders.windows(2).all(|pair| pair[0].y1 < pair[1].y0));
            let label = format!("{} (%)", t!(LIMIT_LABELS[0]));
            for (input, display, expected, valid) in [
                ("0", "1", 1, true),
                ("", "", 1, false),
                ("18446744073709551616000x", "", 1, false),
                ("18446744073709551616000", "100", 100, true),
                ("57", "57", 57, true),
            ] {
                let tree = context.accessibility();
                let (id, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() == Role::SpinButton && node.label() == Some(&label)
                    })
                    .expect("CPU Limiter Setup numeric entry");
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::SetValue,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: Some(ActionData::Value(input.into())),
                }));
                context.frame(&mut surface, &mut fixture);
                if input != display {
                    context.frame(&mut surface, &mut fixture);
                }
                assert_eq!(fixture.0.has_invalid_inputs(), !valid);
                assert_eq!(
                    fixture.1.cpu_limiter.focus_allowed_cpu_time_percent,
                    expected,
                );
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::SpinButton
                        && node.label() == Some(&label)
                        && node.value() == Some(display)
                }));
            }
        }
    }

    #[test]
    fn limiter_affinity_shows_trigger_outcome_and_warns_with_all_processors() {
        struct Fixture(CpuLimiterRule, CpuTopology);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                limiter_rule(ui, &mut self.0, Some(&self.1), &[]);
            }
        }

        let topology = crate::cpu_topology::test_topology();
        let mut rule = new_cpu_limiter_rule(r"C:\Apps\test.exe".into());
        let limit = CpuLimiterAffinityLimit {
            trigger_percent: 42,
            sustain_seconds: 7,
            selection: crate::cpu_topology::test_selection(0b11),
        };
        rule.affinity_limit = Some(limit.clone());
        let mut fixture = Fixture(rule, topology);
        let mut surface = Offscreen::new(640.0, 600.0, 1.0).expect("create limiter surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);
        let shows = |context: &Context, text: &str| {
            context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
        };
        let preview = t!(
            "cpu_limiter.affinity_preview",
            trigger = 42,
            duration = 7,
            count = 2,
            total = 64
        );
        let all = t!("cpu_limiter.affinity_all_selected");
        assert!(shows(
            &context,
            &t!("cpu_limiter.affinity_selected_count", count = 2, total = 64)
        ));
        assert!(shows(&context, &preview));
        assert!(!shows(&context, &all));

        fixture.0.affinity_limit = Some(CpuLimiterAffinityLimit {
            selection: all_processors(&fixture.1, true).expect("group 0 fixture processors"),
            ..limit
        });
        surface.invalidate();
        context.frame(&mut surface, &mut fixture);
        assert!(shows(
            &context,
            &t!(
                "cpu_limiter.affinity_selected_count",
                count = 64,
                total = 64
            )
        ));
        assert!(shows(&context, &all));
        assert!(!shows(&context, &preview));
    }
}
