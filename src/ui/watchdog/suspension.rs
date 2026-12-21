use crate::application::process_rules::executable_identity;
use std::{fmt, path::Path};

use cpui::{Align, IconName, TableColumn, Tone, Ui};
use rust_i18n::t;

use crate::{
    application::{watchdog::WatchdogCommands, SettingsEditor},
    config::{
        AppSuspensionRule, AppSuspensionSettings, AppSuspensionWindowPolicy, ExecutableSelector,
        NetworkThresholdUnit, Settings,
    },
    process_values::app_suspension::{AppSuspensionSnapshot, AppSuspensionStatus},
    ui::{
        inputs::{restrict, InputFormat},
        notifications,
        table::app_rule_table,
    },
};

use super::super::{
    job::Job,
    rule_picker::{MatchPreview, PathField, RuleCandidates},
    table::{
        quick_edit_popover, quick_edit_trigger, rule_actions, rule_checkbox_column, rule_enabled,
        rule_target, rule_toolbar, table_fill_width, TableSortKey,
    },
    widgets::{
        rule_editor_body_height, rule_editor_buttons, rule_editor_tabs, setting_row, settings_card,
        settings_section, stateful_dialog, suspension_clicked, toggle, with_switch_theme,
    },
};

use super::{commit_rule, enable_card, process_rules, NumberFields, Tab};

impl fmt::Display for AppSuspensionStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = match self {
            Self::AutomationDisabled => "app_suspension.status.automation_disabled",
            Self::Disabled => "app_suspension.status.disabled",
            Self::NoRulesConfigured => "app_suspension.status.no_rules_configured",
            Self::Unsupported => "app_suspension.status.unsupported",
            Self::ForegroundUnknown => "app_suspension.status.foreground_unknown",
            Self::VisibleWindowsUnknown => "app_suspension.status.visible_windows_unknown",
            Self::SessionUnknown => "app_suspension.status.session_unknown",
            Self::Active => "app_suspension.status.active",
            Self::Error(error) => return formatter.write_str(error),
        };
        formatter.write_str(&rust_i18n::t!(key))
    }
}

const RULES_WIDTH: i32 = 1120;
const RULE_DIALOG: &str = "cpui-app-suspension-rule";

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(RULE_DIALOG)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleTab {
    WindowState,
    Audio,
    Network,
    Preview,
}

struct RuleDraft {
    index: Option<usize>,
    rule: AppSuspensionRule,
    tab: RuleTab,
    download: TrafficThreshold,
    upload: TrafficThreshold,
    preview: MatchPreview,
}

#[derive(Default)]
pub(super) struct Editor {
    path: PathField,
    delays: NumberFields,
    draft: Option<RuleDraft>,
    action: Job<AppSuspensionSnapshot>,
    action_suspends: bool,
}

impl Editor {
    pub(super) fn reset_drafts(&mut self) {
        self.path = PathField::default();
        self.delays.0.clear();
        self.draft = None;
    }

    pub(super) fn has_invalid_inputs(&self) -> bool {
        self.invalid_tabs().into_iter().any(|invalid| invalid)
    }

    pub(super) fn invalid_tabs(&self) -> [bool; 2] {
        [!self.delays.0.is_empty(), false]
    }

    pub(super) fn poll_action(&mut self, ui: &mut Ui<'_>) {
        if let Some(result) = self.action.take() {
            let error = match result {
                Ok(snapshot) => snapshot.last_error,
                Err(error) => Some(error),
            };
            match error {
                Some(error) => notifications::error(ui, error),
                None => notifications::report(
                    ui,
                    &t!(if self.action_suspends {
                        "app_suspension.suspend_completed"
                    } else {
                        "app_suspension.resume_completed"
                    }),
                    Tone::Success,
                ),
            }
        }
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        tab: Tab,
        settings: &mut SettingsEditor,
        commands: Option<&WatchdogCommands<'_>>,
        status: &AppSuspensionSnapshot,
    ) {
        let mut enabled = settings.global().app_suspension.enabled;
        if tab == Tab::Setup {
            enable_card(
                ui,
                "app_suspension.enable",
                Some("app_suspension.enable_help"),
                &mut enabled,
            );
        }
        if status.unsupported {
            ui.alert(t!("app_suspension.status.unsupported"))
                .tone(Tone::Warning);
        }
        if tab == Tab::Setup {
            let setup = || AppSuspensionSettings {
                suspendable_apps: Vec::new(),
                ..settings.global().app_suspension
            };
            let mut draft = setup();
            draft.enabled = enabled;
            self.setup(ui, &mut draft);
            if draft != setup() {
                settings.edit_global(|s| {
                    draft.suspendable_apps = std::mem::take(&mut s.app_suspension.suspendable_apps);
                    s.app_suspension = draft;
                });
            }
        } else {
            self.rules(
                ui,
                settings,
                commands
                    .map(|commands| move |path: &str, freeze| commands.set_suspended(path, freeze)),
                status,
            );
        }
    }

    fn setup(&mut self, ui: &mut Ui<'_>, draft: &mut AppSuspensionSettings) {
        let mut window_policy = draft.window_policy();
        settings_section(ui, &t!("nav.settings"), |ui| {
            settings_card(ui).children(|ui| {
                window_state_rows(ui, &mut window_policy, false);
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.background_delay", None),
                    &mut draft.background_delay_seconds,
                    1..=AppSuspensionSettings::MAX_DELAY_SECONDS,
                    "s",
                );
            });
        });
        draft.suspend_visible_window_apps = window_policy.suspend_visible_window_apps;
        draft.suspend_background_apps = window_policy.suspend_background_apps;
        settings_section(ui, &t!("app_suspension.tcp_detection_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.network_wake_enabled,
                    "app_suspension.network_detection",
                    Some("app_suspension.network_detection_help"),
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    (
                        "app_suspension.network_suspension_delay",
                        Some("app_suspension.network_suspension_delay_help"),
                    ),
                    &mut draft.network_wake_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
        settings_section(ui, &t!("app_suspension.audio_detection_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.audio_wake_enabled,
                    "app_suspension.audio_detection",
                    Some("app_suspension.audio_detection_help"),
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.suspend_after_audio", None),
                    &mut draft.audio_wake_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
        settings_section(ui, &t!("app_suspension.temporary_resume_section"), |ui| {
            settings_card(ui).children(|ui| {
                toggle(
                    ui,
                    &mut draft.temporary_thaw_enabled,
                    "app_suspension.temporary_resume",
                    None,
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.resume_every", None),
                    &mut draft.temporary_thaw_interval_seconds,
                    1..=AppSuspensionSettings::MAX_DELAY_SECONDS,
                    "s",
                );
                ui.separator();
                self.delays.uint(
                    ui,
                    ("app_suspension.resume_duration", None),
                    &mut draft.temporary_thaw_duration_seconds,
                    1..=AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS,
                    "s",
                );
            });
        });
    }

    fn rules(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut SettingsEditor,
        mut submit: Option<
            impl FnMut(
                &str,
                bool,
            )
                -> Result<crate::application::CommandReply<AppSuspensionSnapshot>, String>,
        >,
        status: &AppSuspensionSnapshot,
    ) {
        self.path.candidates_for = RuleCandidates::AppSuspension;
        let rules = &settings.global().app_suspension.suspendable_apps;
        let (rows, add) = rule_toolbar(ui, rules, |query, rule| {
            query.matches(rule.selector.value())
        });
        let editing_details = add || PathField::add_rule_dialog_open(ui) || modal_open(ui);

        let mut remove = None;
        let mut edit_rule = None;
        let [enable, state, app, audio, tcp, download, upload, actions] = [
            "common.enable",
            "common.status",
            "process_list.app_name",
            "app_suspension.audio",
            "app_suspension.network",
            "app_suspension.download",
            "app_suspension.upload",
            "common.actions",
        ]
        .map(|label| t!(label));
        let columns = [
            rule_checkbox_column(&enable, 62),
            TableColumn::new(&state).sortable().w(146),
            TableColumn::new(&app)
                .sortable()
                .w(table_fill_width(ui, RULES_WIDTH as f32, 258.0)),
            TableColumn::new(&audio)
                .sortable()
                .w(60)
                .align(Align::Center),
            TableColumn::new(&tcp).sortable().w(60).align(Align::Center),
            TableColumn::new(&download).sortable().w(168),
            TableColumn::new(&upload).sortable().w(168),
            TableColumn::new(&actions).w(120).align(Align::End),
        ];
        let path_field = &self.path;
        let state = |saved: &Settings, selector: &ExecutableSelector, enabled| {
            let exact_path = selector.exact_path();
            let frozen = selector_matches_paths(selector, &status.suspended_apps);
            let guarded = saved.advanced.process_guard.excludes(selector.value());
            let blocked = exact_path.is_some_and(|path| {
                process_rules::contains_process_path(&status.auto_excluded_processes, path)
                    || path_field.unavailable(path)
            });
            let saved_enabled = status.enabled
                && saved.general.enabled
                && saved.app_suspension.enabled
                && saved.app_suspension.suspendable_apps.iter().any(|rule| {
                    rule.enabled && rule.selector.same_target(selector, &executable_identity())
                });
            let can_suspend = enabled
                && !status.unsupported
                && !guarded
                && !blocked
                && exact_path.is_some_and(|path| Path::new(path).is_absolute())
                && saved_enabled;
            let key = if guarded {
                "app_suspension.indicator.protected"
            } else {
                rule_state(status, selector, enabled, frozen, blocked, saved_enabled)
            };
            (key, frozen, can_suspend)
        };
        let rows = rows.sorted(ui, |index, column| {
            let rule = &rules[index];
            match column {
                0 => TableSortKey::number(rule.enabled),
                1 => {
                    let (key, ..) = state(settings.persisted(), &rule.selector, rule.enabled);
                    TableSortKey::text(t!(key))
                }
                2 => TableSortKey::target(&rule.selector),
                3 => TableSortKey::number(rule.audio_wake_enabled),
                4 => TableSortKey::number(rule.network_wake_enabled),
                5 => TableSortKey::number(rule.network_download_threshold_bytes),
                6 => TableSortKey::number(rule.network_upload_threshold_bytes),
                _ => TableSortKey::Empty,
            }
        });
        app_rule_table(ui, &columns, rows, 50, |row, index, icons| {
            let rules = &settings.global().app_suspension.suspendable_apps;
            let rule = &rules[index];
            // Imported rules can share a selector. A removal invalidates their old slots.
            let identity = (&rule.selector, index, rules.len());
            let selector = &rule.selector;
            let target = selector.value();
            let exact_path = selector.exact_path();
            let mut enabled = rule.enabled;
            row.cell(|ui| ui.key(identity, |ui| rule_enabled(ui, &mut enabled)));
            let (key, frozen, can_suspend) = state(settings.persisted(), selector, enabled);
            let state = t!(key);
            row.text(&state).truncate().tooltip(&state);
            row.cell(|ui| icons.target(ui, selector));
            let mut audio_wake = rule.audio_wake_enabled;
            let mut network_wake = rule.network_wake_enabled;
            let mut changed = enabled != rule.enabled;
            changed |= row.cell(|ui| {
                ui.key(("audio", identity), |ui| {
                    ui.checkbox(&mut audio_wake, "")
                        .aria_label(&audio)
                        .tooltip(&audio)
                        .changed()
                })
            });
            changed |= row.cell(|ui| {
                ui.key(("tcp", identity), |ui| {
                    ui.checkbox(&mut network_wake, "")
                        .aria_label(&tcp)
                        .tooltip(&tcp)
                        .changed()
                })
            });
            let mut down = (
                rule.network_download_threshold_bytes,
                rule.network_download_threshold_unit,
            );
            let mut up = (
                rule.network_upload_threshold_bytes,
                rule.network_upload_threshold_unit,
            );
            for (label, threshold) in [(&download, &mut down), (&upload, &mut up)] {
                let (bytes, unit) = *threshold;
                let updated = row.cell(|ui| {
                    ui.key((identity, &**label), |ui| {
                        let summary = format!("{} {}", unit.format_threshold(bytes), unit.label());
                        let trigger = quick_edit_trigger(ui, label, target, &summary);
                        if editing_details {
                            return None;
                        }
                        quick_edit_popover(ui, &trigger, |ui| traffic_field(ui, label, bytes, unit))
                    })
                });
                if let Some(value) = updated {
                    changed |= value != *threshold;
                    *threshold = value;
                }
            }
            row.cell(|ui| {
                let (label, icon) = if frozen {
                    ("app_suspension.resume_temporarily", IconName::Play)
                } else {
                    ("app_suspension.suspend", IconName::Pause)
                };
                let label = t!(label);
                ui.row().gap(4).items_center().children(|ui| {
                    let allowed = submit.is_some()
                        && !self.action.pending()
                        && exact_path.is_some()
                        && (frozen || can_suspend);
                    let clicked = ui.key(selector, |ui| {
                        let button = ui.key((frozen, allowed), |ui| {
                            ui.button("")
                                .icon(icon)
                                .icon_only()
                                .ghost()
                                .small()
                                .aria_label(&label)
                                .tooltip(&label)
                                .disabled(!allowed)
                                .response()
                        });
                        suspension_clicked(ui, &button, allowed)
                    });
                    if clicked {
                        if let (Some(submit), Some(path)) = (submit.as_mut(), exact_path) {
                            if let Err(error) =
                                submit(path, !frozen).and_then(|reply| self.action.wait(ui, reply))
                            {
                                notifications::error(ui, error);
                            } else {
                                self.action_suspends = !frozen;
                            }
                        }
                    }
                    let (edit, deleted) = ui.key(("actions", identity), rule_actions);
                    if edit {
                        edit_rule = Some(index);
                    }
                    if deleted {
                        remove = Some(index);
                    }
                });
            });
            if changed {
                settings.edit_global(|s| {
                    let rule = &mut s.app_suspension.suspendable_apps[index];
                    rule.enabled = enabled;
                    rule.audio_wake_enabled = audio_wake;
                    rule.network_wake_enabled = network_wake;
                    (
                        rule.network_download_threshold_bytes,
                        rule.network_download_threshold_unit,
                    ) = down;
                    (
                        rule.network_upload_threshold_bytes,
                        rule.network_upload_threshold_unit,
                    ) = up;
                });
            }
        });
        if let Some(index) = edit_rule {
            self.draft = Some(RuleDraft::new(
                Some(index),
                settings.global().app_suspension.suspendable_apps[index].clone(),
            ));
            ui.open_dialog(RULE_DIALOG);
        }
        if let Some(index) = remove {
            settings.edit_global(|s| s.app_suspension.suspendable_apps.remove(index));
        }

        let guard = &settings.global().advanced.process_guard;
        let draft = &settings.global().app_suspension;
        let added = self.path.add_rule_dialog(ui, add, true, guard, |selector| {
            process_rules::can_add_process_target(
                selector,
                draft.suspendable_apps.iter().map(|rule| &rule.selector),
                |target| guard.excludes(target),
            ) && selector.exact_path().is_none_or(|path| {
                !process_rules::contains_process_path(&status.auto_excluded_processes, path)
            })
        });
        if let Some(selector) = added {
            self.draft = Some(RuleDraft::new(
                None,
                process_rules::new_app_suspension_rule(selector),
            ));
            ui.open_dialog(RULE_DIALOG);
        }
        if let Some(editor) = &mut self.draft {
            let (saved, finished) = editor.view(ui, draft.window_policy());
            if let Some(rule) = saved
                .filter(|rule| super::rule_changed(&draft.suspendable_apps, editor.index, rule))
            {
                settings.edit_global(|s| {
                    commit_rule(&mut s.app_suspension.suspendable_apps, editor.index, rule)
                });
            }
            if finished {
                self.draft = None;
            }
        }
    }
}

impl RuleDraft {
    fn new(index: Option<usize>, rule: AppSuspensionRule) -> Self {
        Self {
            index,
            download: TrafficThreshold::new(
                rule.network_download_threshold_bytes,
                rule.network_download_threshold_unit,
            ),
            upload: TrafficThreshold::new(
                rule.network_upload_threshold_bytes,
                rule.network_upload_threshold_unit,
            ),
            rule,
            tab: RuleTab::WindowState,
            preview: MatchPreview::default(),
        }
    }

    fn network_valid(&self) -> bool {
        self.download.value().is_some() && self.upload.value().is_some()
    }

    fn view(
        &mut self,
        ui: &mut Ui<'_>,
        setup: AppSuspensionWindowPolicy,
    ) -> (Option<AppSuspensionRule>, bool) {
        let editing = self.index.is_some();
        let title = t!(if editing {
            "common.edit_rule"
        } else {
            "common.add_rule"
        });
        let tabs = [
            (RuleTab::WindowState, t!("app_suspension.window_state")),
            (RuleTab::Audio, t!("app_suspension.audio")),
            (RuleTab::Network, t!("app_suspension.network")),
            (RuleTab::Preview, t!("common.preview_matches")),
        ];
        let tabs = if editing { &tabs[..] } else { &tabs[..3] };
        let height = rule_editor_body_height(ui);
        let (saved, finished) = stateful_dialog(ui, RULE_DIALOG, title, |ui, open| {
            rule_target(ui, &self.rule.selector);
            let valid = self.network_valid();
            let mut tab = self.tab;
            rule_editor_tabs(
                ui,
                &mut tab,
                tabs,
                height,
                |tab| !valid && *tab == RuleTab::Network,
                |ui, tab| {
                    if open && tab != RuleTab::Preview {
                        self.preview = MatchPreview::default();
                    }
                    match tab {
                        RuleTab::WindowState => self.window_state(ui, setup),
                        RuleTab::Audio => enable_card(
                            ui,
                            "app_suspension.audio_detection",
                            Some("app_suspension.audio_detection_help"),
                            &mut self.rule.audio_wake_enabled,
                        ),
                        RuleTab::Network => self.network_fields(ui),
                        RuleTab::Preview => {
                            self.preview.view(ui, open, &self.rule.selector, height)
                        }
                    }
                },
            );
            self.tab = tab;
            let updated = self.network_valid();
            if open && updated != valid {
                ui.request_repaint();
            }
            if rule_editor_buttons(ui, RULE_DIALOG, updated, editing) {
                Some(self.rule.clone())
            } else {
                None
            }
        });
        (saved.flatten(), finished)
    }

    fn window_state(&mut self, ui: &mut Ui<'_>, setup: AppSuspensionWindowPolicy) {
        settings_card(ui).children(|ui| {
            let mut inherited = self.rule.window_policy.is_none();
            toggle(
                ui,
                &mut inherited,
                "app_suspension.use_setup_defaults",
                None,
            );
            ui.separator();
            let mut policy = self.rule.window_policy.unwrap_or(setup);
            window_state_rows(ui, &mut policy, inherited);
            self.rule.window_policy = (!inherited).then_some(policy);
        });
    }

    fn network_fields(&mut self, ui: &mut Ui<'_>) {
        enable_card(
            ui,
            "app_suspension.network_detection",
            Some("app_suspension.tcp_thresholds_help"),
            &mut self.rule.network_wake_enabled,
        );
        settings_card(ui).children(|ui| {
            if let Some(bytes) = self
                .download
                .view(ui, &t!("app_suspension.download"), false)
            {
                self.rule.network_download_threshold_bytes = bytes;
                self.rule.network_download_threshold_unit = self.download.unit;
            }
            ui.separator();
            if let Some(bytes) = self.upload.view(ui, &t!("app_suspension.upload"), false) {
                self.rule.network_upload_threshold_bytes = bytes;
                self.rule.network_upload_threshold_unit = self.upload.unit;
            }
        });
        if !self.network_valid() {
            ui.alert(t!("app_suspension.invalid_network_threshold"))
                .danger();
        }
    }
}

fn window_state_rows(ui: &mut Ui<'_>, policy: &mut AppSuspensionWindowPolicy, inherited: bool) {
    for (index, (label_key, value)) in [
        (
            "app_suspension.visible_window_suspension",
            &mut policy.suspend_visible_window_apps,
        ),
        (
            "app_suspension.background_suspension",
            &mut policy.suspend_background_apps,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            ui.separator();
        }
        let label = t!(label_key);
        setting_row(ui, &label, None, |ui| {
            with_switch_theme(ui, |ui| {
                ui.switch(value, "").disabled(inherited).aria_label(&label);
            });
        });
    }
}

#[derive(Clone)]
struct TrafficThreshold {
    text: String,
    unit: NetworkThresholdUnit,
}

impl TrafficThreshold {
    fn new(bytes: u64, unit: NetworkThresholdUnit) -> Self {
        Self {
            text: unit.format_threshold(bytes),
            unit,
        }
    }

    fn value(&self) -> Option<u64> {
        self.unit.parse_threshold(&self.text)
    }

    fn view(&mut self, ui: &mut Ui<'_>, label: &str, autofocus: bool) -> Option<u64> {
        let options = NetworkThresholdUnit::ALL.map(|unit| (unit, unit.label()));
        setting_row(ui, label, None, |ui| {
            ui.row().gap(4).items_center().children(|ui| {
                restrict(ui, &mut self.text, InputFormat::Decimal, |ui, text| {
                    ui.text_input(text)
                        .aria_label(label)
                        .when(autofocus, |field| field.autofocus())
                        .w(100)
                        .response()
                });
                let parsed = self.value().or_else(|| {
                    let number = self.text.parse::<f64>().ok()?;
                    let boundary = if number.is_sign_negative() {
                        0
                    } else {
                        i64::MAX as u64
                    };
                    self.text = self.unit.format_threshold(boundary);
                    ui.request_repaint();
                    Some(boundary)
                });
                let unit_changed = ui
                    .select(&mut self.unit, &options)
                    .aria_label(label)
                    .changed();
                if let Some(value) = parsed.filter(|_| unit_changed) {
                    self.text = self.unit.format_threshold(value);
                }
                parsed
            })
        })
    }
}

fn traffic_field(
    ui: &mut Ui<'_>,
    label: &str,
    bytes: u64,
    unit: NetworkThresholdUnit,
) -> Option<(u64, NetworkThresholdUnit)> {
    let mut field = ui.local("traffic", || TrafficThreshold::new(bytes, unit));
    let value = field.view(ui, label, true);
    if value.is_none() {
        ui.alert(t!("app_suspension.invalid_network_threshold"))
            .danger();
    }
    let unit = field.unit;
    ui.local_mut(
        "traffic",
        || TrafficThreshold::new(bytes, unit),
        |stored| *stored = field,
    );
    value.map(|value| (value, unit))
}

fn selector_matches_paths(selector: &ExecutableSelector, paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| selector.matches_path(Path::new(path), &executable_identity()))
}

fn rule_state(
    s: &AppSuspensionSnapshot,
    selector: &ExecutableSelector,
    enabled: bool,
    frozen: bool,
    blocked: bool,
    saved_enabled: bool,
) -> &'static str {
    if blocked {
        "app_suspension.indicator.unavailable"
    } else if selector_matches_paths(selector, &s.network_wake_apps) {
        "app_suspension.indicator.network"
    } else if selector_matches_paths(selector, &s.audio_wake_apps) {
        "app_suspension.indicator.audio"
    } else if frozen {
        "app_suspension.indicator.suspended"
    } else if selector_matches_paths(selector, &s.temporary_thawed_apps) {
        "app_suspension.indicator.temporarily_resumed"
    } else if s.enabled
        && enabled
        && selector_matches_paths(selector, &s.wake_detection_unavailable_apps)
    {
        "app_suspension.indicator.wake_detection_unavailable"
    } else if selector_matches_paths(selector, &s.background_grace_apps) {
        "app_suspension.indicator.waiting"
    } else if !enabled {
        "app_suspension.indicator.off"
    } else if s.status_unknown {
        "app_suspension.indicator.unknown"
    } else if selector_matches_paths(selector, &s.running_apps) {
        "app_suspension.indicator.running"
    } else if !s.enabled {
        "app_suspension.indicator.off"
    } else if saved_enabled
        && s.observed_rule_paths
            .as_deref()
            .is_some_and(|paths| paths.iter().any(|target| target == selector.value()))
    {
        "app_suspension.indicator.not_running"
    } else {
        "app_suspension.indicator.unknown"
    }
}

#[cfg(test)]
mod tests {
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    use super::*;

    struct Rules {
        editor: Editor,
        settings: SettingsEditor,
        tab: Tab,
        status: AppSuspensionSnapshot,
    }

    impl App for Rules {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.editor
                .view(ui, self.tab, &mut self.settings, None, &self.status);
        }
    }

    fn invoke(context: &mut Context, role: Role, label: &str, value: Option<&str>) {
        let tree = context.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("{label} is available"));
        assert!(context.accessibility_action(ActionRequest {
            action: if value.is_some() {
                Action::SetValue
            } else {
                Action::Click
            },
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: value.map(|raw| ActionData::Value(raw.into())),
        }));
    }

    #[test]
    fn suspension_setup_switches_stage_independent_tier_settings() {
        let mut settings = Settings::default();
        settings
            .app_suspension
            .suspendable_apps
            .push(process_rules::new_app_suspension_rule(
                "C:/Apps/sample.exe".into(),
            ));
        let initial = settings.app_suspension.clone();
        let mut page = Rules {
            editor: Editor::default(),
            settings: SettingsEditor::with_memory_storage(settings),
            tab: Tab::Setup,
            status: AppSuspensionSnapshot::default(),
        };
        let mut surface = Offscreen::new(520.0, 600.0, 1.0).expect("create setup surface");
        let mut context = Context::new(Theme::dark());
        assert!(context.frame(&mut surface, &mut page).drawn);

        for (action, expected) in [
            ("app_suspension.visible_window_suspension", [true, true]),
            ("app_suspension.background_suspension", [true, false]),
        ] {
            invoke(&mut context, Role::Switch, &t!(action), None);
            context.frame(&mut surface, &mut page);
            let draft = &page.settings.global().app_suspension;
            assert_eq!(draft.suspendable_apps, initial.suspendable_apps);
            assert_eq!(
                [
                    draft.suspend_visible_window_apps,
                    draft.suspend_background_apps,
                ],
                expected,
            );
        }
        assert!(page.settings.has_unsaved_changes());
        assert_eq!(page.settings.persisted().app_suspension, initial);
        page.settings.cancel();
        assert_eq!(page.settings.global().app_suspension, initial);
    }

    #[test]
    fn suspension_rule_can_override_and_restore_setup_defaults() {
        let mut settings = crate::config::Settings::default();
        settings.app_suspension.suspend_background_apps = false;
        let mut expected = settings.app_suspension.window_policy();
        let rule = process_rules::new_app_suspension_rule("C:/Apps/sample.exe".into());
        settings.app_suspension.suspendable_apps.push(rule.clone());
        let mut app = Rules {
            editor: Editor::default(),
            settings: SettingsEditor::with_memory_storage(settings),
            tab: Tab::Rules,
            status: AppSuspensionSnapshot::default(),
        };
        let mut surface = Offscreen::new(1180.0, 640.0, 1.0).expect("create rules surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let visible = t!("app_suspension.visible_window_suspension");
        let inherited = t!("app_suspension.use_setup_defaults");
        let save = t!("common.save");
        let disabled = |context: &Context| {
            context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::Switch && node.label() == Some(&visible) && node.is_disabled()
            })
        };

        context.frame(&mut surface, &mut app);
        invoke(&mut context, Role::Button, &t!("common.edit"), None);
        context.frame(&mut surface, &mut app);
        assert!(disabled(&context));
        invoke(&mut context, Role::Switch, &inherited, None);
        context.frame(&mut surface, &mut app);
        assert!(!disabled(&context));
        invoke(&mut context, Role::Switch, &visible, None);
        context.frame(&mut surface, &mut app);
        invoke(&mut context, Role::Button, &save, None);
        context.frame(&mut surface, &mut app);
        expected.suspend_visible_window_apps = true;
        assert_eq!(
            app.settings.global().app_suspension.suspendable_apps[0].window_policy,
            Some(expected)
        );

        invoke(&mut context, Role::Button, &t!("common.edit"), None);
        context.frame(&mut surface, &mut app);
        invoke(&mut context, Role::Switch, &inherited, None);
        context.frame(&mut surface, &mut app);
        assert!(disabled(&context));
        invoke(&mut context, Role::Button, &save, None);
        context.frame(&mut surface, &mut app);
        assert_eq!(
            app.settings.global().app_suspension.suspendable_apps,
            [rule]
        );
        assert!(!app.settings.has_unsaved_changes());
    }

    #[test]
    fn suspension_rule_controls_stay_reachable_and_confirm_traffic_thresholds() {
        for width in [560.0, 1180.0] {
            let mut settings = crate::config::Settings::default();
            let rule = process_rules::new_app_suspension_rule("C:/Apps/sample.exe".into());
            settings.app_suspension.suspendable_apps.push(rule.clone());
            let mut rules = Rules {
                editor: Editor::default(),
                settings: SettingsEditor::with_settings(settings),
                tab: Tab::Rules,
                status: AppSuspensionSnapshot::default(),
            };
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("create rules surface");
            let mut context = Context::new(Theme::dark());
            assert!(context.frame(&mut surface, &mut rules).drawn);
            invoke(
                &mut context,
                Role::CheckBox,
                &t!("app_suspension.audio"),
                None,
            );
            context.frame(&mut surface, &mut rules);
            assert_eq!(
                rules.settings.global().app_suspension.suspendable_apps[0].audio_wake_enabled,
                !rule.audio_wake_enabled
            );
            if width < RULES_WIDTH as f32 {
                let tree = context.accessibility();
                let table = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Table)
                    .and_then(|(_, node)| node.bounds())
                    .expect("suspension table bounds");
                context.input.pointer = Some((width / 2.0, ((table.y0 + table.y1) / 2.0) as f32));
                context.input.scroll_x = RULES_WIDTH as f32;
                context.frame(&mut surface, &mut rules);
            }
            let tree = context.accessibility();
            let upload = t!("app_suspension.upload");
            let upload_trigger = format!("{upload} · {} · 0 B", rule.selector.value());
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::Button
                    && node.label() == Some(&upload_trigger)
                    && node
                        .bounds()
                        .is_some_and(|bounds| bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width))
            }));
            for (key, disabled) in [("app_suspension.suspend", true), ("common.remove", false)] {
                let label = t!(key);
                let (_, button) = tree
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&label))
                    .expect("rule action");
                assert_eq!(button.is_disabled(), disabled);
                let bounds = button.bounds().expect("rule action bounds");
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= f64::from(width));
                assert_eq!(bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
            }

            invoke(&mut context, Role::Button, &upload_trigger, None);
            context.frame(&mut surface, &mut rules);
            let done = t!("common.done");
            let maximum = i64::MAX.to_string();
            for (raw, displayed) in [("", ""), ("-1", "0"), ("1e1000", &maximum)] {
                invoke(&mut context, Role::TextInput, &upload, Some(raw));
                context.frame(&mut surface, &mut rules);
                context.frame(&mut surface, &mut rules);
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::TextInput
                        && node.label() == Some(&upload)
                        && node.value().unwrap_or_default() == displayed
                }));
                assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                    node.role() == Role::Button
                        && node.label() == Some(&done)
                        && node.is_disabled() == raw.is_empty()
                }));
                assert!(!rules.editor.has_invalid_inputs());
                let staged = &rules.settings.global().app_suspension.suspendable_apps[0];
                assert_eq!(
                    staged.network_upload_threshold_bytes,
                    rule.network_upload_threshold_bytes
                );
            }
            invoke(&mut context, Role::Button, &t!("common.cancel"), None);
            context.frame(&mut surface, &mut rules);
            invoke(&mut context, Role::Button, &upload_trigger, None);
            context.frame(&mut surface, &mut rules);
            assert!(context.accessibility().nodes.iter().any(|(_, node)| {
                node.role() == Role::TextInput
                    && node.label() == Some(&upload)
                    && node.value() == Some("0")
            }));
            invoke(&mut context, Role::TextInput, &upload, Some("28.5"));
            context.frame(&mut surface, &mut rules);
            invoke(&mut context, Role::ComboBox, &upload, None);
            context.frame(&mut surface, &mut rules);
            invoke(&mut context, Role::ListBoxOption, "KB", None);
            context.frame(&mut surface, &mut rules);
            invoke(&mut context, Role::Button, &done, None);
            context.frame(&mut surface, &mut rules);
            let staged = &rules.settings.global().app_suspension.suspendable_apps[0];
            assert_eq!(staged.network_upload_threshold_bytes, 29);
            assert_eq!(
                staged.network_upload_threshold_unit,
                NetworkThresholdUnit::Kilobytes
            );
            assert_eq!(
                staged.network_download_threshold_bytes,
                rule.network_download_threshold_bytes
            );
            assert_eq!(
                rules.settings.persisted().app_suspension.suspendable_apps,
                [rule]
            );
        }
    }

    #[test]
    fn suspension_rule_tabs_keep_the_draft_and_footer_stable() {
        let mut settings = crate::config::Settings::default();
        let rule = process_rules::new_app_suspension_rule("C:/Apps/sample.exe".into());
        settings.app_suspension.suspendable_apps.push(rule.clone());
        let mut app = Rules {
            editor: Editor::default(),
            settings: SettingsEditor::with_settings(settings),
            tab: Tab::Rules,
            status: AppSuspensionSnapshot::default(),
        };
        let mut surface = Offscreen::new(1180.0, 470.0, 1.0).expect("create rules surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.frame(&mut surface, &mut app);
        let audio = t!("app_suspension.audio");
        let tcp = t!("app_suspension.network");
        let upload = t!("app_suspension.upload");
        let save = t!("common.save");
        let footer = |context: &Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::Button && node.label() == Some(&save))
                .expect("rule editor action")
                .1
        };

        for commit in [false, true] {
            invoke(&mut context, Role::Button, &t!("common.edit"), None);
            context.frame(&mut surface, &mut app);
            let bounds = footer(&context).bounds();
            assert!(bounds.is_some_and(|bounds| bounds.y1 <= 454.0));
            invoke(&mut context, Role::Tab, &tcp, None);
            context.frame(&mut surface, &mut app);
            invoke(&mut context, Role::TextInput, &upload, Some(""));
            context.frame(&mut surface, &mut app);
            assert!(footer(&context).is_disabled());
            invoke(&mut context, Role::Tab, &audio, None);
            context.frame(&mut surface, &mut app);
            assert_eq!(footer(&context).bounds(), bounds);
            assert!(footer(&context).is_disabled());
            invoke(
                &mut context,
                Role::Tab,
                &crate::ui::widgets::tab_label(&tcp, true),
                None,
            );
            context.frame(&mut surface, &mut app);
            invoke(&mut context, Role::TextInput, &upload, Some("28"));
            context.frame(&mut surface, &mut app);
            assert!(!footer(&context).is_disabled());
            assert_eq!(footer(&context).bounds(), bounds);
            invoke(
                &mut context,
                Role::Button,
                &t!(if commit {
                    "common.save"
                } else {
                    "common.cancel"
                }),
                None,
            );
            context.frame(&mut surface, &mut app);
            assert_eq!(
                app.settings.global().app_suspension.suspendable_apps[0]
                    .network_upload_threshold_bytes,
                if commit {
                    28
                } else {
                    rule.network_upload_threshold_bytes
                }
            );
        }
        assert_eq!(
            app.settings.persisted().app_suspension.suspendable_apps,
            [rule]
        );
    }

    #[test]
    fn unsupported_suspension_is_explained_on_both_tabs() {
        let mut fixture = Rules {
            editor: Editor::default(),
            settings: SettingsEditor::with_settings(crate::config::Settings::default()),
            tab: Tab::Setup,
            status: AppSuspensionSnapshot::default(),
        };
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("suspension settings surface");
        let mut context = Context::new(Theme::dark());
        let warning = t!("app_suspension.status.unsupported");
        let enable = t!("app_suspension.enable");
        for tab in [Tab::Setup, Tab::Rules] {
            fixture.tab = tab;
            for unsupported in [true, false] {
                fixture.status.unsupported = unsupported;
                surface.invalidate();
                context.frame(&mut surface, &mut fixture);
                let tree = context.accessibility();
                let mut notices = tree.nodes.iter().filter(|(_, node)| {
                    node.role() == Role::Alert && node.value() == Some(&*warning)
                });
                let first = notices.next();
                assert_eq!(first.is_some(), unsupported);
                assert!(notices.next().is_none());
                if let Some((_, first)) = first.filter(|_| tab == Tab::Setup) {
                    let switch = tree
                        .nodes
                        .iter()
                        .find(|(_, node)| node.label() == Some(&*enable));
                    let switch = switch.and_then(|(_, node)| node.bounds()).unwrap();
                    assert!(switch.y1 <= first.bounds().unwrap().y0);
                }
            }
        }
    }

    #[test]
    fn absent_process_status_requires_an_enabled_saved_rule() {
        let path = "C:/Apps/sample.exe";
        let status = AppSuspensionSnapshot {
            enabled: true,
            observed_rule_paths: Some([path.into()].into()),
            ..Default::default()
        };
        assert_eq!(
            rule_state(&status, &path.into(), true, false, false, false),
            "app_suspension.indicator.unknown"
        );
        assert_eq!(
            rule_state(&status, &path.into(), true, false, false, true),
            "app_suspension.indicator.not_running"
        );
    }

    mod action_input {
        use super::*;
        use cpui::{Key, Shortcut};
        use cpui_test::{Element, Harness, Setup};

        const A: &str = r"C:\Alpha\worker.exe";
        const B: &str = r"C:\Beta\worker.exe";

        struct Page {
            editor: Editor,
            settings: SettingsEditor,
            status: AppSuspensionSnapshot,
            connected: bool,
            requests: Vec<(String, bool)>,
        }

        impl App for Page {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let capture = |path: &str, freeze| {
                    self.requests.push((path.to_owned(), freeze));
                    // Stop at the application boundary. Never start a native job.
                    Err("Captured test command".into())
                };
                self.editor.rules(
                    ui,
                    &mut self.settings,
                    self.connected.then_some(capture),
                    &self.status,
                );
            }
        }

        fn page(frozen: bool, paths: &[&str]) -> Harness<Page> {
            let mut settings = Settings::default();
            settings.general.enabled = true;
            settings.app_suspension.enabled = true;
            settings.app_suspension.suspendable_apps = paths
                .iter()
                .map(|&path| process_rules::new_app_suspension_rule(path.into()))
                .collect();
            let mut test = Harness::with(
                Setup::new()
                    .size(1280, 510)
                    .theme(Theme::dark())
                    .fonts(cpui::FontSet::default()),
                Page {
                    editor: Editor::default(),
                    settings: SettingsEditor::with_settings(settings),
                    status: AppSuspensionSnapshot {
                        enabled: true,
                        running_apps: vec![A.into()],
                        suspended_apps: if frozen { vec![A.into()] } else { vec![] },
                        ..Default::default()
                    },
                    connected: true,
                    requests: Vec::new(),
                },
            );
            test.ctx.set_window_focused(true);
            test.frame();
            assert!(!button(&test, frozen).node.is_disabled());
            test
        }

        fn button(test: &Harness<Page>, frozen: bool) -> Element {
            let label = t!(if frozen {
                "app_suspension.resume_temporarily"
            } else {
                "app_suspension.suspend"
            });
            test.all(Role::Button)
                .into_iter()
                .find(|el| el.name() == Some(label.as_ref()))
                .unwrap()
        }

        fn queue(test: &mut Harness<Page>, button: &Element, action: Action) {
            assert!(test.ctx.accessibility_action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: button.id,
                data: None
            }));
        }

        fn verify(test: &mut Harness<Page>, expected: Option<(&str, bool)>) {
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(path, suspend)| (path.to_owned(), suspend))
                .collect();
            assert_eq!(std::mem::take(&mut test.app.requests), expected);
        }

        fn flip(test: &mut Harness<Page>) {
            let paths = &mut test.app.status.suspended_apps;
            if paths.is_empty() {
                paths.push(A.into());
            } else {
                paths.clear();
            }
        }

        #[test]
        fn queued_activation_requires_the_same_operation() {
            crate::ui::test_both_languages(|_| {
                for frozen in [false, true] {
                    let mut test = page(frozen, &[A]);
                    let before = button(&test, frozen);
                    queue(&mut test, &before, Action::Click);
                    test.frame();
                    verify(&mut test, Some((A, !frozen)));
                    queue(&mut test, &before, Action::Click);
                    flip(&mut test);
                    test.frame();
                    verify(&mut test, None);
                    let after = button(&test, !frozen);
                    queue(&mut test, &after, Action::Click);
                    test.frame();
                    verify(&mut test, Some((A, frozen)));
                }
            });
        }

        #[test]
        fn held_input_cannot_reverse_an_operation() {
            crate::ui::test_both_languages(|_| {
                for frozen in [false, true] {
                    let mut test = page(frozen, &[A]);
                    let at = button(&test, frozen).center();
                    test.press_at(at);
                    flip(&mut test);
                    test.frame();
                    test.release();
                    verify(&mut test, None);
                    test.click_at(at);
                    verify(&mut test, Some((A, frozen)));
                }
            });
        }

        #[test]
        fn a_transient_loss_of_permission_expires_the_press() {
            crate::ui::test_both_languages(|_| {
                for frozen in [false, true] {
                    for repress in [false, true] {
                        let mut test = page(frozen, &[A]);
                        let at = button(&test, frozen).center();
                        test.press_at(at);
                        if frozen {
                            test.app.connected = false;
                        } else {
                            test.app.status.auto_excluded_processes.push(A.into());
                        }
                        test.frame();
                        assert!(button(&test, frozen).node.is_disabled());
                        test.app.connected = true;
                        test.app.status.auto_excluded_processes.clear();
                        test.frame();
                        assert!(!button(&test, frozen).node.is_disabled());
                        if repress {
                            // CPUI delivers the old release before the new press in this frame.
                            let input = &mut test.ctx.input;
                            (input.pressed, input.released, input.down) = (true, true, true);
                            test.frame();
                        } else {
                            test.release();
                        }
                        verify(&mut test, None);
                        if repress {
                            test.release();
                        } else {
                            test.click_at(at);
                        }
                        verify(&mut test, Some((A, !frozen)));
                    }
                }
            });
        }

        #[test]
        fn keyboard_activation_requires_fresh_input_after_a_flip() {
            crate::ui::test_both_languages(|_| {
                for frozen in [false, true] {
                    let mut test = page(frozen, &[A]);
                    let before = button(&test, frozen);
                    queue(&mut test, &before, Action::Focus);
                    test.frame();
                    assert_eq!(test.ctx.accessibility().focus, before.id);
                    flip(&mut test);
                    test.key(Key::Enter);
                    verify(&mut test, None);
                    let next = button(&test, !frozen).id;
                    assert_eq!(test.ctx.accessibility().focus, next);
                    test.shortcut(Shortcut::new(Key::Tab).shift());
                    assert_ne!(test.ctx.accessibility().focus, next);
                    test.key(Key::Tab);
                    assert_eq!(test.ctx.accessibility().focus, next);
                    test.key(Key::Enter);
                    verify(&mut test, Some((A, frozen)));
                }
            });
        }

        fn first_path(test: &Harness<Page>) -> &'static str {
            let top = button(test, false).center().1;
            [A, B]
                .into_iter()
                .find(|path| {
                    test.all(Role::Button).into_iter().any(|el| {
                        el.name().is_some_and(|label| label.contains(*path))
                            && (el.center().1 - top).abs() < 2.
                    })
                })
                .expect("top row's labeled threshold control")
        }

        fn change_membership(test: &mut Harness<Page>) {
            // Status alone keeps editing positions stable. A membership change
            // invalidates the cached sort order while both original rules remain.
            test.app.status.running_apps = vec![B.into()];
            test.app.settings.edit_global(|settings| {
                settings.app_suspension.suspendable_apps.push(
                    process_rules::new_app_suspension_rule(r"C:\Gamma\worker.exe".into()),
                )
            });
        }

        #[test]
        fn resorting_by_status_does_not_retarget_input() {
            crate::ui::test_both_languages(|_| {
                for held in [false, true] {
                    let mut test = page(false, &[A, B]);
                    let header = test.get(Role::ColumnHeader, &t!("common.status")).center();
                    test.click_at(header);
                    test.frame();
                    let before = first_path(&test);
                    let original = button(&test, false);
                    if held {
                        test.press_at(original.center());
                    } else {
                        queue(&mut test, &original, Action::Click);
                    }
                    change_membership(&mut test);
                    test.frame();
                    let after = first_path(&test);
                    assert_ne!(before, after);
                    if held {
                        test.release();
                    }
                    verify(&mut test, None);
                    let current = button(&test, false);
                    queue(&mut test, &current, Action::Click);
                    test.frame();
                    verify(&mut test, Some((after, true)));
                }
            });
        }

        #[derive(Clone, Copy)]
        enum RowAction {
            Edit,
            Remove,
            Audio,
            Tcp,
        }

        fn first_control(test: &Harness<Page>, control: RowAction) -> Element {
            let (role, key) = match control {
                RowAction::Edit => (Role::Button, "common.edit"),
                RowAction::Remove => (Role::Button, "common.remove"),
                RowAction::Audio => (Role::CheckBox, "app_suspension.audio"),
                RowAction::Tcp => (Role::CheckBox, "app_suspension.network"),
            };
            let label = t!(key);
            test.all(role)
                .into_iter()
                .find(|el| el.name() == Some(label.as_ref()))
                .unwrap_or_else(|| panic!("missing {label}"))
        }

        fn check_adjacent_input(control: RowAction) {
            crate::ui::test_both_languages(|_| {
                let mut test = page(false, &[A, B]);
                let saved = test
                    .app
                    .settings
                    .persisted()
                    .app_suspension
                    .suspendable_apps
                    .clone();
                let remove = first_control(&test, RowAction::Remove);
                let original = first_control(&test, control);
                // Both requests address A before CPUI runs either one.
                queue(&mut test, &remove, Action::Click);
                queue(&mut test, &original, Action::Click);
                test.frame();
                assert_eq!(
                    test.app.settings.global().app_suspension.suspendable_apps,
                    saved[1..]
                );
                assert!(test.app.editor.draft.is_none());

                // Fresh input really does reach B, including a fresh Remove.
                let current = first_control(&test, control);
                queue(&mut test, &current, Action::Click);
                test.frame();
                let mut expected = saved[1..].to_vec();
                match control {
                    RowAction::Edit => {
                        let draft = test.app.editor.draft.as_ref().unwrap();
                        assert_eq!(draft.index, Some(0));
                        assert_eq!(draft.rule, expected[0]);
                    }
                    RowAction::Remove => expected.clear(),
                    RowAction::Audio => expected[0].audio_wake_enabled ^= true,
                    RowAction::Tcp => expected[0].network_wake_enabled ^= true,
                }
                assert_eq!(
                    test.app.settings.global().app_suspension.suspendable_apps,
                    expected
                );
                assert_eq!(
                    test.app
                        .settings
                        .persisted()
                        .app_suspension
                        .suspendable_apps,
                    saved
                );
                verify(&mut test, None);

                for held in [false, true] {
                    let mut test = page(false, &[A, B]);
                    let header = test.get(Role::ColumnHeader, &t!("common.status")).center();
                    test.click_at(header);
                    test.frame();
                    let before = first_path(&test);
                    let original = first_control(&test, control);
                    if held {
                        test.press_at(original.center());
                    } else {
                        queue(&mut test, &original, Action::Focus);
                        test.frame();
                        assert_eq!(test.ctx.accessibility().focus, original.id);
                    }
                    change_membership(&mut test);
                    let expected = test
                        .app
                        .settings
                        .global()
                        .app_suspension
                        .suspendable_apps
                        .clone();
                    if held {
                        test.frame();
                        test.release();
                    } else {
                        test.key(Key::Enter);
                    }
                    assert!(test.app.editor.draft.is_none());
                    assert_eq!(
                        test.app.settings.global().app_suspension.suspendable_apps,
                        expected
                    );
                    assert_ne!(before, first_path(&test));
                    verify(&mut test, None);
                }
            });
        }

        #[test]
        fn adjacent_queued_remove_twice_preserves_the_next_executable() {
            check_adjacent_input(RowAction::Remove);
            crate::ui::test_both_languages(|_| {
                let mut test = page(false, &[A, A, B]);
                let remove = first_control(&test, RowAction::Remove);
                queue(&mut test, &remove, Action::Click);
                queue(&mut test, &remove, Action::Click);
                test.frame();
                assert_eq!(
                    test.app.settings.global().app_suspension.suspendable_apps,
                    test.app
                        .settings
                        .persisted()
                        .app_suspension
                        .suspendable_apps[1..]
                );
            });
        }

        #[test]
        fn adjacent_edit_stays_with_its_original_rule() {
            check_adjacent_input(RowAction::Edit);
        }

        #[test]
        fn adjacent_audio_stays_with_its_original_rule() {
            check_adjacent_input(RowAction::Audio);
        }

        #[test]
        fn adjacent_tcp_stays_with_its_original_rule() {
            check_adjacent_input(RowAction::Tcp);
        }
    }
}
