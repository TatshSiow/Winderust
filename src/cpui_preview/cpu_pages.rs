mod adaptive;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::{Add, RangeInclusive, Sub},
    str::FromStr,
};

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        cpu_limiter_status::{active_affinity_label, active_limit_label, rule_status},
        cpu_placement_presets::{
            core_presets, processor_kind_label, saved_selection_error, selection_text,
        },
        navigation::Page,
        process_rules::{
            can_add_cpu_limiter_target, can_add_process_target, instance_balancing_status,
            new_cpu_limiter_rule,
        },
        SettingsEditor,
    },
    automation::{InstanceBalancingSnapshot, RuntimeHandle, RuntimeStatusSnapshot},
    config::{
        AdaptiveEnginePreset, CpuAllocationPreset, CpuAllocationRule, CpuAllocationSettings,
        CpuLimiterAffinityLimit, CpuLimiterRule, CpuLimiterSettings, ExecutableSelector,
        InstanceBalancingRule, PowerSourceProfile, ProcessRuleMode, Settings,
    },
    control::instance_limits::validate_path,
    cpu_allocation,
    cpu_topology::{CpuSelection, CpuTopology, SavedSelectionError},
    cpui_preview::inputs::restrict_unsigned,
    features::cpu_control::{
        cpu_allocation::CpuAllocationSnapshot, cpu_limiter::CpuLimiterSnapshot,
    },
};

use super::{
    inputs::{bounded_number_input, percentage_number_input, step_button},
    notifications::{self, Observed},
    rule_picker::PathField,
    table::{
        app_rule_table, rule_actions, rule_enabled, rule_target, rule_toolbar, TableRows,
        TableSortKey,
    },
    watchdog::remove_rule,
    widgets::{
        dialog_footer, rule_editor_buttons, setting_row, settings_card, settings_heading,
        stateful_dialog, toggle_card,
    },
};

const INSTANCE_EDIT: &str = "cpui-instance-balancing-rule";
const LIMITER_EDIT: &str = "cpui-cpu-limiter-rule";
const LIMITER_RULES_WIDTH: i32 = 1198;
const ALLOCATION_PRESET: &str = "cpui-cpu-allocation-preset";
const ALLOCATION_EDIT: &str = "cpui-cpu-allocation-rule";
const ALLOCATION_RULES_WIDTH: i32 = 900;
const ALLOCATION_TIERS: [&str; 3] = [
    "cpu_allocation.focus",
    "common.visible_window",
    "common.background_process",
];

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    adaptive::modal_open(ui)
        || [
            INSTANCE_EDIT,
            LIMITER_EDIT,
            ALLOCATION_EDIT,
            ALLOCATION_PRESET,
        ]
        .into_iter()
        .any(|key| ui.is_dialog_open(key))
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Setup,
    Rules,
}

enum AllocationPresetDialog {
    Preview(CpuAllocationPreset),
    Edit {
        index: Option<usize>,
        preset: CpuAllocationPreset,
    },
}

type LimitDrafts = BTreeMap<&'static str, InvalidNumber>;

struct InvalidNumber {
    text: String,
    message: String,
}

struct LimiterEdit {
    rule: CpuLimiterRule,
    numbers: LimitDrafts,
    scope: LimiterEditScope,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LimiterEditScope {
    Rule,
    Affinity,
    CpuTime(usize),
}

struct AllocationEdit {
    source: PowerSourceProfile,
    rule: CpuAllocationRule,
    tier: Option<&'static str>,
}

struct AllocationRowEdit {
    index: usize,
    tier: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Editor {
    page: Option<Page>,
    tabs: HashMap<Page, Tab>,
    path: PathField,
    topology: Option<Result<CpuTopology, String>>,
    allocation_preset: Option<AllocationPresetDialog>,
    allocation_edit: Option<AllocationEdit>,
    adaptive_expanded: [[bool; 4]; 2],
    adaptive_numbers: [LimitDrafts; 2],
    adaptive_preset_numbers: LimitDrafts,
    adaptive_preset: Option<(Option<usize>, AdaptiveEnginePreset)>,
    adaptive_preview: Option<(PowerSourceProfile, AdaptiveEnginePreset)>,
    instance_edit: Option<(usize, PathField)>,
    limiter_edit: Option<LimiterEdit>,
    // Drafts stay available for the closing animation after input returns to the page.
    editor_open: bool,
    limiter_numbers: [LimitDrafts; 2],
    adaptive_error: Observed,
    limiter_error: Observed,
    instance_error: Observed,
}

impl Editor {
    pub(super) fn reset(&mut self) {
        let tabs = std::mem::take(&mut self.tabs);
        *self = Self {
            tabs,
            adaptive_error: std::mem::take(&mut self.adaptive_error),
            limiter_error: std::mem::take(&mut self.limiter_error),
            instance_error: std::mem::take(&mut self.instance_error),
            ..Self::default()
        };
    }

    pub(super) fn editor_open(&self) -> bool {
        self.editor_open
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.adaptive_numbers
            .iter()
            .chain(&self.limiter_numbers)
            .any(|drafts| !drafts.is_empty())
    }

    pub(super) fn invalid_profiles(&self, page: Page) -> [bool; 2] {
        let drafts = match page {
            Page::AdaptiveEngine => &self.adaptive_numbers,
            Page::CpuLimiter => &self.limiter_numbers,
            _ => return [false; 2],
        };
        drafts.each_ref().map(|drafts| !drafts.is_empty())
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, compact: bool) {
        let tabs = match page {
            Page::AdaptiveEngine => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Rules, t!("common.exclusions")),
            ][..],
            Page::CpuLimiter => &[
                (Tab::Setup, t!("common.setup")),
                (Tab::Rules, t!("common.rules")),
            ],
            _ => return,
        };
        let setup_invalid = self
            .invalid_profiles(page)
            .into_iter()
            .any(|invalid| invalid);
        super::widgets::editor_tabs_with_errors(
            ui,
            self.tabs.entry(page).or_default(),
            tabs,
            compact,
            |tab| *tab == Tab::Setup && setup_invalid,
        );
    }

    fn tab(&self, page: Page) -> Tab {
        self.tabs.get(&page).copied().unwrap_or_default()
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        _runtime: &RuntimeHandle,
        status: &RuntimeStatusSnapshot,
    ) {
        if self.page != Some(page) {
            let adaptive_numbers = std::mem::take(&mut self.adaptive_numbers);
            let limiter_numbers = std::mem::take(&mut self.limiter_numbers);
            self.reset();
            self.page = Some(page);
            self.adaptive_numbers = adaptive_numbers;
            self.limiter_numbers = limiter_numbers;
        }
        let features = &status.feature_status;
        let invalid = self.invalid_profiles(page);
        match page {
            Page::AdaptiveEngine => {
                self.adaptive_error.update(
                    ui,
                    "adaptive-engine-runtime",
                    features.adaptive_engine_process.last_error.as_deref(),
                    Tone::Danger,
                );
                self.adaptive(ui, settings);
            }
            Page::CpuLimiter => {
                self.limiter_error.update(
                    ui,
                    "cpu-limiter-runtime",
                    features.cpu_limiter.last_error.as_deref(),
                    Tone::Danger,
                );
                self.limiter(ui, settings, &features.cpu_limiter);
            }
            Page::CpuSetsSoft | Page::ProcessorAffinityHard => {
                let hard = page == Page::ProcessorAffinityHard;
                let status = if hard {
                    &features.processor_affinity_hard
                } else {
                    &features.cpu_sets_soft
                };
                self.allocation(ui, settings, hard, status);
            }
            Page::InstanceBalancing => {
                self.instance_error.update(
                    ui,
                    "instance-balancing-runtime",
                    features.instance_balancing.last_error.as_deref(),
                    Tone::Danger,
                );
                self.instance_balancing(ui, settings, &features.instance_balancing);
            }
            _ => {}
        }
        if self.invalid_profiles(page) != invalid {
            ui.request_repaint();
        }
    }

    fn load_topology(&mut self, ui: &mut Ui<'_>) {
        self.topology
            .get_or_insert_with(|| read_topology(ui, "cpu_allocation.topology_unavailable"));
    }

    pub(super) fn presets(&mut self, ui: &mut Ui<'_>, page: Page, settings: &mut SettingsEditor) {
        if page == Page::AdaptiveEngine {
            let invalid = self.invalid_profiles(page);
            self.adaptive_preset_panel(ui, settings);
            if self.invalid_profiles(page) != invalid {
                ui.request_repaint();
            }
        } else {
            let topology = self
                .topology
                .get_or_insert_with(|| read_topology(ui, "cpu_allocation.topology_unavailable"));
            allocation_presets(
                ui,
                &mut self.allocation_preset,
                settings,
                topology,
                page == Page::ProcessorAffinityHard,
            );
            self.editor_open = modal_open(ui);
        }
    }

    fn limiter(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &CpuLimiterSnapshot,
    ) {
        if self.tab(Page::CpuLimiter) == Tab::Setup {
            let mut enabled = settings.cpu_limiter.enabled;
            toggle_card(ui, &mut enabled, &t!("cpu_limiter.enable"), None);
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
        let mut rules = settings.cpu_limiter.rules.clone();
        let (matching_rows, add_rule) = rule_toolbar(ui, &rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let saved_rule = |rule: &CpuLimiterRule| {
            saved_profile
                .cpu_limiter
                .rules
                .iter()
                .find(|saved| saved.selector.same_target(&rule.selector))
        };
        let mut remove = None;
        let mut edit_rule = None;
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
            TableColumn::new(&enable)
                .sortable()
                .w(64)
                .align(Align::Center),
            TableColumn::new(&status).sortable().w(192),
            TableColumn::new(&app).sortable(),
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
                    let (mode, limit) = [
                        (rule.focus_mode, rule.focus_allowed_cpu_time_percent),
                        (
                            rule.visible_window_mode,
                            rule.visible_window_allowed_cpu_time_percent,
                        ),
                        (
                            rule.background_mode,
                            rule.background_allowed_cpu_time_percent,
                        ),
                    ][column - 4];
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
        app_rule_table(
            ui,
            &columns,
            matching_rows,
            LIMITER_RULES_WIDTH,
            50,
            |row, index, icons| {
                let rule = &mut rules[index];
                let key = state_key(rule);
                row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
                row.cell(|ui| status_badge(ui, key, ""));
                row.cell(|ui| icons.target(ui, &rule.selector));
                let uses_affinity = rule.affinity_limit.is_some();
                let mut scope = row
                    .cell(|ui| {
                        if uses_affinity {
                            let label = t!("cpu_limiter.load_triggered_affinity");
                            ui.button(&label)
                                .ghost()
                                .small()
                                .w_fill()
                                .aria_label(format_args!("{label} · {}", rule.selector.value()))
                                .tooltip(&label)
                                .clicked()
                        } else {
                            ui.text(t!("cpu_limiter.cpu_time")).truncate();
                            false
                        }
                    })
                    .then_some(LimiterEditScope::Affinity);
                let (selector, tiers) = limiter_time_tiers(rule);
                let selector = selector.value();
                for (tier, (label, (mode, limit))) in [&focus, &window, &background]
                    .into_iter()
                    .zip(tiers)
                    .enumerate()
                {
                    if row.cell(|ui| {
                        if uses_affinity {
                            ui.text("—").muted();
                            return false;
                        }
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            ui.select(mode, &modes)
                                .aria_label(format_args!("{label} · {selector}"))
                                .w_fill();
                            *mode == ProcessRuleMode::Enabled
                                && ui
                                    .button(format_args!("{limit}%"))
                                    .ghost()
                                    .small()
                                    .w(46)
                                    .aria_label(format_args!(
                                        "{} · {selector} · {limit}%",
                                        t!(LIMIT_LABELS[tier])
                                    ))
                                    .tooltip(t!(LIMIT_LABELS[tier]))
                                    .clicked()
                        })
                    }) {
                        scope = Some(LimiterEditScope::CpuTime(tier));
                    }
                }
                let (edit, delete) = row.cell(rule_actions);
                if let Some(scope) = edit.then_some(LimiterEditScope::Rule).or(scope) {
                    edit_rule = Some((rule.clone(), scope));
                }
                if delete {
                    remove = Some(index);
                }
            },
        );
        if let Some((rule, scope)) = edit_rule {
            if !matches!(scope, LimiterEditScope::CpuTime(_)) {
                self.load_topology(ui);
            }
            self.limiter_edit = Some(LimiterEdit {
                rule,
                numbers: LimitDrafts::new(),
                scope,
            });
            ui.open_dialog(LIMITER_EDIT);
        }
        remove_rule(&mut rules, remove);
        let guard = &settings.global().advanced.process_guard;
        if let Some(target) =
            self.path
                .add_rule_dialog(ui, add_rule, false, Some(guard), |target| {
                    can_add_cpu_limiter_target(&settings.cpu_limiter, guard, target)
                })
        {
            rules.push(new_cpu_limiter_rule(target));
        }
        if let Some(LimiterEdit {
            rule: draft,
            numbers,
            scope,
        }) = &mut self.limiter_edit
        {
            let topology = self
                .topology
                .as_ref()
                .and_then(|topology| topology.as_ref().ok());
            let presets = &settings.global().cpu_allocation_presets;
            let title = t!(match *scope {
                LimiterEditScope::Rule => "common.edit_rule",
                LimiterEditScope::Affinity => "cpu_limiter.load_triggered_affinity",
                LimiterEditScope::CpuTime(tier) => LIMIT_LABELS[tier],
            });
            let (buttons, finished) = stateful_dialog(ui, LIMITER_EDIT, title, |ui, _| {
                let height = cpu_dialog_body_height(ui);
                ui.scroll().w_fill().h(height).gap(8).children(|ui| {
                    match *scope {
                        LimiterEditScope::Rule => {
                            limiter_status(
                                ui,
                                &saved_profile.cpu_limiter,
                                saved_rule(draft),
                                enabled,
                                current_status,
                            );
                            settings_card(ui).children(|ui| {
                                limiter_rule_fields(ui, draft, topology, presets, Some(numbers));
                            });
                        }
                        LimiterEditScope::Affinity => {
                            rule_target(ui, &draft.selector);
                            if let Some(limit) = &mut draft.affinity_limit {
                                settings_card(ui).children(|ui| {
                                    limiter_affinity_fields(
                                        ui,
                                        limit,
                                        topology,
                                        presets,
                                        Some(numbers),
                                        true,
                                    );
                                });
                            }
                        }
                        LimiterEditScope::CpuTime(tier) => {
                            let (selector, mut tiers) = limiter_time_tiers(draft);
                            let (_, limit) = &mut tiers[tier];
                            rule_target(ui, selector);
                            settings_card(ui).children(|ui| {
                                cpu_time_limit(ui, LIMIT_LABELS[tier], limit, Some(numbers));
                            });
                        }
                    }
                    if !numbers.is_empty() {
                        let key = if draft.affinity_limit.is_some() {
                            "cpu_limiter.invalid_affinity_trigger"
                        } else {
                            "cpu_limiter.invalid_limit"
                        };
                        ui.alert(t!(key)).danger();
                    }
                });
                let valid = numbers.is_empty()
                    && match *scope {
                        LimiterEditScope::CpuTime(tier) => {
                            let (mode, limit) = &limiter_time_tiers(draft).1[tier];
                            **mode == ProcessRuleMode::Enabled && (1..=100).contains(&**limit)
                        }
                        LimiterEditScope::Rule | LimiterEditScope::Affinity => {
                            draft.affinity_limit.as_ref().map_or_else(
                                || {
                                    *scope == LimiterEditScope::Rule
                                        && draft.has_valid_allowed_cpu_time()
                                },
                                |limit| {
                                    limit.is_valid()
                                        && topology.is_some_and(|topology| {
                                            valid_selection(&limit.selection, topology, true)
                                        })
                                },
                            )
                        }
                    };
                dialog_footer(ui, |ui| {
                    let cancel = ui.button(t!("common.cancel")).outline().clicked();
                    let save = ui
                        .button(t!("common.save"))
                        .primary()
                        .disabled(!valid)
                        .clicked();
                    (cancel, save)
                })
            });
            let (cancel, save) = buttons.unwrap_or_default();
            if save {
                if let Some(rule) = rules
                    .iter_mut()
                    .find(|rule| rule.selector.same_target(&draft.selector))
                {
                    match *scope {
                        LimiterEditScope::Rule => rule.clone_from(draft),
                        LimiterEditScope::Affinity => {
                            rule.affinity_limit.clone_from(&draft.affinity_limit);
                        }
                        LimiterEditScope::CpuTime(tier) => {
                            let (_, limit) = &mut limiter_time_tiers(rule).1[tier];
                            **limit = *limiter_time_tiers(draft).1[tier].1;
                        }
                    }
                }
            }
            if cancel || save {
                ui.close_dialog(LIMITER_EDIT);
            }
            if finished {
                self.limiter_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        if rules != settings.cpu_limiter.rules {
            settings.cpu_limiter.rules = rules;
        }
    }

    fn allocation(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        hard: bool,
        status: &CpuAllocationSnapshot,
    ) {
        let key = if hard {
            "processor_affinity_hard.enable"
        } else {
            "cpu_sets_soft.enable"
        };
        let mut enabled = allocation_settings(settings, hard).enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!(key),
            Some(&t!("cpu_allocation.rule_scope")),
        );
        if enabled != allocation_settings(settings, hard).enabled {
            allocation_settings_mut(settings, hard).enabled = enabled;
        }
        self.load_topology(ui);
        let topology = self.topology.as_ref().and_then(|value| value.as_ref().ok());
        settings_heading(ui, &t!("common.rules"));
        let presets = &settings.global().cpu_allocation_presets;
        let mut rules = allocation_settings(settings, hard).rules.clone();
        let (matching_rows, add_rule) = rule_toolbar(ui, &rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let (edit, remove) = allocation_rule_table(
            ui,
            &mut rules,
            matching_rows,
            status,
            topology,
            hard,
            presets,
        );
        let power_source = settings.selected_power_source();
        if let Some(AllocationRowEdit { index, tier }) = edit {
            self.allocation_edit = Some(AllocationEdit {
                source: power_source,
                rule: rules[index].clone(),
                tier,
            });
            ui.open_dialog(ALLOCATION_EDIT);
        }
        remove_rule(&mut rules, remove);
        let guard = &settings.global().advanced.process_guard;
        if let Some(selector) =
            self.path
                .add_rule_dialog(ui, add_rule, false, Some(guard), |target| {
                    topology.is_some()
                        && can_add_process_target(
                            target,
                            settings
                                .cpu_sets_soft
                                .rules
                                .iter()
                                .chain(&settings.processor_affinity_hard.rules)
                                .map(|rule| &rule.selector),
                            |name| guard.excludes(name),
                        )
                })
        {
            if let Some(selection) = topology.and_then(|topology| all_processors(topology, hard)) {
                rules.push(CpuAllocationRule {
                    enabled: true,
                    selector,
                    focus_selection: selection.clone(),
                    visible_window_selection: selection.clone(),
                    background_selection: selection,
                });
            }
        }
        if let Some(edit) = &mut self.allocation_edit {
            if edit.source != power_source {
                ui.close_dialog(ALLOCATION_EDIT);
            }
            if allocation_rule_dialog(ui, edit, &mut rules, topology, hard, presets) {
                self.allocation_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        if rules != allocation_settings(settings, hard).rules {
            allocation_settings_mut(settings, hard).rules = rules;
        }
    }

    fn instance_balancing(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &InstanceBalancingSnapshot,
    ) {
        let master_enabled =
            settings.persisted().general.enabled && settings.persisted().instance_balancing.enabled;
        let mut enabled = settings.global().instance_balancing.enabled;
        toggle_card(
            ui,
            &mut enabled,
            &t!("instance_balancing.enable"),
            Some(&t!("instance_balancing.enable_help")),
        );
        if enabled != settings.global().instance_balancing.enabled {
            settings.edit_global(|settings| settings.instance_balancing.enabled = enabled);
        }
        let mut rules = settings.global().instance_balancing.rules.clone();
        settings_heading(ui, &t!("common.rules"));
        let (rows, add_rule) = rule_toolbar(ui, &rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let mut remove = None;
        let mut edit_rule = None;
        let [enable, state, app, actions] = [
            "common.enable",
            "common.status",
            "process_list.app_name",
            "common.actions",
        ]
        .map(|key| t!(key));
        let columns = [
            TableColumn::new(&enable)
                .sortable()
                .w(64)
                .align(Align::Center),
            TableColumn::new(&state).sortable().w(104),
            TableColumn::new(&app).sortable(),
            TableColumn::new(&actions).w(86).align(Align::Center),
        ];
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::text(t!(instance_balancing_status(
                    master_enabled && rule.enabled,
                    status.rule_result(rule)
                ))),
                2 => TableSortKey::target(&rule.selector),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 430, 50, |row, index, icons| {
            let rule = &mut rules[index];
            let result = status.rule_result(rule);
            let enabled = master_enabled && rule.enabled;
            let key = instance_balancing_status(enabled, result);
            let detail = result
                .filter(|_| enabled)
                .map_or_else(String::new, |(_, detail)| detail.message(&[]));
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| status_badge(ui, key, &detail));
            row.cell(|ui| icons.target(ui, &rule.selector));
            let (edit, delete) = row.cell(rule_actions);
            if edit {
                let mut field = PathField::default();
                field.set_target(&rule.selector);
                edit_rule = Some((index, field));
            }
            if delete {
                remove = Some(index);
            }
        });
        if let Some(rule) = edit_rule {
            self.instance_edit = Some(rule);
            ui.open_dialog(INSTANCE_EDIT);
        }
        if let Some(index) = remove {
            rules.remove(index);
            self.instance_edit = None;
        }
        if let Some(selector) = self
            .path
            .add_rule_dialog(ui, add_rule, false, None, |target| {
                valid_balancing_target(&rules, target, None)
            })
        {
            rules.push(InstanceBalancingRule {
                enabled: true,
                selector,
            });
        }
        if let Some((index, input)) = &mut self.instance_edit {
            let (selector, finished) =
                stateful_dialog(ui, INSTANCE_EDIT, t!("common.edit_rule"), |ui, open| {
                    input.target_editor(ui, INSTANCE_EDIT, open, "common.save", None, |target| {
                        valid_balancing_target(&rules, target, Some(*index))
                    })
                });
            if let (Some(rule), Some(Some(selector))) = (rules.get_mut(*index), selector) {
                rule.selector = selector;
            }
            if finished {
                self.instance_edit = None;
            }
        }
        self.editor_open = modal_open(ui);
        if rules != settings.global().instance_balancing.rules {
            settings.edit_global(|settings| settings.instance_balancing.rules = rules);
        }
    }
}

const LIMIT_LABELS: [&str; 3] = [
    "cpu_limiter.focus_allowed_cpu_time",
    "cpu_limiter.visible_window_allowed_cpu_time",
    "cpu_limiter.background_allowed_cpu_time",
];

type LimiterTimeTiers<'a> = [(&'a mut ProcessRuleMode, &'a mut u8); 3];

fn limiter_time_tiers(rule: &mut CpuLimiterRule) -> (&ExecutableSelector, LimiterTimeTiers<'_>) {
    (
        &rule.selector,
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
        ],
    )
}

fn status_badge(ui: &mut Ui<'_>, key: &str, detail: &str) {
    ui.badge(t!(key))
        .tone(match key {
            "common.applied" => Tone::Success,
            "common.waiting" => Tone::Warning,
            "common.error" => Tone::Danger,
            _ => Tone::Neutral,
        })
        .when(!detail.is_empty(), |badge| badge.tooltip(detail));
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

pub(super) fn limiter_rule(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
) -> bool {
    limiter_rule_fields(ui, rule, topology, presets, None)
}

fn limiter_rule_fields(
    ui: &mut Ui<'_>,
    rule: &mut CpuLimiterRule,
    topology: Option<&CpuTopology>,
    presets: &[CpuAllocationPreset],
    mut numbers: Option<&mut LimitDrafts>,
) -> bool {
    rule_target(ui, &rule.selector);
    let mut changed = switch(ui, "common.enabled", &mut rule.enabled);
    let had_affinity = rule.affinity_limit.is_some();
    let mut affinity = had_affinity;
    let methods = [
        (false, t!("cpu_limiter.cpu_time")),
        (true, t!("cpu_limiter.load_triggered_affinity")),
    ];
    if select(ui, "cpu_limiter.limit_method", &mut affinity, &methods) {
        if affinity {
            if let Some(selection) = topology.and_then(|topology| all_processors(topology, true)) {
                rule.affinity_limit = Some(CpuLimiterAffinityLimit {
                    selection,
                    ..CpuLimiterAffinityLimit::default()
                });
                changed = true;
            }
        } else {
            rule.affinity_limit = None;
            changed = true;
        }
        if had_affinity != rule.affinity_limit.is_some() {
            if let Some(numbers) = numbers.as_mut() {
                numbers.clear();
            }
        }
    }
    ui.text(t!("cpu_limiter.limit_method_help"))
        .muted()
        .w_fill();
    if let Some(limit) = &mut rule.affinity_limit {
        return limiter_affinity_fields(ui, limit, topology, presets, numbers, false) || changed;
    }
    ui.text(t!("cpu_limiter.cpu_time_scope_help")).muted();
    let choices = limiter_modes();
    for (key, (mode, limit)) in LIMIT_LABELS.into_iter().zip(limiter_time_tiers(rule).1) {
        changed |= select(ui, key, mode, &choices);
        if *mode == ProcessRuleMode::Enabled {
            changed |= cpu_time_limit(ui, key, limit, numbers.as_deref_mut());
        } else if let Some(numbers) = numbers.as_mut() {
            numbers.remove(key);
        }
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

fn allocation_rule_table(
    ui: &mut Ui<'_>,
    rules: &mut [CpuAllocationRule],
    rows: TableRows,
    status: &CpuAllocationSnapshot,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> (Option<AllocationRowEdit>, Option<usize>) {
    let [enable, state, app, actions] = [
        "common.enable",
        "common.status",
        "process_list.app_name",
        "common.actions",
    ]
    .map(|key| t!(key));
    let [focus, window, background] = ALLOCATION_TIERS.map(|key| t!(key));
    let columns = [
        TableColumn::new(&enable)
            .sortable()
            .w(64)
            .align(Align::Center),
        TableColumn::new(&state).sortable().w(114),
        TableColumn::new(&app).sortable(),
        TableColumn::new(&focus).sortable().w(142),
        TableColumn::new(&window).sortable().w(142),
        TableColumn::new(&background).sortable().w(160),
        TableColumn::new(&actions).w(86).align(Align::Center),
    ];
    let built_in = topology
        .filter(|_| !rules.is_empty())
        .and_then(|topology| {
            let processors = cpu_allocation::logical_processors_for_topology(topology)
                .into_iter()
                .filter(|(id, _)| !hard || id.group == 0)
                .collect::<Vec<_>>();
            core_presets(topology, &processors).ok()
        })
        .unwrap_or_default();
    let unavailable = |rule: &CpuAllocationRule| {
        status
            .auto_excluded_processes
            .iter()
            .any(|path| rule.selector.matches_path(std::path::Path::new(path)))
    };
    let selection_label = |selection: &CpuSelection| {
        if topology.is_some_and(|topology| valid_selection(selection, topology, hard)) {
            built_in
                .iter()
                .map(|(selection, name)| (selection, name))
                .chain(
                    presets
                        .iter()
                        .map(|preset| (&preset.selection, &preset.name)),
                )
                .find(|(preset, _)| *preset == selection)
                .map_or_else(|| t!("common.custom"), |(_, name)| name.as_str().into())
        } else {
            t!("cpu_allocation.unavailable_selection")
        }
    };
    let rows = rows.sorted(ui, |index, column| {
        let rule = &rules[index];
        match column {
            0 => TableSortKey::number(rule.enabled),
            1 => TableSortKey::number(unavailable(rule)),
            2 => TableSortKey::target(&rule.selector),
            3..=5 => {
                let selection = [
                    &rule.focus_selection,
                    &rule.visible_window_selection,
                    &rule.background_selection,
                ][column - 3];
                TableSortKey::text(selection_label(selection))
            }
            _ => TableSortKey::Empty,
        }
    });
    let mut edit = None;
    let mut remove = None;
    app_rule_table(
        ui,
        &columns,
        rows,
        ALLOCATION_RULES_WIDTH,
        50,
        |row, index, icons| {
            let rule = &mut rules[index];
            row.cell(|ui| rule_enabled(ui, &mut rule.enabled));
            row.cell(|ui| {
                if unavailable(rule) {
                    ui.text(t!("common.unavailable")).muted();
                }
            });
            row.cell(|ui| icons.target(ui, &rule.selector));
            for (key, selection) in ALLOCATION_TIERS.into_iter().zip([
                &rule.focus_selection,
                &rule.visible_window_selection,
                &rule.background_selection,
            ]) {
                if row.cell(|ui| {
                    let label = selection_label(selection);
                    let detail = format!("{label} · {}", selection_text(selection));
                    ui.row().w_fill().gap(4).items_center().children(|ui| {
                        ui.text(label).truncate().tooltip(&detail);
                        ui.button(t!("common.edit"))
                            .ghost()
                            .small()
                            .icon(IconName::Edit)
                            .icon_only()
                            .disabled(topology.is_none())
                            .aria_label(format_args!(
                                "{} · {} · {detail}",
                                t!(key),
                                rule.selector.value()
                            ))
                            .tooltip(&detail)
                            .clicked()
                    })
                }) {
                    edit = Some(AllocationRowEdit {
                        index,
                        tier: Some(key),
                    });
                }
            }
            let (edit_clicked, remove_clicked) = row.cell(rule_actions);
            if edit_clicked {
                edit = Some(AllocationRowEdit { index, tier: None });
            }
            if remove_clicked {
                remove = Some(index);
            }
        },
    );
    (edit, remove)
}

fn cpu_dialog_body_height(ui: &Ui<'_>) -> f32 {
    // Reserve room for the dialog title, app identity, and footer on a compact window.
    (ui.window_size().1 - 208.0).clamp(100.0, 350.0)
}

fn allocation_rule_dialog(
    ui: &mut Ui<'_>,
    edit: &mut AllocationEdit,
    rules: &mut [CpuAllocationRule],
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> bool {
    let draft = &mut edit.rule;
    let (save, finished) = stateful_dialog(
        ui,
        ALLOCATION_EDIT,
        t!(edit.tier.unwrap_or("common.edit_rule")),
        |ui, _| {
            rule_target(ui, &draft.selector);
            let height = cpu_dialog_body_height(ui);
            let valid = ui.scroll().w_fill().h(height).gap(8).children(|ui| {
                let mut valid = true;
                for (key, selection) in ALLOCATION_TIERS.into_iter().zip([
                    &mut draft.focus_selection,
                    &mut draft.visible_window_selection,
                    &mut draft.background_selection,
                ]) {
                    if edit.tier.is_none_or(|tier| tier == key) {
                        settings_card(ui).children(|ui| {
                            if edit.tier.is_none() {
                                settings_heading(ui, &t!(key));
                            }
                            ui.key((key, edit.tier), |ui| {
                                processor_picker_with_open(
                                    ui,
                                    selection,
                                    topology,
                                    hard,
                                    presets,
                                    edit.tier.is_some(),
                                );
                            });
                        });
                        if edit.tier.is_some() {
                            valid = topology
                                .is_some_and(|topology| valid_selection(selection, topology, hard));
                        }
                    }
                }
                valid
            });
            rule_editor_buttons(ui, ALLOCATION_EDIT, valid, true)
        },
    );
    if save == Some(true) {
        if let Some(rule) = rules
            .iter_mut()
            .find(|rule| rule.selector.same_target(&draft.selector))
        {
            rule.focus_selection = draft.focus_selection.clone();
            rule.visible_window_selection = draft.visible_window_selection.clone();
            rule.background_selection = draft.background_selection.clone();
        }
    }
    finished
}

fn allocation_settings(settings: &Settings, hard: bool) -> &CpuAllocationSettings {
    if hard {
        &settings.processor_affinity_hard
    } else {
        &settings.cpu_sets_soft
    }
}

fn allocation_settings_mut(settings: &mut Settings, hard: bool) -> &mut CpuAllocationSettings {
    if hard {
        &mut settings.processor_affinity_hard
    } else {
        &mut settings.cpu_sets_soft
    }
}

fn valid_balancing_target(
    rules: &[InstanceBalancingRule],
    target: &ExecutableSelector,
    editing: Option<usize>,
) -> bool {
    target
        .exact_path()
        .is_none_or(|path| validate_path(path).is_ok())
        && target.is_configured()
        && rules.iter().enumerate().all(|(index, rule)| {
            Some(index) == editing || matches!(rule.same_target(target), Ok(false))
        })
}

fn allocation_presets(
    ui: &mut Ui<'_>,
    dialog: &mut Option<AllocationPresetDialog>,
    settings: &mut SettingsEditor,
    topology: &mut Result<CpuTopology, String>,
    hard: bool,
) {
    let mut opened = None;
    settings_heading(ui, &t!("cpu_allocation.core_presets"));
    ui.text(t!("cpu_allocation.cache_domains_help"))
        .muted()
        .w_fill();
    let core_presets = topology.as_ref().ok().map(|topology| {
        let processors = cpu_allocation::logical_processors_for_topology(topology)
            .into_iter()
            .filter(|(id, _)| !hard || id.group == 0)
            .collect::<Vec<_>>();
        core_presets(topology, &processors)
    });
    match core_presets {
        Some(Ok(presets)) => {
            for (selection, name) in presets {
                if ui.button(&name).ghost().w_fill().tooltip(&name).clicked() {
                    opened = Some(AllocationPresetDialog::Preview(CpuAllocationPreset {
                        name,
                        selection,
                    }));
                }
            }
        }
        Some(Err(error)) => {
            ui.alert(t!("cpu_allocation.topology_unavailable", error = error))
                .tone(Tone::Warning);
        }
        None => {
            ui.text(t!("common.unavailable")).muted();
        }
    }

    settings_heading(ui, &t!("common.custom_presets"));
    let mut remove = None;
    let presets = &settings.global().cpu_allocation_presets;
    if presets.is_empty() {
        ui.text(t!("common.no_custom_presets")).muted();
    }
    for (index, preset) in presets.iter().enumerate() {
        ui.key((index, preset.name.as_str()), |ui| {
            ui.row().w_fill().gap(4).items_center().children(|ui| {
                if ui
                    .button(&preset.name)
                    .ghost()
                    .w_fill()
                    .tooltip(&preset.name)
                    .clicked()
                {
                    opened = Some(AllocationPresetDialog::Preview(preset.clone()));
                }
                let edit = t!("common.edit");
                if ui
                    .button(&edit)
                    .ghost()
                    .small()
                    .icon(IconName::Edit)
                    .icon_only()
                    .tooltip(&edit)
                    .clicked()
                {
                    opened = Some(AllocationPresetDialog::Edit {
                        index: Some(index),
                        preset: preset.clone(),
                    });
                }
                let label = t!("common.remove");
                if ui
                    .button(&label)
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .icon_only()
                    .tooltip(&label)
                    .clicked()
                {
                    remove = Some(index);
                }
            });
        });
    }
    if let Some(index) = remove {
        settings.edit_global(|settings| settings.cpu_allocation_presets.remove(index));
    }
    let current = topology.as_ref().ok();
    if ui
        .button(t!("common.add_preset"))
        .primary()
        .disabled(current.is_none())
        .clicked()
    {
        if let Some(selection) = current.and_then(|topology| all_processors(topology, hard)) {
            opened = Some(AllocationPresetDialog::Edit {
                index: None,
                preset: CpuAllocationPreset {
                    name: String::new(),
                    selection,
                },
            });
        }
    }
    if let Some(opened) = opened {
        *topology = read_topology(ui, "cpu_allocation.preset_topology_unavailable");
        *dialog = Some(opened);
        ui.open_dialog(ALLOCATION_PRESET);
    }
    let finished = match dialog {
        Some(AllocationPresetDialog::Preview(preset)) => {
            allocation_preset_preview(ui, preset, topology, hard)
        }
        Some(AllocationPresetDialog::Edit { index, preset }) => {
            allocation_preset_editor(ui, *index, preset, settings, topology, hard)
        }
        None => false,
    };
    if finished {
        *dialog = None;
    }
}

fn allocation_preset_preview(
    ui: &mut Ui<'_>,
    preset: &CpuAllocationPreset,
    topology: &Result<CpuTopology, String>,
    hard: bool,
) -> bool {
    let (close, finished) = stateful_dialog(ui, ALLOCATION_PRESET, &preset.name, |ui, _| {
        ui.scroll().w_fill().max_h(350).gap(8).children(|ui| {
            settings_heading(ui, &t!("cpu_allocation.selected_logical_cpus"));
            match topology {
                Ok(topology) => {
                    let cores = topology
                        .processors()
                        .iter()
                        .map(|processor| processor.core)
                        .collect::<BTreeSet<_>>();
                    ui.text(t!(
                        "cpu_allocation.topology_summary",
                        processors = topology.processors().len(),
                        cores = cores.len(),
                        groups = topology.groups().len(),
                        numa_nodes = topology.numa_nodes().len()
                    ))
                    .muted()
                    .w_fill();
                    if let Err(error) = verify_selection(&preset.selection, topology, hard) {
                        ui.alert(saved_selection_error(error)).tone(Tone::Warning);
                    }
                }
                Err(_) => {
                    ui.text(t!("common.unavailable")).muted();
                }
            }
            ui.text(selection_text(&preset.selection)).w_fill();
        });
        dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked())
    });
    if close == Some(true) {
        ui.close_dialog(ALLOCATION_PRESET);
    }
    finished
}

fn allocation_preset_editor(
    ui: &mut Ui<'_>,
    index: Option<usize>,
    preset: &mut CpuAllocationPreset,
    settings: &mut SettingsEditor,
    topology: &mut Result<CpuTopology, String>,
    hard: bool,
) -> bool {
    let title = if index.is_some() {
        t!("common.edit_preset")
    } else {
        t!("common.add_preset")
    };
    let (buttons, finished) = stateful_dialog(ui, ALLOCATION_PRESET, title, |ui, open| {
        let height = cpu_dialog_body_height(ui);
        let name = preset.name.trim();
        // A newly saved preset must not conflict with itself while the editor fades out.
        let duplicate = ui.local_mut(
            "duplicate-preset-name",
            || false,
            |duplicate| {
                if open {
                    *duplicate = settings
                        .global()
                        .cpu_allocation_presets
                        .iter()
                        .enumerate()
                        .any(|(i, preset)| {
                            Some(i) != index && preset.name.trim().eq_ignore_ascii_case(name)
                        });
                }
                *duplicate
            },
        );
        ui.scroll().w_fill().h(height).gap(8).children(|ui| {
            let label = t!("cpu_allocation.preset_name");
            let mut field = ui.field(&label);
            if duplicate {
                field = field.error(t!("cpu_allocation.duplicate_preset_name"));
            }
            field.children(|ui| {
                ui.text_input(&mut preset.name)
                    .placeholder(t!("cpu_allocation.preset_name_placeholder"))
                    .aria_label(&label)
                    .w_fill();
            });
            match topology {
                Ok(topology) => {
                    processor_picker(ui, &mut preset.selection, Some(topology), hard, &[]);
                }
                Err(_) => {
                    ui.text(t!("common.unavailable")).muted();
                }
            }
        });
        dialog_footer(ui, |ui| {
            let cancel = ui.button(t!("common.cancel")).outline().clicked();
            let save = ui
                .button(t!("common.save"))
                .primary()
                .disabled(
                    preset.name.trim().is_empty()
                        || duplicate
                        || !topology.as_ref().is_ok_and(|topology| {
                            valid_selection(&preset.selection, topology, hard)
                        }),
                )
                .clicked();
            (cancel, save)
        })
    });
    let (mut close, save) = buttons.unwrap_or_default();
    if save {
        *topology = read_topology(ui, "cpu_allocation.preset_topology_unavailable");
        if topology
            .as_ref()
            .is_ok_and(|current| valid_selection(&preset.selection, current, hard))
        {
            preset.name = preset.name.trim().to_owned();
            settings.edit_global(|settings| match index {
                Some(index) => settings.cpu_allocation_presets[index] = preset.clone(),
                None => settings.cpu_allocation_presets.push(preset.clone()),
            });
            close = true;
        } else {
            ui.request_repaint();
        }
    }
    if close {
        ui.close_dialog(ALLOCATION_PRESET);
    }
    finished
}

fn read_topology(ui: &mut Ui<'_>, message: &'static str) -> Result<CpuTopology, String> {
    cpu_allocation::processor_topology().inspect_err(|error| {
        notifications::warning(ui, t!(message, error = error));
    })
}

pub(super) fn all_processors(topology: &CpuTopology, hard: bool) -> Option<CpuSelection> {
    CpuSelection::bind(
        topology,
        topology
            .processors()
            .iter()
            .map(|entry| entry.id)
            .filter(|id| !hard || id.group == 0)
            .collect(),
    )
    .ok()
}

fn valid_selection(selection: &CpuSelection, topology: &CpuTopology, hard: bool) -> bool {
    verify_selection(selection, topology, hard).is_ok()
}

fn verify_selection(
    selection: &CpuSelection,
    topology: &CpuTopology,
    hard: bool,
) -> Result<(), SavedSelectionError> {
    if hard {
        selection.resolve_group_zero(topology).map(|_| ())
    } else {
        selection.resolve_processors(topology).map(|_| ())
    }
}

pub(super) fn processor_picker(
    ui: &mut Ui<'_>,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
) -> bool {
    processor_picker_with_open(ui, selection, topology, hard, presets, false)
}

fn processor_picker_with_open(
    ui: &mut Ui<'_>,
    selection: &mut CpuSelection,
    topology: Option<&CpuTopology>,
    hard: bool,
    presets: &[CpuAllocationPreset],
    initially_open: bool,
) -> bool {
    let Some(topology) = topology else {
        ui.text(t!(
            "cpu_allocation.topology_unavailable",
            error = t!("cpu_allocation.selection_unavailable")
        ));
        return false;
    };
    ui.text(selection_text(selection)).muted();
    let mut changed = false;
    if let Err(error) = verify_selection(selection, topology, hard) {
        ui.text(saved_selection_error(error)).w_fill().muted();
        if let Some(reviewed) = selection
            .rebind(topology)
            .ok()
            .filter(|reviewed| valid_selection(reviewed, topology, hard))
        {
            if ui
                .button(t!("cpu_allocation.use_this_selection"))
                .outline()
                .clicked()
            {
                *selection = reviewed;
                changed = true;
            }
        }
    }
    ui.collapsible(t!("cpu_limiter.choose_processors"))
        .default_open(initially_open)
        .children(|ui| {
            let visible = cpu_allocation::logical_processors_for_topology(topology)
                .into_iter()
                .filter(|(id, _)| !hard || id.group == 0)
                .collect::<Vec<_>>();
            let mut choices = match core_presets(topology, &visible) {
                Ok(choices) => choices,
                Err(error) => {
                    ui.text(t!("cpu_allocation.topology_unavailable", error = error));
                    Vec::new()
                }
            };
            for preset in presets {
                match verify_selection(&preset.selection, topology, hard) {
                    Ok(()) => choices.push((preset.selection.clone(), preset.name.clone())),
                    Err(error) => {
                        ui.text(format!(
                            "{} · {}",
                            preset.name,
                            saved_selection_error(error)
                        ))
                        .w_fill()
                        .muted();
                    }
                }
            }
            if select(ui, "cpu_allocation.core_presets", selection, &choices) {
                changed = true;
            }
            let valid = valid_selection(selection, topology, hard);
            let mut members = selection.processors().to_vec();
            let mut edited = false;
            let columns = (ui.available_width() / 85.0).floor().clamp(1.0, 6.0) as usize;
            for row in visible.chunks(columns) {
                let last = (members.len() == 1).then(|| members[0]);
                edited |= ui
                    .multi_toggle_group(&mut members)
                    .small()
                    .children(|group| {
                        for (id, cpu) in row {
                            let label = format!("G{}:CPU {}", id.group, id.number);
                            let core =
                                format!("{} {}", processor_kind_label(cpu.kind), cpu.core_index);
                            group
                                .item(*id, &label)
                                .aria_label(format!("{label} ({core})"))
                                .tooltip(core)
                                .disabled(!valid || last == Some(*id));
                        }
                    });
            }
            if edited && !members.is_empty() {
                if let Ok(bound) = CpuSelection::bind(topology, members) {
                    *selection = bound;
                    changed = true;
                }
            }
        });
    changed
}

fn switch(ui: &mut Ui<'_>, key: &str, value: &mut bool) -> bool {
    ui.switch(value, t!(key)).changed()
}

fn profile_index(settings: &SettingsEditor) -> usize {
    usize::from(settings.selected_power_source() == PowerSourceProfile::OnBattery)
}

fn cpu_time_limit(
    ui: &mut Ui<'_>,
    key: &'static str,
    value: &mut u8,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    percentage_setting(ui, key, &t!(key), value, 1..=100, numbers)
}

fn percentage_setting(
    ui: &mut Ui<'_>,
    key: &'static str,
    label: &str,
    value: &mut u8,
    range: RangeInclusive<u8>,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    let label = format!("{label} (%)");
    setting_row(ui, &label, None, |ui| {
        ui.row()
            .w_fill()
            .max_w(320)
            .gap(8)
            .items_center()
            .children(|ui| {
                let slider = ui.slider(value, range.clone()).aria_label(&label).changed();
                let entry = if let Some(numbers) = numbers {
                    if slider {
                        numbers.remove(key);
                    }
                    limit_number(ui, key, &label, value, range, numbers)
                } else {
                    let mut changed = u32::from(*value);
                    let range = u32::from(*range.start())..=u32::from(*range.end());
                    let edited = percentage_number_input(ui, &mut changed, &range, &label);
                    *value = changed as u8;
                    edited
                };
                slider || entry
            })
    })
}

fn numeric_setting<
    N: cpui::Num + Ord + From<u8> + FromStr + ToString + Add<Output = N> + Sub<Output = N>,
>(
    ui: &mut Ui<'_>,
    key: &'static str,
    value: &mut N,
    range: RangeInclusive<N>,
    numbers: Option<&mut LimitDrafts>,
) -> bool {
    let Some(numbers) = numbers else {
        return number(ui, key, value, range);
    };
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        limit_number(ui, key, &label, value, range, numbers)
    })
}

fn limit_number<
    N: Copy + Ord + From<u8> + FromStr + ToString + Add<Output = N> + Sub<Output = N>,
>(
    ui: &mut Ui<'_>,
    key: &'static str,
    label: &str,
    value: &mut N,
    range: RangeInclusive<N>,
    numbers: &mut LimitDrafts,
) -> bool {
    let original = *value;
    let mut raw = numbers
        .remove(key)
        .map_or_else(|| value.to_string(), |draft| draft.text);
    let (min, max) = (*range.start(), *range.end());
    ui.row().gap(4).items_center().children(|ui| {
        if step_button(ui, false, *value > min) {
            raw = (*value - N::from(1)).clamp(min, max).to_string();
        }
        restrict_unsigned(ui, &mut raw, &range, |ui, raw| {
            ui.text_input(raw).w(72).aria_label(label).response()
        });
        if step_button(ui, true, *value < max) {
            raw = (*value + N::from(1)).clamp(min, max).to_string();
        }
    });
    // A saved value can be valid for persistence even when its editor limits new input.
    if let Some(parsed) = raw
        .parse()
        .ok()
        .filter(|parsed| *parsed == original || range.contains(parsed))
    {
        *value = parsed;
    } else {
        let (min, max) = (min.to_string(), max.to_string());
        let message = format!("{label} · {min}–{max}");
        numbers.insert(key, InvalidNumber { text: raw, message });
    }
    *value != original
}

fn number<N: cpui::Num + Ord + FromStr + ToString>(
    ui: &mut Ui<'_>,
    key: &str,
    value: &mut N,
    range: RangeInclusive<N>,
) -> bool {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        bounded_number_input(ui, value, &range, &label, 144, false)
    })
}

fn select<V: Clone + PartialEq, T: std::fmt::Display>(
    ui: &mut Ui<'_>,
    key: &str,
    selected: &mut V,
    options: &[(V, T)],
) -> bool {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        ui.select(selected, options)
            .w(204)
            .aria_label(&label)
            .changed()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Rect, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    fn invoke(context: &mut Context, role: Role, label: &str) {
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {role:?} {label}"));
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        }));
    }

    fn compact_dialog_geometry(context: &Context) -> (Rect, Rect) {
        let tree = context.accessibility();
        let bounds = |role, label: Option<&str>| {
            tree.nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == role && label.is_none_or(|l| node.label() == Some(l))
                })
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {role:?} bounds"))
        };
        let dialog = bounds(Role::Dialog, None);
        let save = bounds(Role::Button, Some(t!("common.save").as_ref()));
        assert!(dialog.y0 >= 16.0 && save.y1 <= 454.0);
        (dialog, save)
    }

    #[test]
    fn allocation_rule_table_stages_selection_repairs_only_on_confirmation() {
        struct Fixture(Editor, SettingsEditor, bool);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0
                    .allocation(ui, &mut self.1, self.2, &CpuAllocationSnapshot::default());
            }
        }

        for (width, hard) in [(560.0, false), (1400.0, true)] {
            let topology = crate::cpu_topology::test_topology();
            let repaired = CpuSelection::from_group_zero_mask(&topology, 3).unwrap();
            let unbound = CpuSelection::new(repaired.processors().to_vec(), None).unwrap();
            let path = r"C:\Apps\placement.exe";
            let mut settings = Settings::default();
            allocation_settings_mut(&mut settings, hard)
                .rules
                .push(CpuAllocationRule {
                    enabled: true,
                    selector: path.into(),
                    focus_selection: unbound.clone(),
                    visible_window_selection: repaired.clone(),
                    background_selection: repaired.clone(),
                });
            let editor = Editor {
                topology: Some(Ok(topology)),
                ..Editor::default()
            };
            let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings), hard);
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            context.frame(&mut surface, &mut fixture);
            let table = context
                .accessibility()
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Table)
                .and_then(|(_, node)| node.bounds())
                .expect("CPU allocation rules table");
            if width < ALLOCATION_RULES_WIDTH as f32 {
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = ALLOCATION_RULES_WIDTH as f32;
                context.frame(&mut surface, &mut fixture);
            }
            for confirm in [false, true] {
                let command = if confirm {
                    format!(
                        "{} · {path} · {} · {}",
                        t!(ALLOCATION_TIERS[0]),
                        t!("cpu_allocation.unavailable_selection"),
                        selection_text(&unbound),
                    )
                } else {
                    t!("common.edit").into_owned()
                };
                invoke(&mut context, Role::Button, &command);
                context.frame(&mut surface, &mut fixture);
                assert!(fixture.0.editor_open());
                let geometry = compact_dialog_geometry(&context);
                let draft = fixture.0.allocation_edit.as_ref().expect("rule draft");
                assert_eq!(draft.tier, confirm.then_some(ALLOCATION_TIERS[0]));
                let choose = t!("cpu_limiter.choose_processors");
                invoke(&mut context, Role::Button, &choose);
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                invoke(&mut context, Role::Button, &choose);
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                invoke(
                    &mut context,
                    Role::Button,
                    &t!("cpu_allocation.use_this_selection"),
                );
                context.frame(&mut surface, &mut fixture);
                assert_eq!(compact_dialog_geometry(&context), geometry);
                let draft = fixture.0.allocation_edit.as_ref().expect("rule draft");
                assert_eq!(draft.rule.focus_selection, repaired);
                assert_eq!(
                    allocation_settings(&fixture.1, hard).rules[0].focus_selection,
                    unbound
                );
                invoke(
                    &mut context,
                    Role::Button,
                    &t!(if confirm {
                        "common.save"
                    } else {
                        "common.cancel"
                    }),
                );
                context.frame(&mut surface, &mut fixture);
                assert!(!fixture.0.editor_open());
                assert_eq!(fixture.1.has_unsaved_changes(), confirm);
            }
            let staged = &allocation_settings(&fixture.1, hard).rules[0];
            assert_eq!(staged.focus_selection, repaired);
            assert_eq!(staged.visible_window_selection, repaired);
            assert_eq!(staged.background_selection, repaired);
            assert!(staged.enabled);
            assert_eq!(
                allocation_settings(fixture.1.persisted(), hard).rules[0].focus_selection,
                unbound
            );
        }
    }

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
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput && node.label() == Some(path_search.as_ref())
            }));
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
                            node.role() == Role::TextInput && node.label() == Some(&label)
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
                        node.role() == Role::TextInput
                            && node.label() == Some(&label)
                            && node.value() == Some(displayed)
                    }));
                    assert_eq!(
                        fixture.1.cpu_limiter.rules[1].focus_allowed_cpu_time_percent,
                        90
                    );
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
            assert!(matches!(
                fixture.0.limiter_edit.as_ref().unwrap().scope,
                LimiterEditScope::CpuTime(0)
            ));
            let label = format!("{} (%)", t!(LIMIT_LABELS[0]));
            let tree = context.accessibility();
            let (field, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(label.as_str())
                })
                .expect("focused Custom CPU time input");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *field,
                data: Some(ActionData::Value("61".into())),
            }));
            context.frame(&mut surface, &mut fixture);
            let mut updated = fixture.1.cpu_limiter.rules[1].clone();
            assert_eq!(updated.focus_allowed_cpu_time_percent, 57);
            updated.focus_allowed_cpu_time_percent = 61;
            invoke(&mut context, Role::Button, &t!("common.save"));
            context.frame(&mut surface, &mut fixture);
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

            let label = format!("{} · {path}", t!("cpu_limiter.load_triggered_affinity"));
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
                    node.role() == Role::TextInput && node.label() == Some(label.as_str())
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

            invoke(&mut context, Role::Button, &t!("common.save"));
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
                        node.role() == Role::TextInput && node.label() == Some(&label)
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
                    node.role() == Role::TextInput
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

    #[test]
    fn allocation_preset_editor_keeps_its_footer_stable_when_choosing_processors() {
        struct Fixture(
            CpuAllocationPreset,
            SettingsEditor,
            Result<CpuTopology, String>,
        );
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(ALLOCATION_PRESET);
                allocation_preset_editor(ui, None, &mut self.0, &mut self.1, &mut self.2, false);
            }
        }

        let preset = CpuAllocationPreset {
            name: "Test".to_owned(),
            selection: crate::cpu_topology::test_selection(1),
        };
        let mut fixture = Fixture(
            preset,
            SettingsEditor::with_settings(Settings::default()),
            Ok(crate::cpu_topology::test_topology()),
        );
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create preset surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut fixture);
        let geometry = compact_dialog_geometry(&context);
        let choose = t!("cpu_limiter.choose_processors");
        for expanded in [true, false] {
            invoke(&mut context, Role::Button, &choose);
            context.frame(&mut surface, &mut fixture);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.label() == Some(choose.as_ref()) && node.is_expanded() == Some(expanded)
            }));
            assert_eq!(compact_dialog_geometry(&context), geometry);
        }
    }

    #[test]
    fn built_in_and_custom_cpu_presets_open_read_only_dialogs() {
        struct Fixture(Editor, SettingsEditor);
        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.presets(ui, Page::CpuSetsSoft, &mut self.1);
            }
        }

        let custom = CpuAllocationPreset {
            name: "My CPU selection".to_owned(),
            selection: crate::cpu_topology::test_selection(1),
        };
        let settings = Settings {
            cpu_allocation_presets: vec![custom.clone()],
            ..Settings::default()
        };
        let topology = crate::cpu_topology::test_topology();
        let built_in = all_processors(&topology, false).expect("fixture processors");
        let editor = Editor {
            topology: Some(Ok(topology)),
            ..Editor::default()
        };
        let mut fixture = Fixture(editor, SettingsEditor::with_settings(settings));
        let mut surface = Offscreen::new(640.0, 600.0, 1.0).expect("create presets surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let click =
            |context: &mut Context, surface: &mut Offscreen, fixture: &mut Fixture, label: &str| {
                let bounds = context
                    .accessibility()
                    .nodes
                    .iter()
                    .find_map(|(_, node)| {
                        (node.role() == Role::Button && node.label() == Some(label))
                            .then(|| node.bounds())
                            .flatten()
                    })
                    .unwrap_or_else(|| panic!("missing preset control {label}"));
                context.input.pointer = Some((
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                ));
                (context.input.pressed, context.input.down) = (true, true);
                context.frame(surface, fixture);
                (context.input.released, context.input.down) = (true, false);
                context.frame(surface, fixture);
                surface.invalidate();
                context.frame(surface, fixture);
            };
        context.frame(&mut surface, &mut fixture);
        for (name, selection) in [
            (t!("cpu_allocation.all"), built_in),
            (
                std::borrow::Cow::Borrowed(custom.name.as_str()),
                custom.selection.clone(),
            ),
        ] {
            click(&mut context, &mut surface, &mut fixture, &name);
            let editor = fixture.0.allocation_preset.as_ref().expect("preview open");
            let AllocationPresetDialog::Preview(preset) = editor else {
                panic!("opened a writable preset editor");
            };
            assert_eq!(preset.selection, selection);
            let text = selection_text(&selection);
            let tree = context.accessibility();
            assert!(tree.nodes.iter().any(
                |(_, node)| node.role() == Role::Dialog && node.label() == Some(name.as_ref())
            ));
            assert!(tree
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some(text.as_str())));
            assert!(!tree
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Button
                    && node.label() == Some(t!("common.save").as_ref())));
            click(
                &mut context,
                &mut surface,
                &mut fixture,
                &t!("common.close"),
            );
            assert!(fixture.0.allocation_preset.is_none());
            fixture.0.topology = Some(Ok(crate::cpu_topology::test_topology()));
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
        }
        assert_eq!(fixture.1.global().cpu_allocation_presets, vec![custom]);
        assert!(!fixture.1.has_unsaved_changes());
    }
}
