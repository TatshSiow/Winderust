mod instance_status;
mod resource_thresholds;
mod suspension;

use crate::application::process_rules::executable_identity;
use std::{collections::BTreeMap, ops::RangeInclusive, path::Path};

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use super::{
    inputs::{restrict, restrict_unsigned, slider_stepper, stepper, InputFormat},
    job::Job,
    notifications::{self, Observed},
    rule_picker::{MatchPreview, PathField, RuleCandidates},
    table::{
        app_rule_table, quick_edit_popover, quick_edit_trigger, rule_actions, rule_checkbox_column,
        rule_enabled, rule_notify, rule_remove, rule_target, rule_toolbar, table_fill_width,
        TableSortKey,
    },
    widgets::{
        editor_tabs_with_errors, rule_editor_body_height, rule_editor_buttons, rule_editor_tabs,
        setting_row, settings_card, settings_heading, settings_section, stateful_dialog, toggle,
        toggle_card, TabLayout,
    },
};
use crate::{
    action_log::ActionLogFeature,
    application::{
        navigation::Page,
        process_rules,
        sleep_prevention::{local_end_time, TemporaryRequests},
        watchdog::{KeepRunningStatus, WatchdogCommands, WatchdogStatus},
        SettingsEditor,
    },
    config::executable_validation::validate_path,
    config::{
        ExecutableIdentity, ExecutableSelector, InstanceLimitsRule, KeepRunningRule,
        MemoryTrimSettings, ProcessExclusionRule, SleepPreventionRule,
    },
    memory_trim_values::{MemoryTrimSnapshot, MemoryTrimStatus},
    memory_units::capacity_label,
    process_values::instance_limits::MAX_PREVIEW_SECONDS,
    process_values::sleep_prevention::{
        SleepPreventionSnapshot, TemporarySleepPrevention, TemporarySleepPreventionDuration,
    },
};

const KEEP_RUNNING_DIALOG: &str = "cpui-keep-running-rule";
const INSTANCE_LIMITS_DIALOG: &str = "cpui-instance-limits-rule";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(KEEP_RUNNING_DIALOG)
        || ui.is_dialog_open(INSTANCE_LIMITS_DIALOG)
        || ui.is_dialog_open(instance_status::DIALOG)
        || resource_thresholds::modal_open(ui)
        || suspension::modal_open(ui)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Setup,
    Rules,
}

fn tab_index(page: Page) -> Option<usize> {
    match page {
        Page::ResourceThresholds => Some(0),
        Page::MemoryTrim => Some(1),
        Page::SleepPrevention => Some(2),
        Page::AppSuspension => Some(3),
        _ => None,
    }
}

struct KeepRunningEdit {
    index: Option<usize>,
    rule: KeepRunningRule,
    details: RuleDetails,
}

struct InstanceLimitsEdit {
    index: Option<usize>,
    rule: InstanceLimitsRule,
    numbers: NumberFields,
    details: RuleDetails,
}

#[derive(Default)]
struct RuleDetails {
    showing_preview: bool,
    preview: MatchPreview,
    valid: Option<bool>,
}

impl RuleDetails {
    fn view(
        &mut self,
        ui: &mut Ui<'_>,
        open: bool,
        selector: &ExecutableSelector,
        add_height: Option<f32>,
        form: impl FnOnce(&mut Ui<'_>) -> bool,
    ) -> bool {
        // Reserve the title, two-line rule target and footer at the current text scale.
        let available = ui.window_size().1 - 112.0 - 96.0 * ui.theme().text_scale;
        let validation = if let Some(height) = add_height {
            let height = height.min(available.max(100.0));
            Some(ui.scroll().w_fill().h(height).gap(8).children(form))
        } else {
            let height = rule_editor_body_height(ui)
                .min((available - ui.theme().control_height - 16.0).max(100.0));
            let tabs = [
                (false, t!("common.setup")),
                (true, t!("common.preview_matches")),
            ];
            let invalid = self.valid == Some(false);
            rule_editor_tabs(
                ui,
                &mut self.showing_preview,
                &tabs,
                height,
                |preview| !preview && invalid,
                |ui, preview| {
                    if preview {
                        self.preview.view(ui, open, selector, height);
                        None
                    } else {
                        if open {
                            self.preview = MatchPreview::default();
                        }
                        Some(form(ui))
                    }
                },
            )
        };
        if let Some(valid) = validation.filter(|_| open) {
            if add_height.is_none() && self.valid != Some(valid) {
                ui.request_repaint();
            }
            self.valid = Some(valid);
        }
        self.valid.unwrap_or_default()
    }
}

#[derive(Default)]
pub(super) struct Editor {
    tabs: [Tab; 4],
    paths: [PathField; 4],
    numbers: NumberFields,
    keep_rule: Option<KeepRunningEdit>,
    limits_rule: Option<InstanceLimitsEdit>,
    viewing_limits: bool,
    limits_preview: instance_status::PreviewEditor,
    quick_edit_generation: u64,
    suspension: suspension::Editor,
    thresholds: resource_thresholds::Editor,
    sleep_minutes: [Option<String>; 2],
    sleep_request: Job<()>,
    sleep_request_starts_timer: bool,
    trim_request: Job<MemoryTrimSnapshot>,
    keep_running_error: Observed,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.numbers.0.clear();
        self.keep_rule = None;
        self.limits_rule = None;
        self.quick_edit_generation = self.quick_edit_generation.wrapping_add(1);
        self.suspension.reset_drafts();
        self.thresholds.reset_drafts();
        for field in &mut self.paths {
            *field = PathField::default();
        }
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        !self.numbers.0.is_empty()
            || self.suspension.has_invalid_inputs()
            || self.thresholds.has_invalid_inputs()
    }

    pub(super) fn tabs(&mut self, ui: &mut Ui<'_>, page: Page, layout: TabLayout) {
        let Some(index) = tab_index(page) else {
            return;
        };
        let tabs = [
            (Tab::Setup, t!("common.setup")),
            (
                Tab::Rules,
                t!(if page == Page::MemoryTrim {
                    "common.exclusions"
                } else {
                    "common.rules"
                }),
            ),
        ];
        let [setup_invalid, rules_invalid] = self.invalid_tabs(page);
        editor_tabs_with_errors(ui, &mut self.tabs[index], &tabs, layout, |tab| match tab {
            Tab::Setup => setup_invalid,
            Tab::Rules => rules_invalid,
        });
    }

    fn invalid_tabs(&self, page: Page) -> [bool; 2] {
        match page {
            Page::ResourceThresholds => [self.thresholds.has_invalid_inputs(), false],
            Page::MemoryTrim => [
                self.numbers
                    .0
                    .keys()
                    .any(|key| key.starts_with("memory_trim.")),
                false,
            ],
            Page::AppSuspension => self.suspension.invalid_tabs(),
            _ => [false; 2],
        }
    }

    pub(super) fn poll_actions(&mut self, ui: &mut Ui<'_>) {
        if let Some(result) = self.sleep_request.take() {
            match result {
                Ok(()) => notifications::report(
                    ui,
                    &t!(if self.sleep_request_starts_timer {
                        "sleep_prevention.temporary_started"
                    } else {
                        "sleep_prevention.temporary_stopped"
                    }),
                    Tone::Success,
                ),
                Err(error) => notifications::error(ui, error),
            }
        }
        if let Some(result) = self.trim_request.take() {
            match result {
                Ok(snapshot) => {
                    if let Some(error) = trim_error(&snapshot) {
                        notifications::error(ui, error);
                    } else {
                        let detail = trim_summary(&snapshot);
                        let message = if snapshot.trimmed_processes > 0 {
                            let result = t!(
                                "memory_trim.manual_completed",
                                count = snapshot.trimmed_processes
                            );
                            format!("{result}\n{detail}").into()
                        } else {
                            detail
                        };
                        notifications::report(ui, &message, Tone::Success);
                    }
                }
                Err(error) => notifications::error(ui, error),
            }
        }
        self.suspension.poll_action(ui);
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        page: Page,
        settings: &mut SettingsEditor,
        commands: Option<WatchdogCommands<'_>>,
        status: WatchdogStatus<'_>,
    ) -> Option<ActionLogFeature> {
        let invalid = self.invalid_tabs(page);
        let tab = tab_index(page).map_or(Tab::Setup, |index| self.tabs[index]);
        let mut history = None;
        match page {
            Page::ResourceThresholds => self.thresholds.view(ui, tab, settings),
            Page::MemoryTrim => self.memory_trim(ui, tab, settings, commands.as_ref()),
            Page::KeepRunning => {
                self.keep_running(ui, settings, commands.as_ref(), status.keep_running)
            }
            Page::SleepPrevention => self.sleep_prevention(
                ui,
                tab,
                settings,
                commands.map(WatchdogCommands::temporary_requests),
                status.sleep_prevention,
            ),
            Page::InstanceLimits => {
                history = self
                    .instance_limits(ui, settings, commands.as_ref(), status.instance_limits)
                    .then_some(ActionLogFeature::InstanceLimits);
            }
            Page::AppSuspension => {
                self.suspension
                    .view(ui, tab, settings, commands.as_ref(), status.app_suspension)
            }
            _ => unreachable!("only Watchdog feature pages reach the editor"),
        }
        if self.invalid_tabs(page) != invalid {
            ui.request_repaint();
        }
        history
    }

    fn memory_trim(
        &mut self,
        ui: &mut Ui<'_>,
        tab: Tab,
        settings: &mut SettingsEditor,
        commands: Option<&WatchdogCommands<'_>>,
    ) {
        if tab == Tab::Setup {
            let setup = || MemoryTrimSettings {
                exclusions: Vec::new(),
                ..settings.global().memory_trim
            };
            let mut draft = setup();
            settings_card(ui).children(|ui| {
                setting_row(ui, &t!("memory_trim.manual_trim"), None, |ui| {
                    let pending = self.trim_request.pending();
                    if ui
                        .button(t!(if pending {
                            "memory_trim.manual_trim_running"
                        } else {
                            "memory_trim.trim_now"
                        }))
                        .outline()
                        .disabled(commands.is_none() || pending)
                        .clicked()
                    {
                        if let Some(commands) = commands {
                            if let Err(error) = commands
                                .trim_now()
                                .and_then(|reply| self.trim_request.wait(ui, reply))
                            {
                                notifications::error(ui, error);
                            }
                        }
                    }
                });
            });
            enable_card(
                ui,
                "memory_trim.enable",
                Some("memory_trim.enable_help"),
                &mut draft.enabled,
            );
            settings_section(ui, &t!("nav.settings"), |ui| {
                ui.column().w_fill().gap(12).children(|ui| {
                    for (value, label) in [
                        (
                            &mut draft.exclude_foreground,
                            "memory_trim.exclude_foreground",
                        ),
                        (
                            &mut draft.exclude_visible_windows,
                            "memory_trim.exclude_visible_windows",
                        ),
                    ] {
                        settings_card(ui).children(|ui| toggle(ui, value, label, None));
                    }
                    let mut load = u64::from(draft.system_memory_load_threshold_percent);
                    settings_card(ui).children(|ui| {
                        self.numbers.uint(
                            ui,
                            (
                                "memory_trim.memory_threshold",
                                Some("memory_trim.memory_threshold_help"),
                            ),
                            &mut load,
                            1..=100,
                            "%",
                        );
                    });
                    draft.system_memory_load_threshold_percent = load as u8;
                    settings_card(ui).children(|ui| {
                        self.numbers.uint(
                            ui,
                            ("memory_trim.working_set_threshold", None),
                            &mut draft.process_working_set_threshold_mb,
                            1..=1_000_000,
                            "MB",
                        );
                    });
                    settings_card(ui).children(|ui| {
                        self.numbers.uint(
                            ui,
                            ("memory_trim.idle_time", Some("memory_trim.idle_time_help")),
                            &mut draft.process_idle_seconds,
                            1..=86_400,
                            "s",
                        );
                    });
                });
            });
            if draft != setup() {
                settings.edit_global(|settings| {
                    draft.exclusions = std::mem::take(&mut settings.memory_trim.exclusions);
                    settings.memory_trim = draft;
                });
            }
        } else {
            let field = &mut self.paths[0];
            let exclusions = &settings.global().memory_trim.exclusions;
            let (rows, add) = rule_toolbar(ui, exclusions, |query, rule| {
                query.matches(rule.selector.value())
            });
            let mut remove = None;
            let app = t!("process_list.app_name");
            let enable = t!("common.enable");
            let actions = t!("common.actions");
            let columns = [
                rule_checkbox_column(&enable, 86),
                TableColumn::new(&app)
                    .sortable()
                    .w(table_fill_width(ui, 400.0, 182.0)),
                TableColumn::new(&actions).w(82).align(Align::Center),
            ];
            let rows = rows.sorted(ui, |index, column| {
                let rule = &exclusions[index];
                match column {
                    0 => TableSortKey::number(rule.enabled),
                    1 => TableSortKey::target(&rule.selector),
                    _ => TableSortKey::Empty,
                }
            });
            app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
                let rule = &settings.global().memory_trim.exclusions[index];
                let mut enabled = rule.enabled;
                row.cell(|ui| rule_enabled(ui, &mut enabled));
                row.cell(|ui| icons.target(ui, &rule.selector));
                if enabled != rule.enabled {
                    settings.edit_global(|s| s.memory_trim.exclusions[index].enabled = enabled);
                }
                if row.cell(rule_remove) {
                    remove = Some(index);
                }
            });
            if let Some(index) = remove {
                settings.edit_global(|s| s.memory_trim.exclusions.remove(index));
            }
            let guard = &settings.global().advanced.process_guard;
            field.candidates_for = RuleCandidates::Exclusion;
            let selector = field.add_rule_dialog(ui, add, false, guard, |selector| {
                process_rules::can_add_process_target(
                    selector,
                    settings
                        .global()
                        .memory_trim
                        .exclusions
                        .iter()
                        .map(|rule| &rule.selector),
                    |_| false,
                )
            });
            if let Some(selector) = selector {
                settings.edit_global(|s| {
                    s.memory_trim.exclusions.push(ProcessExclusionRule {
                        selector,
                        ..Default::default()
                    })
                });
            }
        }
    }

    fn sleep_prevention(
        &mut self,
        ui: &mut Ui<'_>,
        tab: Tab,
        settings: &mut SettingsEditor,
        requests: Option<TemporaryRequests<'_>>,
        live: &SleepPreventionSnapshot,
    ) {
        if tab == Tab::Setup {
            let help = t!("sleep_prevention.enable_help");
            let detail = if let Some(error) = &live.last_error {
                Some(error.as_str().into())
            } else if live.display_requested {
                Some(t!("sleep_prevention.status_system_and_display"))
            } else if live.system_requested {
                Some(t!("sleep_prevention.status_system"))
            } else if live.enabled && !live.observation_known {
                Some(t!("common.unknown"))
            } else {
                None
            };
            let help = match detail {
                Some(detail) => format!("{help}\n{detail}").into(),
                None => help,
            };
            let mut enabled = settings.global().sleep_prevention.enabled;
            toggle_card(
                ui,
                &mut enabled,
                &t!("sleep_prevention.enable"),
                Some(&help),
            );
            if enabled != settings.global().sleep_prevention.enabled {
                settings.edit_global(|s| s.sleep_prevention.enabled = enabled);
            }
            settings_section(ui, &t!("sleep_prevention.temporary_controls"), |ui| {
                settings_card(ui).children(|ui| {
                    for (index, (kind, title)) in [
                        (
                            TemporarySleepPrevention::KeepAwake,
                            "sleep_prevention.temporary_keep_awake",
                        ),
                        (
                            TemporarySleepPrevention::KeepDisplayOn,
                            "sleep_prevention.temporary_keep_display_on",
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if index > 0 {
                            ui.separator();
                        }
                        let until = live.temporary.until(kind);
                        let duration =
                            self.sleep_minutes[index].get_or_insert_with(|| "15".to_owned());
                        let mut request = None;
                        ui.key(index, |ui| {
                            let title = t!(title);
                            let minutes_label = t!("sleep_prevention.timer_minutes");
                            setting_row(ui, &title, None, |ui| {
                                ui.row().items_center().gap(8).children(|ui| {
                                    if let Some(until) = until {
                                        let time = local_end_time(until).unwrap_or_else(|| {
                                            t!("common.unavailable").into_owned()
                                        });
                                        ui.text(t!(
                                            "sleep_prevention.temporary_ends_at",
                                            time = time
                                        ))
                                        .muted();
                                    } else {
                                        stepper(
                                            ui,
                                            duration,
                                            &(1..=u64::from(
                                                TemporarySleepPreventionDuration::MAX_MINUTES,
                                            )),
                                            &format!("{title} ({minutes_label})"),
                                        );
                                        ui.text(&minutes_label).muted();
                                    }
                                    let minutes = duration
                                        .parse()
                                        .ok()
                                        .and_then(TemporarySleepPreventionDuration::from_minutes);
                                    let label = t!(if until.is_some() {
                                        "sleep_prevention.temporary_stop"
                                    } else {
                                        "sleep_prevention.temporary_start"
                                    });
                                    if ui
                                        .button(label)
                                        .outline()
                                        .disabled(
                                            requests.is_none()
                                                || self.sleep_request.pending()
                                                || until.is_none() && minutes.is_none(),
                                        )
                                        .clicked()
                                    {
                                        request =
                                            Some(if until.is_some() { None } else { minutes });
                                    }
                                })
                            });
                        });
                        if let (Some(requests), Some(duration)) = (&requests, request) {
                            if let Err(error) = requests
                                .submit(kind, duration)
                                .and_then(|receiver| self.sleep_request.wait(ui, receiver))
                            {
                                notifications::error(ui, error);
                            } else {
                                self.sleep_request_starts_timer = duration.is_some();
                            }
                        }
                    }
                });
            });
        } else {
            let field = &mut self.paths[1];
            let rules = &settings.global().sleep_prevention.rules;
            let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
                query.matches(rule.selector.value())
            });
            let mut remove = None;
            let app = t!("process_list.app_name");
            let enable = t!("common.enable");
            let display = t!("sleep_prevention.keep_display_on");
            let actions = t!("common.actions");
            let columns = [
                rule_checkbox_column(&enable, 86),
                TableColumn::new(&app)
                    .sortable()
                    .w(table_fill_width(ui, 520.0, 150.0)),
                TableColumn::new(&display)
                    .sortable()
                    .w(140)
                    .align(Align::Center),
                TableColumn::new(&actions).w(82).align(Align::Center),
            ];
            let rows = rows.sorted(ui, |index, column| {
                let rule = &rules[index];
                match column {
                    0 => TableSortKey::number(rule.enabled),
                    1 => TableSortKey::target(&rule.selector),
                    2 => TableSortKey::number(rule.keep_display_on),
                    _ => TableSortKey::Empty,
                }
            });
            app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
                let rule = &settings.global().sleep_prevention.rules[index];
                let mut enabled = rule.enabled;
                let mut display_on = rule.keep_display_on;
                row.cell(|ui| rule_enabled(ui, &mut enabled));
                row.cell(|ui| icons.target(ui, &rule.selector));
                row.cell(|ui| {
                    ui.checkbox(&mut display_on, "")
                        .aria_label(&display)
                        .tooltip(&display);
                });
                if enabled != rule.enabled || display_on != rule.keep_display_on {
                    settings.edit_global(|s| {
                        let rule = &mut s.sleep_prevention.rules[index];
                        rule.enabled = enabled;
                        rule.keep_display_on = display_on;
                    });
                }
                if row.cell(rule_remove) {
                    remove = Some(index);
                }
            });
            if let Some(index) = remove {
                settings.edit_global(|s| s.sleep_prevention.rules.remove(index));
            }
            let guard = &settings.global().advanced.process_guard;
            let selector = field.add_rule_dialog(ui, add, false, guard, |selector| {
                selector
                    .exact_path()
                    .is_none_or(|path| validate_path(path).is_ok())
                    && process_rules::can_add_process_target(
                        selector,
                        settings
                            .global()
                            .sleep_prevention
                            .rules
                            .iter()
                            .map(|rule| &rule.selector),
                        |target| guard.excludes(target),
                    )
            });
            if let Some(selector) = selector {
                settings.edit_global(|s| {
                    s.sleep_prevention.rules.push(SleepPreventionRule {
                        selector,
                        enabled: true,
                        keep_display_on: false,
                    })
                });
            }
        }
    }

    fn keep_running(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        commands: Option<&WatchdogCommands<'_>>,
        status: KeepRunningStatus<'_>,
    ) {
        let dialog = KEEP_RUNNING_DIALOG;
        let mut enabled = settings.global().keep_running.enabled;
        enable_card(
            ui,
            "keep_running.enable",
            Some("keep_running.enable_help"),
            &mut enabled,
        );
        if enabled != settings.global().keep_running.enabled {
            settings.edit_global(|s| s.keep_running.enabled = enabled);
        }
        let rules = &settings.global().keep_running.rules;
        self.keep_running_error.update(
            ui,
            "keep-running-status-error",
            status.last_error(),
            Tone::Danger,
        );
        settings_heading(ui, &t!("common.rules"));
        let field = &mut self.paths[2];
        let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value()) || query.matches(rule.launch_executable())
        });
        let editing_details =
            add || ui.is_dialog_open(dialog) || PathField::add_rule_dialog_open(ui);
        let mut remove = None;
        let mut edit_rule = None;
        let [enable, notify, state, app, arguments, actions] = [
            "common.enable",
            "common.notify",
            "common.status",
            "process_list.app_name",
            "keep_running.arguments",
            "common.actions",
        ]
        .map(|label| t!(label));
        let columns = [
            rule_checkbox_column(&enable, 56),
            rule_checkbox_column(&notify, 56),
            TableColumn::new(&state).sortable().w(136),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 800.0, 172.0)),
            TableColumn::new(&arguments).sortable().w(184),
            TableColumn::new(&actions).w(110).align(Align::End),
        ];
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::number(rule.notify),
                2 => TableSortKey::text(t!(status.row(enabled, rule).label_key)),
                3 => TableSortKey::target(&rule.selector),
                4 => TableSortKey::text(&rule.arguments),
                _ => TableSortKey::Empty,
            }
        });
        let pending = settings.has_unsaved_changes();
        let row_height = if status.has_rule_details() { 84 } else { 50 };
        app_rule_table(ui, &columns, rows, row_height, |row, index, icons| {
            let rule = &settings.global().keep_running.rules[index];
            let mut checked = rule.enabled;
            let mut notify = rule.notify;
            row.cell(|ui| rule_enabled(ui, &mut checked));
            row.cell(|ui| rule_notify(ui, &mut notify));
            if checked != rule.enabled || notify != rule.notify {
                settings.edit_global(|s| {
                    let rule = &mut s.keep_running.rules[index];
                    rule.enabled = checked;
                    rule.notify = notify;
                });
            }
            let rule = &settings.global().keep_running.rules[index];
            let rule_status = status.row(enabled, rule);
            row.cell(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    let label = t!(rule_status.label_key);
                    ui.text(&label).text_sm().truncate().tooltip(&label);
                    if let Some(attempts) = rule_status.attempts {
                        ui.text(t!("keep_running.attempts", count = attempts))
                            .text_sm()
                            .muted();
                        if let Some(seconds) = rule_status.next_retry_seconds {
                            let retry = t!("keep_running.next_retry", seconds = seconds);
                            ui.text(&retry).text_sm().muted().truncate().tooltip(&retry);
                        }
                        if let Some(error) = rule_status.last_error {
                            ui.text(error).text_sm().muted().truncate().tooltip(error);
                        }
                    }
                });
            });
            row.cell(|ui| icons.target(ui, &rule.selector));
            let updated = row.cell(|ui| {
                ui.key((&rule.selector, self.quick_edit_generation), |ui| {
                    let empty = t!("common.none");
                    let reading: &str = if rule.arguments.is_empty() {
                        &empty
                    } else {
                        &rule.arguments
                    };
                    let trigger = quick_edit_trigger(
                        ui,
                        &t!("keep_running.edit_arguments"),
                        rule.selector.value(),
                        reading,
                    );
                    if !rule.arguments.is_empty() {
                        ui.tooltip(&trigger, &rule.arguments);
                    }
                    if editing_details {
                        return None;
                    }
                    quick_edit_popover(ui, &trigger, |ui| {
                        let mut edited = rule.clone();
                        edited.arguments = ui.local("arguments", || rule.arguments.clone());
                        ui.field(&arguments).children(|ui| {
                            ui.text_input(&mut edited.arguments)
                                .autofocus()
                                .clearable()
                                .w_fill();
                        });
                        let valid = edited.validate(&executable_identity()).is_ok();
                        if !valid {
                            ui.alert(t!("keep_running.invalid")).danger();
                        }
                        ui.local_mut("arguments", String::new, |arguments| {
                            arguments.clone_from(&edited.arguments);
                        });
                        valid.then_some(edited.arguments)
                    })
                })
            });
            row.cell(|ui| {
                ui.row().w_fill().gap(4).justify_end().children(|ui| {
                    if rule_status.paused {
                        let resume = t!("keep_running.resume");
                        let help = if pending {
                            t!("keep_running.save_before_resume")
                        } else {
                            resume.clone()
                        };
                        if ui
                            .button("")
                            .icon(IconName::Play)
                            .icon_only()
                            .ghost()
                            .small()
                            .aria_label(&resume)
                            .tooltip(&help)
                            .disabled(commands.is_none() || pending)
                            .clicked()
                        {
                            if let Some(commands) = commands {
                                if let Err(error) = commands.resume_keep_running(rule) {
                                    notifications::error(ui, error);
                                } else {
                                    notifications::report(
                                        ui,
                                        &t!("keep_running.resume_requested"),
                                        Tone::Success,
                                    );
                                }
                            }
                        }
                    }
                    let (edit, deleted) = rule_actions(ui);
                    if edit {
                        edit_rule = Some(index);
                    }
                    if deleted {
                        remove = Some(index);
                    }
                });
            });
            if let Some(arguments) = updated.filter(|args| args != &rule.arguments) {
                settings.edit_global(|s| s.keep_running.rules[index].arguments = arguments);
            }
        });
        if let Some(index) = edit_rule {
            self.keep_rule = Some(KeepRunningEdit {
                index: Some(index),
                rule: settings.global().keep_running.rules[index].clone(),
                details: RuleDetails::default(),
            });
            ui.open_dialog(dialog);
        }
        if let Some(index) = remove {
            settings.edit_global(|s| s.keep_running.rules.remove(index));
        }
        let rules = &settings.global().keep_running.rules;
        let selector = field.add_rule_dialog(
            ui,
            add,
            true,
            &settings.global().advanced.process_guard,
            |selector| {
                process_rules::can_add_process_target(
                    selector,
                    rules.iter().map(|rule| &rule.selector),
                    |name| name.eq_ignore_ascii_case("winderust.exe"),
                ) && (selector.exact_path().is_none()
                    || KeepRunningRule::with_selector(selector.clone())
                        .validate(&executable_identity())
                        .is_ok())
            },
        );
        if let Some(selector) = selector {
            self.keep_rule = Some(KeepRunningEdit {
                index: None,
                rule: KeepRunningRule::with_selector(selector),
                details: RuleDetails::default(),
            });
            ui.open_dialog(dialog);
        }
        if let Some(KeepRunningEdit {
            index,
            rule,
            details,
        }) = &mut self.keep_rule
        {
            let title = t!(if index.is_some() {
                "common.edit_rule"
            } else {
                "common.add_rule"
            });
            let (save, finished) = stateful_dialog(ui, dialog, title, |ui, open| {
                rule_target(ui, &rule.selector);
                let needs_launch_path = rule.selector.exact_path().is_none();
                let height =
                    index
                        .is_none()
                        .then_some(if needs_launch_path { 264.0 } else { 168.0 });
                let target = rule.selector.clone();
                let current_valid = details.valid.unwrap_or_default();
                let valid = details.view(ui, open, &target, height, |ui| {
                    if needs_launch_path {
                        ui.field(t!("keep_running.launch_path"))
                            .description(t!("keep_running.launch_path_help"))
                            .children(|ui| {
                                restrict(
                                    ui,
                                    rule.launch_path.get_or_insert_with(String::new),
                                    InputFormat::ExecutablePath,
                                    |ui, text| {
                                        ui.text_input(text)
                                            .placeholder(t!("common.executable_path"))
                                            .clearable()
                                            .w_fill()
                                            .response()
                                    },
                                );
                            });
                    }
                    ui.field(t!("keep_running.arguments"))
                        .description(t!("keep_running.launch_help"))
                        .children(|ui| {
                            ui.text_input(&mut rule.arguments).clearable().w_fill();
                        });
                    let valid = if open {
                        let path = rule.launch_executable();
                        let guarded = settings.global().advanced.process_guard.excludes(path)
                            && !index
                                .and_then(|index| rules.get(index))
                                .is_some_and(|previous| {
                                    executable_identity().same_path(
                                        Path::new(previous.launch_executable()),
                                        Path::new(path),
                                    )
                                });
                        if guarded {
                            ui.text(t!(
                                "settings.process_guard_rule_blocked",
                                name = file_name(path)
                            ))
                            .muted();
                        }
                        rule.validate(&executable_identity()).is_ok()
                            && !guarded
                            && !file_name(path).eq_ignore_ascii_case("winderust.exe")
                            && !rules.iter().enumerate().any(|(other, candidate)| {
                                Some(other) != *index
                                    && executable_identity().same_path(
                                        Path::new(candidate.launch_executable()),
                                        Path::new(path),
                                    )
                            })
                    } else {
                        current_valid
                    };
                    if !valid {
                        ui.alert(t!("keep_running.invalid")).danger();
                    }
                    valid
                });
                rule_editor_buttons(ui, dialog, valid, index.is_some())
            });
            if save == Some(true) && rule_changed(rules, *index, rule) {
                settings
                    .edit_global(|s| commit_rule(&mut s.keep_running.rules, *index, rule.clone()));
            }
            if finished {
                self.keep_rule = None;
            }
        }
    }

    pub(super) fn stop_limits_view(&mut self, commands: WatchdogCommands<'_>) {
        if std::mem::take(&mut self.viewing_limits) {
            self.limits_preview = Default::default();
            commands.view_instance_limits(false);
        }
    }

    fn instance_limits(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        commands: Option<&WatchdogCommands<'_>>,
        status: Option<&crate::process_values::instance_limits::InstanceLimitsStatus>,
    ) -> bool {
        let dialog = INSTANCE_LIMITS_DIALOG;
        let mut enabled = settings.global().instance_limits.enabled;
        enable_card(
            ui,
            "instance_limits.enable",
            Some("instance_limits.enable_help"),
            &mut enabled,
        );
        if enabled != settings.global().instance_limits.enabled {
            settings.edit_global(|s| s.instance_limits.enabled = enabled);
        }
        let rules = &settings.global().instance_limits.rules;
        let history = ui.row().w_fill().items_center().gap(8).children(|ui| {
            settings_heading(ui, &t!("common.rules"));
            ui.spacer();
            if ui.button(t!("common.status")).outline().clicked() {
                ui.open_dialog(instance_status::DIALOG);
            }
            let help = t!("instance_limits.history_help");
            ui.button(t!("instance_limits.history"))
                .outline()
                .aria_description(&help)
                .tooltip(&help)
                .clicked()
        });
        if let (Some(request), Some(status), Some(commands)) = (
            instance_status::dialog(ui, status, &mut self.limits_preview),
            status,
            commands,
        ) {
            self.limits_preview.rejected = !commands.preview_instance_limit(status, request);
        }
        let visible = ui.is_dialog_open(instance_status::DIALOG);
        if self.viewing_limits != visible || (visible && status.is_none()) {
            self.viewing_limits = visible;
            if !visible {
                self.limits_preview = Default::default();
            }
            if let Some(commands) = commands {
                commands.view_instance_limits(visible);
            }
        }
        let field = &mut self.paths[3];
        let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let editing_details =
            add || ui.is_dialog_open(dialog) || PathField::add_rule_dialog_open(ui);
        let mut remove = None;
        let app = t!("process_list.app_name");
        let enable = t!("common.enable");
        let notify = t!("common.notify");
        let maximum = t!("instance_limits.maximum");
        let actions = t!("common.actions");
        let columns = [
            rule_checkbox_column(&enable, 68),
            rule_checkbox_column(&notify, 68),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, 600.0, 118.0)),
            TableColumn::new(&maximum)
                .sortable()
                .w(184)
                .align(Align::Center),
            TableColumn::new(&actions).w(88).align(Align::Center),
        ];
        let mut edit_rule = None;
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => TableSortKey::number(rule.notify),
                2 => TableSortKey::target(&rule.selector),
                3 => TableSortKey::number(rule.max_instances),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rule = &settings.global().instance_limits.rules[index];
            let mut checked = rule.enabled;
            let mut notify = rule.notify;
            row.cell(|ui| rule_enabled(ui, &mut checked));
            row.cell(|ui| rule_notify(ui, &mut notify));
            row.cell(|ui| icons.target(ui, &rule.selector));
            let updated = row.cell(|ui| {
                ui.key((self.quick_edit_generation, &rule.selector), |ui| {
                    let trigger = quick_edit_trigger(
                        ui,
                        &maximum,
                        rule.selector.value(),
                        &rule.max_instances.to_string(),
                    );
                    if editing_details {
                        return None;
                    }
                    quick_edit_popover(ui, &trigger, |ui| {
                        let range = 1..=u32::MAX;
                        let mut text = ui.local("maximum", || rule.max_instances.to_string());
                        setting_row(ui, &maximum, None, |ui| {
                            restrict_unsigned(ui, &mut text, &range, |ui, text| {
                                ui.text_input(text)
                                    .w(100)
                                    .aria_label(&maximum)
                                    .autofocus()
                                    .response()
                            });
                        });
                        let value = text.parse().ok().filter(|value| range.contains(value));
                        if value.is_none() {
                            ui.alert(t!(
                                "memory_trim.invalid_threshold",
                                setting = &maximum,
                                maximum = u32::MAX
                            ))
                            .danger();
                        }
                        ui.local_mut("maximum", String::new, |stored| *stored = text);
                        value
                    })
                })
            });
            let maximum = updated.unwrap_or(rule.max_instances);
            if checked != rule.enabled || notify != rule.notify || maximum != rule.max_instances {
                settings.edit_global(|s| {
                    let rule = &mut s.instance_limits.rules[index];
                    rule.enabled = checked;
                    rule.notify = notify;
                    rule.max_instances = maximum;
                });
            }
            let (edit, deleted) = row.cell(rule_actions);
            if edit {
                edit_rule = Some(index);
            }
            if deleted {
                remove = Some(index);
            }
        });
        if let Some(index) = edit_rule {
            self.limits_rule = Some(InstanceLimitsEdit {
                index: Some(index),
                rule: settings.global().instance_limits.rules[index].clone(),
                numbers: NumberFields::default(),
                details: RuleDetails::default(),
            });
            ui.open_dialog(dialog);
        }
        if let Some(index) = remove {
            settings.edit_global(|s| s.instance_limits.rules.remove(index));
        }
        let rules = &settings.global().instance_limits.rules;
        let guard = &settings.global().advanced.process_guard;
        let selector = field.add_rule_dialog(ui, add, true, guard, |selector| {
            selector
                .exact_path()
                .is_none_or(|path| !guard.excludes(path))
                && InstanceLimitsRule::with_selector(selector.clone())
                    .validate(&executable_identity())
                    .is_ok()
                && rules.iter().all(|rule| {
                    matches!(
                        rule.same_target(selector, &executable_identity()),
                        Ok(false)
                    )
                })
        });
        if let Some(selector) = selector {
            self.limits_rule = Some(InstanceLimitsEdit {
                index: None,
                rule: InstanceLimitsRule::with_selector(selector),
                numbers: NumberFields::default(),
                details: RuleDetails::default(),
            });
            ui.open_dialog(dialog);
        }
        if let Some(InstanceLimitsEdit {
            index,
            rule,
            numbers,
            details,
        }) = &mut self.limits_rule
        {
            let title = t!(if index.is_some() {
                "common.edit_rule"
            } else {
                "common.add_rule"
            });
            let (save, finished) = stateful_dialog(ui, dialog, title, |ui, open| {
                rule_target(ui, &rule.selector);
                let target = rule.selector.clone();
                let height = index.is_none().then_some(184.0);
                let valid = details.view(ui, open, &target, height, |ui| {
                    let mut maximum = u64::from(rule.max_instances);
                    numbers.uint(
                        ui,
                        ("instance_limits.maximum", None),
                        &mut maximum,
                        1..=u64::from(u32::MAX),
                        "",
                    );
                    rule.max_instances = maximum as u32;
                    numbers.uint(
                        ui,
                        (
                            "instance_limits.preview_grace",
                            Some("instance_limits.preview_grace_help"),
                        ),
                        &mut rule.preview_grace_seconds,
                        1..=MAX_PREVIEW_SECONDS,
                        "s",
                    );
                    if !numbers.0.is_empty() {
                        // The field already explains its error. The draft still holds the last valid number.
                        return false;
                    }
                    if !(1..=MAX_PREVIEW_SECONDS).contains(&rule.preview_grace_seconds) {
                        ui.alert(t!("instance_limits.preview_invalid_grace"))
                            .danger();
                        return false;
                    }
                    let valid = rule.validate(&executable_identity()).is_ok();
                    if !valid {
                        ui.alert(t!("instance_limits.invalid")).danger();
                    }
                    valid
                });
                rule_editor_buttons(ui, dialog, valid, index.is_some())
            });
            if save == Some(true) && rule_changed(rules, *index, rule) {
                settings.edit_global(|s| {
                    commit_rule(&mut s.instance_limits.rules, *index, rule.clone())
                });
            }
            if finished {
                self.limits_rule = None;
            }
        }
        history
    }
}

#[derive(Default)]
struct NumberFields(BTreeMap<&'static str, String>);

impl NumberFields {
    fn uint(
        &mut self,
        ui: &mut Ui<'_>,
        (key, help): (&'static str, Option<&str>),
        current: &mut u64,
        allowed: RangeInclusive<u64>,
        unit: &str,
    ) {
        let mut text = self
            .0
            .get(key)
            .cloned()
            .unwrap_or_else(|| current.to_string());
        let label = t!(key);
        let label = if unit.is_empty() {
            label.into_owned()
        } else {
            format!("{label} ({unit})")
        };
        let help = help.map(|key| t!(key));
        let changed = setting_row(ui, &label, help.as_deref(), |ui| {
            if unit == "%" {
                slider_stepper(ui, &mut text, *current, &allowed, &label)
            } else {
                stepper(ui, &mut text, &allowed, &label)
            }
        });
        if changed {
            if let Some(value) = text.parse().ok().filter(|n| allowed.contains(n)) {
                *current = value;
                self.0.remove(key);
            } else {
                self.0.insert(key, text);
            }
        }
        if self.0.contains_key(key) {
            ui.alert(t!(
                "memory_trim.invalid_threshold",
                setting = t!(key),
                maximum = allowed.end()
            ))
            .danger();
        }
    }
}

pub(super) fn enable_card(ui: &mut Ui<'_>, title: &str, help: Option<&str>, enabled: &mut bool) {
    let help = help.map(|key| t!(key));
    toggle_card(ui, enabled, &t!(title), help.as_deref());
}

fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}

fn rule_changed<T: PartialEq>(rules: &[T], index: Option<usize>, rule: &T) -> bool {
    index.is_none_or(|i| rules.get(i).is_some_and(|current| current != rule))
}

fn commit_rule<T>(rules: &mut Vec<T>, index: Option<usize>, rule: T) {
    if let Some(index) = index {
        rules[index] = rule;
    } else {
        rules.push(rule);
    }
}

fn trim_summary(snapshot: &MemoryTrimSnapshot) -> std::borrow::Cow<'static, str> {
    if snapshot.trimmed_processes == 0 {
        return t!("memory_trim.manual_no_trim");
    }
    match snapshot.readback {
        Some(readback) if readback.processes < snapshot.trimmed_processes => t!(
            "memory_trim.manual_partial_reduction",
            reduction = capacity_label(readback.reduction_bytes),
            measured = readback.processes,
            trimmed = snapshot.trimmed_processes
        ),
        Some(readback) => t!(
            "memory_trim.manual_reduction",
            reduction = capacity_label(readback.reduction_bytes)
        ),
        None => t!("memory_trim.manual_reduction_unavailable"),
    }
}

fn trim_error(snapshot: &MemoryTrimSnapshot) -> Option<String> {
    let key = match &snapshot.status {
        MemoryTrimStatus::ForegroundUnknown => "memory_trim.manual_foreground_unknown",
        MemoryTrimStatus::VisibleWindowsUnknown => "memory_trim.manual_visible_windows_unknown",
        MemoryTrimStatus::ManualCompleted if snapshot.failed_processes == 0 => {
            return snapshot.last_error.clone();
        }
        MemoryTrimStatus::ManualCompleted => {
            return Some(
                t!(
                    "memory_trim.manual_failed",
                    trimmed = snapshot.trimmed_processes,
                    failed = snapshot.failed_processes
                )
                .into_owned(),
            );
        }
        MemoryTrimStatus::Error(error) => return Some(error.clone()),
        MemoryTrimStatus::Disabled
        | MemoryTrimStatus::AutomationDisabled
        | MemoryTrimStatus::WaitingForMemoryLoad { .. }
        | MemoryTrimStatus::Active => "memory_trim.manual_result_unavailable",
    };
    Some(t!(key).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::watchdog::WatchdogFixture;
    use crate::config::{ResourceThresholdsRule, Settings};
    use std::sync::mpsc;

    #[test]
    fn sleep_prevention_status_reports_live_windows_requests() {
        struct Setup(Editor, SettingsEditor, SleepPreventionSnapshot);

        impl cpui::App for Setup {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0
                    .sleep_prevention(ui, Tab::Setup, &mut self.1, None, &self.2);
            }
        }

        let mut setup = Setup(
            Editor::default(),
            SettingsEditor::with_settings(Settings::default()),
            SleepPreventionSnapshot::default(),
        );
        let mut context = cpui::Context::new(cpui::Theme::dark());
        let mut surface = cpui::Offscreen::new(440.0, 500.0, 1.0).expect("setup surface");
        for (key, enabled, known, system, display, error) in [
            (None, true, true, false, false, None),
            (
                Some("sleep_prevention.status_system"),
                false,
                true,
                true,
                false,
                None,
            ),
            (
                Some("sleep_prevention.status_system_and_display"),
                false,
                true,
                true,
                true,
                None,
            ),
            (Some("common.unknown"), true, false, false, false, None),
            (None, true, true, true, false, Some("Request rejected")),
        ] {
            setup.2 = SleepPreventionSnapshot {
                enabled,
                observation_known: known,
                system_requested: system,
                display_requested: display,
                last_error: error.map(str::to_owned),
                ..Default::default()
            };
            surface.invalidate();
            context.frame(&mut surface, &mut setup);
            let tree = context.accessibility();
            let status = t!("common.status");
            assert!(!tree
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some(&status)));
            let help = t!("sleep_prevention.enable_help");
            let text = key
                .map(|key| t!(key))
                .or(error.map(Into::into))
                .map_or_else(|| help.to_string(), |detail| format!("{help}\n{detail}"));
            let bounds = tree
                .nodes
                .iter()
                .find(|(_, node)| node.value() == Some(text.as_str()))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing Sleep Prevention help and state {text}"));
            assert!(bounds.x0 >= 0.0 && bounds.x1 <= 440.0);
        }
        assert!(!setup.1.has_unsaved_changes());
    }

    #[test]
    fn manual_memory_trim_result_appears_only_in_the_toast() {
        use cpui::accesskit::{Live, Role};

        use crate::memory_trim_values::MemoryTrimReadback;

        struct App(Editor, Option<SettingsEditor>);

        impl cpui::App for App {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.poll_actions(ui);
                if let Some(settings) = &mut self.1 {
                    self.0.memory_trim(ui, Tab::Setup, settings, None);
                }
            }
        }

        let (sender, receiver) = mpsc::channel();
        sender
            .send(Ok(MemoryTrimSnapshot {
                status: MemoryTrimStatus::ManualCompleted,
                trimmed_processes: 2,
                readback: Some(MemoryTrimReadback {
                    reduction_bytes: crate::memory_units::MEBIBYTE,
                    processes: 1,
                }),
                ..MemoryTrimSnapshot::default()
            }))
            .unwrap();
        let mut app = App(
            Editor {
                trim_request: Job::from_receiver(receiver),
                ..Editor::default()
            },
            None,
        );
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        let mut surface = cpui::Offscreen::new(600.0, 440.0, 1.0).unwrap();
        let start = std::time::Instant::now();
        context.input.time = Some(start);
        context.frame(&mut surface, &mut app);
        for _ in 0..2 {
            surface.invalidate();
            context.frame(&mut surface, &mut app);
        }

        let message = t!("memory_trim.manual_completed", count = 2);
        let detail = t!(
            "memory_trim.manual_partial_reduction",
            reduction = "1.0 MiB",
            measured = 1,
            trimmed = 2
        );
        let (_, toast) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::Status && node.label() == Some(&message))
            .expect("manual trim result appears in a toast");
        let bounds = toast.bounds().unwrap();
        let center_x = (bounds.x0 + bounds.x1) / 2.0;
        assert!(
            (center_x - 300.0).abs() < 1.0 && bounds.y1 > 400.0,
            "{bounds:?}"
        );
        assert_eq!(toast.description(), Some(detail.as_ref()));
        assert_eq!(toast.live(), Some(Live::Polite));
        assert!(!app.0.trim_request.pending());

        app.1 = Some(SettingsEditor::with_settings(Settings::default()));
        context.input.time = Some(start + std::time::Duration::from_secs(6));
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        let inline_summary = t!("memory_trim.manual_reduction", reduction = "1.0 MiB");
        assert!(context.accessibility().nodes.iter().all(|(_, node)| {
            node.role() != Role::Label
                || (node.value() != Some(&inline_summary) && node.value() != Some(&detail))
        }));
    }

    #[test]
    fn memory_trim_percentage_stepper_shares_the_slider_value_and_stops_at_its_limit() {
        use cpui::accesskit::{Action, ActionRequest, Role, TreeId};

        struct Threshold {
            fields: NumberFields,
            value: u64,
            increase: &'static str,
        }

        impl cpui::App for Threshold {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.increase = ui.locale().increase;
                self.fields.uint(
                    ui,
                    ("memory_trim.memory_threshold", None),
                    &mut self.value,
                    1..=100,
                    "%",
                );
            }
        }

        let mut context = cpui::Context::new(cpui::Theme::dark());
        let mut surface = cpui::Offscreen::new(360.0, 180.0, 1.0).expect("threshold card");
        let mut threshold = Threshold {
            fields: NumberFields::default(),
            value: 99,
            increase: "",
        };
        context.frame(&mut surface, &mut threshold);
        let tree = context.accessibility();
        let (increase, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| {
                node.role() == Role::Button && node.label() == Some(threshold.increase)
            })
            .expect("increase step");
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *increase,
            data: None,
        }));
        context.frame(&mut surface, &mut threshold);
        assert_eq!(threshold.value, 100);
        let tree = context.accessibility();
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::Slider && node.numeric_value() == Some(100.0)
        }));
        assert!(tree
            .nodes
            .iter()
            .any(|(id, node)| id == increase && node.is_disabled()));
    }

    #[test]
    fn watchdog_rule_validation_keeps_the_dialog_and_footer_in_place() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};

        struct RuleForm(Editor, SettingsEditor, Page, &'static str);

        impl cpui::App for RuleForm {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.open_dialog(self.3);
                self.0.view(
                    ui,
                    self.2,
                    &mut self.1,
                    None,
                    WatchdogFixture::default().status(),
                );
            }
        }

        let path = r"C:\Apps\worker.exe";
        let selector = crate::config::ExecutableSelector::from_name("worker.exe").unwrap();
        let mut keep = KeepRunningRule::with_selector(selector);
        keep.launch_path = Some(path.into());
        for index in [None, Some(0)] {
            for (page, dialog, draft, role, label, invalid, malformed, valid) in [
                (
                    Page::KeepRunning,
                    KEEP_RUNNING_DIALOG,
                    Editor {
                        keep_rule: Some(KeepRunningEdit {
                            index,
                            rule: keep.clone(),
                            details: RuleDetails::default(),
                        }),
                        ..Editor::default()
                    },
                    Role::TextInput,
                    "keep_running.launch_path",
                    "relative.exe",
                    r"C:\Apps\worker?.exe",
                    path,
                ),
                (
                    Page::InstanceLimits,
                    INSTANCE_LIMITS_DIALOG,
                    Editor {
                        limits_rule: Some(InstanceLimitsEdit {
                            index,
                            rule: InstanceLimitsRule::new(path.into()),
                            numbers: NumberFields::default(),
                            details: RuleDetails::default(),
                        }),
                        ..Editor::default()
                    },
                    Role::SpinButton,
                    "instance_limits.maximum",
                    "",
                    "2x",
                    "2",
                ),
            ] {
                let mut form = RuleForm(
                    draft,
                    SettingsEditor::with_settings(Settings::default()),
                    page,
                    dialog,
                );
                let mut theme = cpui::Theme::dark();
                theme.motion = 0.0;
                let mut context = cpui::Context::new(theme);
                let mut surface =
                    cpui::Offscreen::new(560.0, 470.0, 1.0).expect("rule dialog surface");
                context.frame(&mut surface, &mut form);
                let control = |context: &cpui::Context, role, label: &str| {
                    context
                        .accessibility()
                        .nodes
                        .into_iter()
                        .find(|(_, node)| node.role() == role && node.label() == Some(label))
                        .expect("rule dialog control")
                };
                let (title, action) = if index.is_some() {
                    (t!("common.edit_rule"), t!("common.save"))
                } else {
                    (t!("common.add_rule"), t!("common.add_rule"))
                };
                let frame = control(&context, Role::Dialog, &title).1.bounds().unwrap();
                let footer = control(&context, Role::Button, &action).1.bounds().unwrap();
                assert!(frame.y0 >= 16.0 && footer.y1 <= 454.0);
                if page == Page::KeepRunning {
                    for (label, help) in [
                        ("keep_running.launch_path", "keep_running.launch_path_help"),
                        ("keep_running.arguments", "keep_running.launch_help"),
                    ] {
                        let field = control(&context, Role::TextInput, &t!(label)).1;
                        assert_eq!(field.description(), Some(t!(help).as_ref()));
                    }
                }
                for (text, displayed, disabled) in [
                    (invalid, invalid, true),
                    (malformed, invalid, true),
                    (valid, valid, false),
                ] {
                    let input = control(&context, role, &t!(label)).0;
                    assert!(context.accessibility_action(ActionRequest {
                        action: Action::SetValue,
                        target_tree: TreeId::ROOT,
                        target_node: input,
                        data: Some(ActionData::Value(text.into())),
                    }));
                    context.frame(&mut surface, &mut form);
                    if text != displayed || index.is_some() {
                        context.frame(&mut surface, &mut form);
                    }
                    assert_eq!(
                        control(&context, role, &t!(label)).1.value(),
                        Some(displayed)
                    );
                    assert_eq!(
                        control(&context, Role::Dialog, &title).1.bounds(),
                        Some(frame)
                    );
                    let button = control(&context, Role::Button, &action).1;
                    assert_eq!(button.bounds(), Some(footer));
                    assert_eq!(button.is_disabled(), disabled);
                    if index.is_some() {
                        let setup = crate::ui::widgets::tab_label(t!("common.setup"), disabled);
                        for tab in [&t!("common.preview_matches")[..], &setup] {
                            let target = control(&context, Role::Tab, tab).0;
                            assert!(context.accessibility_action(ActionRequest {
                                action: Action::Click,
                                target_tree: TreeId::ROOT,
                                target_node: target,
                                data: None,
                            }));
                            context.frame(&mut surface, &mut form);
                            assert_eq!(
                                control(&context, Role::Dialog, &title).1.bounds(),
                                Some(frame)
                            );
                            let button = control(&context, Role::Button, &action).1;
                            assert_eq!(button.bounds(), Some(footer));
                            assert_eq!(button.is_disabled(), disabled);
                        }
                    }
                }
                context.set_text_scale(cpui::TextScale::Fixed(2.25));
                context.frame(&mut surface, &mut form);
                let footer = control(&context, Role::Button, &action).1.bounds().unwrap();
                assert!(footer.y1 <= 454.0);
            }
        }
    }

    #[test]
    fn instance_limits_stages_only_confirmed_maximum_and_preview_grace_in_both_languages() {
        crate::ui::test_both_languages(check_instance_limits_edits);
    }

    fn check_instance_limits_edits(language: crate::config::AppLanguage) {
        use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};

        struct Rules(Editor, SettingsEditor);

        impl cpui::App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    self.0.instance_limits(ui, &mut self.1, None, None);
                });
            }
        }

        let path = r"C:\Apps\worker.exe";
        let mut settings = Settings::default();
        settings.instance_limits.rules = vec![
            InstanceLimitsRule::new(r"C:\Apps\other.exe".into()),
            InstanceLimitsRule::new(path.into()),
        ];
        let mut rules = Rules(Editor::default(), SettingsEditor::with_settings(settings));
        let mut theme = cpui::Theme::dark();
        theme.motion = 0.0;
        let mut context = cpui::Context::new(theme);
        context.set_locale(crate::ui::locale(language));
        let mut surface = cpui::Offscreen::new(840.0, 440.0, 1.0).expect("rule table surface");
        context.frame(&mut surface, &mut rules);
        let maximum = t!("instance_limits.maximum");
        let trigger = format!("{maximum} · {path} · 1");
        let node = |context: &cpui::Context, role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .expect("Instance Limits rule control")
        };
        let invoke = |context: &mut cpui::Context, role, label: &str, value: Option<&str>| {
            assert!(context.accessibility_action(ActionRequest {
                action: if value.is_some() {
                    Action::SetValue
                } else {
                    Action::Click
                },
                target_tree: TreeId::ROOT,
                target_node: node(context, role, label).0,
                data: value.map(|value| ActionData::Value(value.into())),
            }));
        };
        invoke(&mut context, Role::Button, &trigger, None);
        context.frame(&mut surface, &mut rules);
        let done = t!("common.done");
        for (raw, display) in [
            ("", ""),
            ("7", "7"),
            ("7x", "7"),
            ("0", "1"),
            ("4294967296", "4294967295"),
        ] {
            invoke(&mut context, Role::TextInput, &maximum, Some(raw));
            context.frame(&mut surface, &mut rules);
            context.frame(&mut surface, &mut rules);
            assert_eq!(
                node(&context, Role::TextInput, &maximum)
                    .1
                    .value()
                    .unwrap_or_default(),
                display
            );
            assert_eq!(
                node(&context, Role::Button, &done).1.is_disabled(),
                raw.is_empty()
            );
            let staged = &rules.1.global().instance_limits.rules;
            assert_eq!(staged[0].max_instances, 1);
            assert_eq!(staged[1].max_instances, 1);
        }
        invoke(&mut context, Role::Button, &t!("common.cancel"), None);
        context.frame(&mut surface, &mut rules);
        assert!(!rules.1.has_unsaved_changes());
        invoke(&mut context, Role::Button, &trigger, None);
        context.frame(&mut surface, &mut rules);
        assert_eq!(
            node(&context, Role::TextInput, &maximum).1.value(),
            Some("1")
        );
        invoke(&mut context, Role::TextInput, &maximum, Some("8"));
        context.frame(&mut surface, &mut rules);
        invoke(&mut context, Role::Button, &done, None);
        context.frame(&mut surface, &mut rules);
        assert_eq!(rules.1.global().instance_limits.rules[1].max_instances, 8);
        assert_eq!(
            rules.1.persisted().instance_limits.rules[1].max_instances,
            1
        );
        assert!(rules.1.has_unsaved_changes());

        rules.1.cancel();
        rules.0.reset_drafts();
        context.frame(&mut surface, &mut rules);
        assert!(context
            .accessibility()
            .nodes
            .into_iter()
            .any(|(_, node)| { node.role() == Role::Button && node.label() == Some(&trigger) }));
        assert!(!rules.1.has_unsaved_changes());

        let grace = format!("{} (s)", t!("instance_limits.preview_grace"));
        let edit = t!("common.edit");
        let save = t!("common.save");
        invoke(&mut context, Role::Button, &edit, None);
        context.frame(&mut surface, &mut rules);
        assert_eq!(
            node(&context, Role::SpinButton, &grace).1.value(),
            Some("10")
        );
        let limit = MAX_PREVIEW_SECONDS.to_string();
        let error = t!(
            "memory_trim.invalid_threshold",
            setting = t!("instance_limits.preview_grace"),
            maximum = MAX_PREVIEW_SECONDS
        );
        for (raw, display) in [("", ""), ("2x", ""), ("0", "1"), ("99999", limit.as_str())] {
            invoke(&mut context, Role::SpinButton, &grace, Some(raw));
            context.frame(&mut surface, &mut rules);
            context.frame(&mut surface, &mut rules);
            assert_eq!(
                node(&context, Role::SpinButton, &grace)
                    .1
                    .value()
                    .unwrap_or_default(),
                display
            );
            assert_eq!(
                node(&context, Role::Button, &save).1.is_disabled(),
                display.is_empty()
            );
            let tree = context.accessibility();
            let alerts = tree
                .nodes
                .iter()
                .filter(|(_, item)| item.role() == Role::Alert)
                .filter_map(|(_, item)| item.value());
            assert!(alerts.eq(display.is_empty().then_some(error.as_ref())));
            assert!(!rules.1.has_unsaved_changes());
        }
        invoke(&mut context, Role::Button, &t!("common.cancel"), None);
        context.frame(&mut surface, &mut rules);
        assert!(!rules.1.has_unsaved_changes());
        invoke(&mut context, Role::Button, &edit, None);
        context.frame(&mut surface, &mut rules);
        assert_eq!(
            node(&context, Role::SpinButton, &grace).1.value(),
            Some("10")
        );
        let index = rules.0.limits_rule.as_ref().unwrap().index.unwrap();
        invoke(&mut context, Role::SpinButton, &grace, Some("17"));
        context.frame(&mut surface, &mut rules);
        invoke(&mut context, Role::Button, &save, None);
        context.frame(&mut surface, &mut rules);
        let mut expected = rules.1.persisted().instance_limits.rules.clone();
        assert_eq!(expected[index].preview_grace_seconds, 10);
        expected[index].preview_grace_seconds = 17;
        assert_eq!(rules.1.global().instance_limits.rules, expected);
        assert!(rules.1.has_unsaved_changes());
    }

    #[test]
    fn keep_running_arguments_column_stages_only_confirmed_edits_on_the_filtered_rule() {
        use cpui::accesskit::{Action, ActionData, ActionRequest, Role, TreeId};

        struct Rules(Editor, SettingsEditor);

        impl cpui::App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.keep_running(
                    ui,
                    &mut self.1,
                    None,
                    WatchdogFixture::default().status().keep_running,
                );
            }
        }

        let selector = crate::config::ExecutableSelector::from_name("worker*.exe").unwrap();
        let mut worker = KeepRunningRule::with_selector(selector);
        worker.launch_path = Some(r"C:\Apps\worker-tool.exe".into());
        let other = KeepRunningRule::new(r"C:\Apps\other.exe".into());
        let mut settings = Settings::default();
        settings.keep_running.rules = vec![other.clone(), worker.clone()];
        let mut app = Rules(Editor::default(), SettingsEditor::with_settings(settings));
        let mut context = cpui::Context::new(cpui::Theme::dark());
        let mut surface = cpui::Offscreen::new(960.0, 470.0, 1.0).expect("rules table surface");
        let arguments = t!("keep_running.arguments");
        let edit = format!(
            "{} · worker*.exe · {}",
            t!("keep_running.edit_arguments"),
            t!("common.none")
        );
        let input = |context: &cpui::Context, role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
        };
        let invoke = |context: &mut cpui::Context, role, label: &str, value: Option<&str>| {
            let (target_node, _) = input(context, role, label).expect("rule control");
            assert!(context.accessibility_action(ActionRequest {
                action: if value.is_some() {
                    Action::SetValue
                } else {
                    Action::Click
                },
                target_tree: TreeId::ROOT,
                target_node,
                data: value.map(|value| ActionData::Value(value.into())),
            }));
        };

        context.frame(&mut surface, &mut app);
        invoke(
            &mut context,
            Role::TextInput,
            &t!("common.search_rules"),
            Some("worker"),
        );
        context.frame(&mut surface, &mut app);
        let quoted = r#"--profile "Work Profile" --label "測試""#;
        for (action, staged) in [
            (Some("common.cancel"), false),
            (None, false),
            (Some("common.done"), true),
        ] {
            invoke(&mut context, Role::Button, &edit, None);
            context.frame(&mut surface, &mut app);
            assert_eq!(
                input(&context, Role::TextInput, &arguments)
                    .expect("arguments quick edit")
                    .1
                    .value()
                    .unwrap_or_default(),
                ""
            );
            assert!(input(&context, Role::TextInput, &t!("keep_running.launch_path")).is_none());
            invoke(&mut context, Role::TextInput, &arguments, Some(quoted));
            context.frame(&mut surface, &mut app);
            assert!(!app.1.has_unsaved_changes());
            if let Some(action) = action {
                invoke(&mut context, Role::Button, &t!(action), None);
            } else {
                context.input.push_key(cpui::Key::Escape);
            }
            context.frame(&mut surface, &mut app);
            assert_eq!(app.1.has_unsaved_changes(), staged);
        }

        assert_eq!(app.1.persisted().keep_running.rules[1], worker);
        worker.arguments = quoted.into();
        assert_eq!(app.1.global().keep_running.rules, [other, worker]);
    }

    #[test]
    fn populated_rule_tables_render_in_the_compact_watchdog_editor() {
        use cpui::accesskit::Role;

        struct Content {
            editor: Editor,
            settings: SettingsEditor,
            status: WatchdogFixture,
            page: Page,
        }
        impl cpui::App for Content {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().p(16).gap(12).children(|ui| {
                    self.editor.tabs(ui, self.page, TabLayout::Compact);
                    ui.scroll().w_fill().h_fill().gap(12).children(|ui| {
                        self.editor.view(
                            ui,
                            self.page,
                            &mut self.settings,
                            None,
                            self.status.status(),
                        );
                    });
                });
            }
        }

        let path = "C:/Apps/sample.exe";
        let mut settings = Settings::default();
        let mut keep_rule = KeepRunningRule::new(path.into());
        let arguments_value = r#"--profile "a long profile name with spaces for truncation""#;
        keep_rule.arguments = arguments_value.into();
        settings.keep_running.enabled = true;
        settings.keep_running.rules.push(keep_rule.clone());
        let status = WatchdogFixture::paused(keep_rule);
        settings
            .memory_trim
            .exclusions
            .push(process_rules::new_process_exclusion_rule(path));
        settings.sleep_prevention.rules.push(SleepPreventionRule {
            selector: path.into(),
            enabled: true,
            keep_display_on: false,
        });
        settings
            .instance_limits
            .rules
            .push(InstanceLimitsRule::new(path.into()));
        settings
            .resource_thresholds
            .rules
            .push(ResourceThresholdsRule::new(path.into()));
        let mut content = Content {
            editor: Editor {
                tabs: [Tab::Rules; 4],
                ..Editor::default()
            },
            settings: SettingsEditor::with_settings(settings),
            status,
            page: Page::MemoryTrim,
        };
        for width in [560.0, 960.0] {
            let mut context = cpui::Context::new(cpui::Theme::dark());
            let mut surface =
                cpui::Offscreen::new(width, 470.0, 1.0).expect("create CPUI test surface");
            for page in [
                Page::MemoryTrim,
                Page::SleepPrevention,
                Page::KeepRunning,
                Page::InstanceLimits,
                Page::ResourceThresholds,
            ] {
                content.page = page;
                surface.invalidate();
                assert!(context.frame(&mut surface, &mut content).drawn);
                let tree = context.accessibility();
                let header = |name: &str, role: Role| {
                    tree.nodes
                        .iter()
                        .find(|(_, node)| {
                            node.role() == role && node.label().or(node.value()) == Some(name)
                        })
                        .and_then(|(_, node)| node.bounds())
                        .unwrap_or_else(|| panic!("missing {name} header for {}", page.label()))
                };
                let enable = header(&t!("common.enable"), Role::ColumnHeader).x0;
                let app = header(&t!("process_list.app_name"), Role::ColumnHeader).x0;
                assert!(enable < app, "{}", page.label());

                if width == 960.0 {
                    let actions: &[&str] = match page {
                        Page::KeepRunning => {
                            &["keep_running.resume", "common.edit", "common.remove"]
                        }
                        Page::InstanceLimits | Page::ResourceThresholds => {
                            &["common.edit", "common.remove"]
                        }
                        _ => &["common.remove"],
                    };
                    for key in actions {
                        let label = t!(*key);
                        let bounds = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| {
                                node.role() == Role::Button && node.label() == Some(&label)
                            })
                            .and_then(|(_, node)| node.bounds())
                            .unwrap_or_else(|| {
                                panic!("missing {label} button for {}", page.label())
                            });
                        assert!(bounds.width() > 0.0);
                        assert!((bounds.width() - bounds.height()).abs() < 0.5, "{label}");
                    }
                }
                if page == Page::KeepRunning {
                    if width == 960.0 {
                        let arguments = header(&t!("keep_running.arguments"), Role::ColumnHeader);
                        let actions = header(&t!("common.actions"), Role::Label).x0;
                        assert!(app < arguments.x0 && arguments.x1 <= actions);
                        let edit = format!(
                            "{} · {path} · {}",
                            t!("keep_running.edit_arguments"),
                            arguments_value
                        );
                        let bounds = tree
                            .nodes
                            .iter()
                            .find(|(_, node)| {
                                node.role() == Role::Button && node.label() == Some(&edit)
                            })
                            .and_then(|(_, node)| node.bounds())
                            .expect("Arguments column edit button");
                        assert!(
                            arguments.x0 <= bounds.x0 && bounds.x1 <= arguments.x1,
                            "arguments button {bounds:?} outside column {arguments:?}"
                        );
                    }
                    assert!(tree.nodes.iter().any(|(_, node)| {
                        node.value() == Some(&*t!("keep_running.attempts", count = 3))
                    }));
                    assert!(tree.nodes.iter().any(|(_, node)| {
                        node.label() == Some(&*t!("keep_running.resume")) && node.is_disabled()
                    }));
                }
            }
        }
    }
}
