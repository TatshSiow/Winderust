use std::{
    borrow::Cow,
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use cpui::{Align, IconName, TableColumn, Tone, Ui, Waker};
use rust_i18n::t;

use crate::{
    application::{
        feature_status::power_plan::{
            automation_detail, current_plan_guid, current_plan_name,
            managed_by_adaptive_processor_power, power_rule_status, runtime_rule_index_in_draft,
        },
        navigation::Page,
        process_rules, SettingsEditor,
    },
    backend::{
        automation::{RuntimeCommandError, RuntimeHandle, RuntimeStatusSnapshot},
        diagnostics,
    },
    config::{
        ByCpuLoadRule, ByCpuLoadStability, ByFocusRule, ByFocusSettings, ByRunningAppRule,
        ByRunningAppSettings, ByTimeRule, CpuLoadPercent, CpuUsageComparison, ExecutableSelector,
        PowerSourceProfile, ProcessGuardSettings, RuleTime, Settings, WeekdaySetting,
        CHECK_INTERVAL_MAX_MS, CHECK_INTERVAL_MIN_MS,
    },
    control::power_plan::{ManualPowerPlanError, PowerPlanStatus},
    cpui_preview::inputs::{restrict, restrict_unsigned, InputFormat},
    features::power_plan_control::by_running_app::{
        preview_matches, rule_name, ByRunningAppPreview, ByRunningAppPreviewMatch,
    },
    power::{self, PowerPlan},
    rules::{decision_engine::matching_by_focus_rules, DecisionState},
};

use super::{
    inputs::slider_stepper,
    notifications::{self, Observed},
    rule_picker::PathField,
    rule_table,
    table::{
        app_rule_table, clear_rule_sort, rule_actions, rule_enabled, rule_toolbar,
        rule_toolbar_with_action, TableSortKey,
    },
    widgets::{
        dialog_footer, rule_editor_buttons, setting_row, settings_card, settings_heading,
        settings_section, stateful_dialog, toggle_card,
    },
};

const PREVIEW: &str = "cpui-preview-power-rules";
const RULE_EDITOR: &str = "cpui-power-rule-editor";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(PREVIEW) || ui.is_dialog_open(RULE_EDITOR)
}

pub(super) enum Action {
    OpenAdaptiveProcessorPower,
}

#[derive(Default)]
pub(super) struct Editor {
    load: Option<Receiver<Result<Vec<PowerPlan>, String>>>,
    plans: Vec<PowerPlan>,
    catalog_loaded: bool,
    loading_failed: bool,
    checked_active_guid: Option<String>,
    switching: Option<Receiver<Result<(), RuntimeCommandError>>>,
    active_plan_error: Observed,
    automation_error: Observed,
    executable: PathField,
    page: Option<Page>,
    focus_preview: FocusPreview,
    running_preview: Option<RunningPreview>,
    preview_start_failed: bool,
    time_rule: Option<RuleDraft<ByTimeRule>>,
    load_rule: Option<RuleDraft<ByCpuLoadRule>>,
    focus_rule: Option<RuleDraft<ByFocusRule>>,
    running_rule: Option<RuleDraft<ByRunningAppRule>>,
    fallback_interval: Option<String>,
    activity_timeout: [Option<String>; 2],
}

impl Editor {
    pub(super) fn switch_pending(&self) -> bool {
        self.switching.is_some()
    }

    pub(super) fn poll_switch(&mut self, ui: &mut Ui<'_>) {
        if let Some(result) = self.switching.as_ref().and_then(receive_switch) {
            self.switching = None;
            match result {
                Ok(()) => {
                    self.load_plans(ui);
                    notifications::success(ui, &t!("power_plan_control.switched"));
                }
                Err(error) => notifications::error(ui, error),
            }
        }
    }

    pub(super) fn reset_drafts(&mut self) {
        self.reset_rule_drafts();
        self.fallback_interval = None;
        self.activity_timeout = [None, None];
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.invalid_setup()
            || self
                .invalid_activity_profiles()
                .into_iter()
                .any(|invalid| invalid)
    }

    pub(super) fn invalid_setup(&self) -> bool {
        self.fallback_interval.is_some()
    }

    pub(super) fn invalid_activity_profiles(&self) -> [bool; 2] {
        self.activity_timeout.each_ref().map(Option::is_some)
    }

    fn reset_rule_drafts(&mut self) {
        self.executable = PathField::default();
        self.time_rule = None;
        self.load_rule = None;
        self.focus_rule = None;
        self.running_rule = None;
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        runtime: &RuntimeHandle,
        status: &RuntimeStatusSnapshot,
    ) -> Option<Action> {
        if self.page != Some(page) {
            ui.close_dialog(PREVIEW);
            ui.close_dialog(RULE_EDITOR);
            self.page = Some(page);
            self.reset_rule_drafts();
            self.reset_preview();
        }
        self.poll_catalog(ui, &status.power_plan_status);
        if self.loading_failed && ui.button(t!("settings.refresh")).outline().clicked() {
            self.load_plans(ui);
        }

        if page == Page::PowerPlanControl {
            let invalid = self.invalid_setup();
            let action = self.overview(ui, settings, runtime, status);
            if self.invalid_setup() != invalid {
                ui.request_repaint();
            }
            return action;
        }
        let invalid = self.invalid_activity_profiles();
        match page {
            Page::ByActivity => self.by_activity(ui, settings),
            Page::ByFocus | Page::ByRunningApp => self.by_app(ui, page, settings, status),
            Page::ByCpuLoad => self.by_cpu_load(ui, settings, status),
            Page::ByTime => self.by_time(ui, settings, status),
            _ => unreachable!("Power Plan Control route received a different page"),
        }
        if self.invalid_activity_profiles() != invalid {
            ui.request_repaint();
        }
        None
    }

    pub(super) fn current_plan_label(
        &mut self,
        ui: &mut Ui<'_>,
        status: &PowerPlanStatus,
    ) -> String {
        current_plan_name(status, self.catalog(ui, status))
    }

    pub(super) fn catalog(&mut self, ui: &mut Ui<'_>, status: &PowerPlanStatus) -> &[PowerPlan] {
        self.poll_catalog(ui, status);
        &self.plans
    }

    fn poll_catalog(&mut self, ui: &mut Ui<'_>, status: &PowerPlanStatus) {
        if let Some(result) = self.load.as_ref().and_then(receive) {
            self.load = None;
            match result {
                Ok(plans) => {
                    self.plans = plans;
                    self.catalog_loaded = true;
                }
                Err(error) => {
                    diagnostics::error("power.list.load_failed", &error);
                    self.loading_failed = true;
                    notifications::warning(ui, t!("power_plan_control.catalog_unavailable"));
                }
            }
        }
        if let Some(current) = &status.current_guid {
            // A load can finish after the runtime has already verified a plan transition.
            for plan in &mut self.plans {
                plan.active = plan.guid.eq_ignore_ascii_case(current);
            }
        }
        if self.catalog_refresh_needed(status.current_guid.as_deref()) {
            self.load_plans(ui);
        }
    }

    fn catalog_refresh_needed(&mut self, current_guid: Option<&str>) -> bool {
        if self.load.is_some() {
            return false;
        }
        let missing_active_plan = current_guid.is_some_and(|guid| {
            if self
                .checked_active_guid
                .as_deref()
                .is_some_and(|checked| checked.eq_ignore_ascii_case(guid))
            {
                return false;
            }
            self.checked_active_guid = Some(guid.to_owned());
            !self
                .plans
                .iter()
                .any(|plan| plan.guid.eq_ignore_ascii_case(guid))
        });
        missing_active_plan || (!self.catalog_loaded && !self.loading_failed)
    }

    fn load_plans(&mut self, ui: &mut Ui<'_>) {
        self.loading_failed = false;
        let (sender, receiver) = mpsc::channel();
        let waker = ui.waker();
        match thread::Builder::new()
            .name("winderust-cpui-power-plans".into())
            .spawn(move || {
                let _ = sender.send(power::list_plans());
                waker.wake();
            }) {
            Ok(_) => self.load = Some(receiver),
            Err(error) => {
                diagnostics::error("power.list.start_failed", &error);
                self.loading_failed = true;
                notifications::warning(ui, t!("power_plan_control.catalog_unavailable"));
            }
        }
    }

    fn overview(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        runtime: &RuntimeHandle,
        status: &RuntimeStatusSnapshot,
    ) -> Option<Action> {
        let status = &status.power_plan_status;
        let active = current_plan_guid(status, &self.plans);
        let managed = managed_by_adaptive_processor_power(status, &self.plans);
        let read_error = status
            .active_plan_read_error
            .as_deref()
            .filter(|_| !managed)
            .map(|error| {
                format!(
                    "{}\n{error}",
                    t!("power_plan_control.active_plan_read_failed")
                )
            });
        self.active_plan_error.update(
            ui,
            "active-power-plan-read-error",
            read_error.as_deref(),
            Tone::Warning,
        );
        let automation = if !managed && read_error.is_none() {
            automation_detail(
                status,
                &self.plans,
                active,
                settings.persisted().general.enabled,
            )
        } else {
            None
        };
        self.automation_error.update(
            ui,
            "power-plan-automation-error",
            automation
                .as_ref()
                .filter(|(_, failed)| *failed)
                .map(|(detail, _)| detail.as_str()),
            Tone::Danger,
        );
        let has_other_plans = self.plans.iter().any(|plan| !plan.managed_adaptive);
        let open_adaptive = settings_section(ui, &t!("common.power_plan"), |ui| {
            settings_card(ui).children(|ui| {
                if managed {
                    let label = t!("common.current_power_plan");
                    let selector = |ui: &mut Ui<'_>| {
                        ui.select(&mut (), &[((), power::ADAPTIVE_PLAN_NAME)])
                            .w(216)
                            .aria_label(&label)
                            .disabled(true);
                    };
                    let shortcut = |ui: &mut Ui<'_>| {
                        ui.button(t!("nav.adaptive_processor_power"))
                            .outline()
                            .clicked()
                    };
                    if ui.available_width() < 560.0 {
                        setting_row(ui, &label, None, selector);
                        return shortcut(ui);
                    }
                    return setting_row(ui, &label, None, |ui| {
                        ui.row().gap(8).items_center().children(|ui| {
                            let open = shortcut(ui);
                            selector(ui);
                            open
                        })
                    });
                }

                let mut selected = active.map(str::to_owned);
                let disabled = self.switching.is_some()
                    || self.load.is_some()
                    || self.loading_failed
                    || !has_other_plans;
                let label = t!("common.current_power_plan");
                let help = self
                    .switching
                    .is_some()
                    .then(|| t!("power_plan_control.switching"));
                let mut choices = plan_choices(&self.plans, selected.as_ref(), true);
                if disabled && selected.is_none() {
                    choices[0].1 = t!(if self.load.is_some() {
                        "common.loading"
                    } else {
                        "common.unavailable"
                    });
                }
                let changed = setting_row(ui, &label, help.as_deref(), |ui| {
                    ui.select(&mut selected, &choices)
                        .w(216)
                        .aria_label(&label)
                        .disabled(disabled)
                        .changed()
                });
                if let Some(guid) = selected.filter(|guid| {
                    changed && !active.is_some_and(|active| active.eq_ignore_ascii_case(guid))
                }) {
                    match runtime.request_power_plan_switch(guid) {
                        Ok(result) => self.switching = Some(result),
                        Err(error) => notifications::error(ui, switch_error(error)),
                    }
                }
                if let Some((detail, false)) = automation {
                    ui.text(detail).muted();
                }
                false
            })
        });
        settings_section(ui, &t!("power_plan_control.switching_settings"), |ui| {
            settings_card(ui).children(|ui| {
                let mut pause = settings
                    .global()
                    .general
                    .pause_power_plan_switching_while_plugged_in;
                let label = t!("power_plan_control.pause_plugged");
                if setting_row(ui, &label, None, |ui| {
                    ui.switch(&mut pause, "").aria_label(&label).changed()
                }) {
                    settings.edit_global(|settings| {
                        settings.general.pause_power_plan_switching_while_plugged_in = pause
                    });
                }
                ui.separator();
                let mut restore = settings.global().general.restore_previous_power_plan;
                let label = t!("power_plan_control.restore_previous_plan");
                if setting_row(
                    ui,
                    &label,
                    Some(&t!("power_plan_control.restore_previous_plan_help")),
                    |ui| ui.switch(&mut restore, "").aria_label(&label).changed(),
                ) {
                    settings.edit_global(|settings| {
                        settings.general.restore_previous_power_plan = restore
                    });
                }
                ui.separator();
                let label = format!(
                    "{} (ms)",
                    t!("power_plan_control.fallback_polling_interval")
                );
                let mut interval = settings.global().general.check_interval_ms;
                let previous = interval;
                setting_row(
                    ui,
                    &label,
                    Some(&t!("power_plan_control.fallback_polling_interval_help")),
                    |ui| {
                        slider_value(
                            ui,
                            &label,
                            &mut interval,
                            CHECK_INTERVAL_MIN_MS..=CHECK_INTERVAL_MAX_MS,
                            250,
                            &mut self.fallback_interval,
                        );
                    },
                );
                if self.fallback_interval.is_some() {
                    ui.alert(t!("power_plan_control.invalid_fallback_polling_interval"))
                        .danger();
                }
                if previous != interval {
                    settings.edit_global(|settings| settings.general.check_interval_ms = interval);
                }
            });
        });

        open_adaptive.then_some(Action::OpenAdaptiveProcessorPower)
    }

    fn by_activity(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        let mut draft = settings.by_activity.clone();
        let source = usize::from(settings.selected_power_source() == PowerSourceProfile::OnBattery);
        let timeout = &mut self.activity_timeout[source];
        toggle_card(ui, &mut draft.enabled, &t!("by_activity.enable"), None);
        settings_section(ui, &t!("by_activity.power_plans"), |ui| {
            settings_card(ui).children(|ui| {
                plan_field(
                    ui,
                    "by_activity.idle_plan",
                    &mut draft.power_plans.power_save_guid,
                    &self.plans,
                    false,
                    false,
                );
                ui.separator();
                plan_field(
                    ui,
                    "by_activity.active_plan",
                    &mut draft.power_plans.performance_guid,
                    &self.plans,
                    false,
                    false,
                );
            });
        });
        settings_section(ui, &t!("by_activity.input_detection"), |ui| {
            settings_card(ui).children(|ui| {
                let selected = [
                    draft.input_detection.keyboard,
                    draft.input_detection.mouse,
                    draft.input_detection.controller,
                ]
                .into_iter()
                .filter(|selected| *selected)
                .count();
                let inputs = [
                    (
                        "by_activity.keyboard_input",
                        &mut draft.input_detection.keyboard,
                    ),
                    ("by_activity.mouse_input", &mut draft.input_detection.mouse),
                    (
                        "by_activity.controller_input",
                        &mut draft.input_detection.controller,
                    ),
                ];
                for (key, input) in inputs {
                    let label = t!(key);
                    let last = selected == 1 && *input;
                    if setting_row(ui, &label, None, |ui| {
                        ui.switch(input, "")
                            .aria_label(&label)
                            .disabled(last)
                            .changed()
                    }) {
                        draft.switch_to_performance_on_resume = true;
                    }
                    ui.separator();
                }
                let label = format!("{} (s)", t!("by_activity.idle_timeout"));
                setting_row(
                    ui,
                    &label,
                    Some(&t!("by_activity.idle_timeout_help")),
                    |ui| {
                        slider_value(
                            ui,
                            &label,
                            &mut draft.idle_timeout_seconds,
                            1..=3600,
                            1,
                            timeout,
                        );
                    },
                );
                if timeout.is_some() {
                    ui.alert(t!("by_activity.invalid_idle_timeout")).danger();
                }
            });
        });
        if draft.enabled && !draft.input_detection.any_enabled() {
            ui.alert(t!("by_activity.input_detection_help")).warning();
        } else if draft != settings.by_activity {
            settings.by_activity = draft;
        }
    }

    fn by_app(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let focus = page == Page::ByFocus;
        let (enable_key, enable_help) = if focus {
            ("by_focus.enable", "by_focus.enable_help")
        } else {
            ("by_running_app.enable", "by_running_app.enable_help")
        };
        let current = if focus {
            settings.by_focus.enabled
        } else {
            settings.by_running_app.enabled
        };
        let mut enabled = current;
        toggle_card(ui, &mut enabled, &t!(enable_key), Some(&t!(enable_help)));
        if enabled != current {
            if focus {
                settings.by_focus.enabled = enabled;
            } else {
                settings.by_running_app.enabled = enabled;
            }
        }
        settings_heading(ui, &t!("common.rules"));
        let (preview, add_rule) = if focus {
            let (rules, preview, add_rule) = app_rules(
                ui,
                &settings.by_focus.rules,
                &mut self.focus_rule,
                RuleTableStatus::new(settings, status, DecisionState::ByFocus, enabled, |s| {
                    &s.by_focus.rules
                }),
                &self.plans,
                |rule| AppRuleFields {
                    name: &mut rule.name,
                    enabled: &mut rule.enabled,
                    selector: &rule.selector,
                    plan: &mut rule.power_plan_guid,
                },
            );
            if let Some(rules) = rules {
                settings.by_focus.rules = rules;
            }
            (preview, add_rule)
        } else {
            let (rules, preview, add_rule) = app_rules(
                ui,
                &settings.by_running_app.rules,
                &mut self.running_rule,
                RuleTableStatus::new(
                    settings,
                    status,
                    DecisionState::ByRunningApp,
                    enabled,
                    |s| &s.by_running_app.rules,
                ),
                &self.plans,
                |rule| AppRuleFields {
                    name: &mut rule.name,
                    enabled: &mut rule.enabled,
                    selector: &rule.selector,
                    plan: &mut rule.power_plan_guid,
                },
            );
            if let Some(rules) = rules {
                settings.by_running_app.rules = rules;
            }
            (preview, add_rule)
        };
        if preview {
            self.reset_preview();
            ui.open_dialog(PREVIEW);
        }
        let guard = (!focus).then(|| &settings.global().advanced.process_guard);
        let selector = self
            .executable
            .add_rule_dialog(ui, add_rule, false, guard, |selector| {
                if focus {
                    process_rules::can_add_by_focus_target(settings, selector)
                } else {
                    process_rules::can_add_by_running_app_target(settings, selector)
                }
            });
        if let Some(selector) = selector {
            if focus {
                settings
                    .by_focus
                    .rules
                    .push(process_rules::new_by_focus_rule(selector, None));
            } else {
                settings
                    .by_running_app
                    .rules
                    .push(process_rules::new_by_running_app_rule(selector, None));
            }
        }
        self.preview(ui, focus, settings);
    }

    fn reset_preview(&mut self) {
        self.focus_preview = FocusPreview::default();
        self.running_preview = None;
        self.preview_start_failed = false;
    }

    fn preview(&mut self, ui: &mut Ui<'_>, focus: bool, settings: &SettingsEditor) {
        let body_height = (ui.window_size().1 - 216.0).clamp(100.0, 280.0);
        let (done, finished) =
            stateful_dialog(ui, PREVIEW, t!("common.preview_matches"), |ui, open| {
                if focus {
                    let label = t!("common.executable_path");
                    ui.text_input(&mut self.focus_preview.input)
                        .aria_label(&label)
                        .placeholder(&label);
                }
                ui.scroll().w_fill().h(body_height).gap(8).children(|ui| {
                    if focus {
                        self.focus_preview
                            .view(ui, &settings.by_focus, &self.plans, open);
                    } else {
                        if open && self.running_preview.is_none() && !self.preview_start_failed {
                            match RunningPreview::start(
                                settings.by_running_app.clone(),
                                settings.global().advanced.process_guard.clone(),
                            ) {
                                Ok(preview) => self.running_preview = Some(preview),
                                Err(error) => {
                                    diagnostics::error("power.preview.start_failed", &error);
                                    self.preview_start_failed = true;
                                    notifications::warning(
                                        ui,
                                        t!("by_running_app.preview_failed", error = error),
                                    );
                                }
                            }
                        }
                        if let Some(preview) = &mut self.running_preview {
                            preview.view(ui, &self.plans, open);
                        } else {
                            ui.text(t!("common.unavailable")).muted();
                        }
                    }
                });
                dialog_footer(ui, |ui| ui.button(t!("common.done")).primary().clicked())
            });
        if done == Some(true) {
            ui.close_dialog(PREVIEW);
        }
        if finished {
            self.reset_preview();
        }
    }

    fn by_time(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_time.enabled;
        toggle_card(ui, &mut enabled, &t!("by_time.enable"), None);
        if enabled != settings.by_time.enabled {
            settings.by_time.enabled = enabled;
        }
        if let Some(rules) = schedule_rules(
            ui,
            &settings.by_time.rules,
            &mut self.time_rule,
            RuleTableStatus::new(settings, status, DecisionState::ByTime, enabled, |s| {
                &s.by_time.rules
            }),
            |rule| {
                let configured = !rule.days.is_empty() && rule.start_time != rule.end_time;
                ScheduleRuleFields {
                    name: &rule.name,
                    enabled: &mut rule.enabled,
                    plans: [rule.power_plan_guid.as_deref().filter(|_| configured), None],
                }
            },
            |ui, rule, inputs| time_rule(ui, rule, &self.plans, inputs),
        ) {
            settings.by_time.rules = rules;
        }
    }

    fn by_cpu_load(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        status: &RuntimeStatusSnapshot,
    ) {
        let mut enabled = settings.by_cpu_load.enabled;
        toggle_card(ui, &mut enabled, &t!("by_cpu_load.enable"), None);
        if enabled != settings.by_cpu_load.enabled {
            settings.by_cpu_load.enabled = enabled;
        }
        if let Some(rules) = schedule_rules(
            ui,
            &settings.by_cpu_load.rules,
            &mut self.load_rule,
            RuleTableStatus::new(settings, status, DecisionState::ByCpuLoad, enabled, |s| {
                &s.by_cpu_load.rules
            }),
            |rule| ScheduleRuleFields {
                name: &rule.name,
                enabled: &mut rule.enabled,
                plans: [
                    rule.power_plan_guid.as_deref(),
                    rule.else_power_plan_guid
                        .as_deref()
                        .filter(|_| rule.else_enabled),
                ],
            },
            |ui, rule, inputs| load_rule(ui, rule, &self.plans, inputs),
        ) {
            settings.by_cpu_load.rules = rules;
        }
    }
}

struct RuleDraft<T> {
    source: PowerSourceProfile,
    index: Option<usize>,
    rule: T,
    inputs: RuleInputs,
}

#[derive(Default)]
struct RuleInputs {
    start: Option<String>,
    end: Option<String>,
    threshold: Option<String>,
    upper: Option<String>,
    duration: Option<String>,
    release: Option<String>,
    release_upper: Option<String>,
    hold: Option<String>,
}

enum RuleAction {
    Move(usize),
    Edit,
    Remove,
}

struct RuleTableStatus<'a> {
    source: PowerSourceProfile,
    status: &'a PowerPlanStatus,
    state: DecisionState,
    enabled: bool,
    selected: Option<usize>,
}

impl<'a> RuleTableStatus<'a> {
    fn new<T: Eq>(
        settings: &SettingsEditor,
        runtime: &'a RuntimeStatusSnapshot,
        state: DecisionState,
        enabled: bool,
        rules: impl Fn(&Settings) -> &[T],
    ) -> Self {
        let source = settings.selected_power_source();
        let published = runtime
            .power_plan_rule_context
            .as_ref()
            .filter(|context| context.source == source);
        let published = published.map(|context| match source {
            PowerSourceProfile::PluggedIn => context.settings.as_ref(),
            PowerSourceProfile::OnBattery => context.settings.battery_profile(),
        });
        let status = &runtime.power_plan_status;
        Self {
            source,
            state,
            status,
            enabled: enabled && settings.global().general.enabled,
            selected: runtime_rule_index_in_draft(
                published.map(&rules),
                rules(settings),
                status.rule_index,
            ),
        }
    }

    fn key(
        &self,
        index: usize,
        enabled: bool,
        configured: bool,
        plans: [Option<&str>; 2],
    ) -> &'static str {
        power_rule_status(
            self.enabled && enabled,
            configured,
            self.selected == Some(index),
            self.state,
            plans,
            self.status,
        )
    }

    fn badge(
        &self,
        ui: &mut Ui<'_>,
        index: usize,
        enabled: bool,
        configured: bool,
        plans: [Option<&str>; 2],
    ) {
        let key = self.key(index, enabled, configured, plans);
        let tone = match key {
            "common.applied" => Tone::Success,
            "common.waiting" => Tone::Warning,
            "common.error" => Tone::Danger,
            _ => Tone::Neutral,
        };
        ui.badge(t!(key)).tone(tone);
    }
}

struct ScheduleRuleFields<'a> {
    name: &'a str,
    enabled: &'a mut bool,
    plans: [Option<&'a str>; 2],
}

fn schedule_rules<T: Clone + Default + PartialEq>(
    ui: &mut Ui<'_>,
    rules: &[T],
    draft: &mut Option<RuleDraft<T>>,
    status: RuleTableStatus<'_>,
    identity: impl Fn(&mut T) -> ScheduleRuleFields<'_>,
    fields: impl FnOnce(&mut Ui<'_>, &mut T, &mut RuleInputs) -> Result<(), String>,
) -> Option<Vec<T>> {
    let source = status.source;
    let mut edited = rules.to_vec();
    let mut action = None;
    settings_heading(ui, &t!("common.rules"));
    let (rows, add_rule) = rule_toolbar(ui, rules, |query, _| {
        let index = query.source_index;
        query.matches(&visible_rule_name(identity(&mut edited[index]).name, index))
    });
    if add_rule {
        *draft = Some(RuleDraft {
            source,
            index: None,
            rule: T::default(),
            inputs: RuleInputs::default(),
        });
        ui.open_dialog(RULE_EDITOR);
    }
    let [enable, state, name, actions] = [
        "common.enable",
        "common.status",
        "common.rule_name",
        "common.actions",
    ]
    .map(|key| t!(key));
    let columns = [
        TableColumn::new(&enable)
            .sortable()
            .w(64)
            .align(Align::Center),
        TableColumn::new(&state).sortable().w(88),
        TableColumn::new(&name).sortable(),
        TableColumn::new(&actions).w(152).align(Align::End),
    ];
    let rows = rows.sorted(ui, |index, column| {
        let rule = identity(&mut edited[index]);
        match column {
            0 => TableSortKey::number(*rule.enabled),
            1 => TableSortKey::text(t!(status.key(index, *rule.enabled, true, rule.plans))),
            2 => TableSortKey::text(visible_rule_name(rule.name, index)),
            _ => TableSortKey::Empty,
        }
    });
    rule_table(ui, &columns, rows, 500, 48, |row, index| {
        let ScheduleRuleFields {
            name,
            enabled,
            plans,
        } = identity(&mut edited[index]);
        row.cell(|ui| rule_enabled(ui, enabled));
        row.cell(|ui| status.badge(ui, index, *enabled, true, plans));
        row.cell(|ui| rule_name_label(ui, name, index));
        row.cell(|ui| {
            if let Some(value) = rule_table_actions(ui, index, rules.len()) {
                action = Some((index, value));
            }
        });
    });
    apply_rule_action(ui, &mut edited, draft, source, action);
    rule_editor(
        ui,
        &mut edited,
        draft,
        source,
        true,
        |rule| identity(rule).name,
        fields,
    );
    (edited != rules).then_some(edited)
}

fn rule_name_label(ui: &mut Ui<'_>, name: &str, index: usize) {
    if name.trim().is_empty() {
        ui.text(visible_rule_name(name, index)).muted();
    } else {
        ui.text(name).truncate().tooltip(name);
    }
}

fn visible_rule_name(name: &str, index: usize) -> Cow<'_, str> {
    if name.trim().is_empty() {
        t!("common.rule", number = index + 1)
    } else {
        Cow::Borrowed(name)
    }
}

fn rule_table_actions(ui: &mut Ui<'_>, index: usize, count: usize) -> Option<RuleAction> {
    ui.row().gap(4).items_center().children(|ui| {
        let mut action = None;
        for (key, icon, target) in [
            (
                "common.move_rule_up",
                IconName::ArrowUp,
                index.checked_sub(1),
            ),
            (
                "common.move_rule_down",
                IconName::ArrowDown,
                (index + 1 < count).then_some(index + 1),
            ),
        ] {
            let label = t!(key);
            let clicked = ui
                .button("")
                .ghost()
                .small()
                .icon(icon)
                .icon_only()
                .tooltip(&label)
                .aria_label(&label)
                .disabled(target.is_none())
                .clicked();
            if let Some(target) = target.filter(|_| clicked) {
                action = Some(RuleAction::Move(target));
            }
        }
        let (edit, remove) = rule_actions(ui);
        if edit {
            action = Some(RuleAction::Edit);
        }
        if remove {
            action = Some(RuleAction::Remove);
        }
        action
    })
}

fn apply_rule_action<T: Clone>(
    ui: &mut Ui<'_>,
    rules: &mut Vec<T>,
    draft: &mut Option<RuleDraft<T>>,
    source: PowerSourceProfile,
    action: Option<(usize, RuleAction)>,
) {
    match action {
        Some((index, RuleAction::Edit)) => {
            *draft = Some(RuleDraft {
                source,
                index: Some(index),
                rule: rules[index].clone(),
                inputs: RuleInputs::default(),
            });
            ui.open_dialog(RULE_EDITOR);
        }
        Some((index, RuleAction::Remove)) => {
            rules.remove(index);
        }
        Some((index, RuleAction::Move(target))) => {
            rules.swap(index, target);
            clear_rule_sort(ui);
        }
        None => {}
    }
}

fn rule_editor<T: Clone>(
    ui: &mut Ui<'_>,
    rules: &mut Vec<T>,
    draft: &mut Option<RuleDraft<T>>,
    source: PowerSourceProfile,
    fixed_height: bool,
    rule_name: impl FnOnce(&mut T) -> &str,
    fields: impl FnOnce(&mut Ui<'_>, &mut T, &mut RuleInputs) -> Result<(), String>,
) {
    if draft.as_ref().is_some_and(|draft| draft.source != source) {
        *draft = None;
    }
    let Some(active_draft) = draft.as_mut() else {
        ui.close_dialog(RULE_EDITOR);
        return;
    };
    let editing = active_draft.index.is_some();
    let title = t!(if editing {
        "common.edit_rule"
    } else {
        "common.add_rule"
    });
    let maximum = (ui.window_size().1 - 152.0).max(100.0);
    let (save, finished) = stateful_dialog(ui, RULE_EDITOR, title, |ui, _| {
        let validation = ui
            .scroll()
            .w_fill()
            .max_h(maximum)
            .when(fixed_height, |body| body.h(maximum.min(460.0)))
            .gap(8)
            .children(|ui| {
                let validation = fields(ui, &mut active_draft.rule, &mut active_draft.inputs);
                if let Err(error) = &validation {
                    ui.alert(error).danger();
                }
                validation
            });
        let name = rule_name(&mut active_draft.rule);
        let valid = validation.is_ok() && !name.trim().is_empty();
        rule_editor_buttons(ui, RULE_EDITOR, valid, editing)
    });
    if save == Some(true) {
        if let Some(index) = active_draft.index {
            if let Some(rule) = rules.get_mut(index) {
                *rule = active_draft.rule.clone();
            }
        } else {
            rules.push(active_draft.rule.clone());
        }
    }
    if finished {
        *draft = None;
    }
}

type FocusResult = Result<Vec<FocusMatch>, String>;

#[derive(Default)]
struct FocusPreview {
    input: String,
    checked_path: Option<PathBuf>,
    result: Option<FocusResult>,
    reading: Option<Receiver<FocusResult>>,
}

struct FocusMatch {
    index: usize,
    rule: String,
    plan: String,
}

impl FocusPreview {
    fn view(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &ByFocusSettings,
        plans: &[PowerPlan],
        open: bool,
    ) {
        let path = process_rules::power_rule_path(&self.input).map(Path::new);
        if let Some(result) = self.reading.as_ref().filter(|_| open).and_then(receive) {
            self.reading = None;
            if let Some(error) = result
                .as_ref()
                .err()
                .filter(|_| path == self.checked_path.as_deref())
            {
                notifications::warning(ui, t!("by_focus.preview_failed", error = error));
            }
            self.result = Some(result);
        }
        let Some(path) = path else {
            if !self.input.trim().is_empty() {
                ui.text(t!("common.executable_path_format_hint")).muted();
            }
            return;
        };
        if open && self.checked_path.as_deref() != Some(path) && self.reading.is_none() {
            let (send, read) = mpsc::channel();
            let checked = path.to_path_buf();
            let candidate = checked.clone();
            let settings = settings.clone();
            let wake = ui.waker();
            self.checked_path = Some(checked);
            self.result = None;
            match thread::Builder::new()
                .name("winderust-focus-preview".into())
                .spawn(move || {
                    let matches = matching_by_focus_rules(&settings, &candidate)
                        .map(|(index, rule, plan)| FocusMatch {
                            index,
                            rule: rule.selector.value().to_owned(),
                            plan: plan.to_owned(),
                        })
                        .collect();
                    if send.send(Ok(matches)).is_ok() {
                        wake.wake();
                    }
                }) {
                Ok(_) => self.reading = Some(read),
                Err(error) => {
                    notifications::warning(ui, t!("by_focus.preview_failed", error = error));
                    self.result = Some(Err(error.to_string()));
                }
            }
        }
        let path_matches = self.checked_path.as_deref() == Some(path);
        match self.result.as_ref().filter(|_| path_matches) {
            Some(Ok(matches)) => {
                let Some((primary, others)) = matches.split_first() else {
                    ui.text(t!("power_plan_control.preview_no_winner")).muted();
                    return;
                };
                winner(
                    ui,
                    &rule_label(primary.index, &primary.rule),
                    Some(&primary.plan),
                    plans,
                );
                if !others.is_empty() {
                    settings_heading(ui, &t!("by_focus.preview_other_matches"));
                }
                for other in others {
                    ui.field(rule_label(other.index, &other.rule))
                        .children(|ui| {
                            ui.text(plan_name(plans, Some(&other.plan)));
                        });
                }
            }
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
            }
            None => {
                ui.text(t!("common.loading")).muted();
            }
        }
    }
}

struct RunningPreview {
    settings: Arc<ByRunningAppSettings>,
    request: Sender<Waker>,
    responses: Receiver<Result<ByRunningAppPreview, String>>,
    last: Option<Result<ByRunningAppPreview, String>>,
    waiting: bool,
}

impl RunningPreview {
    fn start(settings: ByRunningAppSettings, guard: ProcessGuardSettings) -> std::io::Result<Self> {
        let (request, requests) = mpsc::channel::<Waker>();
        let (send, responses) = mpsc::channel();
        let settings = Arc::new(settings);
        let snapshot = Arc::clone(&settings);
        thread::Builder::new()
            .name("winderust-running-app-preview".into())
            .spawn(move || {
                let mut next = Instant::now();
                for wake in requests {
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                    let result = preview_matches(&snapshot, &guard);
                    next = Instant::now() + Duration::from_secs(1);
                    if send.send(result).is_err() {
                        break;
                    }
                    wake.wake();
                }
            })?;
        Ok(Self {
            settings,
            request,
            responses,
            last: None,
            waiting: false,
        })
    }

    fn record(&mut self, ui: &mut Ui<'_>, result: Result<ByRunningAppPreview, String>) {
        if let Err(error) = &result {
            let last_error = self.last.as_ref().and_then(|last| last.as_ref().err());
            if last_error != Some(error) {
                notifications::warning(ui, t!("by_running_app.preview_failed", error = error));
            }
        }
        self.last = Some(result);
    }

    fn view(&mut self, ui: &mut Ui<'_>, plans: &[PowerPlan], open: bool) {
        if let Some(result) = open.then(|| receive(&self.responses)).flatten() {
            self.record(ui, result);
            self.waiting = false;
        }
        if open && !self.waiting {
            if self.request.send(ui.waker()).is_err() {
                self.record(ui, Err(t!("common.unavailable").into_owned()));
            }
            self.waiting = true;
        }
        match &self.last {
            None => {
                ui.text(t!("by_running_app.preview_loading")).muted();
            }
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
            }
            Some(Ok(preview)) => {
                if let Some((index, rule)) = preview
                    .winner
                    .and_then(|i| self.settings.rules.get(i).map(|r| (i, r)))
                {
                    winner(
                        ui,
                        &rule_label(index, rule_name(rule)),
                        rule.configured_plan(),
                        plans,
                    );
                } else {
                    ui.text(t!("power_plan_control.preview_no_winner")).muted();
                }
                for (index, (rule, rows)) in
                    self.settings.rules.iter().zip(&preview.rules).enumerate()
                {
                    ui.card().children(|ui| {
                        settings_heading(ui, &rule_label(index, rule_name(rule)));
                        if !rule.enabled {
                            ui.text(t!("common.disabled")).muted();
                        } else if rule.configured_plan().is_none() {
                            ui.text(t!("by_running_app.preview_no_plan")).muted();
                        } else if preview.winner.is_some_and(|winner| winner < index)
                            && rows
                                .iter()
                                .any(|row| row.kind == ByRunningAppPreviewMatch::Match)
                        {
                            ui.text(t!(
                                "by_running_app.preview_lower_priority",
                                plan = plan_name(plans, rule.configured_plan())
                            ))
                            .muted();
                        }
                        if rows.is_empty() {
                            ui.text(t!("by_running_app.preview_no_matches")).muted();
                        }
                        for (kind, label) in [
                            (
                                ByRunningAppPreviewMatch::Match,
                                "by_running_app.preview_matches",
                            ),
                            (
                                ByRunningAppPreviewMatch::SameNameDifferentPath,
                                "by_running_app.preview_same_name",
                            ),
                            (
                                ByRunningAppPreviewMatch::Unavailable,
                                "by_running_app.preview_unavailable",
                            ),
                        ] {
                            let mut rows =
                                rows.iter().filter(|entry| entry.kind == kind).peekable();
                            if rows.peek().is_none() {
                                continue;
                            }
                            ui.text(t!(label)).muted();
                            for entry in rows {
                                let name = entry
                                    .path
                                    .as_deref()
                                    .unwrap_or_else(|| Path::new(rule.selector.value()))
                                    .file_name()
                                    .and_then(|value| value.to_str())
                                    .unwrap_or_else(|| rule.selector.value());
                                ui.row().items_center().gap(8).children(|ui| {
                                    ui.icon(IconName::Monitor);
                                    ui.text(t!("by_running_app.preview_pid", pid = entry.pid));
                                    ui.text(name).truncate().tooltip(name);
                                });
                                if let Some(path) = &entry.path {
                                    ui.text(path.display()).truncate().tooltip(path.display());
                                } else {
                                    ui.text(t!("by_running_app.preview_path_unavailable"))
                                        .muted();
                                }
                            }
                        }
                    });
                }
            }
        }
    }
}

fn rule_label(index: usize, rule: &str) -> String {
    format!(
        "{} · {}",
        t!("common.rule", number = index + 1),
        rule.trim_start()
    )
}

fn winner(ui: &mut Ui<'_>, rule: &str, plan: Option<&str>, plans: &[PowerPlan]) {
    ui.text(t!(
        "power_plan_control.preview_winner",
        rule = rule,
        plan = plan_name(plans, plan)
    ));
}

fn plan_name(plans: &[PowerPlan], guid: Option<&str>) -> String {
    guid.and_then(|guid| {
        plans
            .iter()
            .find(|plan| plan.guid.eq_ignore_ascii_case(guid))
    })
    .map_or_else(
        || t!("common.selected_plan_unavailable").into_owned(),
        |plan| plan.name.clone(),
    )
}

fn receive_switch(
    receiver: &Receiver<Result<(), RuntimeCommandError>>,
) -> Option<Result<(), String>> {
    match receiver.try_recv() {
        Ok(result) => Some(result.map_err(switch_error)),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => {
            Some(Err(switch_error(RuntimeCommandError::WorkerExited)))
        }
    }
}

fn switch_error(error: RuntimeCommandError) -> String {
    let key = match error {
        RuntimeCommandError::PowerPlanUnavailable => "common.selected_plan_unavailable",
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ManagedByAdaptive) => {
            "power_plan_control.switch_managed_active"
        }
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ManagedTarget) => {
            "power_plan_control.switch_managed_target"
        }
        RuntimeCommandError::PowerPlan(ManualPowerPlanError::ActiveRecoveryPending(detail)) => {
            diagnostics::error("power.manual_switch.recovery_pending", &detail);
            "power_plan_control.switch_active_recovery_pending"
        }
        RuntimeCommandError::RuntimeStopped | RuntimeCommandError::WorkerExited => {
            "power_plan_control.switch_runtime_unavailable"
        }
        RuntimeCommandError::QueueFull => "power_plan_control.switch_busy",
        RuntimeCommandError::InvalidRequest(detail)
        | RuntimeCommandError::CommandFailed(detail)
        | RuntimeCommandError::PowerPlan(ManualPowerPlanError::SwitchFailed(detail)) => {
            diagnostics::error("power.manual_switch.failed", &detail);
            "power_plan_control.switch_failed"
        }
    };
    t!(key).into_owned()
}

fn receive<T, E: std::fmt::Display>(
    receiver: &Receiver<Result<T, E>>,
) -> Option<Result<T, String>> {
    match receiver.try_recv() {
        Ok(result) => Some(result.map_err(|error| error.to_string())),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(t!("common.unavailable").into_owned())),
    }
}

fn slider_value(
    ui: &mut Ui<'_>,
    label: &str,
    value: &mut u64,
    range: RangeInclusive<u64>,
    step: u64,
    invalid: &mut Option<String>,
) {
    ui.row()
        .w_fill()
        .max_w(320)
        .items_center()
        .gap(4)
        .children(|ui| {
            let mut raw = invalid.take().unwrap_or_else(|| value.to_string());
            if ui.slider(value, range.clone()).aria_label(label).changed() {
                raw = value.to_string();
            }
            let decrease = ui.locale().decrease;
            if ui
                .button(decrease)
                .icon(IconName::Minus)
                .icon_only()
                .outline()
                .tooltip(decrease)
                .disabled(*value <= *range.start())
                .clicked()
            {
                raw = value
                    .saturating_sub(step)
                    .clamp(*range.start(), *range.end())
                    .to_string();
            }
            restrict_unsigned(ui, &mut raw, &range, |ui, text| {
                ui.text_input(text).w(72).aria_label(label).response()
            });
            let increase = ui.locale().increase;
            if ui
                .button(increase)
                .icon(IconName::Plus)
                .icon_only()
                .outline()
                .tooltip(increase)
                .disabled(*value >= *range.end())
                .clicked()
            {
                raw = value
                    .saturating_add(step)
                    .clamp(*range.start(), *range.end())
                    .to_string();
            }
            update_number(value, &range, invalid, raw);
        });
}

fn update_number(
    value: &mut u64,
    range: &RangeInclusive<u64>,
    invalid: &mut Option<String>,
    raw: String,
) {
    match raw.parse() {
        Ok(parsed) if parsed == *value || range.contains(&parsed) => *value = parsed,
        _ => *invalid = Some(raw),
    }
}

fn plan_field(
    ui: &mut Ui<'_>,
    key: &str,
    selected: &mut Option<String>,
    plans: &[PowerPlan],
    require_plan: bool,
    disabled: bool,
) -> bool {
    let choices = plan_choices(plans, selected.as_ref(), require_plan);
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        ui.select(selected, &choices)
            .w(216)
            .aria_label(&label)
            .disabled(disabled)
            .changed()
    })
}

fn plan_choices<'a>(
    plans: &'a [PowerPlan],
    selected: Option<&String>,
    require_plan: bool,
) -> Vec<(Option<String>, Cow<'a, str>)> {
    let mut choices = Vec::new();
    if !require_plan || selected.is_none() {
        choices.push((
            None,
            if require_plan {
                t!("power_plan_control.choose_plan")
            } else {
                t!("common.none")
            },
        ));
    }
    for plan in plans.iter().filter(|plan| !plan.managed_adaptive) {
        let guid = selected
            .filter(|guid| guid.eq_ignore_ascii_case(&plan.guid))
            .unwrap_or(&plan.guid);
        choices.push((Some(guid.clone()), plan.name.as_str().into()));
    }
    if let Some(guid) = selected {
        if !choices
            .iter()
            .any(|(value, _)| value.as_ref() == Some(guid))
        {
            choices.push((Some(guid.clone()), t!("common.selected_plan_unavailable")));
        }
    }
    choices
}

struct AppRuleFields<'a> {
    name: &'a mut String,
    enabled: &'a mut bool,
    selector: &'a ExecutableSelector,
    plan: &'a mut Option<String>,
}

fn app_rules<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    rules: &[T],
    draft: &mut Option<RuleDraft<T>>,
    status: RuleTableStatus<'_>,
    plans: &[PowerPlan],
    fields: impl Fn(&mut T) -> AppRuleFields<'_>,
) -> (Option<Vec<T>>, bool, bool) {
    let mut edited = rules.to_vec();
    let (rows, preview, add_rule) = rule_toolbar_with_action(
        ui,
        rules,
        |query, _| {
            let index = query.source_index;
            let rule = fields(&mut edited[index]);
            query.matches(&visible_rule_name(rule.name, index))
                || query.matches(rule.selector.value())
        },
        |ui| {
            ui.button(t!("common.preview_matches"))
                .outline()
                .disabled(rules.is_empty())
                .clicked()
        },
    );
    let mut action = None;
    let [enable, state, app, plan, actions] = [
        "common.enable",
        "common.status",
        "process_list.app_name",
        "common.power_plan",
        "common.actions",
    ]
    .map(|key| t!(key));
    let columns = [
        TableColumn::new(&enable)
            .sortable()
            .w(56)
            .align(Align::Center),
        TableColumn::new(&state).sortable().w(88),
        TableColumn::new(&app).sortable(),
        TableColumn::new(&plan).sortable().w(168),
        TableColumn::new(&actions).w(152).align(Align::End),
    ];
    let rows = rows.sorted(ui, |index, column| {
        let rule = fields(&mut edited[index]);
        match column {
            0 => TableSortKey::number(*rule.enabled),
            1 => TableSortKey::text(t!(status.key(
                index,
                *rule.enabled,
                !rule.selector.value().trim().is_empty(),
                [rule.plan.as_deref(), None],
            ))),
            2 => TableSortKey::text(visible_rule_name(rule.name, index)),
            3 => {
                let label = rule.plan.as_ref().map_or_else(
                    || t!("common.none"),
                    |guid| {
                        plans
                            .iter()
                            .find(|plan| {
                                !plan.managed_adaptive && guid.eq_ignore_ascii_case(&plan.guid)
                            })
                            .map_or_else(
                                || t!("common.selected_plan_unavailable"),
                                |plan| plan.name.as_str().into(),
                            )
                    },
                );
                TableSortKey::text(label)
            }
            _ => TableSortKey::Empty,
        }
    });
    app_rule_table(ui, &columns, rows, 660, 52, |row, index, icons| {
        let AppRuleFields {
            name,
            enabled,
            selector,
            plan: selected,
        } = fields(&mut edited[index]);
        row.cell(|ui| rule_enabled(ui, enabled));
        let target = selector.value();
        row.cell(|ui| {
            status.badge(
                ui,
                index,
                *enabled,
                !target.trim().is_empty(),
                [selected.as_deref(), None],
            )
        });
        row.cell(|ui| {
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                icons.view(ui, selector);
                ui.column().w_fill().gap(2).children(|ui| {
                    rule_name_label(ui, name, index);
                    if name != target {
                        ui.text(target).text_sm().muted().truncate().tooltip(target);
                    }
                });
            });
        });
        row.cell(|ui| {
            let choices = plan_choices(plans, selected.as_ref(), false);
            ui.select(selected, &choices)
                .w(cpui::Sizing::FILL)
                .aria_label(&plan);
        });
        row.cell(|ui| {
            if let Some(value) = rule_table_actions(ui, index, rules.len()) {
                action = Some((index, value));
            }
        });
    });
    if rules.is_empty() {
        *draft = None;
    }
    let source = status.source;
    apply_rule_action(ui, &mut edited, draft, source, action);
    rule_editor(
        ui,
        &mut edited,
        draft,
        source,
        false,
        |rule| fields(rule).name.as_str(),
        |ui, rule, _| {
            let AppRuleFields { name, selector, .. } = fields(rule);
            ui.text(selector.value()).muted();
            let label = t!("common.rule_name");
            ui.field(&label).children(|ui| {
                ui.text_input(name).aria_label(&label);
            });
            Ok(())
        },
    );
    ((edited != rules).then_some(edited), preview, add_rule)
}

fn rule_title(ui: &mut Ui<'_>, enabled: &mut bool, name: &mut String) {
    settings_section(ui, &t!("common.rule_details"), |ui| {
        settings_card(ui).children(|ui| {
            ui.switch(enabled, t!("common.enabled"));
            ui.separator();
            let label = t!("common.rule_name");
            ui.field(&label).children(|ui| {
                ui.text_input(name).aria_label(&label);
            });
        });
    });
}

fn time_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByTimeRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> Result<(), String> {
    rule_title(ui, &mut rule.enabled, &mut rule.name);
    settings_section(ui, &t!("by_time.schedule"), |ui| {
        settings_card(ui).children(|ui| {
            ui.flow().gap(6).children(|ui| {
                for (day, key) in WeekdaySetting::all().into_iter().zip([
                    "weekday.mon",
                    "weekday.tue",
                    "weekday.wed",
                    "weekday.thu",
                    "weekday.fri",
                    "weekday.sat",
                    "weekday.sun",
                ]) {
                    let mut included = rule.days.contains(&day);
                    if ui.checkbox(&mut included, t!(key)).changed() {
                        if included {
                            rule.days.push(day);
                        } else {
                            rule.days.retain(|present| *present != day);
                        }
                    }
                }
            });
            ui.separator();
            time_field(ui, "by_time.start", &mut rule.start_time, &mut inputs.start);
            ui.separator();
            time_field(ui, "by_time.end", &mut rule.end_time, &mut inputs.end);
            if rule.days.is_empty() {
                ui.text(t!("by_time.no_days")).muted();
            } else if rule.start_time == rule.end_time {
                ui.text(t!("by_time.equal_times")).muted();
            }
        });
    });
    settings_section(ui, &t!("common.power_plan_selection"), |ui| {
        settings_card(ui).children(|ui| {
            plan_field(
                ui,
                "common.power_plan",
                &mut rule.power_plan_guid,
                plans,
                false,
                false,
            );
        });
    });
    if inputs.start.is_some() || inputs.end.is_some() {
        return Err(t!("by_time.invalid_time").into_owned());
    }
    Ok(())
}

fn time_field(ui: &mut Ui<'_>, key: &str, time: &mut RuleTime, invalid: &mut Option<String>) {
    let label = t!(key);
    setting_row(ui, &label, None, |ui| {
        let mut raw = invalid.take().unwrap_or_else(|| time.to_string());
        restrict(ui, &mut raw, InputFormat::ClockTime, |ui, text| {
            ui.text_input(text)
                .aria_label(&label)
                .placeholder("HH:MM")
                .w(120)
                .response()
        });
        match raw.parse() {
            Ok(valid) => *time = valid,
            Err(_) => *invalid = Some(raw),
        }
    });
}

fn load_rule(
    ui: &mut Ui<'_>,
    rule: &mut ByCpuLoadRule,
    plans: &[PowerPlan],
    inputs: &mut RuleInputs,
) -> Result<(), String> {
    rule_title(ui, &mut rule.enabled, &mut rule.name);
    settings_section(ui, &t!("by_cpu_load.condition"), |ui| {
        settings_card(ui).children(|ui| load_condition(ui, rule, inputs));
    });
    settings_section(ui, &t!("common.power_plan_selection"), |ui| {
        settings_card(ui).children(|ui| {
            plan_field(
                ui,
                "by_cpu_load.target_plan",
                &mut rule.power_plan_guid,
                plans,
                false,
                false,
            );
            if !rule.is_else() {
                ui.separator();
                let label = t!("by_cpu_load.else");
                setting_row(ui, &label, Some(&t!("by_cpu_load.else_help")), |ui| {
                    ui.switch(&mut rule.else_enabled, "").aria_label(&label);
                });
                if rule.else_enabled {
                    ui.separator();
                    plan_field(
                        ui,
                        "by_cpu_load.else_plan",
                        &mut rule.else_power_plan_guid,
                        plans,
                        false,
                        false,
                    );
                }
            }
        });
    });
    if rule.is_else() {
        return rule.validate();
    }
    if inputs.threshold.is_some() || inputs.upper.is_some() {
        return Err(t!("by_cpu_load.invalid_threshold").into_owned());
    }
    if inputs.duration.is_some() || inputs.hold.is_some() {
        return Err(t!(
            "by_cpu_load.invalid_duration",
            maximum = ByCpuLoadRule::MAX_DURATION_SECONDS
        )
        .into_owned());
    }
    if rule.upper_threshold_percent.is_some_and(|upper| {
        rule.comparison == CpuUsageComparison::Between && rule.threshold_percent > upper
    }) {
        return Err(t!("by_cpu_load.invalid_range").into_owned());
    }
    if inputs.release.is_some()
        || inputs.release_upper.is_some()
        || rule.validate_stability().is_err()
    {
        return Err(t!("by_cpu_load.invalid_stability").into_owned());
    }
    rule.validate()
}

fn load_condition(ui: &mut Ui<'_>, rule: &mut ByCpuLoadRule, inputs: &mut RuleInputs) {
    let mut comparisons = vec![
        (
            CpuUsageComparison::AtOrBelow,
            t!("by_cpu_load.comparison_at_or_below"),
        ),
        (
            CpuUsageComparison::AtOrAbove,
            t!("by_cpu_load.comparison_at_or_above"),
        ),
        (
            CpuUsageComparison::Between,
            t!("by_cpu_load.comparison_between"),
        ),
    ];
    if rule.is_else() {
        comparisons.push((CpuUsageComparison::Else, t!("by_cpu_load.else")));
    }
    let label = t!("by_cpu_load.if");
    let comparison_changed = setting_row(ui, &label, None, |ui| {
        ui.select(&mut rule.comparison, &comparisons)
            .aria_label(&label)
            .w(216)
            .changed()
    });
    if rule.is_else() {
        return;
    }
    let between = rule.comparison == CpuUsageComparison::Between;
    let mut upper = rule.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX);
    ui.separator();
    percent_field(
        ui,
        if between {
            "by_cpu_load.lower_threshold"
        } else {
            "by_cpu_load.threshold"
        },
        &mut rule.threshold_percent,
        &mut inputs.threshold,
    );
    if between {
        ui.separator();
        percent_field(
            ui,
            "by_cpu_load.upper_threshold",
            &mut upper,
            &mut inputs.upper,
        );
        rule.upper_threshold_percent = Some(upper);
    } else if comparison_changed {
        rule.upper_threshold_percent = None;
        inputs.upper = None;
        inputs.release_upper = None;
    }
    ui.separator();
    duration_field(
        ui,
        "by_cpu_load.duration",
        &mut rule.duration_seconds,
        &mut inputs.duration,
    );

    ui.separator();
    let mut stable = rule.stability.is_some();
    let label = t!("by_cpu_load.stability");
    setting_row(ui, &label, Some(&t!("by_cpu_load.stability_help")), |ui| {
        ui.switch(&mut stable, "").aria_label(&label);
    });
    if !stable {
        rule.stability = None;
        inputs.release = None;
        inputs.release_upper = None;
        inputs.hold = None;
        return;
    }
    let stability = rule.stability.get_or_insert(ByCpuLoadStability {
        exit_threshold_percent: rule.threshold_percent,
        exit_upper_threshold_percent: between.then_some(upper),
        minimum_hold_seconds: 0,
    });
    ui.separator();
    percent_field(
        ui,
        if rule.comparison == CpuUsageComparison::AtOrBelow {
            "by_cpu_load.release_above"
        } else {
            "by_cpu_load.release_below"
        },
        &mut stability.exit_threshold_percent,
        &mut inputs.release,
    );
    if between {
        ui.separator();
        percent_field(
            ui,
            "by_cpu_load.release_above",
            stability.exit_upper_threshold_percent.get_or_insert(upper),
            &mut inputs.release_upper,
        );
    } else {
        stability.exit_upper_threshold_percent = None;
    }
    ui.separator();
    duration_field(
        ui,
        "by_cpu_load.minimum_hold",
        &mut stability.minimum_hold_seconds,
        &mut inputs.hold,
    );
}

fn percent_field(
    ui: &mut Ui<'_>,
    key: &str,
    value: &mut CpuLoadPercent,
    invalid: &mut Option<String>,
) {
    let label = format!("{} (%)", t!(key));
    let mut number = u64::from(value.get());
    setting_row(ui, &label, None, |ui| {
        let range = 0..=100;
        let mut raw = invalid.take().unwrap_or_else(|| number.to_string());
        slider_stepper(ui, &mut raw, number, &range, &label);
        update_number(&mut number, &range, invalid, raw);
    });
    if let Some(percent) = u8::try_from(number)
        .ok()
        .and_then(|whole| CpuLoadPercent::new(whole).ok())
    {
        *value = percent;
    }
}

fn duration_field(ui: &mut Ui<'_>, key: &str, value: &mut u64, invalid: &mut Option<String>) {
    let label = format!("{} (s)", t!(key));
    setting_row(ui, &label, None, |ui| {
        let mut raw = invalid.take().unwrap_or_else(|| value.to_string());
        let range = 0..=ByCpuLoadRule::MAX_DURATION_SECONDS;
        restrict_unsigned(ui, &mut raw, &range, |ui, text| {
            ui.text_input(text).w(120).aria_label(&label).response()
        });
        update_number(value, &range, invalid, raw);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_intervals_bound_edits_before_updating_settings() {
        use cpui::{
            accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
            App, Context, Offscreen, Theme,
        };

        struct Intervals {
            polling: u64,
            duration: u64,
            polling_draft: Option<String>,
            duration_draft: Option<String>,
        }

        impl App for Intervals {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                slider_value(
                    ui,
                    "Polling interval",
                    &mut self.polling,
                    CHECK_INTERVAL_MIN_MS..=CHECK_INTERVAL_MAX_MS,
                    250,
                    &mut self.polling_draft,
                );
                duration_field(
                    ui,
                    "by_cpu_load.duration",
                    &mut self.duration,
                    &mut self.duration_draft,
                );
            }
        }

        let mut app = Intervals {
            polling: CHECK_INTERVAL_MAX_MS + 1,
            duration: 10,
            polling_draft: None,
            duration_draft: None,
        };
        let mut surface = Offscreen::new(560.0, 260.0, 1.0).expect("intervals surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut app);
        assert_eq!(app.polling, CHECK_INTERVAL_MAX_MS + 1);
        assert!(app.polling_draft.is_none());
        let duration = format!("{} (s)", t!("by_cpu_load.duration"));
        for (label, typed, expected) in [
            ("Polling interval", "12", CHECK_INTERVAL_MIN_MS),
            ("Polling interval", "60001", CHECK_INTERVAL_MAX_MS),
            (
                &duration,
                "184467440737095516160",
                ByCpuLoadRule::MAX_DURATION_SECONDS,
            ),
        ] {
            let input = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(label))
                    .expect("interval text field")
            };
            let (id, _) = input(&context);
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: Some(ActionData::Value(typed.into())),
            }));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            if label == "Polling interval" {
                assert_eq!(app.polling, expected);
                assert!(app.polling_draft.is_none());
            } else {
                assert_eq!(app.duration, expected);
                assert!(app.duration_draft.is_none());
            }
            assert_eq!(
                input(&context).1.value(),
                Some(expected.to_string().as_str())
            );
        }
    }

    #[test]
    fn rule_preview_keeps_dialog_and_done_button_in_place() {
        use cpui::{accesskit::Role, App, Context, Offscreen, Theme};

        struct Preview(Editor, SettingsEditor, bool);

        impl App for Preview {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(PREVIEW);
                self.0.preview(ui, self.2, &self.1);
            }
        }

        let path = r"C:\Apps\worker.exe";
        let mut settings = Settings::default();
        settings
            .by_running_app
            .rules
            .push(process_rules::new_by_running_app_rule(path, None));
        let title = t!("common.preview_matches");
        let done = t!("common.done");
        let bounds = |context: &Context, role: Role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label} bounds"))
        };
        for focus in [true, false] {
            let (request, _requests) = mpsc::channel();
            let (_respond, responses) = mpsc::channel();
            let mut app = Preview(
                Editor {
                    focus_preview: FocusPreview {
                        input: path.into(),
                        checked_path: Some(path.into()),
                        ..FocusPreview::default()
                    },
                    running_preview: Some(RunningPreview {
                        settings: Arc::new(settings.by_running_app.clone()),
                        request,
                        responses,
                        last: None,
                        waiting: true,
                    }),
                    ..Editor::default()
                },
                SettingsEditor::with_settings(settings.clone()),
                focus,
            );
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("preview surface");
            context.frame(&mut surface, &mut app);
            let dialog = bounds(&context, Role::Dialog, &title);
            let footer = bounds(&context, Role::Button, &done);
            assert!(dialog.y0 >= 16.0 && footer.y1 <= 454.0);

            for failed in [false, true] {
                if focus {
                    app.0.focus_preview.result = Some(if failed {
                        Err("The rule preview is unavailable.".into())
                    } else {
                        Ok(vec![FocusMatch {
                            index: 0,
                            rule: path.into(),
                            plan: "plan".into(),
                        }])
                    });
                } else {
                    app.0.running_preview.as_mut().expect("preview").last = Some(if failed {
                        Err("The rule preview is unavailable.".into())
                    } else {
                        Ok(ByRunningAppPreview {
                            rules: vec![Vec::new()],
                            winner: None,
                        })
                    });
                }
                surface.invalidate();
                context.frame(&mut surface, &mut app);
                assert_eq!(bounds(&context, Role::Dialog, &title), dialog);
                assert_eq!(bounds(&context, Role::Button, &done), footer);
            }
        }
    }

    #[test]
    fn app_rule_tables_keep_plan_selection_and_priority() {
        use cpui::{
            accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
            App, Context, Offscreen, Theme,
        };

        struct Rules(Editor, SettingsEditor, Page, RuntimeStatusSnapshot);

        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.by_app(ui, self.2, &mut self.1, &self.3);
            }
        }

        let paths = [r"C:\Apps\First.exe", r"C:\Apps\Second.exe"];
        let first = "First.exe";
        let second = "Second.exe";
        for page in [Page::ByFocus, Page::ByRunningApp] {
            let editor = Editor {
                plans: vec![
                    PowerPlan {
                        guid: "allowed".into(),
                        name: "Ordinary plan".into(),
                        active: false,
                        managed_adaptive: false,
                    },
                    PowerPlan {
                        guid: "managed".into(),
                        name: "Managed plan".into(),
                        active: true,
                        managed_adaptive: true,
                    },
                ],
                ..Editor::default()
            };
            let mut initial = crate::config::Settings::default();
            initial.general.enabled = true;
            initial.by_focus.enabled = true;
            initial.by_running_app.enabled = true;
            initial.by_focus.rules = paths
                .map(|path| process_rules::new_by_focus_rule(path, None))
                .into();
            initial.by_running_app.rules = paths
                .map(|path| process_rules::new_by_running_app_rule(path, None))
                .into();
            let mut app = Rules(
                editor,
                SettingsEditor::with_settings(initial),
                page,
                RuntimeStatusSnapshot::default(),
            );
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("app rules surface");
            let mut context = Context::new(theme);
            let click = |context: &mut Context, role, label: &str| {
                let tree = context.accessibility();
                let (id, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.role() == role && node.label() == Some(label) && !node.is_disabled()
                    })
                    .unwrap_or_else(|| panic!("missing {label} on {page:?}"));
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                }));
            };

            context.frame(&mut surface, &mut app);
            let search_label = t!("common.search_rules");
            let preview_label = t!("common.preview_matches");
            let add_label = t!("common.add_rule");
            let tree = context.accessibility();
            let (search, field) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(search_label.as_ref())
                })
                .expect("search rules field");
            let button_bounds = |label: &str| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
                    .and_then(|(_, node)| node.bounds())
                    .expect("rules toolbar button")
            };
            let search_bounds = field.bounds().expect("search bounds");
            let preview = button_bounds(&preview_label);
            let add = button_bounds(&add_label);
            assert!(search_bounds.x1 <= preview.x0 && preview.x1 <= add.x0);
            assert_eq!(preview.y0, add.y0);
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: *search,
                data: Some(ActionData::Value(r"c:\APPS\SECOND".into())),
            }));
            context.frame(&mut surface, &mut app);
            click(&mut context, Role::ComboBox, &t!("common.power_plan"));
            context.frame(&mut surface, &mut app);
            assert!(!context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::ListBoxOption && node.label() == Some("Managed plan")
            }));
            click(&mut context, Role::ListBoxOption, "Ordinary plan");
            context.frame(&mut surface, &mut app);
            app.3.power_plan_status = Arc::new(PowerPlanStatus {
                owner: Some(crate::control::power_plan::PowerPlanOwner::OrdinaryAutomation),
                decision_state: Some(if page == Page::ByFocus {
                    DecisionState::ByFocus
                } else {
                    DecisionState::ByRunningApp
                }),
                rule_index: Some(1),
                target_guid: Some("allowed".into()),
                current_guid: Some("allowed".into()),
                ..Default::default()
            });
            app.3.power_plan_rule_context =
                Some(crate::backend::automation::PowerPlanRuleContext {
                    settings: Arc::new(app.1.global().clone()),
                    source: PowerSourceProfile::PluggedIn,
                });
            click(&mut context, Role::Button, &t!("common.move_rule_up"));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.label() == Some(&t!("common.applied"))
                    || node.value() == Some(&t!("common.applied"))
            }));
            let rows: Vec<_> = if page == Page::ByFocus {
                app.1
                    .by_focus
                    .rules
                    .iter()
                    .map(|rule| {
                        (
                            rule.name.as_str(),
                            rule.selector.value(),
                            rule.power_plan_guid.as_deref(),
                        )
                    })
                    .collect()
            } else {
                app.1
                    .by_running_app
                    .rules
                    .iter()
                    .map(|rule| {
                        (
                            rule.name.as_str(),
                            rule.selector.value(),
                            rule.power_plan_guid.as_deref(),
                        )
                    })
                    .collect()
            };
            assert_eq!(
                rows,
                [(second, paths[1], Some("allowed")), (first, paths[0], None)]
            );

            click(&mut context, Role::Button, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Dialog && node.label() == Some(&t!("common.add_rule"))
            }));
            let name_label = t!("common.executable_name");
            click(&mut context, Role::Tab, &name_label);
            context.frame(&mut surface, &mut app);
            let (name, _) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == Role::TextInput && node.label() == Some(name_label.as_ref())
                })
                .expect("executable name field");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: name,
                data: Some(ActionData::Value("worker?.exe".into())),
            }));
            context.frame(&mut surface, &mut app);
            assert_eq!(app.1.by_focus.rules.len(), 2);
            assert_eq!(app.1.by_running_app.rules.len(), 2);
            click(&mut context, Role::Button, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            let selector = if page == Page::ByFocus {
                &app.1.by_focus.rules[2].selector
            } else {
                &app.1.by_running_app.rules[2].selector
            };
            assert!(selector.matches_name("WORKERA.EXE"));
            assert!(!selector.matches_name("WORKERAB.EXE"));
            if page == Page::ByFocus {
                click(&mut context, Role::Button, &preview_label);
                context.frame(&mut surface, &mut app);
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::Dialog && node.label() == Some(&preview_label)
                }));
                click(&mut context, Role::Button, &t!("common.done"));
                context.frame(&mut surface, &mut app);
                app.1.by_focus.rules.clear();
            } else {
                app.1.by_running_app.rules.clear();
            }
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            let tree = context.accessibility();
            for (label, disabled) in [(&preview_label, true), (&add_label, false)] {
                assert!(tree.nodes.iter().any(|(_, node)| {
                    node.role() == Role::Button
                        && node.label() == Some(label)
                        && node.is_disabled() == disabled
                }));
            }
        }
    }

    #[test]
    fn scheduled_rule_dialog_stages_only_saved_rules_for_its_source() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};
        use cpui::{App, Context, Key, Offscreen, Theme};

        struct Rules(Editor, SettingsEditor, Page);

        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                match self.2 {
                    Page::ByTime => {
                        self.0
                            .by_time(ui, &mut self.1, &RuntimeStatusSnapshot::default())
                    }
                    Page::ByCpuLoad => {
                        self.0
                            .by_cpu_load(ui, &mut self.1, &RuntimeStatusSnapshot::default())
                    }
                    _ => unreachable!(),
                }
            }
        }

        for page in [Page::ByTime, Page::ByCpuLoad] {
            let mut initial = crate::config::Settings::default();
            initial.by_time.rules.clear();
            initial.by_cpu_load.rules.clear();
            initial.battery_profile_mut();
            let mut app = Rules(
                Editor::default(),
                SettingsEditor::with_settings(initial),
                page,
            );
            let rule_count = |app: &Rules| match app.2 {
                Page::ByTime => app.1.by_time.rules.len(),
                Page::ByCpuLoad => app.1.by_cpu_load.rules.len(),
                _ => unreachable!(),
            };
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("schedule editor surface");
            let mut context = Context::new(theme);
            let click = |context: &mut Context, label: &str| {
                let tree = context.accessibility();
                let (id, node) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| {
                        node.label() == Some(label)
                            && node.role() == Role::Button
                            && !node.is_disabled()
                    })
                    .unwrap_or_else(|| panic!("missing action {label} on {page:?}"));
                assert!(node.bounds().is_some_and(|bounds| bounds.y1 <= 470.0));
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                }));
            };

            context.frame(&mut surface, &mut app);
            click(&mut context, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            assert_eq!(rule_count(&app), 0);
            context.input.push_key(Key::Escape);
            context.frame(&mut surface, &mut app);
            assert_eq!(rule_count(&app), 0);

            click(&mut context, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            let tree = context.accessibility();
            let add = t!("common.add_rule");
            let dialog_bounds = |context: &Context, title: &str| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == Role::Dialog && node.label() == Some(title))
                    .and_then(|(_, node)| node.bounds())
                    .expect("schedule rule dialog bounds")
            };
            let opened = dialog_bounds(&context, &add);
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(&t!("common.add_rule"))
                    && node.is_disabled()
            }));
            let enter_text = |context: &mut Context, label: &str, text: &str| {
                let tree = context.accessibility();
                let (id, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(label))
                    .unwrap_or_else(|| panic!("missing {label} field"));
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::SetValue,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: Some(ActionData::Value(text.into())),
                }));
            };
            enter_text(&mut context, &t!("common.rule_name"), "Power schedule");
            context.frame(&mut surface, &mut app);
            let (label, invalid, valid) = if page == Page::ByTime {
                let label = t!("by_time.start").into_owned();
                let clock_value = |context: &Context| {
                    context
                        .accessibility()
                        .nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == Role::TextInput && node.label() == Some(&label)
                        })
                        .and_then(|(_, node)| node.value())
                        .expect("start time value")
                        .to_owned()
                };
                let original = clock_value(&context);
                for rejected in ["24:01", "12:60"] {
                    enter_text(&mut context, &label, rejected);
                    context.frame(&mut surface, &mut app);
                    context.frame(&mut surface, &mut app);
                    assert_eq!(clock_value(&context), original);
                }
                (label, "09:", "09:15")
            } else {
                (format!("{} (%)", t!("by_cpu_load.threshold")), "", "60")
            };
            enter_text(&mut context, &label, invalid);
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog_bounds(&context, &add), opened);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(&t!("common.add_rule"))
                    && node.is_disabled()
            }));
            enter_text(&mut context, &label, valid);
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog_bounds(&context, &add), opened);
            click(&mut context, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            assert_eq!(rule_count(&app), 1);

            click(&mut context, &t!("common.edit"));
            context.frame(&mut surface, &mut app);
            assert_eq!(dialog_bounds(&context, &t!("common.edit_rule")), opened);
            context.input.push_key(Key::Escape);
            context.frame(&mut surface, &mut app);
            assert_eq!(rule_count(&app), 1);

            click(&mut context, &t!("common.add_rule"));
            context.frame(&mut surface, &mut app);
            app.1.select_power_source(PowerSourceProfile::OnBattery);
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            assert!(app.0.time_rule.is_none() && app.0.load_rule.is_none());
            assert_eq!(rule_count(&app), 0);
            app.1.select_power_source(PowerSourceProfile::PluggedIn);
            assert_eq!(rule_count(&app), 1);
        }
    }

    #[test]
    fn active_plan_label_tracks_runtime_when_catalog_flags_are_stale() {
        use cpui::{App, Context, Offscreen, Theme};

        struct Catalog(Editor, PowerPlanStatus, String);
        impl App for Catalog {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.2 = self.0.current_plan_label(ui, &self.1);
            }
        }

        let editor = Editor {
            plans: vec![
                PowerPlan {
                    guid: "old".into(),
                    name: "Old plan".into(),
                    active: true,
                    managed_adaptive: false,
                },
                PowerPlan {
                    guid: "new".into(),
                    name: "New plan".into(),
                    active: false,
                    managed_adaptive: false,
                },
            ],
            catalog_loaded: true,
            ..Default::default()
        };
        let mut fixture = Catalog(editor, PowerPlanStatus::default(), String::new());
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create catalog surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.2, "Old plan");

        fixture.1.current_guid = Some("NEW".into());
        surface.invalidate();
        context.frame(&mut surface, &mut fixture);
        assert_eq!(fixture.2, "New plan");
        assert!(!fixture.0.plans[0].active);
        assert!(fixture.0.plans[1].active);
    }

    #[test]
    fn catalog_refreshes_once_for_a_new_active_plan_after_pending_load() {
        let mut editor = Editor {
            plans: vec![PowerPlan {
                guid: "catalogued".into(),
                name: "Existing plan".into(),
                active: true,
                managed_adaptive: false,
            }],
            catalog_loaded: true,
            ..Default::default()
        };
        assert!(!editor.catalog_refresh_needed(Some("CATALOGUED")));

        let (_sender, pending) = mpsc::channel();
        editor.load = Some(pending);
        assert!(!editor.catalog_refresh_needed(Some("new-plan")));
        editor.load = None;

        assert!(editor.catalog_refresh_needed(Some("new-plan")));
        assert!(!editor.catalog_refresh_needed(Some("NEW-PLAN")));
        assert!(!editor.catalog_refresh_needed(Some("catalogued")));
        assert!(editor.catalog_refresh_needed(Some("new-plan")));
    }
}
