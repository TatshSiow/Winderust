use crate::application::process_rules::executable_identity;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    time::Duration,
};

use cpui::{Bitmap, FileDialog, IconName, Key, Response, Sizing, Ui};
use rust_i18n::t;

use crate::{
    application::process_rules::{exact_path_input, picked_path_input},
    config::executable_validation::validate_path,
    config::{
        builtin_process_name, normalize_path_slashes, ExecutableSelector, ProcessGuardSettings,
    },
    foreground::{
        list_process_candidates, process_list::verified_process_executable_path,
        same_executable_path, ProcessCandidateInfo,
    },
    process_values::executable_grouping_key,
    runtime::observations::CycleObservations,
    ui::{
        icons::executable_icon,
        inputs::{restrict, InputFormat},
        notifications,
    },
};

use super::{
    job::{refresh_due, Job},
    widgets::{confirmation_footer, stateful_dialog, tab_bar},
};

const BROWSE: &str = "cpui-rule-executable";
const ADD_RULE_DIALOG: &str = "rule-add-target";
const OPTION_HEIGHT: f32 = 40.0;
const PREVIEW_ROW_HEIGHT: f32 = 44.0;
const PREVIEW_INTERVAL: Duration = Duration::from_secs(3);

fn at_launch_targets_winderust(path: &str) -> bool {
    static EXECUTABLE: std::sync::LazyLock<Option<PathBuf>> =
        std::sync::LazyLock::new(|| std::env::current_exe().ok());
    EXECUTABLE
        .as_ref()
        .is_some_and(|own_path| same_executable_path(Path::new(path), own_path))
}

#[derive(Default)]
pub(super) struct PathField {
    text: String,
    pub(super) candidates_for: RuleCandidates,
    by_name: bool,
    name: String,
    expanded: HashSet<OsString>,
    selected: Option<PathBuf>,
    candidates: Option<Result<Vec<Candidate>, String>>,
    job: Job<Vec<Candidate>>,
    next_refresh: Duration,
    invalid_unicode: bool,
    target_valid: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RuleCandidates {
    #[default]
    Standard,
    AppSuspension,
    Exclusion,
    AtLaunch,
}

struct Candidate {
    info: ProcessCandidateInfo,
    icon: Option<Bitmap>,
}

enum PickerRow<'a> {
    Suggestion(&'a Candidate, ExecutableSelector, bool),
    Matches(&'a Candidate, usize),
    Pid(u32),
}

impl PickerRow<'_> {
    fn selectable_path(&self) -> Option<&Path> {
        match self {
            Self::Suggestion(candidate, _, true) | Self::Matches(candidate, _) => {
                Some(&candidate.info.image_path)
            }
            Self::Suggestion(..) | Self::Pid(_) => None,
        }
    }
}

impl PathField {
    pub(super) fn open_add_rule(&mut self, ui: &mut Ui<'_>, target: Option<&ExecutableSelector>) {
        *self = Self {
            candidates_for: self.candidates_for,
            ..Self::default()
        };
        if let Some(target) = target {
            self.set_target(target);
        }
        ui.open_dialog(ADD_RULE_DIALOG);
    }

    pub(super) fn add_rule_dialog_open(ui: &Ui<'_>) -> bool {
        ui.is_dialog_open(ADD_RULE_DIALOG)
    }

    pub(super) fn add_rule_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        open: bool,
        details_follow: bool,
        guard: &ProcessGuardSettings,
        valid: impl Fn(&ExecutableSelector) -> bool,
    ) -> Option<ExecutableSelector> {
        if open {
            self.open_add_rule(ui, None);
        }
        let confirm = if details_follow {
            "common.continue"
        } else {
            "common.add_rule"
        };
        let (target, finished) =
            stateful_dialog(ui, ADD_RULE_DIALOG, t!("common.add_rule"), |ui, open| {
                self.target_editor(ui, ADD_RULE_DIALOG, open, confirm, guard, valid)
            });
        if finished {
            self.job = Job::default();
        }
        target.flatten()
    }

    pub(super) fn set_target(&mut self, target: &ExecutableSelector) {
        self.by_name = target.exact_path().is_none();
        if let Some(path) = target.exact_path() {
            self.text = picked_path_input(path.to_owned());
        } else {
            self.name = target.value().to_owned();
        }
    }

    pub(super) fn target_editor(
        &mut self,
        ui: &mut Ui<'_>,
        dialog: &str,
        open: bool,
        label: &'static str,
        guard: &ProcessGuardSettings,
        valid: impl Fn(&ExecutableSelector) -> bool,
    ) -> Option<ExecutableSelector> {
        let (target, submitted) = self.target_input(ui, open, guard, &valid);
        if open {
            self.target_valid = target.is_some();
        }
        let (cancel, confirm) = confirmation_footer(ui, t!(label), self.target_valid);
        let result = target.filter(|_| !cancel && (confirm || submitted));
        if open && (cancel || result.is_some()) {
            ui.close_dialog(dialog);
        }
        result
    }

    fn target_input(
        &mut self,
        ui: &mut Ui<'_>,
        open: bool,
        guard: &ProcessGuardSettings,
        valid: &impl Fn(&ExecutableSelector) -> bool,
    ) -> (Option<ExecutableSelector>, bool) {
        if open {
            if let Some(result) = self.job.take() {
                self.record_candidates(ui, result);
            }
            if let Some([path]) = ui.file_dialog_result(BROWSE) {
                if let Some(path) = path.to_str() {
                    self.text = picked_path_input(path.to_owned());
                    self.invalid_unicode = false;
                } else {
                    self.invalid_unicode = true;
                }
            }
        }

        let at_launch = self.candidates_for == RuleCandidates::AtLaunch;
        let valid = |target: &ExecutableSelector| {
            valid(target)
                && !(at_launch && target.exact_path().is_some_and(at_launch_targets_winderust))
        };
        if at_launch {
            self.by_name = false;
            ui.text(t!("common.executable_path")).font_medium();
        } else if tab_bar(
            ui,
            &mut self.by_name,
            &[
                (false, t!("common.executable_path")),
                (true, t!("common.executable_name")),
            ],
        )
        .changed()
        {
            self.selected = None;
            self.expanded.clear();
        }
        let (value, key) = if self.by_name {
            (&mut self.name, "common.executable_name")
        } else if at_launch {
            (&mut self.text, "common.executable_path")
        } else {
            (&mut self.text, "common.search_running_apps")
        };
        let label = t!(key);
        let (input, changed) = ui.key(self.by_name, |ui| {
            let field = |ui: &mut Ui<'_>, text: &mut String| {
                ui.text_input(text)
                    .aria_label(&label)
                    .placeholder(if at_launch {
                        t!("process_priority.at_launch_path_placeholder")
                    } else {
                        label.clone()
                    })
                    .icon(IconName::Search)
                    .w_fill()
                    .clearable()
                    .response()
            };
            if self.by_name {
                restrict(ui, value, InputFormat::ExecutableName, field)
            } else {
                let input = field(ui, value);
                (input, input.changed())
            }
        });
        if changed {
            self.selected = None;
            self.expanded.clear();
            if !self.by_name {
                self.invalid_unicode = false;
            }
        }
        let target = self.selector();
        let matching = target.as_ref().filter(|target| self.is_complete(target));
        if open
            && !self.job.pending()
            && (self.candidates.is_none()
                || matching.is_some() && refresh_due(ui, self.next_refresh))
        {
            self.load_candidates(ui, guard.clone());
        }
        self.picker_actions(ui, open);

        let height = (ui.window_size().1 - 312.0).clamp(80.0, 240.0);
        let (picked, list_activated) = ui.column().w_fill().h(height).gap(4).children(|ui| {
            let heading = if matching.is_some() {
                "common.matching_apps"
            } else {
                "common.suggested_apps"
            };
            ui.text(t!(heading)).text_sm().font_bold();
            if let Some(name) = target
                .as_ref()
                .and_then(|target| builtin_process_name(target.value()))
                .filter(|name| guard.excludes(name))
            {
                let key = if self.candidates_for == RuleCandidates::Exclusion {
                    "settings.process_guard_exclusion"
                } else {
                    "settings.process_guard_rule_blocked"
                };
                ui.text(t!(key, name = name)).text_sm().muted();
            }
            if !self.by_name {
                let path = exact_path_input(&self.text);
                if self.invalid_unicode {
                    ui.alert(t!("common.unsupported_unicode_path")).danger();
                } else if at_launch
                    && target
                        .as_ref()
                        .is_some_and(|target| self.is_complete(target) && !valid(target))
                {
                    let key = if at_launch_targets_winderust(path) {
                        "process_priority.at_launch_self"
                    } else if crate::config::ProcessPriorityAtLaunchRule::valid_path(path) {
                        "process_priority.at_launch_duplicate"
                    } else {
                        "process_priority.at_launch_invalid"
                    };
                    ui.text(t!(key, path = path)).muted();
                } else if path.contains(['\\', '/', ':']) && validate_path(path).is_err() {
                    ui.text(t!("common.executable_path_format_hint")).muted();
                }
            }
            ui.key(self.by_name, |ui| {
                self.candidate_list(ui, &input, matching, guard, &valid)
            })
        });
        let (target, submitted) = if let Some(picked) = picked {
            self.set_target(&picked);
            self.invalid_unicode = false;
            self.selected = None;
            ui.request_repaint();
            (Some(picked), false)
        } else {
            (target, input.submitted() && !list_activated)
        };
        let target = target.filter(|target| {
            (self.candidates_for == RuleCandidates::Exclusion || !guard.excludes(target.value()))
                && target.exact_path().is_none_or(|path| {
                    let blocked = self.candidates_for == RuleCandidates::AppSuspension
                        && self.candidate(path).is_some_and(|info| {
                            info.has_control_access && !info.has_suspendable_instance
                        });
                    !(self.invalid_unicode || blocked)
                })
                && valid(target)
        });
        (target, submitted)
    }

    fn selector(&self) -> Option<ExecutableSelector> {
        if self.by_name {
            ExecutableSelector::from_name(self.name.trim())
        } else {
            let path = exact_path_input(&self.text);
            let target = ExecutableSelector::from(normalize_path_slashes(path).into_owned());
            target.is_configured().then_some(target)
        }
    }

    fn is_complete(&self, target: &ExecutableSelector) -> bool {
        matches!(target, ExecutableSelector::NamePattern { .. })
            || Path::new(target.value())
                .extension()
                .is_some_and(|extension| !extension.is_empty())
            || self
                .candidates
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .is_some_and(|candidates| {
                    candidates.iter().any(|candidate| {
                        target.matches_path(&candidate.info.image_path, &executable_identity())
                    })
                })
    }

    fn picker_actions(&self, ui: &mut Ui<'_>, open: bool) {
        ui.row()
            .w_fill()
            .min_h(36)
            .gap(8)
            .items_center()
            .children(|ui| {
                if self.by_name {
                    ui.text(t!("common.executable_name_rule_scope"))
                        .text_sm()
                        .w_fill()
                        .muted();
                } else {
                    if ui
                        .button(t!("common.browse_local_executable"))
                        .icon(IconName::FolderOpen)
                        .clicked()
                        && open
                    {
                        ui.show_file_dialog(
                            BROWSE,
                            FileDialog::open_file()
                                .title(t!("common.select_executable"))
                                .filter(t!("common.executable_files"), &["exe"]),
                        );
                    }
                }
            });
    }

    pub(super) fn unavailable(&self, path: &str) -> bool {
        self.candidate(path).is_some_and(|info| {
            (info.has_control_access || info.guard_override) && !info.has_suspendable_instance
        })
    }

    fn candidate(&self, path: &str) -> Option<&ProcessCandidateInfo> {
        self.candidates
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .and_then(|candidates| {
                candidates
                    .iter()
                    .map(|candidate| &candidate.info)
                    .find(|info| same_executable_path(&info.image_path, Path::new(path)))
            })
    }

    fn load_candidates(&mut self, ui: &mut Ui<'_>, guard: ProcessGuardSettings) {
        let exclusion = self.candidates_for == RuleCandidates::Exclusion;
        let mut icons: HashMap<_, _> = self
            .candidates
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .into_iter()
            .flatten()
            .map(|candidate| (candidate.info.image_path.clone(), candidate.icon.clone()))
            .collect();
        if let Err(error) = self.job.start(ui, move || {
            let mut candidates = list_process_candidates(|name| {
                (exclusion && builtin_process_name(name).is_some()) || !guard.is_enabled(name)
            })?;
            candidates.sort_by_cached_key(|candidate| {
                (candidate.name.to_lowercase(), candidate.image_path.clone())
            });
            Ok(candidates
                .into_iter()
                .map(|info| Candidate {
                    icon: icons
                        .remove(&info.image_path)
                        .unwrap_or_else(|| executable_icon(&info.image_path)),
                    info,
                })
                .collect())
        }) {
            self.record_candidates(ui, Err(error));
        }
    }

    fn record_candidates(&mut self, ui: &mut Ui<'_>, result: Result<Vec<Candidate>, String>) {
        if let Err(error) = &result {
            if !matches!(&self.candidates, Some(Err(previous)) if previous == error) {
                notifications::error(ui, error);
            }
        }
        self.candidates = Some(result);
        self.next_refresh = ui.elapsed() + PREVIEW_INTERVAL;
    }

    fn candidate_list(
        &mut self,
        ui: &mut Ui<'_>,
        input: &Response,
        matching: Option<&ExecutableSelector>,
        guard: &ProcessGuardSettings,
        valid: &impl Fn(&ExecutableSelector) -> bool,
    ) -> (Option<ExecutableSelector>, bool) {
        let candidates = match &self.candidates {
            Some(Ok(candidates)) => candidates,
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
                return (None, false);
            }
            None => {
                ui.text(t!("common.loading")).muted();
                return (None, false);
            }
        };
        let query = if self.by_name {
            self.name.trim().to_lowercase()
        } else {
            normalize_path_slashes(exact_path_input(&self.text)).to_lowercase()
        };
        let mut rows = Vec::new();
        if let Some(selector) = matching {
            for candidate in candidates {
                let info = &candidate.info;
                if info.running.is_empty()
                    || !selector.matches_path(&info.image_path, &executable_identity())
                {
                    continue;
                }
                let members = info.running.iter().filter(|member| {
                    selector.basename_may_match(&member.name, &executable_identity())
                });
                let count = members.clone().count();
                if count > 0 {
                    rows.push(PickerRow::Matches(candidate, count));
                    if self
                        .expanded
                        .contains::<OsStr>(executable_grouping_key(&info.image_path).as_ref())
                    {
                        rows.extend(members.map(|member| PickerRow::Pid(member.pid)));
                    }
                }
            }
        } else {
            rows.extend(candidates.iter().filter_map(|candidate| {
                let info = &candidate.info;
                let path = info.image_path.to_str()?;
                let guard_off = !guard.is_enabled(path);
                let exclusion = self.candidates_for == RuleCandidates::Exclusion;
                if (!exclusion && guard.excludes(path))
                    || !(exclusion
                        || self.candidates_for == RuleCandidates::AtLaunch
                        || info.has_control_access
                        || guard_off && info.guard_override)
                    || !(query.is_empty()
                        || info.name.to_lowercase().contains(&query)
                        || path.to_lowercase().contains(&query))
                {
                    return None;
                }
                let target = if self.by_name {
                    ExecutableSelector::from_name(info.image_path.file_name()?.to_str()?)?
                } else {
                    ExecutableSelector::from(path)
                };
                let suspendable_only = self.candidates_for == RuleCandidates::AppSuspension;
                let available = (!suspendable_only
                    || info.has_suspendable_instance
                    || (guard_off && info.guard_override && !info.has_control_access))
                    && valid(&target);
                (available || suspendable_only)
                    .then_some(PickerRow::Suggestion(candidate, target, available))
            }));
        }
        if rows.is_empty() {
            let label = if matching.is_some() || query.is_empty() {
                "common.no_process_matches"
            } else {
                "process_list.no_filter_matches"
            };
            empty_list(ui, label, Sizing::FILL);
            return (None, false);
        }

        let mut moved = None;
        let mut activated = None;
        if ui.input().preedit.is_empty() && !ui.input().command && !ui.input().shift {
            let selected = rows.iter().position(|row| {
                row.selectable_path()
                    .is_some_and(|path| self.selected.as_deref() == Some(path))
            });
            let down = ui.key_pressed_on(input, Key::Down);
            let up = ui.key_pressed_on(input, Key::Up);
            if down || up {
                let selectable: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| row.selectable_path().map(|path| (index, path)))
                    .collect();
                if !selectable.is_empty() {
                    let current = selected
                        .and_then(|index| selectable.iter().position(|&(row, _)| row == index));
                    let count = selectable.len();
                    let next = if down {
                        current.map_or(0, |index| (index + 1) % count)
                    } else {
                        current.map_or(count - 1, |index| (index + count - 1) % count)
                    };
                    let (index, path) = selectable[next];
                    self.selected = Some(path.to_owned());
                    moved = Some(index);
                }
            }
            if input.submitted() {
                activated = selected;
            }
        }
        let list = ui
            .list(rows.len())
            .row_height(OPTION_HEIGHT)
            .h(Sizing::FILL)
            .bordered()
            .rounded_md()
            .row_key(|index| match &rows[index] {
                PickerRow::Suggestion(candidate, ..) | PickerRow::Matches(candidate, _) => {
                    (Some(&candidate.info.image_path), None)
                }
                PickerRow::Pid(pid) => (None, Some(*pid)),
            })
            .show(|ui, index| {
                let (candidate, available, group) = match &rows[index] {
                    PickerRow::Suggestion(candidate, _, available) => {
                        (*candidate, *available, None)
                    }
                    PickerRow::Matches(candidate, count) => (
                        *candidate,
                        true,
                        Some((
                            *count,
                            self.expanded.contains::<OsStr>(
                                executable_grouping_key(&candidate.info.image_path).as_ref(),
                            ),
                        )),
                    ),
                    PickerRow::Pid(pid) => {
                        ui.row().h_fill().items_center().pl(36).children(|ui| {
                            ui.text(t!("common.match_preview_pid", pid = pid))
                                .text_sm()
                                .muted();
                        });
                        return;
                    }
                };
                let path = &candidate.info.image_path;
                if option(
                    ui,
                    candidate,
                    available,
                    self.selected.as_ref() == Some(path),
                    group,
                ) {
                    activated = Some(index);
                }
            });
        if let Some(index) = moved.or_else(|| input.changed().then_some(0)) {
            ui.scroll_to_row(&list, index);
        }
        match activated.map(|index| &rows[index]) {
            Some(PickerRow::Suggestion(_, target, true)) => {
                ui.focus(input);
                (Some(target.clone()), true)
            }
            Some(PickerRow::Matches(candidate, _)) => {
                let key = executable_grouping_key(&candidate.info.image_path);
                if !self.expanded.remove::<OsStr>(key.as_ref()) {
                    self.expanded.insert(key.into_owned());
                }
                ui.request_repaint();
                (None, true)
            }
            _ => (None, false),
        }
    }
}

struct Match {
    pid: u32,
    name: String,
    path: PathBuf,
    icon: Option<Bitmap>,
}

type PreviewResult = Result<Vec<Match>, String>;

#[derive(Default)]
pub(super) struct MatchPreview {
    job: Job<(ExecutableSelector, PreviewResult)>,
    result: Option<(ExecutableSelector, PreviewResult)>,
    next_refresh: Duration,
}

impl MatchPreview {
    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        open: bool,
        selector: &ExecutableSelector,
        max_height: f32,
    ) {
        if let Some(result) = open.then(|| self.job.take()).flatten() {
            let (target, result) = match result {
                Ok(result) => result,
                Err(error) => (selector.clone(), Err(error)),
            };
            if &target == selector {
                self.record_result(ui, target, result);
            }
        }
        let result = self
            .result
            .as_ref()
            .filter(|(target, _)| target == selector)
            .map(|(_, result)| result);
        if open && !self.job.pending() && (result.is_none() || refresh_due(ui, self.next_refresh)) {
            let requested = selector.clone();
            let icons =
                result
                    .and_then(|result| result.as_ref().ok())
                    .map_or_else(HashMap::new, |rows| {
                        rows.iter()
                            .map(|row| (row.path.clone(), row.icon.clone()))
                            .collect()
                    });
            if let Err(error) = self.job.start(ui, move || {
                let result = load_matches(&requested, icons);
                Ok((requested, result))
            }) {
                self.record_result(ui, selector.clone(), Err(error));
                ui.text(t!("common.unavailable")).muted();
                return;
            }
        }
        match result {
            None => {
                ui.text(t!("common.loading")).muted();
            }
            Some(Err(_)) => {
                ui.text(t!("common.unavailable")).muted();
            }
            Some(Ok(matches)) if matches.is_empty() => {
                empty_list(
                    ui,
                    "common.no_process_matches",
                    PREVIEW_ROW_HEIGHT.min(max_height),
                );
            }
            Some(Ok(matches)) => {
                let height = (matches.len() as f32 * PREVIEW_ROW_HEIGHT).min(max_height);
                ui.list(matches.len())
                    .row_height(PREVIEW_ROW_HEIGHT)
                    .h(height)
                    .bordered()
                    .rounded_md()
                    .row_key(|index| matches[index].pid)
                    .show(|ui, index| {
                        let entry = &matches[index];
                        ui.column().w_fill().gap(0).px(8).children(|ui| {
                            ui.row().items_center().gap(8).children(|ui| {
                                if let Some(icon) = &entry.icon {
                                    ui.image(icon).size(20, 20);
                                } else {
                                    ui.icon(IconName::FloatingWindow).size(20);
                                }
                                ui.text(t!("common.match_preview_pid", pid = entry.pid));
                                ui.text(&entry.name).truncate();
                            });
                            let path = entry.path.to_string_lossy();
                            ui.text(&path).text_sm().muted().truncate().tooltip(&path);
                        });
                    });
            }
        }
    }

    fn record_result(
        &mut self,
        ui: &mut Ui<'_>,
        target: ExecutableSelector,
        result: PreviewResult,
    ) {
        if let Err(error) = &result {
            if !matches!(&self.result, Some((previous, Err(reason))) if previous == &target && reason == error)
            {
                notifications::error(ui, t!("common.match_preview_failed", error = error));
            }
        }
        self.result = Some((target, result));
        self.next_refresh = ui.elapsed() + PREVIEW_INTERVAL;
    }
}

fn empty_list(ui: &mut Ui<'_>, label: &str, height: impl Into<Sizing>) {
    ui.column()
        .w_fill()
        .h(height)
        .bordered()
        .rounded_md()
        .p(8)
        .children(|ui| {
            ui.text(t!(label)).muted();
        });
}

fn load_matches(
    selector: &ExecutableSelector,
    mut icons: HashMap<PathBuf, Option<Bitmap>>,
) -> PreviewResult {
    let mut observations = CycleObservations::default();
    let processes = observations.processes_for_path_matching(|process| {
        selector.basename_may_match(&process.name, &executable_identity())
    })?;
    let current_pid = std::process::id();
    let mut matches: Vec<_> = processes
        .iter()
        .filter_map(|process| {
            if process.id == current_pid || process.is_critical != Some(false) {
                return None;
            }
            let path = verified_process_executable_path(process)?;
            if !selector.matches_observed_path(&path, &process.name, &executable_identity()) {
                return None;
            }
            let icon = icons
                .entry(path.to_path_buf())
                .or_insert_with(|| executable_icon(&path))
                .clone();
            Some(Match {
                pid: process.id,
                name: process.name.clone(),
                path: path.into_owned(),
                icon,
            })
        })
        .collect();
    matches.sort_unstable_by_key(|entry| entry.pid);
    Ok(matches)
}

fn option(
    ui: &mut Ui<'_>,
    candidate: &Candidate,
    available: bool,
    selected: bool,
    group: Option<(usize, bool)>,
) -> bool {
    let highlight = ui.theme().muted;
    let path = candidate.info.image_path.to_string_lossy();
    let name = group.map_or_else(
        || Cow::Borrowed(candidate.info.name.as_str()),
        |(count, _)| Cow::Owned(format!("{} ({count})", candidate.info.name)),
    );
    let label = match group {
        Some((_, true)) => t!("process_list.collapse_group"),
        Some((_, false)) => t!("process_list.expand_group"),
        None => Cow::Borrowed(candidate.info.name.as_str()),
    };
    let detail = if available {
        path.clone()
    } else {
        let unavailable = t!("app_suspension.indicator.unavailable");
        Cow::Owned(format!("{unavailable} · {path}"))
    };
    ui.stack()
        .w_fill()
        .h(OPTION_HEIGHT)
        .rounded_sm()
        .when(selected, |row| row.bg(highlight))
        .when(available, |row| row.hover(|style| style.bg(highlight)))
        .children(|ui| {
            ui.row()
                .w_fill()
                .h_fill()
                .items_center()
                .gap(8)
                .px(8)
                .children(|ui| {
                    if let Some((_, expanded)) = group {
                        ui.icon(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(12);
                    }
                    if let Some(icon) = &candidate.icon {
                        ui.image(icon).size(20, 20);
                    } else {
                        ui.icon(IconName::FloatingWindow).size(20);
                    }
                    ui.column().gap(0).w_fill().children(|ui| {
                        ui.text(&name)
                            .text_sm()
                            .when(!available, |text| text.muted())
                            .truncate();
                        ui.text(&detail).text_sm().muted().truncate();
                    });
                });
            ui.button("")
                .aria_label(&label)
                .aria_value(group.map_or(detail, |_| Cow::Owned(format!("{name} · {path}"))))
                .tooltip(&path)
                .link()
                .w_fill()
                .large()
                .disabled(!available)
                .clicked()
        })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::foreground::ProcessCandidateInstance;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Node, NodeId, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
    };

    fn picker_node(context: &Context, role: Role, label: &str) -> (NodeId, Node) {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {role:?} {label}"))
    }

    fn text_node(context: &Context, text: &str) -> Option<Node> {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find_map(|(_, node)| {
                (node.role() == Role::Label
                    && (node.value() == Some(text) || node.label() == Some(text)))
                .then_some(node)
            })
    }

    fn activate(context: &mut Context, role: Role, label: &str) {
        let (id, _) = picker_node(context, role, label);
        activate_node(context, id);
    }

    fn activate_node(context: &mut Context, id: NodeId) {
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        }));
    }

    fn set_input(context: &mut Context, label: &str, value: &str) -> NodeId {
        let (field, _) = picker_node(context, Role::TextInput, label);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: field,
            data: Some(ActionData::Value(value.into())),
        }));
        field
    }

    struct Picker {
        field: PathField,
        guard: ProcessGuardSettings,
        opened: bool,
        added: Option<ExecutableSelector>,
    }

    impl App for Picker {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if !self.opened {
                ui.open_dialog(ADD_RULE_DIALOG);
                self.opened = true;
            }
            if let Some(target) =
                self.field
                    .add_rule_dialog(ui, false, false, &self.guard, |target| {
                        target
                            .exact_path()
                            .is_none_or(|path| Path::new(path).is_absolute())
                    })
            {
                self.added = Some(target);
            }
        }
    }

    fn candidate(name: &str, path: &str, suspendable: bool, pids: &[u32]) -> Candidate {
        Candidate {
            info: ProcessCandidateInfo {
                name: name.into(),
                image_path: path.into(),
                has_control_access: true,
                has_suspendable_instance: suspendable,
                guard_override: false,
                running: pids
                    .iter()
                    .map(|&pid| ProcessCandidateInstance {
                        pid,
                        name: name.to_owned(),
                    })
                    .collect(),
            },
            icon: None,
        }
    }

    fn seeded_field(
        candidates: Vec<Candidate>,
    ) -> (PathField, mpsc::Sender<Result<Vec<Candidate>, String>>) {
        let (sender, receiver) = mpsc::channel();
        let field = PathField {
            candidates: Some(Ok(candidates)),
            job: Job::from_receiver(receiver),
            ..PathField::default()
        };
        (field, sender)
    }

    #[test]
    fn adaptive_engine_exclusions_offer_read_only_targets_by_path_and_name() {
        let path = r"C:\Windows\System32\audiodg.exe";
        let name = "audiodg.exe";
        for by_name in [false, true] {
            let mut entry = candidate(name, path, false, &[]);
            entry.info.has_control_access = false;
            entry.info.guard_override = true;
            let (field, _update) = seeded_field(vec![entry]);
            let mut editor = Picker {
                field,
                guard: ProcessGuardSettings::default(),
                opened: false,
                added: None,
            };
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("picker surface");
            context.frame(&mut surface, &mut editor);
            assert!(!context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Button && node.label() == Some(name)));
            editor.field.candidates_for = RuleCandidates::Exclusion;
            if by_name {
                activate(&mut context, Role::Tab, &t!("common.executable_name"));
            }
            surface.invalidate();
            context.frame(&mut surface, &mut editor);
            activate(&mut context, Role::Button, name);
            context.frame(&mut surface, &mut editor);
            context.frame(&mut surface, &mut editor);
            assert!(text_node(
                &context,
                &t!("settings.process_guard_exclusion", name = name)
            )
            .is_some());
            activate(&mut context, Role::Button, &t!("common.add_rule"));
            context.frame(&mut surface, &mut editor);
            let expected = if by_name {
                ExecutableSelector::from_name(name)
            } else {
                Some(path.into())
            };
            assert_eq!(editor.added, expected);
        }
    }

    #[test]
    fn process_guard_controls_typed_rules_without_disabling_exclusions() {
        let name = "audiodg.exe";
        let path = r"C:\Windows\System32\audiodg.exe";
        crate::ui::test_both_languages(|language| {
            for (width, theme) in [(560.0, Theme::light()), (1400.0, Theme::dark())] {
                for target in [
                    ExecutableSelector::from(path),
                    ExecutableSelector::from_name(name).unwrap(),
                ] {
                    let (mut field, _update) = seeded_field(Vec::new());
                    field.set_target(&target);
                    let mut editor = Picker {
                        field,
                        guard: ProcessGuardSettings::default(),
                        opened: false,
                        added: None,
                    };
                    let mut theme = theme;
                    theme.motion = 0.0;
                    let mut context = Context::new(theme);
                    context.set_locale(crate::ui::locale(language));
                    let mut surface = Offscreen::new(width, 470.0, 1.0).expect("picker surface");
                    let add = t!("common.add_rule");
                    for (kind, guarded, disabled) in [
                        (RuleCandidates::Standard, true, true),
                        (RuleCandidates::Exclusion, true, false),
                        (RuleCandidates::Standard, false, false),
                    ] {
                        editor.field.candidates_for = kind;
                        editor.guard.set_enabled(name, guarded);
                        surface.invalidate();
                        context.frame(&mut surface, &mut editor);
                        assert_eq!(
                            picker_node(&context, Role::Button, &add).1.is_disabled(),
                            disabled
                        );
                    }
                    activate(&mut context, Role::Button, &add);
                    context.frame(&mut surface, &mut editor);
                    assert_eq!(editor.added, Some(target));
                }
            }
        });
    }

    #[test]
    fn closing_match_preview_draws_cached_results_without_polling() {
        struct ClosingPreview(MatchPreview, ExecutableSelector, bool);

        impl App for ClosingPreview {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.view(ui, self.2, &self.1, 200.0);
            }
        }

        let path = PathBuf::from(r"C:\Apps\worker.exe");
        let target = ExecutableSelector::from(path.to_string_lossy().into_owned());
        let cached = Match {
            pid: 42,
            name: "worker.exe".into(),
            path,
            icon: None,
        };
        let mut preview = ClosingPreview(
            MatchPreview {
                result: Some((target.clone(), Ok(vec![cached]))),
                ..MatchPreview::default()
            },
            target.clone(),
            false,
        );
        let mut context = Context::new(Theme::dark());
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("preview surface");
        context.frame(&mut surface, &mut preview);
        assert!(!preview.0.job.pending());

        let (sender, receiver) = mpsc::channel();
        sender.send(Ok((target, Ok(Vec::new())))).unwrap();
        preview.0.job = Job::from_receiver(receiver);
        surface.invalidate();
        context.frame(&mut surface, &mut preview);
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.value() == Some("worker.exe")));

        preview.2 = true;
        surface.invalidate();
        let frame = context.frame(&mut surface, &mut preview);
        assert!(frame.wake.is_some());
        assert!(!preview.0.job.pending());
        let empty = text_node(&context, &t!("common.no_process_matches"))
            .and_then(|node| node.bounds())
            .expect("empty preview row");
        assert!(empty.x0 >= 8.0);
    }

    #[test]
    fn target_modes_keep_input_and_action_alignment() {
        struct Editor(PathField, Option<ExecutableSelector>);

        impl App for Editor {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                crate::ui::widgets::settings_card(ui).children(|ui| {
                    if let Some(target) = self.0.target_editor(
                        ui,
                        "test-target",
                        true,
                        "common.add_rule",
                        &ProcessGuardSettings::default(),
                        |_| true,
                    ) {
                        self.1 = Some(target);
                    }
                });
            }
        }

        let path: ExecutableSelector = r"C:\Apps\worker.exe".into();
        let pattern = ExecutableSelector::from_name("Worker*.exe").expect("valid pattern");
        for width in [560.0, 1440.0] {
            let mut surface = Offscreen::new(width, 480.0, 1.0).expect("target form surface");
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let (field, _update) = seeded_field(Vec::new());
            let mut editor = Editor(field, None);
            let bounds = |context: &Context, role, label: &str| {
                picker_node(context, role, label)
                    .1
                    .bounds()
                    .expect("visible target control")
            };
            editor.0.set_target(&path);
            context.frame(&mut surface, &mut editor);
            let add = t!("common.add_rule");
            let path_bounds = bounds(&context, Role::TextInput, &t!("common.search_running_apps"));
            let add_bounds = bounds(&context, Role::Button, &add);
            editor.0.set_target(&pattern);
            surface.invalidate();
            context.frame(&mut surface, &mut editor);
            let name_bounds = bounds(&context, Role::TextInput, &t!("common.executable_name"));
            assert_eq!(name_bounds.x0, path_bounds.x0);
            assert_eq!(name_bounds.height(), path_bounds.height());
            let name_add_bounds = bounds(&context, Role::Button, &add);
            assert_eq!(name_add_bounds.x0, add_bounds.x0);
            assert_eq!(name_add_bounds.x1, add_bounds.x1);
            assert_eq!(name_add_bounds.height(), add_bounds.height());
            context.input.pointer = Some((
                name_add_bounds.x0 as f32 + 5.0,
                name_add_bounds.y0 as f32 + 5.0,
            ));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut editor);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut editor);
            assert_eq!(editor.1.as_ref(), Some(&pattern));
        }
    }

    #[test]
    fn running_apps_are_ready_to_select_in_both_match_modes() {
        const AVAILABLE: &str = r"C:\Programs\writable.exe";
        for by_name in [false, true] {
            let (mut field, _update) = seeded_field(vec![
                candidate("service.exe", r"C:\Programs\service.exe", false, &[11]),
                candidate("writable.exe", AVAILABLE, true, &[12]),
                candidate("another.exe", r"C:\Other\another.exe", true, &[13]),
            ]);
            field.candidates_for = RuleCandidates::AppSuspension;
            let mut editor = Picker {
                field,
                guard: ProcessGuardSettings::default(),
                opened: false,
                added: None,
            };
            let mut theme = Theme::dark();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("picker surface");
            context.frame(&mut surface, &mut editor);

            let path = t!("common.executable_path");
            let name = t!("common.executable_name");
            let add = t!("common.add_rule");
            assert_eq!(
                picker_node(&context, Role::Tab, &path).1.is_selected(),
                Some(true)
            );
            assert_eq!(
                picker_node(&context, Role::Tab, &name).1.is_selected(),
                Some(false)
            );
            assert!(picker_node(&context, Role::Button, "service.exe")
                .1
                .is_disabled());
            assert_eq!(
                picker_node(&context, Role::Button, "writable.exe")
                    .1
                    .value(),
                Some(AVAILABLE)
            );
            assert!(!picker_node(&context, Role::Button, "another.exe")
                .1
                .is_disabled());
            assert!(picker_node(&context, Role::Button, &add).1.is_disabled());

            let footer = picker_node(&context, Role::Button, &add)
                .1
                .bounds()
                .expect("visible Add rule");
            assert!(footer.y1 <= 454.0);
            let query_label = if by_name {
                activate(&mut context, Role::Tab, &name);
                context.frame(&mut surface, &mut editor);
                context.frame(&mut surface, &mut editor);
                assert_eq!(
                    picker_node(&context, Role::Tab, &name).1.is_selected(),
                    Some(true)
                );
                name
            } else {
                picker_node(
                    &context,
                    Role::Button,
                    &t!("common.browse_local_executable"),
                );
                t!("common.search_running_apps")
            };
            assert_eq!(
                picker_node(&context, Role::Button, &add).1.bounds(),
                Some(footer)
            );
            set_input(&mut context, &query_label, "not-matching");
            context.frame(&mut surface, &mut editor);
            assert!(text_node(&context, &t!("process_list.no_filter_matches")).is_some());
            assert_eq!(
                picker_node(&context, Role::Button, &add).1.bounds(),
                Some(footer)
            );
            let query = if by_name { "WRIT" } else { "pRoGraMS" };
            let field = set_input(&mut context, &query_label, query);
            context.frame(&mut surface, &mut editor);
            assert!(!context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("another.exe")));
            assert_eq!(
                picker_node(&context, Role::Button, &add).1.bounds(),
                Some(footer)
            );

            if by_name {
                set_input(&mut context, &query_label, AVAILABLE);
                context.frame(&mut surface, &mut editor);
                assert_eq!(editor.field.name, query);
                activate(&mut context, Role::Button, "writable.exe");
                context.frame(&mut surface, &mut editor);
            } else {
                assert!(context.accessibility_action(ActionRequest {
                    action: Action::Focus,
                    target_tree: TreeId::ROOT,
                    target_node: field,
                    data: None,
                }));
                context.frame(&mut surface, &mut editor);
                context.input.push_key(Key::Down);
                context.frame(&mut surface, &mut editor);
                context.input.push_key(Key::Enter);
                context.frame(&mut surface, &mut editor);
            }
            context.frame(&mut surface, &mut editor);
            let expected = if by_name {
                ExecutableSelector::from_name("writable.exe").expect("literal filename")
            } else {
                AVAILABLE.into()
            };
            let input = picker_node(&context, Role::TextInput, &query_label).1;
            assert_eq!(input.value(), Some(expected.value()));
            assert!(editor.added.is_none());
            assert!(!picker_node(&context, Role::Button, &add).1.is_disabled());
            activate(&mut context, Role::Button, &add);
            context.frame(&mut surface, &mut editor);
            assert_eq!(editor.added, Some(expected));
            assert!(!context
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.role() == Role::Dialog));
        }
    }

    #[test]
    fn typed_targets_show_only_current_matches_without_replacing_the_rule() {
        const FIRST: &str = r"C:\Apps\WorkerA.exe";
        const SECOND: &str = r"C:\Portable\WorkerA.exe";
        const EXTENSIONLESS: &str = r"C:\Apps\daemon";
        const ABSENT: &str = r"C:\Apps\missing.exe";
        let (field, _update) = seeded_field(vec![
            candidate("WorkerA.exe", FIRST, true, &[701, 702]),
            candidate("WorkerA.exe", SECOND, true, &[703]),
            candidate(
                "other-WorkerA.exe",
                r"C:\Apps\other-WorkerA.exe",
                true,
                &[704],
            ),
            candidate("WorkerAB.exe", r"C:\Apps\WorkerAB.exe", true, &[705]),
            candidate("daemon", EXTENSIONLESS, true, &[706]),
            candidate(
                "daemon-helper.exe",
                r"C:\Apps\daemon-helper.exe",
                true,
                &[707],
            ),
        ]);
        let mut editor = Picker {
            field,
            guard: ProcessGuardSettings::default(),
            opened: false,
            added: None,
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(780.0, 620.0, 1.0).expect("picker surface");
        let name = t!("common.executable_name");
        let path = t!("common.search_running_apps");
        let groups = |context: &Context, opened| {
            let label = t!(if opened {
                "process_list.collapse_group"
            } else {
                "process_list.expand_group"
            });
            context
                .accessibility()
                .nodes
                .into_iter()
                .filter(|(_, node)| node.role() == Role::Button && node.label() == Some(&*label))
                .collect::<Vec<_>>()
        };
        let assert_groups = |context: &Context, expected: &[&str]| {
            let visible = groups(context, false);
            assert_eq!(visible.len(), expected.len(), "{visible:?}");
            for path in expected {
                assert!(
                    visible
                        .iter()
                        .any(|(_, node)| node.value().is_some_and(|value| value.contains(path))),
                    "missing group {path}"
                );
            }
            visible
        };
        let has_text = |context: &Context, text: &str| text_node(context, text).is_some();
        let for_pid = |context: &Context, pid: u32| {
            has_text(context, &t!("common.match_preview_pid", pid = pid))
        };

        context.frame(&mut surface, &mut editor);
        activate(&mut context, Role::Tab, &name);
        context.frame(&mut surface, &mut editor);
        set_input(&mut context, &name, "worker?.exe");
        context.frame(&mut surface, &mut editor);
        let visible = assert_groups(&context, &[FIRST, SECOND]);
        assert!(has_text(&context, "WorkerA.exe (2)"));
        assert!(!for_pid(&context, 701));
        let first = visible
            .iter()
            .find(|(_, node)| node.value().is_some_and(|value| value.contains(FIRST)))
            .expect("first executable group")
            .0;
        let second = visible.iter().find(|(id, _)| *id != first).unwrap().0;
        activate_node(&mut context, first);
        context.frame(&mut surface, &mut editor);
        context.frame(&mut surface, &mut editor);
        assert!(for_pid(&context, 701));
        assert!(for_pid(&context, 702));
        assert!(!for_pid(&context, 703));
        assert_eq!(assert_groups(&context, &[SECOND])[0].0, second);
        assert_eq!(
            picker_node(&context, Role::TextInput, &name).1.value(),
            Some("worker?.exe")
        );
        assert!(editor.added.is_none());
        let expanded = groups(&context, true)[0].0;
        activate_node(&mut context, expanded);
        context.frame(&mut surface, &mut editor);
        context.frame(&mut surface, &mut editor);
        assert!(!for_pid(&context, 701));

        set_input(&mut context, &name, "workera.exe");
        context.frame(&mut surface, &mut editor);
        assert_groups(&context, &[FIRST, SECOND]);
        set_input(&mut context, &name, "daemon");
        context.frame(&mut surface, &mut editor);
        assert_groups(&context, &[EXTENSIONLESS]);

        activate(&mut context, Role::Tab, &t!("common.executable_path"));
        context.frame(&mut surface, &mut editor);
        set_input(&mut context, &path, "c:/portable/workera.exe");
        context.frame(&mut surface, &mut editor);
        assert_groups(&context, &[SECOND]);
        set_input(&mut context, &path, ABSENT);
        context.frame(&mut surface, &mut editor);
        let empty = text_node(&context, &t!("common.no_process_matches"))
            .and_then(|node| node.bounds())
            .expect("empty match row");
        let heading = text_node(&context, &t!("common.matching_apps"))
            .and_then(|node| node.bounds())
            .expect("visible match heading");
        assert!(empty.x0 >= heading.x0 + 8.0);
        let add = t!("common.add_rule");
        assert!(!picker_node(&context, Role::Button, &add).1.is_disabled());
        activate(&mut context, Role::Button, &add);
        context.frame(&mut surface, &mut editor);
        assert_eq!(editor.added, Some(ABSENT.into()));
    }
}
