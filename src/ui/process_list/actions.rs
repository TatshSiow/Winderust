pub(super) use crate::application::process_list_values::commands::Selection;
#[cfg(test)]
use crate::application::process_list_values::commands::TestSession;
use std::path::Path;

use cpui::{IconName, Sizing, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{
        priority_control::{Kind, Value},
        process_list_values::{
            commands::{suspend_options, Command, Commands},
            menu::{priority_choices, SettingAction},
            read_current, value_kind, CurrentControls,
        },
        SettingsEditor,
    },
    config::ProcessGuardSettings,
    process_values::ProcessInfo,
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
    Setting(SettingAction),
    Suspend(bool),
    Trim,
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
        commands: Commands<'_>,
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
                if let Err(error) =
                    Self::act(&mut self.job, ui, commands, &selection, action, guard)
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
        status: &[(u32, u64)],
        processes: &[ProcessInfo],
        guard: &ProcessGuardSettings,
    ) -> Vec<MenuItem<'static>> {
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
        commands: Commands<'_>,
        status: &[(u32, u64)],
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
                            commands,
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
                        commands,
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
        commands: Commands<'_>,
        selection: &Selection,
        action: Action,
        guard: &ProcessGuardSettings,
    ) -> Result<(), String> {
        let command = match action {
            Action::Setting(setting) => Command::Setting(setting),
            Action::Suspend(suspend) => Command::Suspend(suspend),
            Action::Trim => Command::Trim,
            Action::Location => Command::Location,
            Action::Properties => Command::Properties,
            _ => return Err(t!("process_list.no_action_targets").into_owned()),
        };
        let name = selection.name.clone();
        let work = commands.prepare(command, selection.processes.clone(), guard);
        job.start(ui, move || {
            work()?;
            completion_message(action, &name)
        })
    }

    fn stop(
        &mut self,
        ui: &mut Ui<'_>,
        commands: Commands<'_>,
        selection: Selection,
        tree: bool,
        guard: &ProcessGuardSettings,
    ) {
        let work = commands.prepare(Command::Stop { tree }, selection.processes, guard);
        if let Err(error) = self.job.start(ui, move || {
            work()?;
            completion_message(Action::Stop(tree), &selection.name)
        }) {
            notifications::error(ui, error);
        }
    }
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
    status: &[(u32, u64)],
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
        if suspension_clicked(ui, resume, suspend) {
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
            action = Some(Action::Setting(SettingAction::Efficiency(enabled)));
        }
    }
    for (index, kind) in PRIORITY_KINDS.into_iter().enumerate() {
        let label = t!(priority_label(kind));
        let options: Vec<_> = std::iter::once((None, t!("common.unknown").into_owned()))
            .chain(
                priority_choices(kind, settings.advanced.expose_all_priority_values)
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
                        action = Some(Action::Setting(SettingAction::Priority(value)));
                    }
                }
            })
        });
    }
    action
}

fn suspension_clicked(ui: &mut Ui<'_>, resume: bool, allowed: bool) -> bool {
    let button = ui.key(("suspension", resume, allowed), |ui| {
        ui.button(suspend_label(resume))
            .outline()
            .disabled(!allowed)
            .response()
    });
    let pressed = ui.input().pressed;
    let down = ui.input().down;
    let release_first = pressed && ui.input().released && down;
    let (previous, cancelled) = ui.local_mut(
        "suspension",
        || (button, false),
        |(last, cancelled)| {
            // CPUI may keep pointer capture through a frame without the original offer.
            let discard_release = *cancelled && release_first;
            if pressed {
                *cancelled = false;
            }
            if down && !button.pressed() {
                *cancelled = true;
            }
            (
                std::mem::replace(last, button),
                discard_release || *cancelled,
            )
        },
    );
    // Recover keyboard focus only when CPUI confirms the old button still owns
    // the activation key. A new accessibility focus request must take priority.
    if allowed
        && !pressed
        && previous.id() != button.id()
        && (ui.key_pressed_on(&previous, cpui::Key::Enter)
            || ui.key_pressed_on(&previous, cpui::Key::Space))
    {
        ui.focus(&button);
    }
    button.clicked() && !(cancelled && button.released())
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
        Action::Setting(SettingAction::Priority(value)) => {
            return Ok(t!(
                "process_list.priority_set",
                setting = t!(priority_label(value_kind(value))),
                value = value,
                name = name
            )
            .into_owned());
        }
        Action::Setting(SettingAction::RestorePriority(value)) => {
            return restored(priority_label(value_kind(value)))
        }
        Action::Setting(SettingAction::RestoreEfficiency(_)) => {
            "process_list.efficiency_override_removed"
        }
        Action::Setting(SettingAction::Efficiency(true)) => "process_list.efficiency_enabled",
        Action::Setting(SettingAction::Efficiency(false)) => "process_list.efficiency_disabled",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_completion_names_the_setting_value_and_process() {
        let value = Value::Process(crate::config::ProcessPrioritySetting::AboveNormal);
        let name = "worker.exe";
        let message = completion_message(Action::Setting(SettingAction::Priority(value)), name)
            .expect("completion");
        assert!(message.contains(t!("nav.process_priority").as_ref()));
        assert!(message.contains(&value.to_string()));
        assert!(message.contains(name));
    }

    #[test]
    fn override_completion_names_the_restored_setting_and_process() {
        let value = Value::Process(crate::config::ProcessPrioritySetting::AboveNormal);
        let name = "worker.exe";
        assert_eq!(
            completion_message(Action::Setting(SettingAction::RestorePriority(value)), name)
                .expect("priority restore"),
            t!(
                "process_list.setting_restored",
                setting = t!("nav.process_priority"),
                name = name
            )
        );
        assert_eq!(
            completion_message(
                Action::Setting(SettingAction::RestoreEfficiency(true)),
                name
            )
            .expect("efficiency restore"),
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
            runtime: TestSession,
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
                    self.runtime.commands(),
                    &[],
                    &mut self.settings,
                    &[],
                    &mut ExecutableIcons::default(),
                );
            }
        }

        let mut settings = crate::config::Settings::default();
        settings.general.enabled = false;
        let mut settings = SettingsEditor::with_settings(settings);
        let runtime = TestSession::new(&mut settings);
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
    fn suspension_tracks_the_selected_generation_and_eligibility() {
        let guard = ProcessGuardSettings::default();
        let mut current = worker();
        let mut selection = Selection::new(vec![current.clone()], false).unwrap();
        for (instances, eligible, expected) in [
            (&[][..], true, (false, true)),
            (&[(42, 99)][..], true, (false, true)),
            (&[(42, 100)][..], true, (true, true)),
            (&[(42, 100)][..], false, (true, false)),
            (&[][..], true, (false, true)),
        ] {
            assert_eq!(
                suspend_options(&selection, instances, eligible, &guard),
                expected
            );
        }
        current.is_service_account = None;
        assert!(selection.refresh(std::slice::from_ref(&current)));
        assert_eq!(
            suspend_options(&selection, &[], true, &guard),
            (false, false)
        );
        current.creation_time = None;
        assert!(!selection.refresh(&[current]));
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

    mod details_input {
        use super::*;
        use cpui::{
            accesskit::{self, Role},
            App, Context, Key, Offscreen, Theme,
        };

        struct Details {
            selection: Selection,
            live: ProcessInfo,
            settings: SettingsEditor,
            suspended: bool,
            action: Option<Action>,
            tab: Tab,
        }

        impl App for Details {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(DETAILS);
                let population = std::slice::from_ref(&self.live);
                assert!(self.selection.refresh(population));
                let eligible = self
                    .selection
                    .can_act(&self.settings.persisted().advanced.process_guard);
                let status: &[(u32, u64)] = if self.suspended { &[(42, 100)] } else { &[] };
                // Exercise the real tab through action selection, stopping before native dispatch.
                let (action, _) =
                    stateful_dialog(ui, DETAILS, t!("process_list.rule_details"), |ui, _| {
                        ui.column().w_fill().h(500.).gap(8).children(|ui| {
                            rule_editor_tabs(
                                ui,
                                &mut self.tab,
                                &[
                                    (Tab::Priority, t!("process_list.details_priority")),
                                    (Tab::Cpu, t!("process_list.details_cpu")),
                                    (Tab::PowerPlans, t!("process_list.details_power")),
                                    (Tab::Actions, t!("common.actions")),
                                ],
                                Sizing::FILL,
                                |_| false,
                                |ui, tab| {
                                    assert!(tab == Tab::Actions);
                                    immediate(
                                        ui,
                                        &self.selection,
                                        status,
                                        &self.settings,
                                        population,
                                        eligible,
                                        &CurrentControls::default(),
                                    )
                                },
                            )
                        })
                    });
                if let Some(action) = action.flatten() {
                    assert!(self.action.replace(action).is_none());
                }
            }
        }

        struct Dialog {
            app: Details,
            context: Context,
            surface: Offscreen,
        }

        impl Dialog {
            fn open(suspended: bool) -> Self {
                let mut theme = Theme::dark();
                theme.motion = 0.;
                let mut context = Context::new(theme);
                context.set_window_focused(true);
                let mut dialog = Self {
                    context,
                    surface: Offscreen::new(840., 680., 1.).unwrap(),
                    app: Details {
                        selection: Selection::new(vec![worker()], false).unwrap(),
                        live: worker(),
                        settings: SettingsEditor::with_settings(crate::config::Settings::default()),
                        suspended,
                        action: None,
                        tab: Tab::Actions,
                    },
                };
                dialog.draw();
                dialog.draw();
                assert!(!dialog.button().1.is_disabled());
                dialog
            }

            fn draw(&mut self) {
                self.context.frame(&mut self.surface, &mut self.app);
            }

            fn button(&self) -> (accesskit::NodeId, accesskit::Node) {
                self.named_button(&suspend_label(self.app.suspended))
            }

            fn named_button(&self, label: &str) -> (accesskit::NodeId, accesskit::Node) {
                self.context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, n)| n.role() == Role::Button && n.label() == Some(label))
                    .unwrap_or_else(|| panic!("missing button {label}"))
            }

            fn queue(&mut self, action: accesskit::Action) {
                self.queue_on(self.button().0, action);
            }

            fn queue_on(&mut self, target_node: accesskit::NodeId, action: accesskit::Action) {
                assert!(self.context.accessibility_action(accesskit::ActionRequest {
                    action,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node,
                    data: None,
                }));
            }

            fn press(&mut self) {
                let bounds = self.button().1.bounds().unwrap();
                self.context.input.pointer = Some((
                    (bounds.x0 + 12.) as f32,
                    ((bounds.y0 + bounds.y1) * 0.5) as f32,
                ));
                self.draw();
                self.context.input.pressed = true;
                self.context.input.down = true;
                self.draw();
            }

            fn release(&mut self) -> Option<Action> {
                self.context.input.released = true;
                self.context.input.down = false;
                self.draw();
                self.app.action.take()
            }
        }

        #[test]
        fn queued_click_targets_the_offered_operation() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.queue(accesskit::Action::Click);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Suspend(!suspended)));
                    dialog.queue(accesskit::Action::Click);
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), None);
                    dialog.queue(accesskit::Action::Click);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Suspend(suspended)));
                }
            });
        }

        #[test]
        fn held_press_requires_a_continuous_operation() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.press();
                    assert_eq!(dialog.release(), Some(Action::Suspend(!suspended)));
                    dialog.press();
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    assert_eq!(dialog.release(), None);
                    dialog.press();
                    assert_eq!(dialog.release(), Some(Action::Suspend(suspended)));
                    dialog.press();
                    dialog.app.suspended = suspended;
                    dialog.draw();
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    assert_eq!(dialog.release(), None);
                }
            });
        }

        #[test]
        fn coalesced_details_release_cannot_revive_a_cancelled_press() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.press();
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    dialog.app.suspended = suspended;
                    dialog.draw();

                    dialog.context.input.pressed = true;
                    dialog.context.input.released = true;
                    dialog.context.input.down = true;
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), None);
                    assert_eq!(dialog.release(), Some(Action::Suspend(!suspended)));
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), None);

                    dialog.context.input.pressed = true;
                    dialog.context.input.released = true;
                    dialog.context.input.down = false;
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Suspend(!suspended)));
                }
            });
        }

        #[test]
        fn held_press_expires_on_permission_loss() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.press();
                    dialog.app.live.can_set_information = false;
                    dialog.draw();
                    assert!(dialog.button().1.is_disabled());
                    dialog.app.live.can_set_information = true;
                    dialog.draw();
                    assert!(!dialog.button().1.is_disabled());
                    assert_eq!(dialog.release(), None);
                    dialog.press();
                    assert_eq!(dialog.release(), Some(Action::Suspend(!suspended)));
                }
            });
        }

        #[test]
        fn explicit_accessibility_focus_wins_over_a_changed_suspension_offer() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.queue(accesskit::Action::Focus);
                    dialog.draw();
                    assert_eq!(dialog.context.accessibility().focus, dialog.button().0);
                    let trim = dialog.named_button(&t!("process_list.trim_memory")).0;
                    dialog.queue_on(trim, accesskit::Action::Focus);
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    assert_eq!(dialog.context.accessibility().focus, trim);
                    dialog.context.input.keys.push(Key::Enter);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Trim));
                }
            });
        }

        #[test]
        fn tab_can_reach_the_replacement_after_a_passive_status_change() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.queue(accesskit::Action::Focus);
                    dialog.draw();
                    dialog.app.suspended = !suspended;
                    dialog.draw();
                    let replacement = dialog.button().0;
                    for _ in 0..dialog.context.accessibility().nodes.len() {
                        dialog.context.input.keys.push(Key::Tab);
                        dialog.draw();
                        if dialog.context.accessibility().focus == replacement {
                            break;
                        }
                    }
                    assert_eq!(dialog.context.accessibility().focus, replacement);
                    assert_eq!(dialog.app.action.take(), None);
                    dialog.context.input.keys.push(Key::Enter);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Suspend(suspended)));
                }
            });
        }

        #[test]
        fn enter_requires_a_fresh_activation_after_the_operation_changes() {
            crate::ui::test_both_languages(|_| {
                for suspended in [false, true] {
                    let mut dialog = Dialog::open(suspended);
                    dialog.queue(accesskit::Action::Focus);
                    dialog.draw();
                    assert_eq!(dialog.context.accessibility().focus, dialog.button().0);
                    dialog.app.suspended = !suspended;
                    dialog.context.input.keys.push(Key::Enter);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), None);
                    assert_eq!(dialog.context.accessibility().focus, dialog.button().0);
                    for reverse in [true, false] {
                        dialog.context.input.shift = reverse;
                        dialog.context.input.keys.push(Key::Tab);
                        dialog.draw();
                        assert_eq!(
                            dialog.context.accessibility().focus == dialog.button().0,
                            !reverse
                        );
                    }
                    dialog.context.input.keys.push(Key::Enter);
                    dialog.draw();
                    assert_eq!(dialog.app.action.take(), Some(Action::Suspend(suspended)));
                }
            });
        }
    }
}
