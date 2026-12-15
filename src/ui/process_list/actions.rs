use std::{path::Path, sync::Arc};

use cpui::{IconName, Sizing, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        priority_control::{Kind, Value},
        process_list_values::{
            is_default, live_action_available, read_current, snapshot_target, value_kind,
            CurrentControls,
        },
        SettingsEditor,
    },
    config::{ProcessDynamicPriorityBoostSetting, ProcessGuardSettings},
    control::dynamic_priority_boost::DynamicPriorityBoostState,
    foreground::{self, ProcessInfo},
    runtime::automation::{
        ProcessControlActionReceiver, ProcessListSetting, RuntimeFeatureStatus, RuntimeHandle,
    },
};

use super::{
    super::{
        job::Job,
        notifications,
        table::ExecutableIcons,
        widgets::{
            dialog_footer, rule_editor_tabs, setting_row, settings_card, stateful_dialog,
            table_settings_select_width,
        },
    },
    menu::{MenuItem, Submenu},
    rule_details::Controls,
};

const DETAILS: &str = "cpui-process-details";
const STOP: &str = "cpui-stop-process";

pub(super) fn overlay_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(DETAILS) || ui.is_dialog_open(STOP)
}

pub(super) const PRIORITY_KINDS: [Kind; 6] = [
    Kind::Process,
    Kind::Thread,
    Kind::Io,
    Kind::Gpu,
    Kind::Memory,
    Kind::DynamicBoost,
];

pub(super) struct Selection {
    name: String,
    processes: Vec<ProcessInfo>,
    nested: bool,
}

impl Selection {
    pub(super) fn new(processes: Vec<ProcessInfo>, nested: bool) -> Option<Self> {
        Some(Self {
            name: processes.first()?.name.clone(),
            processes,
            nested,
        })
    }

    fn path(&self) -> Option<&Path> {
        self.processes
            .first()?
            .image_path
            .as_deref()
            .filter(|path| !path.as_os_str().is_empty())
    }

    fn refresh(&mut self, population: &[ProcessInfo]) -> bool {
        self.processes.iter_mut().all(|selected| {
            let Some(current) = population.iter().find(|current| {
                current.id == selected.id && current.creation_time == selected.creation_time
            }) else {
                return false;
            };
            selected.clone_from(current);
            true
        })
    }

    fn can_act(&self, guard: &ProcessGuardSettings) -> bool {
        self.processes
            .iter()
            .any(|p| live_action_available(p, guard))
    }

    fn can_stop(&self, guard: &ProcessGuardSettings) -> bool {
        self.can_act(guard)
            && self
                .processes
                .iter()
                .all(|process| snapshot_target(process, guard).is_ok())
    }

    fn has_tree(&self, population: &[ProcessInfo]) -> bool {
        self.nested
            || self.processes.len() > 1
            || self.processes.iter().any(|parent| {
                population.iter().any(|child| {
                    child.id != parent.id
                        && child.parent_id == Some(parent.id)
                        && parent
                            .creation_time
                            .zip(child.creation_time)
                            .is_none_or(|(p, c)| c >= p)
                })
            })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Actions,
    Priority,
    Cpu,
    PowerPlans,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Efficiency(bool),
    RestoreEfficiency(bool),
    Suspend(bool),
    Trim,
    Priority(Value),
    RestorePriority(Value),
    Details,
    RuleDetails,
    CopyPath,
    Location,
    Properties,
    Stop(bool),
}

#[derive(Default)]
pub(super) struct Readback {
    job: Job<CurrentControls>,
    started: bool,
    pub(super) current: CurrentControls,
}

impl Readback {
    pub(super) fn update(
        &mut self,
        ui: &mut Ui<'_>,
        selection: &Selection,
        settings: &SettingsEditor,
    ) {
        if let Some(result) = self.job.take() {
            match result {
                Ok(current) => self.current = current,
                Err(error) => notifications::error(ui, error),
            }
        }
        if !self.started {
            self.started = true;
            let processes = selection.processes.clone();
            let guard = settings.persisted().advanced.process_guard.clone();
            let allow = settings
                .persisted()
                .general
                .allow_cross_session_process_control;
            if let Err(error) = self
                .job
                .start(ui, move || Ok(read_current(&processes, allow, &guard)))
            {
                notifications::error(ui, error);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    selection: Option<Selection>,
    stopping: Option<(Selection, bool)>,
    stop_label: Option<(String, bool)>,
    tab: Tab,
    job: Job<String>,
    readback: Readback,
    rules: Controls,
}

impl Panel {
    fn open(&mut self, ui: &mut Ui<'_>, selection: Selection, tab: Tab) {
        self.selection = Some(selection);
        self.tab = tab;
        self.readback = Readback::default();
        ui.open_dialog(DETAILS);
    }

    pub(super) fn apply(
        &mut self,
        ui: &mut Ui<'_>,
        runtime: &Arc<RuntimeHandle>,
        selection: Selection,
        action: Action,
        guard: &ProcessGuardSettings,
    ) {
        match action {
            Action::Details => self.open(ui, selection, Tab::Actions),
            Action::RuleDetails => self.open(ui, selection, Tab::Priority),
            Action::CopyPath => {
                if let Some(path) = selection.path().and_then(Path::to_str) {
                    ui.copy_text(path);
                }
            }
            Action::Stop(tree) => self.confirm_stop(ui, selection, tree, guard),
            action if !self.job.pending() => {
                if let Err(error) = Self::act(&mut self.job, ui, runtime, &selection, action, guard)
                {
                    notifications::error(ui, error);
                }
            }
            _ => {}
        }
    }

    fn confirm_stop(
        &mut self,
        ui: &mut Ui<'_>,
        selection: Selection,
        tree: bool,
        guard: &ProcessGuardSettings,
    ) {
        if selection.can_stop(guard) && !self.job.pending() {
            self.stop_label = Some((selection.name.clone(), tree));
            self.stopping = Some((selection, tree));
            ui.close_dialog(DETAILS);
            ui.open_dialog(STOP);
        }
    }

    pub(super) fn menu_items(
        &self,
        selection: &mut Selection,
        status: &RuntimeFeatureStatus,
        processes: &[ProcessInfo],
        guard: &ProcessGuardSettings,
    ) -> Vec<MenuItem> {
        let idle = selection.refresh(processes) && !self.job.pending();
        let eligible = idle && selection.can_act(guard);
        let can_stop = idle && selection.can_stop(guard);
        let path = selection.path();
        let (resume, can_suspend) = suspend_options(selection, status, eligible, guard);
        let mut items = vec![
            MenuItem::branch(
                t!("process_list.efficiency_mode"),
                Submenu::Efficiency,
                eligible,
            ),
            MenuItem::branch(t!("nav.priority_control"), Submenu::Priority, eligible),
            MenuItem::action(suspend_label(resume), Action::Suspend(!resume), can_suspend)
                .icon(if resume {
                    IconName::Play
                } else {
                    IconName::Pause
                })
                .separated(),
            MenuItem::action(t!("process_list.trim_memory"), Action::Trim, eligible)
                .icon(IconName::Scissors),
        ];
        for (show, key, tree) in [
            (
                selection.processes.len() == 1,
                "process_list.stop_process",
                false,
            ),
            (
                selection.has_tree(processes),
                "process_list.stop_process_tree",
                true,
            ),
        ] {
            if show {
                items.push(
                    MenuItem::action(t!(key), Action::Stop(tree), can_stop).icon(if tree {
                        IconName::ListTree
                    } else {
                        IconName::Stop
                    }),
                );
            }
        }
        items.push(
            MenuItem::action(
                t!("process_list.open_rule_details"),
                Action::RuleDetails,
                true,
            )
            .icon(IconName::Settings)
            .separated(),
        );
        for (key, icon, enabled, action) in [
            (
                "process_list.open_process_location",
                IconName::FolderOpen,
                path.is_some() && !self.job.pending(),
                Action::Location,
            ),
            (
                "process_list.copy_executable_path",
                IconName::Copy,
                path.and_then(Path::to_str).is_some(),
                Action::CopyPath,
            ),
            (
                "process_list.properties",
                IconName::Info,
                path.is_some() && !self.job.pending(),
                Action::Properties,
            ),
        ] {
            items.push(MenuItem::action(t!(key), action, enabled).icon(icon));
        }
        items
    }
    pub(super) fn poll_action(&mut self, ui: &mut Ui<'_>) {
        let Some(result) = self.job.take() else {
            return;
        };
        self.readback = Readback::default();
        match result {
            Ok(message) => notifications::report(ui, &message, Tone::Success),
            Err(error) => notifications::error(ui, error),
        }
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        runtime: &Arc<RuntimeHandle>,
        status: &RuntimeFeatureStatus,
        settings: &mut SettingsEditor,
        processes: &[ProcessInfo],
        icons: &mut ExecutableIcons,
    ) -> Option<String> {
        let mut launch_path = None;
        if let Some(selection) = &mut self.selection {
            let current = selection.refresh(processes);
            let eligible =
                current && selection.can_act(&settings.persisted().advanced.process_guard);
            let unavailable = CurrentControls::default();
            if current && self.tab == Tab::Actions && ui.is_dialog_open(DETAILS) {
                self.readback.update(ui, selection, settings);
            }
            let tabs = [
                (Tab::Priority, t!("process_list.details_priority")),
                (Tab::Cpu, t!("process_list.details_cpu")),
                (Tab::PowerPlans, t!("process_list.details_power")),
                (Tab::Actions, t!("common.actions")),
            ];
            let path = selection
                .path()
                .filter(|path| current && path.is_absolute())
                .and_then(Path::to_str);
            // Leave room for CPUI's dialog margins, padding, and scaled title.
            let theme = ui.theme();
            let title_height = theme.font_size + theme.font_size_heading;
            let height =
                (ui.window_size().1 - 32.0 - 7.0 * theme.spacing - title_height).clamp(0.0, 500.0);
            let (action, finished) =
                stateful_dialog(ui, DETAILS, t!("process_list.rule_details"), |ui, open| {
                    ui.column().w_fill().h(height).gap(8).children(|ui| {
                        details_target(ui, selection, icons, open);
                        let previous_tab = self.tab;
                        super::rule_details::select_profile(
                            ui,
                            settings,
                            !open || previous_tab == Tab::Actions || path.is_none(),
                        );
                        let action = rule_editor_tabs(
                            ui,
                            &mut self.tab,
                            &tabs,
                            Sizing::FILL,
                            |_| false,
                            |ui, tab| {
                                if tab == Tab::Actions {
                                    return immediate(
                                        ui,
                                        selection,
                                        status,
                                        settings,
                                        processes,
                                        eligible && !self.job.pending(),
                                        if current {
                                            &self.readback.current
                                        } else {
                                            &unavailable
                                        },
                                    );
                                }
                                if let Some(path) = path {
                                    if settings.global().advanced.process_guard.excludes(path) {
                                        ui.text(t!(
                                            "settings.process_guard_rule_blocked",
                                            name = selection.name
                                        ))
                                        .muted();
                                    }
                                    ui.column().w_fill().gap(8).disabled(!open).children(|ui| {
                                        match tab {
                                            Tab::Priority => {
                                                self.rules.priority(ui, settings, path)
                                            }
                                            Tab::Cpu => self.rules.cpu(ui, settings, path, open),
                                            Tab::PowerPlans => {
                                                self.rules.power(ui, settings, path, open)
                                            }
                                            Tab::Actions => {}
                                        }
                                    });
                                } else {
                                    ui.text(t!(if current {
                                        "process_list.rule_details_unsupported_path"
                                    } else {
                                        "common.unavailable"
                                    }))
                                    .muted();
                                }
                                None
                            },
                        );
                        if self.tab != previous_tab {
                            ui.request_repaint();
                        }
                        let (launch, close) = dialog_footer(ui, |ui| {
                            let launch = self.tab == Tab::Priority
                                && path.is_some()
                                && ui.key("at-launch", |ui| {
                                    ui.button(t!("process_priority.at_launch_open"))
                                        .link()
                                        .clicked()
                                });
                            let close = ui.key("close", |ui| {
                                ui.button(t!("common.close")).outline().clicked()
                            });
                            (launch, close)
                        });
                        if launch && open {
                            launch_path = path.map(str::to_owned);
                        }
                        if (launch || close) && open {
                            ui.close_dialog(DETAILS);
                        }
                        action
                    })
                });
            if let Some(action) = action.flatten() {
                match action {
                    Action::Stop(tree) => {
                        if let Some(selection) = self.selection.take() {
                            self.confirm_stop(
                                ui,
                                selection,
                                tree,
                                &settings.persisted().advanced.process_guard,
                            );
                        }
                    }
                    action if !self.job.pending() => {
                        if let Err(error) = Self::act(
                            &mut self.job,
                            ui,
                            runtime,
                            selection,
                            action,
                            &settings.persisted().advanced.process_guard,
                        ) {
                            notifications::error(ui, error);
                        }
                    }
                    _ => {}
                }
            }
            if finished {
                self.selection = None;
            }
        }
        if let Some((name, tree)) = &self.stop_label {
            let (title, description, confirm) = if *tree {
                (
                    "process_list.stop_tree_confirm_title",
                    "process_list.stop_tree_confirm",
                    "process_list.stop_process_tree",
                )
            } else {
                (
                    "process_list.stop_confirm_title",
                    "process_list.stop_confirm",
                    "process_list.stop_process",
                )
            };
            if ui
                .alert_dialog(STOP, t!(title, name = name))
                .description(t!(description, name = name))
                .confirm(t!(confirm))
                .danger()
                .confirmed()
            {
                if let Some((selection, tree)) = self.stopping.take() {
                    self.stop(
                        ui,
                        runtime,
                        selection,
                        tree,
                        &settings.persisted().advanced.process_guard,
                    );
                }
            }
        }
        if !ui.is_dialog_open(STOP) {
            self.stopping = None;
        }
        launch_path
    }

    fn act(
        job: &mut Job<String>,
        ui: &mut Ui<'_>,
        runtime: &Arc<RuntimeHandle>,
        selection: &Selection,
        action: Action,
        guard: &ProcessGuardSettings,
    ) -> Result<(), String> {
        let processes = selection.processes.clone();
        let name = selection.name.clone();
        let runtime = Arc::clone(runtime);
        let guard = guard.clone();
        job.start(ui, move || {
            match action {
                Action::Location | Action::Properties => {
                    let path = processes
                        .first()
                        .and_then(|p| p.image_path.as_deref())
                        .ok_or_else(|| t!("process_list.no_action_targets").to_string())?;
                    if matches!(action, Action::Location) {
                        foreground::open_process_location(path)?;
                    } else {
                        foreground::open_process_properties(path)?;
                    }
                }
                action => request(&runtime, action, &processes, &guard)?
                    .recv()
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())?
                    .into_process_list_result()?,
            }
            completion_message(action, &name)
        })
    }

    fn stop(
        &mut self,
        ui: &mut Ui<'_>,
        runtime: &Arc<RuntimeHandle>,
        selection: Selection,
        tree: bool,
        guard: &ProcessGuardSettings,
    ) {
        let runtime = Arc::clone(runtime);
        let guard = guard.clone();
        if let Err(error) = self.job.start(ui, move || {
            let mut targets = selection
                .processes
                .iter()
                .map(|p| snapshot_target(p, &guard))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            if tree {
                runtime
                    .request_stop_tree_intent(&targets)
                    .map_err(|error| error.to_string())?;
                targets = foreground::process_tree_action_targets(
                    &targets,
                    &foreground::list_processes_with_paths()?,
                )?;
            }
            runtime
                .request_process_termination(targets)
                .map_err(|error| error.to_string())?
                .recv()
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
                .into_termination_result()?;
            completion_message(Action::Stop(tree), &selection.name)
        }) {
            notifications::error(ui, error);
        }
    }
}

pub(super) fn suspended(process: &ProcessInfo, status: &RuntimeFeatureStatus) -> bool {
    process.creation_time.is_some_and(|creation| {
        status
            .app_suspension
            .suspended_process_instances
            .binary_search(&(process.id, creation))
            .is_ok()
    })
}

fn details_target(ui: &mut Ui<'_>, selection: &Selection, icons: &mut ExecutableIcons, open: bool) {
    let Some(path) = selection.path() else {
        ui.text(&selection.name)
            .w_fill()
            .truncate()
            .tooltip(&selection.name);
        return;
    };
    let target = path.to_string_lossy().into_owned().into();
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.column()
            .w_fill()
            .children(|ui| icons.target(ui, &target));
        if let Some(path) = path.to_str() {
            let label = t!("process_list.copy_executable_path");
            if ui
                .button(&label)
                .icon(IconName::Copy)
                .icon_only()
                .ghost()
                .disabled(!open)
                .aria_label(&label)
                .tooltip(&label)
                .clicked()
            {
                ui.copy_text(path);
            }
        }
    });
}

fn immediate(
    ui: &mut Ui<'_>,
    selection: &Selection,
    status: &RuntimeFeatureStatus,
    settings: &SettingsEditor,
    population: &[ProcessInfo],
    eligible: bool,
    current: &CurrentControls,
) -> Option<Action> {
    let mut action = None;
    let guard = &settings.persisted().advanced.process_guard;
    ui.flow().w_fill().gap(8).children(|ui| {
        if ui
            .button(t!("process_list.trim_memory"))
            .outline()
            .disabled(!eligible)
            .clicked()
        {
            action = Some(Action::Trim);
        }
        let (resume, suspend) = suspend_options(selection, status, eligible, guard);
        if ui
            .button(suspend_label(resume))
            .outline()
            .disabled(!suspend)
            .clicked()
        {
            action = Some(Action::Suspend(!resume));
        }
        if selection.path().is_some() {
            ui.line_break();
            if ui
                .button(t!("process_list.open_process_location"))
                .outline()
                .clicked()
            {
                action = Some(Action::Location);
            }
            if ui.button(t!("process_list.properties")).outline().clicked() {
                action = Some(Action::Properties);
            }
        }
        ui.line_break();
        let stop = eligible && selection.can_stop(guard);
        if ui
            .button(t!("process_list.stop_process"))
            .danger()
            .disabled(!stop || selection.processes.len() != 1)
            .clicked()
        {
            action = Some(Action::Stop(false));
        }
        if ui
            .button(t!("process_list.stop_process_tree"))
            .danger()
            .disabled(!stop || !selection.has_tree(population))
            .clicked()
        {
            action = Some(Action::Stop(true));
        }
    });
    let unknown = t!("common.unknown");
    let affinity = current.affinity_mask.map(|mask| format!("{mask:#X}"));
    setting_row(ui, &t!("nav.processor_affinity_hard"), None, |ui| {
        ui.text(affinity.as_deref().unwrap_or(&unknown));
    });
    if !eligible {
        let priority = current
            .priorities
            .iter()
            .find(|v| matches!(v, Value::Process(_)))
            .map(ToString::to_string);
        setting_row(ui, &t!("nav.process_priority"), None, |ui| {
            ui.text(priority.as_deref().unwrap_or(&unknown));
        });
        setting_row(ui, &t!("process_list.efficiency_mode"), None, |ui| {
            ui.text(match current.efficiency_mode {
                Some(true) => t!("common.enabled"),
                Some(false) => t!("common.disabled"),
                None => unknown,
            });
        });
        if guard.excludes(&selection.name) {
            ui.text(t!("process_list.built_in_exclusion_help")).muted();
        }
        return action;
    }

    let label = t!("process_list.efficiency_mode");
    let mut selected = current.efficiency_mode;
    let options = [
        (None, t!("common.unknown")),
        (Some(true), t!("common.enabled")),
        (Some(false), t!("common.disabled")),
    ];
    let select_width = table_settings_select_width(ui);
    if settings_card(ui).children(|ui| {
        setting_row(ui, &label, None, |ui| {
            ui.select(&mut selected, &options)
                .w(select_width)
                .aria_label(&label)
                .changed()
        })
    }) {
        if let Some(enabled) = selected {
            action = Some(Action::Efficiency(enabled));
        }
    }
    for (index, kind) in PRIORITY_KINDS.into_iter().enumerate() {
        let label = t!(priority_label(kind));
        let options: Vec<_> = std::iter::once((None, t!("common.unknown").into_owned()))
            .chain(
                kind.choices(settings.advanced.expose_all_priority_values)
                    .into_iter()
                    .filter(|&value| !is_default(value))
                    .map(|value| (Some(value), value.to_string())),
            )
            .collect();
        let mut chosen = current
            .priorities
            .iter()
            .copied()
            .find(|&value| value_kind(value) == kind);
        ui.key(index, |ui| {
            settings_card(ui).children(|ui| {
                if setting_row(ui, &label, None, |ui| {
                    ui.select(&mut chosen, &options)
                        .w(select_width)
                        .aria_label(&label)
                        .changed()
                }) {
                    if let Some(value) = chosen {
                        action = Some(Action::Priority(value));
                    }
                }
            })
        });
    }
    action
}

fn suspend_options(
    selection: &Selection,
    status: &RuntimeFeatureStatus,
    eligible: bool,
    guard: &ProcessGuardSettings,
) -> (bool, bool) {
    let resume = selection.processes.iter().any(|p| suspended(p, status));
    let allowed = eligible
        && (resume
            || selection.processes.iter().any(|p| {
                live_action_available(p, guard)
                    && p.session_id.is_some_and(|session| session != 0)
                    && p.is_service_account == Some(false)
            }));
    (resume, allowed)
}

fn suspend_label(resume: bool) -> std::borrow::Cow<'static, str> {
    t!(if resume {
        "process_list.resume_process"
    } else {
        "process_list.suspend_process"
    })
}

pub(super) fn priority_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Process => "nav.process_priority",
        Kind::Thread => "nav.thread_priority",
        Kind::Io => "nav.io_priority",
        Kind::Gpu => "nav.gpu_priority",
        Kind::Memory => "nav.memory_priority",
        Kind::DynamicBoost => "nav.dynamic_priority_boost",
    }
}

fn completion_message(action: Action, name: &str) -> Result<String, String> {
    let restored = |setting| {
        Ok(t!(
            "process_list.setting_restored",
            setting = t!(setting),
            name = name
        )
        .into_owned())
    };
    let key = match action {
        Action::Priority(value) => {
            return Ok(t!(
                "process_list.priority_set",
                setting = t!(priority_label(value_kind(value))),
                value = value,
                name = name
            )
            .into_owned());
        }
        Action::RestorePriority(value) => return restored(priority_label(value_kind(value))),
        Action::RestoreEfficiency(_) => "process_list.efficiency_override_removed",
        Action::Efficiency(true) => "process_list.efficiency_enabled",
        Action::Efficiency(false) => "process_list.efficiency_disabled",
        Action::Suspend(true) => "process_list.suspended",
        Action::Suspend(false) => "process_list.temporarily_resumed",
        Action::Trim => "process_list.memory_trimmed",
        Action::Location => "process_list.location_opened",
        Action::Properties => "process_list.properties_opened",
        Action::Stop(false) => "process_list.stop_requested",
        Action::Stop(true) => "process_list.stop_tree_requested",
        Action::Details | Action::RuleDetails | Action::CopyPath => {
            return Err(t!("process_list.no_action_targets").into_owned());
        }
    };
    Ok(t!(key, name = name).into_owned())
}

fn request(
    runtime: &RuntimeHandle,
    action: Action,
    processes: &[ProcessInfo],
    guard: &ProcessGuardSettings,
) -> Result<ProcessControlActionReceiver, String> {
    let targets = || {
        processes
            .iter()
            .map(|p| snapshot_target(p, guard))
            .collect()
    };
    let unsupported = || t!("process_list.no_action_targets").into_owned();
    match action {
        Action::Efficiency(value) => runtime.request_efficiency_mode_action(targets(), value),
        Action::RestoreEfficiency(value) => runtime.request_restore_process_list_setting(
            targets(),
            ProcessListSetting::EfficiencyMode(value),
        ),
        Action::Suspend(value) => runtime.request_app_suspension_process_action(targets(), value),
        Action::Trim => runtime.request_process_memory_trim(
            processes
                .iter()
                .filter(|p| live_action_available(p, guard))
                .map(|p| snapshot_target(p, guard))
                .collect(),
        ),
        Action::Priority(value) | Action::RestorePriority(value) => {
            let setting = match value {
                Value::Process(value) => ProcessListSetting::ProcessPriority(value),
                Value::Thread(value) => ProcessListSetting::ThreadPriority(value),
                Value::Io(value) => {
                    ProcessListSetting::IoPriority(value.priority().ok_or_else(unsupported)?)
                }
                Value::Gpu(value) => {
                    ProcessListSetting::GpuPriority(value.priority().ok_or_else(unsupported)?)
                }
                Value::Memory(value) => {
                    ProcessListSetting::MemoryPriority(value.priority().ok_or_else(unsupported)?)
                }
                Value::DynamicBoost(value) => {
                    ProcessListSetting::DynamicPriorityBoost(match value {
                        ProcessDynamicPriorityBoostSetting::Enabled => {
                            DynamicPriorityBoostState::Enabled
                        }
                        ProcessDynamicPriorityBoostSetting::Disabled => {
                            DynamicPriorityBoostState::Disabled
                        }
                        ProcessDynamicPriorityBoostSetting::Default => return Err(unsupported()),
                    })
                }
            };
            if matches!(action, Action::RestorePriority(_)) {
                runtime.request_restore_process_list_setting(targets(), setting)
            } else {
                runtime.request_process_list_setting(targets(), setting)
            }
        }
        _ => return Err(unsupported()),
    }
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_completion_names_the_setting_value_and_process() {
        let value = Value::Process(crate::config::ProcessPrioritySetting::AboveNormal);
        let name = "worker.exe";
        let message = completion_message(Action::Priority(value), name).expect("completion");
        assert!(message.contains(t!("nav.process_priority").as_ref()));
        assert!(message.contains(&value.to_string()));
        assert!(message.contains(name));
    }

    #[test]
    fn override_completion_names_the_restored_setting_and_process() {
        let value = Value::Process(crate::config::ProcessPrioritySetting::AboveNormal);
        let name = "worker.exe";
        assert_eq!(
            completion_message(Action::RestorePriority(value), name).expect("priority restore"),
            t!(
                "process_list.setting_restored",
                setting = t!("nav.process_priority"),
                name = name
            )
        );
        assert_eq!(
            completion_message(Action::RestoreEfficiency(true), name).expect("efficiency restore"),
            t!("process_list.efficiency_override_removed", name = name)
        );
    }

    #[test]
    fn process_action_failure_shows_a_toast_without_moving_the_details_dialog() {
        use cpui::accesskit::{Action as AccessAction, ActionRequest, Role, TreeId};
        use cpui::{App, Context, Offscreen, Theme};
        use std::time::{Duration, Instant};

        const ERROR: &str = "Unable to control this process.";

        struct Fixture {
            panel: Panel,
            runtime: Arc<RuntimeHandle>,
            settings: SettingsEditor,
            fail_action: bool,
        }

        impl App for Fixture {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if std::mem::take(&mut self.fail_action) {
                    self.panel
                        .job
                        .start(ui, || Err(ERROR.into()))
                        .expect("start process action fixture");
                }
                self.panel.poll_action(ui);
                ui.open_dialog(DETAILS);
                self.panel.view(
                    ui,
                    &self.runtime,
                    &RuntimeFeatureStatus::default(),
                    &mut self.settings,
                    &[],
                    &mut ExecutableIcons::default(),
                );
            }
        }

        let mut settings = crate::config::Settings::default();
        settings.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(settings);
        let runtime = Arc::new(RuntimeHandle::start(&settings.runtime_settings_snapshot()));
        let process = worker();
        let mut fixture = Fixture {
            panel: Panel {
                selection: Selection::new(vec![process], false),
                ..Panel::default()
            },
            runtime,
            settings,
            fail_action: false,
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("process details surface");
        let node = |context: &Context, role: Role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let close = t!("common.close");
        context.frame(&mut surface, &mut fixture);
        let suspend = t!("process_list.suspend_process");
        assert!(node(&context, Role::Button, &suspend).1.is_disabled());
        let close_button = node(&context, Role::Button, &close).0;
        let bounds = |context: &Context| {
            (
                node(context, Role::Dialog, &t!("process_list.rule_details"))
                    .1
                    .bounds(),
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(id, _)| *id == close_button)
                    .expect("details close button")
                    .1
                    .bounds(),
            )
        };
        let initial = bounds(&context);
        fixture.fail_action = true;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
            if !fixture.panel.job.pending() {
                break;
            }
            assert!(Instant::now() < deadline, "process action completion");
            std::thread::yield_now();
        }
        // CPUI measures the new toast before placing it on the bottom edge.
        for _ in 0..2 {
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
        }
        let toast = node(&context, Role::Status, ERROR).1;
        let toast_bounds = toast.bounds().expect("visible toast bounds");
        assert!(((toast_bounds.x0 + toast_bounds.x1) / 2.0 - 280.0).abs() < 1.0);
        let close_bounds = initial.1.expect("visible Close button");
        let gap = close_bounds.y0 - toast_bounds.y1;
        assert!(
            (gap - f64::from(theme.spacing)).abs() < 1.0,
            "{toast_bounds:?} should sit just above {close_bounds:?}"
        );
        assert_eq!(bounds(&context), initial);
        assert!(close_bounds.y1 <= 454.0);

        for (tab, label) in [
            (Tab::Priority, t!("process_list.details_priority")),
            (Tab::Cpu, t!("process_list.details_cpu")),
            (Tab::PowerPlans, t!("process_list.details_power")),
            (Tab::Actions, t!("common.actions")),
        ] {
            assert!(context.accessibility_action(ActionRequest {
                action: AccessAction::Click,
                target_tree: TreeId::ROOT,
                target_node: node(&context, Role::Tab, &label).0,
                data: None,
            }));
            context.frame(&mut surface, &mut fixture);
            assert!(fixture.panel.tab == tab);
            assert_eq!(bounds(&context), initial);
        }
        fixture.runtime.shutdown().expect("stop disabled runtime");
    }

    fn worker() -> ProcessInfo {
        ProcessInfo {
            id: 42,
            creation_time: Some(100),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "worker.exe".into(),
            image_path: Some(r"C:\Apps\worker.exe".into()),
        }
    }

    #[test]
    fn selection_does_not_follow_a_reused_pid() {
        let mut current = worker();
        let mut selected =
            Selection::new(vec![current.clone()], false).expect("select fixture process");
        assert!(selected.refresh(std::slice::from_ref(&current)));
        current.creation_time = Some(200);
        assert!(!selected.refresh(std::slice::from_ref(&current)));
        assert!(!selected.refresh(&[]));
    }
}
