use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use cpui::{Bitmap, FileDialog, IconName, Key, Response, Sizing, Ui};
use rust_i18n::t;

use crate::{
    application::process_rules::{exact_path_input, picked_path_input},
    config::{ExecutableSelector, ProcessGuardSettings},
    control::instance_limits::validate_path,
    cpui_preview::process_list::executable_icon,
    foreground::{
        list_process_candidates,
        process_list::{normalize_path_slashes, verified_process_executable_path},
        same_executable_path, ProcessCandidateInfo,
    },
    runtime::observations::CycleObservations,
};

use super::Job;

const BROWSE: &str = "cpui-watchdog-executable";
const ADD_RULE_DIALOG: &str = "rule-add-target";
const OPTION_HEIGHT: f32 = 40.0;
const PREVIEW_ROW_HEIGHT: f32 = 44.0;

#[derive(Default)]
pub(in crate::cpui_preview) struct PathField {
    text: String,
    pub(super) suspendable_only: bool,
    by_name: bool,
    name: String,
    show_matches: bool,
    preview: MatchPreview,
    selected: Option<usize>,
    candidates: Option<Result<Vec<Candidate>, String>>,
    job: Job<Vec<Candidate>>,
    invalid_unicode: bool,
}

struct Candidate {
    info: ProcessCandidateInfo,
    icon: Option<Bitmap>,
}

impl PathField {
    pub(in crate::cpui_preview) fn add_rule_dialog_open(ui: &Ui<'_>) -> bool {
        ui.is_dialog_open(ADD_RULE_DIALOG)
    }

    pub(in crate::cpui_preview) fn add_rule_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        open: bool,
        title: &'static str,
        guard: Option<&ProcessGuardSettings>,
        valid: impl Fn(&ExecutableSelector) -> bool,
    ) -> Option<ExecutableSelector> {
        if open {
            *self = Self {
                suspendable_only: self.suspendable_only,
                ..Self::default()
            };
            ui.open_dialog(ADD_RULE_DIALOG);
        }
        ui.dialog(ADD_RULE_DIALOG)
            .title(t!(title))
            .children(|ui| self.target_editor(ui, ADD_RULE_DIALOG, "common.add_rule", guard, valid))
            .flatten()
    }

    pub(in crate::cpui_preview) fn set_target(&mut self, target: &ExecutableSelector) {
        self.by_name = target.exact_path().is_none();
        if let Some(path) = target.exact_path() {
            self.text = picked_path_input(path.to_owned());
        } else {
            self.name = target.value().to_owned();
        }
    }

    pub(in crate::cpui_preview) fn target_editor(
        &mut self,
        ui: &mut Ui<'_>,
        dialog: &str,
        label: &'static str,
        guard: Option<&ProcessGuardSettings>,
        valid: impl Fn(&ExecutableSelector) -> bool,
    ) -> Option<ExecutableSelector> {
        let (target, submitted) = self.target_input(ui, guard, &valid);
        let (cancel, confirm) = ui.row().w_fill().justify_end().gap(8).children(|ui| {
            let cancel = ui.button(t!("common.cancel")).clicked();
            let confirm = ui
                .button(t!(label))
                .primary()
                .disabled(target.is_none())
                .clicked();
            (cancel, confirm)
        });
        let result = target.filter(|_| !cancel && (confirm || submitted));
        if cancel || result.is_some() {
            ui.close_dialog(dialog);
        }
        result
    }

    fn target_input(
        &mut self,
        ui: &mut Ui<'_>,
        guard: Option<&ProcessGuardSettings>,
        valid: &impl Fn(&ExecutableSelector) -> bool,
    ) -> (Option<ExecutableSelector>, bool) {
        if let Some(result) = self.job.take() {
            self.candidates = Some(result);
        } else if self.candidates.is_none() && !self.job.pending() {
            self.load_candidates(ui, guard.cloned());
        }
        if let Some([path]) = ui.file_dialog_result(BROWSE) {
            if let Some(path) = path.to_str() {
                self.text = picked_path_input(path.to_owned());
                self.invalid_unicode = false;
            } else {
                self.invalid_unicode = true;
            }
        }

        if ui
            .tabs(
                &mut self.by_name,
                &[
                    (false, t!("common.executable_path")),
                    (true, t!("common.executable_name")),
                ],
            )
            .changed()
        {
            self.selected = None;
            self.show_matches = false;
        }
        let (value, key) = if self.by_name {
            (&mut self.name, "common.executable_name")
        } else {
            (&mut self.text, "common.search_running_apps")
        };
        let label = t!(key);
        let input = ui.key(self.by_name, |ui| {
            ui.text_input(value)
                .aria_label(&label)
                .placeholder(&label)
                .icon(IconName::Search)
                .w_fill()
                .clearable()
                .response()
        });
        if input.changed() {
            self.selected = None;
            if !self.by_name {
                self.invalid_unicode = false;
            }
        }
        let target = self.selector();
        if target.is_none() {
            self.show_matches = false;
        }
        self.picker_actions(ui, target.is_some());

        let height = (ui.window_size().1 - 312.0).clamp(80.0, 240.0);
        let picked = ui.column().w_fill().h(height).children(|ui| {
            if self.show_matches {
                if let Some(target) = target.as_ref() {
                    self.preview.view(ui, target, height);
                }
                None
            } else {
                if !self.by_name {
                    let path = exact_path_input(&self.text);
                    if self.invalid_unicode {
                        ui.alert(t!("common.unsupported_unicode_path")).danger();
                    } else if path.contains(['\\', '/', ':']) && validate_path(path).is_err() {
                        ui.text(t!("common.executable_path_format_hint")).muted();
                    }
                }
                ui.key(self.by_name, |ui| {
                    self.candidate_list(ui, &input, guard, valid)
                })
            }
        });
        let (target, submitted) = if let Some(picked) = picked {
            self.set_target(&picked);
            self.invalid_unicode = false;
            self.selected = None;
            ui.request_repaint();
            (Some(picked), false)
        } else {
            (target, input.submitted())
        };
        let target = target.filter(|target| {
            target.exact_path().is_none_or(|path| {
                let blocked = self.suspendable_only
                    && guard.is_none_or(|guard| guard.is_enabled(path))
                    && self.unavailable(path);
                !(self.invalid_unicode || blocked)
            }) && valid(target)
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

    fn picker_actions(&mut self, ui: &mut Ui<'_>, can_preview: bool) {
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
                    {
                        ui.show_file_dialog(
                            BROWSE,
                            FileDialog::open_file()
                                .title(t!("common.select_executable"))
                                .filter(t!("common.executable_files"), &["exe"]),
                        );
                    }
                    ui.spacer();
                }
                let preview = if self.show_matches {
                    "common.hide_matches"
                } else {
                    "common.preview_matches"
                };
                if ui
                    .button(t!(preview))
                    .outline()
                    .disabled(!can_preview && !self.show_matches)
                    .clicked()
                {
                    self.show_matches = !self.show_matches;
                    self.selected = None;
                    if self.show_matches {
                        self.preview.refresh();
                    }
                }
            });
    }

    pub(super) fn unavailable(&self, path: &str) -> bool {
        self.candidates
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .is_some_and(|candidates| {
                candidates.iter().any(|candidate| {
                    !candidate.info.has_suspendable_instance
                        && same_executable_path(&candidate.info.image_path, Path::new(path))
                })
            })
    }

    fn load_candidates(&mut self, ui: &Ui<'_>, guard: Option<ProcessGuardSettings>) {
        if let Err(error) = self.job.start(ui, move || {
            let mut candidates = list_process_candidates(|name| {
                guard.as_ref().is_some_and(|guard| !guard.is_enabled(name))
            })?;
            candidates.sort_by_cached_key(|candidate| {
                (candidate.name.to_lowercase(), candidate.image_path.clone())
            });
            Ok(candidates
                .into_iter()
                .map(|info| Candidate {
                    icon: executable_icon(&info.image_path),
                    info,
                })
                .collect())
        }) {
            self.candidates = Some(Err(error));
        }
    }

    fn candidate_list(
        &mut self,
        ui: &mut Ui<'_>,
        input: &Response,
        guard: Option<&ProcessGuardSettings>,
        valid: &impl Fn(&ExecutableSelector) -> bool,
    ) -> Option<ExecutableSelector> {
        let candidates = match &self.candidates {
            Some(Ok(candidates)) => candidates,
            Some(Err(error)) => {
                ui.text(error).muted();
                return None;
            }
            None => {
                ui.text(t!("common.loading")).muted();
                return None;
            }
        };
        let query = if self.by_name {
            self.name.trim().to_lowercase()
        } else {
            normalize_path_slashes(exact_path_input(&self.text)).to_lowercase()
        };
        let pattern = self
            .by_name
            .then(|| ExecutableSelector::from_name(&query))
            .flatten()
            .filter(|target| matches!(target, ExecutableSelector::NamePattern { .. }));
        let choices: Vec<_> = candidates
            .iter()
            .filter_map(|candidate| {
                let info = &candidate.info;
                let path = info.image_path.to_str()?;
                let guard_off = guard.is_some_and(|guard| !guard.is_enabled(path));
                if guard.is_some_and(|guard| guard.excludes(path))
                    || (!info.has_control_access && !guard_off)
                {
                    return None;
                }
                let filename = info.image_path.file_name()?.to_str()?;
                let matches = if let Some(pattern) = &pattern {
                    pattern.matches_name(filename)
                } else {
                    query.is_empty()
                        || info.name.to_lowercase().contains(&query)
                        || path.to_lowercase().contains(&query)
                };
                if !matches {
                    return None;
                }
                let target = if self.by_name {
                    ExecutableSelector::from_name(filename)?
                } else {
                    ExecutableSelector::from(path)
                };
                let available =
                    (!self.suspendable_only || guard_off || info.has_suspendable_instance)
                        && valid(&target);
                (available || self.suspendable_only).then_some((candidate, path, target, available))
            })
            .collect();
        if choices.is_empty() {
            let label = if query.is_empty() {
                "common.no_process_matches"
            } else {
                "process_list.no_filter_matches"
            };
            ui.text(t!(label)).muted();
            return None;
        }

        let mut moved = false;
        let mut picked = None;
        if ui.input().preedit.is_empty() && !ui.input().command && !ui.input().shift {
            let down = ui.key_pressed_on(input, Key::Down);
            let up = ui.key_pressed_on(input, Key::Up);
            if down || up {
                let available: Vec<_> = choices
                    .iter()
                    .enumerate()
                    .filter_map(|(index, (_, _, _, available))| available.then_some(index))
                    .collect();
                if !available.is_empty() {
                    let current = self
                        .selected
                        .and_then(|index| available.iter().position(|&choice| choice == index));
                    let count = available.len();
                    let next = if down {
                        current.map_or(0, |index| (index + 1) % count)
                    } else {
                        current.map_or(count - 1, |index| (index + count - 1) % count)
                    };
                    self.selected = Some(available[next]);
                    moved = true;
                }
            }
            if ui.key_pressed_on(input, Key::Enter) {
                picked = self
                    .selected
                    .and_then(|index| choices.get(index))
                    .filter(|(_, _, _, available)| *available)
                    .map(|(_, _, target, _)| target.clone());
            }
        }
        let list = ui
            .list(choices.len())
            .row_height(OPTION_HEIGHT)
            .h(Sizing::FILL)
            .bordered()
            .rounded_md()
            .show(|ui, index| {
                let (candidate, path, target, available) = &choices[index];
                if ui.key(path, |ui| {
                    option(
                        ui,
                        candidate,
                        path,
                        *available,
                        self.selected == Some(index),
                    )
                }) {
                    picked = Some(target.clone());
                    ui.focus(input);
                }
            });
        if input.changed() || moved {
            ui.scroll_to_row(&list, self.selected.unwrap_or(0));
        }
        picked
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
pub(in crate::cpui_preview) struct MatchPreview {
    job: Job<(ExecutableSelector, PreviewResult)>,
    result: Option<(ExecutableSelector, PreviewResult)>,
}

impl MatchPreview {
    fn refresh(&mut self) {
        self.result = None;
    }

    pub(in crate::cpui_preview) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        selector: &ExecutableSelector,
        max_height: f32,
    ) {
        if let Some(result) = self.job.take() {
            self.result = Some(match result {
                Ok(result) => result,
                Err(error) => (selector.clone(), Err(error)),
            });
        }
        let result = self
            .result
            .as_ref()
            .filter(|(target, _)| target == selector)
            .map(|(_, result)| result);
        if !self.job.pending() {
            let selector = selector.clone();
            let refreshing = result.is_some();
            let icons =
                result
                    .and_then(|result| result.as_ref().ok())
                    .map_or_else(HashMap::new, |rows| {
                        rows.iter()
                            .map(|row| (row.path.clone(), row.icon.clone()))
                            .collect()
                    });
            if let Err(error) = self.job.start(ui, move || {
                if refreshing {
                    thread::sleep(Duration::from_secs(3));
                }
                let result = load_matches(&selector, icons);
                Ok((selector, result))
            }) {
                ui.alert(t!("common.match_preview_failed", error = error))
                    .danger();
                return;
            }
        }
        match result {
            None => {
                ui.text(t!("common.loading")).muted();
            }
            Some(Err(error)) => {
                ui.alert(t!("common.match_preview_failed", error = error))
                    .danger();
            }
            Some(Ok(matches)) if matches.is_empty() => {
                ui.text(t!("common.no_process_matches")).muted();
            }
            Some(Ok(matches)) => {
                let height = (matches.len() as f32 * PREVIEW_ROW_HEIGHT).min(max_height);
                ui.list(matches.len())
                    .row_height(PREVIEW_ROW_HEIGHT)
                    .h(height)
                    .show(|ui, index| {
                        let entry = &matches[index];
                        ui.key(entry.pid, |ui| {
                            ui.column().w_fill().gap(0).children(|ui| {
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
                    });
            }
        }
    }
}

fn load_matches(
    selector: &ExecutableSelector,
    mut icons: HashMap<PathBuf, Option<Bitmap>>,
) -> PreviewResult {
    let mut observations = CycleObservations::default();
    let processes = observations
        .processes_for_path_matching(|process| selector.basename_may_match(&process.name))?;
    let current_pid = std::process::id();
    let mut matches: Vec<_> = processes
        .iter()
        .filter_map(|process| {
            if process.id == current_pid || process.is_critical != Some(false) {
                return None;
            }
            let path = verified_process_executable_path(process)?;
            if !selector.matches_observed_path(&path, &process.name) {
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
    path: &str,
    available: bool,
    selected: bool,
) -> bool {
    let highlight = ui.theme().muted;
    let unavailable = t!("app_suspension.indicator.unavailable");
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
                    if let Some(icon) = &candidate.icon {
                        ui.image(icon).size(20, 20);
                    } else {
                        ui.icon(IconName::FloatingWindow).size(20);
                    }
                    ui.column().gap(0).w_fill().children(|ui| {
                        ui.text(&candidate.info.name)
                            .text_sm()
                            .when(!available, |text| text.muted())
                            .truncate();
                        if available {
                            ui.text(path).text_sm().muted().truncate();
                        } else {
                            ui.text(format!("{unavailable} · {path}"))
                                .text_sm()
                                .muted()
                                .truncate();
                        }
                    });
                });
            ui.button("")
                .aria_label(&candidate.info.name)
                .aria_value(if available {
                    path.to_owned()
                } else {
                    format!("{unavailable} · {path}")
                })
                .tooltip(path)
                .link()
                .w_fill()
                .large()
                .disabled(!available)
                .clicked()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn activate(context: &mut Context, role: Role, label: &str) {
        let (id, _) = picker_node(context, role, label);
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        }));
    }

    #[test]
    fn target_modes_keep_input_and_action_alignment() {
        struct Editor(PathField, Option<ExecutableSelector>);

        impl App for Editor {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                crate::cpui_preview::settings_pages::settings_card(ui).children(|ui| {
                    if let Some(target) =
                        self.0
                            .target_editor(ui, "test-target", "common.add_rule", None, |_| true)
                    {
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
            let mut editor = Editor(
                PathField {
                    candidates: Some(Ok(Vec::new())),
                    ..PathField::default()
                },
                None,
            );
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
        let entry = |name: &str, path: &str, suspendable| Candidate {
            info: ProcessCandidateInfo {
                name: name.into(),
                image_path: path.into(),
                has_control_access: true,
                has_suspendable_instance: suspendable,
            },
            icon: None,
        };

        struct Editor {
            field: PathField,
            opened: bool,
            added: Option<ExecutableSelector>,
        }

        impl App for Editor {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if !self.opened {
                    ui.open_dialog(ADD_RULE_DIALOG);
                    self.opened = true;
                }
                if let Some(path) =
                    self.field
                        .add_rule_dialog(ui, false, "common.add_rule", None, |target| {
                            target
                                .exact_path()
                                .is_none_or(|path| Path::new(path).is_absolute())
                        })
                {
                    self.added = Some(path);
                }
            }
        }

        for by_name in [false, true] {
            let mut editor = Editor {
                field: PathField {
                    suspendable_only: true,
                    candidates: Some(Ok(vec![
                        entry("service.exe", r"C:\Programs\service.exe", false),
                        entry("writable.exe", AVAILABLE, true),
                        entry("another.exe", r"C:\Other\another.exe", true),
                    ])),
                    ..PathField::default()
                },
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
            let (field, _) = picker_node(&context, Role::TextInput, &query_label);
            let query = if by_name { "WRIT" } else { "pRoGraMS" };
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: field,
                data: Some(ActionData::Value(query.into())),
            }));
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
            assert!(
                !picker_node(&context, Role::Button, &t!("common.preview_matches"))
                    .1
                    .is_disabled()
            );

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
}
