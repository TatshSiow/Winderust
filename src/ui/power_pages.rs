use std::{
    borrow::Cow,
    ops::RangeInclusive,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        feature_status::power_plan::{
            automation_detail, current_plan_guid, current_plan_name,
            managed_by_adaptive_processor_power, power_rule_status, runtime_rule_index_in_draft,
        },
        navigation::Page,
        SettingsEditor,
    },
    backend::diagnostics,
    config::{
        ByCpuLoadRule, ByFocusRule, ByRunningAppRule, ByTimeRule, PowerSourceProfile, Settings,
        CHECK_INTERVAL_MAX_MS, CHECK_INTERVAL_MIN_MS,
    },
    control::power_plan::{ManualPowerPlanError, PowerPlanStatus},
    power::{self, PowerPlan},
    rules::DecisionState,
    runtime::automation::{RuntimeCommandError, RuntimeHandle, RuntimeStatusSnapshot},
};

use super::{
    inputs::restrict_unsigned,
    notifications::{self, Observed},
    rule_picker::PathField,
    rule_table,
    table::{
        clear_rule_sort, rule_actions, rule_enabled, rule_toolbar, table_fill_width, TableSortKey,
    },
    widgets::{
        rule_editor_buttons, setting_row, settings_card, settings_heading, settings_section,
        stateful_dialog,
    },
};

mod app_rules;
mod by_activity;
mod by_cpu_load;
mod by_time;

use app_rules::{FocusPreview, RunningPreview};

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
}

struct RuleDraft<T> {
    source: PowerSourceProfile,
    index: Option<usize>,
    rule: T,
    inputs: RuleInputs,
}

#[derive(Default)]
struct RuleInputs {
    start_missing: bool,
    end_missing: bool,
    threshold: Option<String>,
    upper: Option<String>,
    duration: Option<String>,
    show_stability: bool,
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
        TableColumn::new(&name)
            .sortable()
            .w(table_fill_width(ui, 500.0, 134.0)),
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
    rule_table(ui, &columns, rows, 48, |row, index| {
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
            .when(fixed_height, |body| {
                body.h(maximum.min(460.0)).scrollbar_gutter()
            })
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

fn rule_title(ui: &mut Ui<'_>, enabled: &mut bool, name: &mut String) {
    settings_section(ui, &t!("common.rule_details"), |ui| {
        settings_card(ui).children(|ui| {
            ui.switch(enabled, t!("common.enabled"));
            ui.separator();
            rule_name_field(ui, name);
        });
    });
}

fn rule_name_field(ui: &mut Ui<'_>, name: &mut String) {
    let label = t!("common.rule_name");
    ui.field(&label).children(|ui| {
        ui.text_input(name).aria_label(&label).w_fill();
    });
}

#[cfg(test)]
mod tests;
