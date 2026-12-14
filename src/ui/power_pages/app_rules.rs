use std::{
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc,
    },
    thread,
    time::Duration,
};

use cpui::{Align, IconName, TableColumn, Ui, Waker};
use rust_i18n::t;

use crate::{
    application::{navigation::Page, process_rules, SettingsEditor},
    backend::diagnostics,
    config::{ByFocusSettings, ByRunningAppSettings, ExecutableSelector, ProcessGuardSettings},
    features::power_plan_control::by_running_app::{
        preview_matches, rule_name, ByRunningAppPreview, ByRunningAppPreviewMatch,
    },
    power::PowerPlan,
    rules::{decision_engine::matching_by_focus_rules, DecisionState},
    runtime::automation::RuntimeStatusSnapshot,
    ui::{
        job::refresh_due,
        notifications,
        table::{
            app_rule_table, quick_edit_popover, quick_edit_trigger, rule_checkbox_column,
            rule_enabled, rule_target, rule_toolbar_with_action, table_fill_width, TableSortKey,
        },
        widgets::{
            dialog_footer, rule_editor_body_height, rule_editor_tabs, settings_heading,
            stateful_dialog, toggle_card,
        },
    },
};

use super::{
    apply_rule_action, plan_choices, plan_field, receive, rule_editor, rule_name_label,
    rule_table_actions, visible_rule_name, Editor, RuleDraft, RuleTab, RuleTableStatus, PREVIEW,
    RULE_EDITOR,
};

impl Editor {
    pub(super) fn by_app(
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
            app_rules(
                ui,
                &mut self.focus_rule,
                RuleTableStatus::new(
                    settings,
                    status,
                    DecisionState::ByFocus,
                    enabled,
                    |s| &s.by_focus.rules,
                    |s| &mut s.by_focus.rules,
                ),
                &self.plans,
                |rule| AppRuleFields {
                    name: &rule.name,
                    enabled: rule.enabled,
                    selector: &rule.selector,
                    plan: &rule.power_plan_guid,
                },
                |rule| (&mut rule.enabled, &mut rule.power_plan_guid),
            )
        } else {
            app_rules(
                ui,
                &mut self.running_rule,
                RuleTableStatus::new(
                    settings,
                    status,
                    DecisionState::ByRunningApp,
                    enabled,
                    |s| &s.by_running_app.rules,
                    |s| &mut s.by_running_app.rules,
                ),
                &self.plans,
                |rule| AppRuleFields {
                    name: &rule.name,
                    enabled: rule.enabled,
                    selector: &rule.selector,
                    plan: &rule.power_plan_guid,
                },
                |rule| (&mut rule.enabled, &mut rule.power_plan_guid),
            )
        };
        if preview {
            self.reset_preview();
            ui.open_dialog(PREVIEW);
        }
        let guard = &settings.global().advanced.process_guard;
        let selector = self
            .executable
            .add_rule_dialog(ui, add_rule, true, guard, |selector| {
                if focus {
                    process_rules::can_add_by_focus_target(settings, selector)
                } else {
                    process_rules::can_add_by_running_app_target(settings, selector)
                }
            });
        if let Some(selector) = selector {
            let source = settings.selected_power_source();
            if focus {
                let rule = process_rules::new_by_focus_rule(selector, None);
                self.focus_rule = Some(RuleDraft::new(source, None, rule));
            } else {
                let rule = process_rules::new_by_running_app_rule(selector, None);
                self.running_rule = Some(RuleDraft::new(source, None, rule));
            }
            ui.open_dialog(RULE_EDITOR);
        }
        self.preview(ui, focus, settings);
    }

    pub(super) fn reset_preview(&mut self) {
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
                    ui.scroll().w_fill().h(body_height).gap(8).children(|ui| {
                        self.focus_preview.view(
                            ui,
                            &settings.by_focus,
                            &settings.global().advanced.process_guard,
                            &self.plans,
                            open,
                        );
                    });
                } else {
                    ui.column().w_fill().h(body_height).children(|ui| {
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
                    });
                }
                dialog_footer(ui, |ui| ui.button(t!("common.done")).primary().clicked())
            });
        if done == Some(true) {
            ui.close_dialog(PREVIEW);
        }
        if finished {
            self.reset_preview();
        }
    }
}

type FocusResult = Result<Vec<FocusMatch>, String>;

#[derive(Default)]
pub(super) struct FocusPreview {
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
        guard: &ProcessGuardSettings,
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
            let guard = guard.clone();
            let settings = settings.clone();
            let wake = ui.waker();
            self.checked_path = Some(checked);
            self.result = None;
            match thread::Builder::new()
                .name("winderust-focus-preview".into())
                .spawn(move || {
                    let matches = matching_by_focus_rules(&settings, &guard, &candidate)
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

pub(super) struct RunningPreview {
    settings: Arc<ByRunningAppSettings>,
    request: Sender<Waker>,
    responses: Receiver<Result<ByRunningAppPreview, String>>,
    last: Option<Result<ByRunningAppPreview, String>>,
    next_refresh: Option<Duration>,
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
                for wake in requests {
                    let result = preview_matches(&snapshot, &guard);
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
            next_refresh: Some(Duration::ZERO),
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
        if open {
            if self.next_refresh.is_none() {
                match self.responses.try_recv() {
                    Ok(result) => {
                        self.record(ui, result);
                        self.next_refresh = Some(ui.elapsed() + Duration::from_secs(1));
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.record(ui, Err(t!("common.unavailable").into_owned()));
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if self.next_refresh.is_some_and(|at| refresh_due(ui, at)) {
                self.next_refresh = None;
                if self.request.send(ui.waker()).is_err() {
                    self.record(ui, Err(t!("common.unavailable").into_owned()));
                }
            }
        }
        let preview = match &self.last {
            None => {
                ui.text(t!("by_running_app.preview_loading")).muted();
                return;
            }
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
                return;
            }
            Some(Ok(preview)) => preview,
        };
        let count = self.settings.rules.len().min(preview.rules.len());
        ui.list(count + 1)
            .estimated_row_height(100)
            .h_fill()
            .scrollbar_gutter()
            .show(|ui, row| {
                if row == 0 {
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
                    return;
                }
                let index = row - 1;
                let rule = &self.settings.rules[index];
                let rows = &preview.rules[index];
                ui.card().mt(8).children(|ui| {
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
                        let mut rows = rows.iter().filter(|entry| entry.kind == kind).peekable();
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
            });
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

struct AppRuleFields<'a> {
    name: &'a str,
    enabled: bool,
    selector: &'a ExecutableSelector,
    plan: &'a Option<String>,
}

fn app_rules<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    draft: &mut Option<RuleDraft<T>>,
    mut status: RuleTableStatus<'_, T>,
    plans: &[PowerPlan],
    fields: impl Fn(&T) -> AppRuleFields<'_>,
    fields_mut: impl Fn(&mut T) -> (&mut bool, &mut Option<String>),
) -> (bool, bool) {
    let (rows, preview, add_rule) = rule_toolbar_with_action(
        ui,
        status.rules(),
        |query, rule| {
            let rule = fields(rule);
            query.matches(&visible_rule_name(rule.name, query.source_index))
                || query.matches(rule.selector.value())
        },
        |ui| {
            ui.button(t!("common.preview_matches"))
                .outline()
                .disabled(status.rules().is_empty())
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
        rule_checkbox_column(&enable, 56),
        TableColumn::new(&state).sortable().w(88),
        TableColumn::new(&app)
            .sortable()
            .w(table_fill_width(ui, 660.0, 122.0)),
        TableColumn::new(&plan).sortable().w(168),
        TableColumn::new(&actions).w(152).align(Align::End),
    ];
    let plan_display = |selected: Option<&str>| {
        selected.map_or_else(
            || t!("common.none"),
            |guid| {
                plans
                    .iter()
                    .find(|plan| !plan.managed_adaptive && guid.eq_ignore_ascii_case(&plan.guid))
                    .map_or_else(
                        || t!("common.selected_plan_unavailable"),
                        |plan| plan.name.as_str().into(),
                    )
            },
        )
    };
    let rows = rows.sorted(ui, |index, column| {
        let rule = fields(&status.rules()[index]);
        match column {
            0 => TableSortKey::number(rule.enabled),
            1 => TableSortKey::text(t!(status.key(
                index,
                rule.enabled,
                !rule.selector.value().trim().is_empty(),
                [rule.plan.as_deref(), None],
            ))),
            2 => TableSortKey::text(visible_rule_name(rule.name, index)),
            3 => TableSortKey::text(plan_display(rule.plan.as_deref())),
            _ => TableSortKey::Empty,
        }
    });
    app_rule_table(ui, &columns, rows, 52, |row, index, icons| {
        let AppRuleFields {
            name,
            enabled: was_enabled,
            selector,
            plan: selected,
        } = fields(&status.rules()[index]);
        let mut enabled = was_enabled;
        row.cell(|ui| rule_enabled(ui, &mut enabled));
        let target = selector.value();
        row.cell(|ui| {
            status.badge(
                ui,
                index,
                enabled,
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
        let new_plan = row
            .cell(|ui| {
                ui.key(
                    (
                        status.source as u8,
                        status.state as u8,
                        index,
                        selector,
                        selected.as_deref(),
                    ),
                    |ui| {
                        let reading = plan_display(selected.as_deref());
                        let trigger = quick_edit_trigger(ui, &plan, target, &reading);
                        quick_edit_popover(ui, &trigger, |ui| {
                            let mut value = ui.local("plan", || selected.clone());
                            let choices = plan_choices(plans, value.as_ref(), false);
                            ui.field(&plan).children(|ui| {
                                ui.select(&mut value, &choices).w_fill();
                            });
                            ui.local_mut(
                                "plan",
                                || selected.clone(),
                                |draft| draft.clone_from(&value),
                            );
                            Some(value)
                        })
                    },
                )
            })
            .filter(|value| value != selected);
        if enabled != was_enabled || new_plan.is_some() {
            let (active, plan) = fields_mut(&mut status.rules_mut()[index]);
            *active = enabled;
            if let Some(value) = new_plan {
                *plan = value;
            }
        }
        row.cell(|ui| {
            if let Some(value) = rule_table_actions(ui, index, status.rules().len()) {
                action = Some((index, value));
            }
        });
    });
    if status.rules().is_empty() && draft.as_ref().is_some_and(|draft| draft.index.is_some()) {
        *draft = None;
    }
    apply_rule_action(ui, &mut status, draft, action);
    rule_editor(ui, &mut status, draft, |ui, open, editing, rule, inputs| {
        let height = rule_editor_body_height(ui);
        rule_target(ui, fields(rule).selector);
        let tabs = [
            (RuleTab::Setup, t!("common.setup")),
            (RuleTab::Preview, t!("common.preview_matches")),
        ];
        if editing {
            rule_editor_tabs(
                ui,
                &mut inputs.tab,
                &tabs,
                height,
                |_| false,
                |ui, tab| {
                    if tab == RuleTab::Preview {
                        inputs.preview.view(ui, open, fields(rule).selector, height);
                    } else {
                        inputs.preview = Default::default();
                        plan_field(
                            ui,
                            "common.power_plan",
                            fields_mut(rule).1,
                            plans,
                            false,
                            false,
                        );
                    }
                },
            );
        } else {
            plan_field(
                ui,
                "common.power_plan",
                fields_mut(rule).1,
                plans,
                false,
                false,
            );
        }
        true
    });
    (preview, add_rule)
}

#[cfg(test)]
mod tests;
