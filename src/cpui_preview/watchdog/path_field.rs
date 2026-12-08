use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use cpui::{Align, Bitmap, FileDialog, IconName, Key, Place, Rect, Response, Side, Ui};
use rust_i18n::t;

use crate::{
    application::process_rules::{exact_path_input, picked_path_input},
    config::{ExecutableSelector, ProcessGuardSettings},
    control::instance_limits::validate_path,
    cpui_preview::process_list::executable_icon,
    cpui_preview::settings_pages::setting_row,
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
const FIELD_WIDTH: u32 = 460;
const OPTION_HEIGHT: f32 = 40.0;
const MENU_MAX_LIST_HEIGHT: f32 = 240.0;
const PREVIEW_ROW_HEIGHT: f32 = 44.0;

#[derive(Default)]
pub(in crate::cpui_preview) struct PathField {
    pub(in crate::cpui_preview) text: String,
    pub(super) suspendable_only: bool,
    by_name: bool,
    name: String,
    show_matches: bool,
    preview: MatchPreview,
    focused: bool,
    open: bool,
    selected: Option<usize>,
    candidates: Option<Result<Vec<Candidate>, String>>,
    job: Job<Vec<Candidate>>,
    invalid_unicode: bool,
}

struct Candidate {
    info: ProcessCandidateInfo,
    icon: Option<Bitmap>,
}

enum Selection {
    Path(String),
    Browse,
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
        let match_by = t!("common.match_by");
        setting_row(ui, &match_by, None, |ui| {
            ui.select(
                &mut self.by_name,
                &[
                    (false, t!("common.executable_path")),
                    (true, t!("common.executable_name")),
                ],
            )
            .aria_label(&match_by)
            .w(216);
        });
        ui.separator();
        let (target, submitted) = if self.by_name {
            self.open = false;
            self.focused = false;
            self.selected = None;
            let name_label = t!("common.executable_name");
            let input = ui.row().w_fill().max_w(FIELD_WIDTH).children(|ui| {
                ui.text_input(&mut self.name)
                    .aria_label(&name_label)
                    .placeholder(&name_label)
                    .icon(IconName::Search)
                    .w_fill()
                    .clearable()
                    .response()
            });
            (
                ExecutableSelector::from_name(self.name.trim()).filter(valid),
                input.submitted(),
            )
        } else {
            self.path_input(ui, guard, |path| valid(&path.into()))
        };
        let selector = if self.by_name {
            ExecutableSelector::from_name(self.name.trim())
        } else {
            let path = exact_path_input(&self.text);
            let target = ExecutableSelector::from(path);
            target.is_configured().then_some(target)
        };
        ui.row()
            .w_fill()
            .max_w(FIELD_WIDTH)
            .gap(8)
            .items_center()
            .children(|ui| {
                if self.by_name {
                    ui.text(t!("common.executable_name_rule_scope"))
                        .text_sm()
                        .muted();
                }
                let preview = if self.show_matches {
                    "common.hide_matches"
                } else {
                    "common.preview_matches"
                };
                if ui
                    .button(t!(preview))
                    .outline()
                    .disabled(selector.is_none() && !self.show_matches)
                    .clicked()
                {
                    self.show_matches = !self.show_matches;
                    if self.show_matches {
                        self.preview.refresh();
                    }
                }
            });
        if self.show_matches {
            if let Some(selector) = selector.as_ref() {
                self.preview.view(ui, selector);
            }
        }
        (target, submitted)
    }

    fn path_input(
        &mut self,
        ui: &mut Ui<'_>,
        guard: Option<&ProcessGuardSettings>,
        valid: impl Fn(&str) -> bool,
    ) -> (Option<ExecutableSelector>, bool) {
        if let Some(result) = self.job.take() {
            self.candidates = Some(result);
            self.selected = None;
        }
        if let Some([path]) = ui.file_dialog_result(BROWSE) {
            if let Some(path) = path.to_str() {
                self.text = picked_path_input(path.to_owned());
                self.invalid_unicode = false;
            } else {
                self.invalid_unicode = true;
            }
        }
        let (input, field) = ui
            .row()
            .w_fill()
            .max_w(FIELD_WIDTH)
            .children_with_response(|ui| {
                let label = t!("common.search_running_apps");
                ui.text_input(&mut self.text)
                    .aria_label(&label)
                    .placeholder(&label)
                    .icon(IconName::Search)
                    .w_fill()
                    .clearable()
                    .response()
            });
        if input.changed() {
            self.invalid_unicode = false;
            self.selected = None;
        }
        let submitted = input.submitted() && self.selected.is_none();
        let anchor = field.rect();
        let field_pressed = field.pressed() && field.hovered() && ui.input().pressed;
        if !self.open
            && anchor.w > 0.0
            && (field_pressed
                || (input.focused()
                    && (!self.focused || input.changed() || ui.key_pressed_on(&input, Key::Down))))
        {
            self.open = true;
            self.selected = None;
            self.start_search(ui, guard.cloned());
        }
        self.focused = input.focused();
        if self.open {
            self.search(ui, &input, anchor, guard, &valid);
        }
        if self.invalid_unicode {
            ui.alert(t!("common.unsupported_unicode_path")).danger();
        }
        let path = exact_path_input(&self.text);
        if path.contains(['\\', '/', ':']) && validate_path(path).is_err() {
            ui.text(t!("common.executable_path_format_hint")).muted();
        }
        let blocked = self.suspendable_only
            && guard.is_none_or(|guard| guard.is_enabled(path))
            && self.unavailable(path);
        let target = (!self.invalid_unicode && !blocked && valid(path))
            .then(|| normalize_path_slashes(path).into_owned().into());
        (target, submitted)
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

    fn start_search(&mut self, ui: &Ui<'_>, guard: Option<ProcessGuardSettings>) {
        if self.job.pending() {
            return;
        }
        let mut icons: HashMap<_, _> = self
            .candidates
            .take()
            .and_then(Result::ok)
            .unwrap_or_default()
            .into_iter()
            .map(|candidate| (candidate.info.image_path, candidate.icon))
            .collect();
        if let Err(error) = self.job.start(ui, move || {
            let mut candidates = list_process_candidates(|name| {
                guard.as_ref().is_some_and(|guard| !guard.is_enabled(name))
            })?;
            candidates.sort_by_cached_key(|candidate| {
                (candidate.name.to_lowercase(), candidate.image_path.clone())
            });
            Ok(candidates
                .into_iter()
                .map(|info| {
                    let icon = icons
                        .remove(&info.image_path)
                        .unwrap_or_else(|| executable_icon(&info.image_path));
                    Candidate { info, icon }
                })
                .collect())
        }) {
            self.candidates = Some(Err(error));
        }
    }

    fn search(
        &mut self,
        ui: &mut Ui<'_>,
        input: &Response,
        anchor: Rect,
        guard: Option<&ProcessGuardSettings>,
        valid: &impl Fn(&str) -> bool,
    ) {
        let (width, height) = ui.window_size();
        if anchor.w <= 0.0
            || anchor.bottom() <= 0.0
            || anchor.y >= height
            || ui.key_pressed(Key::Tab)
            || (ui.input().preedit.is_empty() && ui.key_pressed(Key::Escape))
        {
            self.open = false;
            self.selected = None;
            return;
        }
        let query = exact_path_input(&self.text).trim().to_lowercase();
        let choices: Vec<_> = self
            .candidates
            .iter()
            .filter_map(|result| result.as_ref().ok())
            .flatten()
            .filter_map(|candidate| {
                let info = &candidate.info;
                let path = info.image_path.to_str()?;
                let guard_off = guard.is_some_and(|guard| !guard.is_enabled(path));
                if guard.is_some_and(|guard| guard.excludes(path))
                    || (!info.has_control_access && !guard_off)
                    || (!query.is_empty()
                        && !info.name.to_lowercase().contains(&query)
                        && !path.to_lowercase().contains(&query))
                {
                    return None;
                }
                let available = valid(path)
                    && (!self.suspendable_only || guard_off || info.has_suspendable_instance);
                (available || self.suspendable_only).then_some((candidate, path, available))
            })
            .collect();
        let browse_index = choices.len();
        let mut moved = false;
        let mut selection = None;
        if ui.input().preedit.is_empty() && !ui.input().command && !ui.input().shift {
            for key in [Key::Up, Key::Down] {
                if ui.key_pressed_on(input, key) {
                    let available: Vec<_> = choices
                        .iter()
                        .enumerate()
                        .filter_map(|(index, (_, _, available))| available.then_some(index))
                        .chain(std::iter::once(browse_index))
                        .collect();
                    let current = self
                        .selected
                        .and_then(|index| available.iter().position(|&choice| choice == index));
                    let next = if key == Key::Down {
                        current.map_or(0, |index| (index + 1) % available.len())
                    } else {
                        current.map_or(available.len() - 1, |index| {
                            (index + available.len() - 1) % available.len()
                        })
                    };
                    self.selected = Some(available[next]);
                    moved = true;
                }
            }
            if ui.key_pressed_on(input, Key::Enter) {
                selection = self.selected.and_then(|index| {
                    if index == browse_index {
                        Some(Selection::Browse)
                    } else {
                        choices.get(index).and_then(|(_, path, available)| {
                            available.then(|| Selection::Path((*path).to_owned()))
                        })
                    }
                });
            }
        }

        let list_height = (anchor.y - 58.0)
            .clamp(40.0, MENU_MAX_LIST_HEIGHT)
            .min(choices.len() as f32 * OPTION_HEIGHT);
        let ((clicked, browse), panel) = ui
            .overlay(Place::Anchored {
                anchor,
                side: Side::Top,
                align: Align::Start,
            })
            .w(anchor.w.min(width - 8.0))
            .p(4)
            .gap(4)
            .bg_surface()
            .bordered()
            .rounded_md()
            .children_with_response(|ui| {
                let mut clicked = None;
                match &self.candidates {
                    None => {
                        ui.text(t!("common.loading")).text_sm().muted();
                    }
                    Some(Err(error)) => {
                        ui.text(error).text_sm().muted();
                    }
                    Some(Ok(_)) if choices.is_empty() => {
                        ui.text(t!("process_list.no_filter_matches"))
                            .text_sm()
                            .muted();
                    }
                    Some(Ok(_)) => {
                        let list = ui
                            .list(choices.len())
                            .row_height(OPTION_HEIGHT)
                            .h(list_height)
                            .show(|ui, index| {
                                let (candidate, path, available) = choices[index];
                                if ui.key(path, |ui| {
                                    option(
                                        ui,
                                        candidate,
                                        path,
                                        available,
                                        self.selected == Some(index),
                                    )
                                }) {
                                    clicked = Some(Selection::Path(path.to_owned()));
                                }
                            });
                        if input.changed() || moved {
                            ui.scroll_to_row(
                                &list,
                                self.selected.unwrap_or(0).min(choices.len() - 1),
                            );
                        }
                    }
                }
                let browse = ui
                    .button(t!("common.browse_local_executable"))
                    .icon(IconName::FolderOpen)
                    .when(self.selected != Some(browse_index), |button| button.ghost())
                    .small()
                    .w_fill()
                    .clicked();
                (clicked, browse)
            });
        if let Some(selection) = selection
            .or(clicked)
            .or(browse.then_some(Selection::Browse))
        {
            self.open = false;
            self.selected = None;
            ui.request_repaint();
            match selection {
                Selection::Path(path) => {
                    self.text = picked_path_input(path);
                    self.invalid_unicode = false;
                    self.focused = true;
                    ui.focus(input);
                }
                Selection::Browse => ui.show_file_dialog(
                    BROWSE,
                    FileDialog::open_file()
                        .title(t!("common.select_executable"))
                        .filter(t!("common.executable_files"), &["exe"]),
                ),
            }
        } else if ui.input().pressed
            && !ui
                .pointer()
                .is_some_and(|(x, y)| anchor.contains(x, y) || panel.rect().contains(x, y))
        {
            self.open = false;
            self.selected = None;
            ui.request_repaint();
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
pub(in crate::cpui_preview) struct MatchPreview {
    job: Job<(ExecutableSelector, PreviewResult)>,
    result: Option<(ExecutableSelector, PreviewResult)>,
}

impl MatchPreview {
    fn refresh(&mut self) {
        self.result = None;
    }

    pub(in crate::cpui_preview) fn view(&mut self, ui: &mut Ui<'_>, selector: &ExecutableSelector) {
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
                let height = (matches.len() as f32 * PREVIEW_ROW_HEIGHT).min(200.0);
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
    use cpui::{accesskit::Role, App, Context, Offscreen, Theme};

    #[test]
    fn target_modes_keep_input_and_action_alignment() {
        #[derive(Default)]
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
            let mut editor = Editor::default();
            let bounds = |context: &Context, role, label: &str| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find(|(_, node)| node.role() == role && node.label() == Some(label))
                    .and_then(|(_, node)| node.bounds())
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
            assert_eq!(
                bounds(&context, Role::TextInput, &t!("common.executable_name")),
                path_bounds
            );
            let name_add_bounds = bounds(&context, Role::Button, &add);
            assert_eq!(name_add_bounds.x0, add_bounds.x0);
            assert_eq!(name_add_bounds.x1, add_bounds.x1);
            assert_eq!(name_add_bounds.height(), add_bounds.height());
            context.input.pointer = Some((add_bounds.x0 as f32 + 5.0, add_bounds.y0 as f32 + 5.0));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut editor);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut editor);
            assert_eq!(editor.1.as_ref(), Some(&pattern));
        }
    }

    #[test]
    fn running_apps_search_filters_paths_and_skips_unavailable_options() {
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
                                .is_some_and(|path| Path::new(path).is_absolute())
                        })
                {
                    self.added = Some(path);
                }
            }
        }

        let (_sender, pending) = std::sync::mpsc::channel();
        let mut editor = Editor {
            field: PathField {
                suspendable_only: true,
                candidates: Some(Ok(vec![
                    entry("service.exe", r"C:\Programs\service.exe", false),
                    entry("writable.exe", AVAILABLE, true),
                    entry("another.exe", r"C:\Other\another.exe", true),
                ])),
                job: Job(Some(pending)),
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
        let bounds = |context: &Context, role: Role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .expect("visible picker control")
        };
        let click = |context: &mut Context, surface: &mut Offscreen, editor: &mut Editor, point| {
            context.input.pointer = Some(point);
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(surface, editor);
            (context.input.released, context.input.down) = (true, false);
            context.frame(surface, editor);
        };
        let input = bounds(&context, Role::TextInput, &t!("common.search_running_apps"));
        assert!(input.x1 - input.x0 >= 200.0, "{input:?}");
        click(
            &mut context,
            &mut surface,
            &mut editor,
            (input.x0 as f32 + 5.0, input.y0 as f32 + 5.0),
        );
        assert!(editor.field.open);

        context.input.text.push_str("pRoGraMS");
        context.frame(&mut surface, &mut editor);
        let tree = context.accessibility();
        assert!(tree
            .nodes
            .iter()
            .any(|(_, node)| { node.label() == Some("service.exe") && node.is_disabled() }));
        assert!(!tree
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("another.exe")));
        let browse = bounds(
            &context,
            Role::Button,
            &t!("common.browse_local_executable"),
        );
        assert!(
            browse.x0 < input.x0 && browse.x1 <= input.x1 + 32.0,
            "{browse:?}"
        );
        assert!(browse.y0 >= 0.0 && browse.y1 < input.y0, "{browse:?}");
        context.input.push_key(Key::Down);
        context.frame(&mut surface, &mut editor);
        context.input.push_key(Key::Enter);
        context.frame(&mut surface, &mut editor);
        assert_eq!(editor.field.text, AVAILABLE);
        assert!(!editor.field.open);
        assert!(editor.added.is_none());

        let input_point = (input.x0 as f32 + 5.0, input.y0 as f32 + 5.0);
        click(&mut context, &mut surface, &mut editor, input_point);
        let item = bounds(&context, Role::Button, "writable.exe");
        click(
            &mut context,
            &mut surface,
            &mut editor,
            (item.x0 as f32 + 5.0, item.y0 as f32 + 5.0),
        );
        assert_eq!(editor.field.text, AVAILABLE);
        assert!(!editor.field.open);
        assert!(editor.added.is_none());

        // A valid exact path can be confirmed even while its suggestions are open.
        click(&mut context, &mut surface, &mut editor, input_point);
        assert!(editor.field.open);
        surface.invalidate();
        context.frame(&mut surface, &mut editor);
        let add = bounds(&context, Role::Button, &t!("common.add_rule"));
        click(
            &mut context,
            &mut surface,
            &mut editor,
            (add.x0 as f32 + 5.0, add.y0 as f32 + 5.0),
        );
        assert_eq!(
            editor
                .added
                .as_ref()
                .and_then(ExecutableSelector::exact_path),
            Some(AVAILABLE)
        );

        assert!(!context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.role() == Role::Dialog));
    }
}
