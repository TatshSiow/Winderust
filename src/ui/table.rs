use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Reverse,
    collections::{HashMap, HashSet, VecDeque},
    fmt::Display,
    path::{Path, PathBuf},
    rc::Rc,
};

use cpui::{
    Align, Bitmap, IconName, Response, Sizing, Sort, SortDirection, TableColumn, TableRow, Ui,
};
use rust_i18n::t;

use super::{
    icons::{executable_icon, IconSize},
    job::Job,
    widgets::dialog_footer,
};
use crate::{
    application::diagnostics,
    config::{ExecutableSelector, PowerSourceProfile},
};

pub(super) fn rule_checkbox_column(label: &str, width: i32) -> TableColumn<'_> {
    TableColumn::new(label)
        .sortable()
        .w(width)
        .align(Align::Center)
}

pub(super) fn rule_enabled(ui: &mut Ui<'_>, enabled: &mut bool) {
    ui.checkbox(enabled, "").aria_label(t!("common.enable"));
}

pub(super) fn rule_notify(ui: &mut Ui<'_>, notify: &mut bool) {
    ui.checkbox(notify, "")
        .aria_label(t!("common.notify"))
        .tooltip(t!("common.notify_rule"));
}

pub(super) fn quick_edit_trigger(
    ui: &mut Ui<'_>,
    field: &str,
    target: &str,
    reading: &str,
) -> Response {
    ui.row().w_fill().overflow_hidden().children(|ui| {
        ui.button(reading)
            .small()
            .ghost()
            .w(Sizing::Percent(1.0))
            .aria_label(format!("{field} · {target} · {reading}"))
            .response()
    })
}

pub(super) fn quick_edit_popover<'a, T>(
    ui: &mut Ui<'a>,
    trigger: &Response,
    edit: impl FnOnce(&mut Ui<'a>) -> Option<T>,
) -> Option<T> {
    ui.popover(trigger)
        .align(Align::End)
        .w(300)
        .children(|ui| {
            let session = ui.local_mut(
                "quick-edit-session",
                || 0_u64,
                |session| {
                    // CPUI keeps the previous draft alive while the popup fades out.
                    if trigger.clicked() {
                        *session = session.wrapping_add(1);
                    }
                    *session
                },
            );
            let value = ui.key(session, edit);
            let (cancel, done) = dialog_footer(ui, |ui| {
                let cancel = ui.button(t!("common.cancel")).clicked();
                let done = ui
                    .button(t!("common.done"))
                    .primary()
                    .disabled(value.is_none())
                    .clicked();
                (cancel, done)
            });
            if cancel || done {
                ui.close_popover();
                ui.focus(trigger);
                ui.request_repaint();
            }
            done.then_some(value).flatten()
        })
        .flatten()
}

pub(super) fn rule_remove(ui: &mut Ui<'_>) -> bool {
    let label = t!("common.remove");
    ui.button("")
        .icon(IconName::Trash)
        .icon_only()
        .ghost()
        .small()
        .aria_label(&label)
        .tooltip(&label)
        .clicked()
}

pub(super) fn rule_actions(ui: &mut Ui<'_>) -> (bool, bool) {
    ui.row()
        .gap(4)
        .items_center()
        .children(|ui| (edit_button(ui, &t!("common.edit")), rule_remove(ui)))
}

fn edit_button(ui: &mut Ui<'_>, label: &str) -> bool {
    ui.button(label)
        .icon(IconName::Edit)
        .icon_only()
        .ghost()
        .small()
        .tooltip(label)
        .clicked()
}

pub(super) const RULE_ICON_SIZE: i32 = 18;

pub(super) fn rule_target(ui: &mut Ui<'_>, target: &ExecutableSelector) {
    rule_target_with_icon(ui, target, generic_rule_icon);
}

fn generic_rule_icon(ui: &mut Ui<'_>) {
    ui.icon(IconName::FloatingWindow).size(RULE_ICON_SIZE);
}

fn rule_target_with_icon(
    ui: &mut Ui<'_>,
    target: &ExecutableSelector,
    icon: impl FnOnce(&mut Ui<'_>),
) {
    let exact_path = target.exact_path();
    let name = rule_target_name(target);
    let detail = if let Some(path) = exact_path {
        (name != path).then_some(Cow::Borrowed(path))
    } else {
        Some(t!("common.any_path"))
    };
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        icon(ui);
        ui.column().w_fill().gap(2).children(|ui| {
            ui.text(name).truncate().tooltip(name);
            if let Some(detail) = detail {
                ui.text(&detail)
                    .text_sm()
                    .muted()
                    .truncate()
                    .when(exact_path.is_some(), |text| text.tooltip(&detail));
            }
        });
    });
}

fn rule_target_name(target: &ExecutableSelector) -> &str {
    target
        .exact_path()
        .and_then(|path| Path::new(path).file_name()?.to_str())
        .unwrap_or_else(|| target.value())
}

// Two alternate sizes for a typical viewport, at most 768 KiB of RGBA per view.
const ALTERNATE_ICON_LIMIT: usize = 48;

#[derive(Default)]
pub(super) struct ExecutableIcons {
    by_path: HashMap<PathBuf, CachedIcon>,
    alternates: VecDeque<(PathBuf, Bitmap)>,
    queued: Vec<PathBuf>,
    load: Job<Vec<(PathBuf, Option<Bitmap>)>>,
    size: IconSize,
}

#[derive(Default)]
struct CachedIcon {
    image: Option<Bitmap>,
    // A failed resize keeps the last usable image without retrying every frame.
    requested: Option<IconSize>,
}

impl ExecutableIcons {
    pub(super) fn poll(&mut self, scale: f32, logical: i32) {
        self.size = IconSize::for_scale(logical, scale);
        match self.load.take() {
            Some(Ok(icons)) => {
                for (path, icon) in icons {
                    let Some(cached) = self.by_path.get_mut(&path) else {
                        continue;
                    };
                    if let Some(image) = icon {
                        cached.requested = None;
                        if image.size().0 == self.size.edge() {
                            if let Some(previous) = cached.image.replace(image) {
                                if self.alternates.len() == ALTERNATE_ICON_LIMIT {
                                    self.alternates.pop_front();
                                }
                                self.alternates.push_back((path, previous));
                            }
                        } else if cached.image.is_none() {
                            // The first load crossed a scale boundary. Let visible rows ask again.
                            self.by_path.remove(&path);
                        }
                    }
                }
            }
            Some(Err(error)) => diagnostics::error("ui.app_icons.load_failed", &error),
            None => {}
        }
    }

    pub(super) fn start_queued(&mut self, ui: &Ui<'_>) {
        if self.queued.is_empty() || self.load.pending() {
            return;
        }
        let paths = std::mem::take(&mut self.queued);
        let size = self.size;
        if let Err(error) = self.load.start(ui, move || {
            Ok(paths
                .into_iter()
                .map(|path| {
                    let icon = executable_icon(&path, size);
                    (path, icon)
                })
                .collect())
        }) {
            diagnostics::error("ui.app_icons.start_failed", &error);
        }
    }

    pub(super) fn retain_paths<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) {
        if !self.is_empty() {
            let paths: HashSet<_> = paths.collect();
            self.retain(|path| paths.contains(path));
        }
    }

    pub(super) fn retain(&mut self, mut is_present: impl FnMut(&Path) -> bool) {
        let before = self.by_path.len();
        self.by_path.retain(|path, _| is_present(path));
        if self.by_path.len() != before {
            self.alternates
                .retain(|(path, _)| self.by_path.contains_key(path));
        }
        self.queued.retain(|path| self.by_path.contains_key(path));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    pub(super) fn cached(&self, path: &Path) -> Option<&Bitmap> {
        self.by_path.get(path)?.image.as_ref()
    }

    #[cfg(test)]
    pub(super) fn seed_load(&mut self, load: Job<Vec<(PathBuf, Option<Bitmap>)>>) {
        self.load = load;
    }

    #[cfg(test)]
    pub(super) fn seed(&mut self, path: PathBuf, image: Option<Bitmap>) {
        self.by_path.insert(
            path,
            CachedIcon {
                image,
                requested: None,
            },
        );
    }

    pub(super) fn get(&mut self, path: &Path) -> Option<&Bitmap> {
        if !path.is_absolute() {
            return None;
        }
        // A running batch wakes the view on completion. Defer new work until then
        // so a removed and reappearing path cannot accept the retired result.
        if self.load.pending() {
            return self.cached(path);
        }
        if !self.by_path.contains_key(path) {
            // Record missing and in-flight paths so repainting never repeats a failed lookup.
            self.by_path
                .insert(path.to_path_buf(), CachedIcon::default());
            self.queued.push(path.to_path_buf());
            return None;
        }
        let cached = self.by_path.get_mut(path)?;
        let image = cached.image.as_mut()?;
        if image.size().0 != self.size.edge() && cached.requested != Some(self.size) {
            if let Some((_, alternate)) = self
                .alternates
                .iter_mut()
                .find(|(key, bitmap)| bitmap.size().0 == self.size.edge() && key == path)
            {
                std::mem::swap(image, alternate);
            } else {
                cached.requested = Some(self.size);
                self.queued.push(path.to_path_buf());
            }
        }
        Some(image)
    }

    fn bitmap(&mut self, target: &ExecutableSelector) -> Option<&Bitmap> {
        self.get(Path::new(target.exact_path()?.trim_start()))
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, target: &ExecutableSelector) {
        if let Some(icon) = self.bitmap(target) {
            ui.image(icon).size(RULE_ICON_SIZE, RULE_ICON_SIZE);
        } else {
            generic_rule_icon(ui);
        }
    }

    pub(super) fn target(&mut self, ui: &mut Ui<'_>, target: &ExecutableSelector) {
        rule_target_with_icon(ui, target, |ui| self.view(ui, target));
    }
}

pub(super) const SCROLLBAR_GUTTER: i32 = 10;

pub(super) struct RuleQuery<'a> {
    text: &'a str,
    pub(super) source_index: usize,
}

impl RuleQuery<'_> {
    pub(super) fn matches(&self, text: &str) -> bool {
        if text.is_ascii() && self.text.is_ascii() {
            text.as_bytes()
                .windows(self.text.len())
                .any(|part| part.eq_ignore_ascii_case(self.text.as_bytes()))
        } else {
            text.to_lowercase().contains(self.text)
        }
    }
}

pub(super) struct TableRows {
    search: Option<String>,
    indices: Option<Vec<usize>>,
    count: usize,
    sort: Option<Sort>,
    editing_rules: bool,
    order: Option<Rc<[usize]>>,
}

struct RuleOrder {
    sort: Sort,
    matches: Option<Vec<usize>>,
    count: usize,
    indices: Rc<[usize]>,
}

impl TableRows {
    pub(super) fn all(count: usize) -> Self {
        Self {
            search: None,
            indices: None,
            count,
            sort: None,
            editing_rules: false,
            order: None,
        }
    }

    pub(super) fn sorted<K: Ord>(
        mut self,
        ui: &mut Ui<'_>,
        mut key: impl FnMut(usize, usize) -> K,
    ) -> Self {
        self.sort = ui.local("table-sort", || None);
        if let Some(sort) = self.sort {
            if self.editing_rules {
                // CPUI scopes focused controls to row positions. Keep those positions
                // stable while users edit sort keys or a rule's live status changes.
                self.order = Some(ui.local_mut(
                    "rule-order",
                    || None::<RuleOrder>,
                    |cached| {
                        if let Some(order) = cached.as_ref().filter(|order| {
                            order.sort == sort
                                && order.count == self.count
                                && order.matches == self.indices
                        }) {
                            return Rc::clone(&order.indices);
                        }
                        let indices = Rc::from(self.sorted_indices(sort, &mut key));
                        *cached = Some(RuleOrder {
                            sort,
                            matches: self.indices.clone(),
                            count: self.count,
                            indices: Rc::clone(&indices),
                        });
                        indices
                    },
                ));
            } else {
                self.indices = Some(self.sorted_indices(sort, key));
            }
        }
        self
    }

    fn sorted_indices<K: Ord>(
        &self,
        sort: Sort,
        mut key: impl FnMut(usize, usize) -> K,
    ) -> Vec<usize> {
        let mut indices = self
            .indices
            .clone()
            .unwrap_or_else(|| (0..self.count).collect());
        if sort.direction == SortDirection::Ascending {
            indices.sort_by_cached_key(|&index| key(index, sort.column));
        } else {
            indices.sort_by_cached_key(|&index| Reverse(key(index, sort.column)));
        }
        indices
    }

    pub(super) fn index(&self, visible: usize) -> usize {
        self.order
            .as_deref()
            .or(self.indices.as_deref())
            .map_or(visible, |indices| indices[visible])
    }

    pub(super) fn sort(&self) -> Option<Sort> {
        self.sort
    }

    pub(super) fn remember_sort(&self, ui: &mut Ui<'_>, sort: Option<Sort>) {
        if sort != self.sort {
            ui.local_mut("table-sort", || None::<Sort>, |current| *current = sort);
            if self.editing_rules {
                clear_rule_order(ui);
            }
            ui.request_repaint();
        }
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TableSortKey {
    Empty,
    Number(u128),
    Numbers(u64, u64, u64),
    Text(String),
}

impl TableSortKey {
    pub(super) fn target(selector: &ExecutableSelector) -> Self {
        Self::text(rule_target_name(selector))
    }

    pub(super) fn text(value: impl AsRef<str>) -> Self {
        Self::Text(value.as_ref().to_lowercase())
    }

    pub(super) fn number(value: impl Into<u128>) -> Self {
        Self::Number(value.into())
    }
}

fn clear_rule_order(ui: &mut Ui<'_>) {
    ui.local_mut("rule-order", || None::<RuleOrder>, |order| *order = None);
}

pub(super) fn sync_rule_profile(ui: &mut Ui<'_>, profile: PowerSourceProfile) {
    let previous = ui.local_mut(
        "rule-profile",
        || profile,
        |last| std::mem::replace(last, profile),
    );
    if previous != profile {
        clear_rule_order(ui);
    }
}

pub(super) fn clear_rule_sort(ui: &mut Ui<'_>) {
    ui.local_mut("table-sort", || None::<Sort>, |sort| *sort = None);
    clear_rule_order(ui);
    ui.request_repaint();
}

pub(super) fn rule_toolbar<T>(
    ui: &mut Ui<'_>,
    rules: &[T],
    matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
) -> (TableRows, bool) {
    let (rows, (), add) = rule_toolbar_with_action(ui, rules, matches, |_| ());
    (rows, add)
}

pub(super) fn rule_toolbar_with_action<T, A>(
    ui: &mut Ui<'_>,
    rules: &[T],
    matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
    action: impl FnOnce(&mut Ui<'_>) -> A,
) -> (TableRows, A, bool) {
    rule_toolbar_with_query(ui, rules, matches, action, None)
}

pub(super) fn rule_toolbar_with_query<T, A>(
    ui: &mut Ui<'_>,
    rules: &[T],
    matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
    action: impl FnOnce(&mut Ui<'_>) -> A,
    query: Option<&str>,
) -> (TableRows, A, bool) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        if let Some(query) = query {
            ui.local_mut("rule-search", String::new, |text| query.clone_into(text));
        }
        let rows = table_search(ui, &t!("common.search_rules"), rules, matches);
        ui.spacer();
        let action = action(ui);
        let add = ui.button(t!("common.add_rule")).primary().clicked();
        (rows, action, add)
    })
}

pub(super) fn table_search<T>(
    ui: &mut Ui<'_>,
    label: &str,
    rules: &[T],
    mut matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
) -> TableRows {
    let mut search = ui.local("rule-search", String::new);
    let empty = rules.is_empty();
    let reset = empty && !search.is_empty();
    if reset {
        search.clear();
    }
    let changed = ui.column().w_fill().max_w(280).children(|ui| {
        ui.text_input(&mut search)
            .aria_label(label)
            .placeholder(label)
            .w_fill()
            .clearable()
            .disabled(empty)
            .changed()
    });
    if changed || reset {
        ui.local_mut("rule-search", String::new, |text| text.clone_from(&search));
    }

    let text = search.trim();
    if text.is_empty() {
        return TableRows {
            editing_rules: true,
            ..TableRows::all(rules.len())
        };
    }
    let text = text.to_lowercase();
    let indices: Vec<_> = rules
        .iter()
        .enumerate()
        .filter_map(|(source_index, rule)| {
            let query = RuleQuery {
                text: &text,
                source_index,
            };
            matches(&query, rule).then_some(source_index)
        })
        .collect();
    TableRows {
        search: Some(text),
        count: indices.len(),
        indices: Some(indices),
        editing_rules: true,
        ..TableRows::all(0)
    }
}

pub(super) fn table_fill_width(ui: &mut Ui<'_>, table_minimum: f32, column_minimum: f32) -> Sizing {
    // CPUI gives fill columns 40 px when they overflow. Keep wider text columns readable.
    if ui.available_width() < table_minimum {
        Sizing::Fixed(column_minimum)
    } else {
        Sizing::FILL
    }
}

pub(super) fn table_empty_state(ui: &mut Ui<'_>, row_height: f32, message: impl Display) {
    // Position the message under the header in viewport coordinates.
    ui.row()
        .w_fill()
        .px(12)
        .pt(row_height + 2.0)
        .min_h(2.0 * row_height + 2.0)
        .items_center()
        .justify_center()
        .children(|ui| {
            ui.text(message).muted();
        });
}

pub(super) fn fitted_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: TableRows,
    row_height: i32,
    mut render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    let mut sort = rows.sort();
    ui.table(columns, rows.count)
        .row_height(row_height)
        .sort(&mut sort)
        .scrollbar_gutter()
        .show(|row, index| render(row, rows.index(index)));
    rows.remember_sort(ui, sort);
}

pub(super) fn rule_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: TableRows,
    row_height: i32,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    let empty = if rows.search.is_some() {
        t!("common.no_matching_rules")
    } else {
        t!("common.no_custom_rules")
    };
    viewport_table(ui, columns, rows, row_height, &empty, render);
}

pub(super) fn viewport_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: TableRows,
    row_height: i32,
    empty: &str,
    mut render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    let search = rows.search.as_deref();
    let count = rows.count;
    let mut sort = rows.sort;

    // CPUI uses one header row and 3 px for the frame and separator.
    ui.key(search, |ui| {
        ui.stack()
            .w_fill()
            .h_fill()
            .min_h(2 * row_height + 3 + SCROLLBAR_GUTTER)
            .children(|ui| {
                ui.table(columns, count)
                    .row_height(row_height)
                    .h_fill()
                    .sort(&mut sort)
                    .scrollbar_gutter()
                    .show(|row, visible_index| render(row, rows.index(visible_index)));
                if count == 0 {
                    table_empty_state(ui, row_height as f32, empty);
                }
            });
    });
    rows.remember_sort(ui, sort);
}

pub(super) enum PresetAction {
    Add,
    PreviewBuiltIn(usize),
    PreviewCustom(usize),
    Edit(usize),
    Remove(usize),
}

pub(super) fn preset_table(
    ui: &mut Ui<'_>,
    built_in: &[(&str, Option<&str>)],
    custom: &[&str],
    can_add: bool,
) -> Option<PresetAction> {
    let names: Vec<_> = built_in
        .iter()
        .map(|(name, _)| *name)
        .chain(custom.iter().copied())
        .collect();
    let name = t!("common.preset_name");
    let kind = t!("common.preset_type");
    let actions = t!("common.actions");
    let built_in_label = t!("common.built_in");
    let custom_label = t!("common.custom");
    let columns = [
        TableColumn::new(&name).sortable(),
        TableColumn::new(&kind).w(74).sortable(),
        TableColumn::new(&actions).w(82).align(Align::Center),
    ];
    ui.column().w_fill().h_fill().gap(8).children(|ui| {
        let (mut rows, add) = ui.row().w_fill().gap(8).items_center().children(|ui| {
            let rows = table_search(ui, &t!("common.search_presets"), &names, |query, name| {
                query.matches(name)
            });
            ui.spacer();
            let add = ui
                .button(t!("common.add_preset"))
                .primary()
                .icon(IconName::Plus)
                .disabled(!can_add)
                .clicked();
            (rows, add)
        });
        rows.editing_rules = false;
        let source = |index| {
            if index < built_in.len() {
                &built_in_label
            } else {
                &custom_label
            }
        };
        let rows = rows.sorted(ui, |index, column| {
            TableSortKey::text(if column == 0 {
                names[index]
            } else {
                source(index)
            })
        });
        let empty = if rows.search.is_some() {
            t!("common.no_matching_presets")
        } else {
            t!("common.no_presets")
        };
        let mut action = add.then_some(PresetAction::Add);
        viewport_table(ui, &columns, rows, 36, &empty, |row, index| {
            let name = names[index];
            let builtin = built_in.get(index);
            if row.cell(|ui| {
                ui.row().w_fill().overflow_hidden().children(|ui| {
                    ui.button(name)
                        .ghost()
                        .small()
                        .tooltip(builtin.and_then(|(_, help)| *help).unwrap_or(name))
                        .clicked()
                })
            }) {
                action = Some(if builtin.is_some() {
                    PresetAction::PreviewBuiltIn(index)
                } else {
                    PresetAction::PreviewCustom(index - built_in.len())
                });
            }
            row.text(source(index)).muted();
            row.cell(|ui| {
                if builtin.is_some() {
                    return;
                }
                let index = index - built_in.len();
                ui.row().items_center().gap(4).children(|ui| {
                    if edit_button(ui, &t!("common.edit_preset")) {
                        action = Some(PresetAction::Edit(index));
                    }
                    if rule_remove(ui) {
                        action = Some(PresetAction::Remove(index));
                    }
                });
            });
        });
        action
    })
}

pub(super) fn app_rule_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: TableRows,
    row_height: i32,
    mut render: impl FnMut(&mut TableRow<'_, 'a>, usize, &mut ExecutableIcons),
) {
    let cache = ui.local("app-rule-icons", || {
        Rc::new(RefCell::new(ExecutableIcons::default()))
    });
    let mut icons = cache.borrow_mut();
    icons.poll(ui.scale_factor(), RULE_ICON_SIZE);
    rule_table(ui, columns, rows, row_height, |row, index| {
        render(row, index, &mut icons);
    });
    icons.start_queued(ui);
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
    };
    use cpui_test::{Harness, Setup};

    #[test]
    fn preset_table_keeps_actions_inside_the_narrow_panel_and_targets_filtered_rows() {
        struct Presets(Option<PresetAction>);
        impl App for Presets {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if let Some(action) =
                    preset_table(ui, &[("Balanced", None)], &["Saved Z", "Saved A"], true)
                {
                    self.0 = Some(action);
                }
            }
        }

        let mut app = Presets(None);
        let mut surface = Offscreen::new(256.0, 290.0, 1.0).expect("preset panel surface");
        let mut context = Context::new(Theme::dark());
        context.frame(&mut surface, &mut app);
        let control = |context: &Context, role, label: &str| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role && node.label() == Some(label))
                .unwrap_or_else(|| panic!("missing {role:?} {label}"))
        };
        let search = t!("common.search_presets");
        let (search_id, field) = control(&context, Role::TextInput, &search);
        let (_, add) = control(&context, Role::Button, &t!("common.add_preset"));
        let (_, remove) = control(&context, Role::Button, &t!("common.remove"));
        assert!(field.bounds().unwrap().x1 <= add.bounds().unwrap().x0);
        assert!(add.bounds().unwrap().x1 <= 256.0);
        assert!(remove.bounds().unwrap().x1 <= 256.0);

        let filter = |context: &mut Context, value: &str| {
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: search_id,
                data: Some(ActionData::Value(value.into())),
            }));
        };
        filter(&mut context, "SAVED A");
        context.frame(&mut surface, &mut app);
        control(&context, Role::Button, "Saved A");
        assert!(!context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some("Saved Z")));
        let edit = control(&context, Role::Button, &t!("common.edit_preset")).0;
        assert!(context.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: edit,
            data: None,
        }));
        context.frame(&mut surface, &mut app);
        assert!(matches!(app.0, Some(PresetAction::Edit(1))));

        filter(&mut context, "Missing");
        context.frame(&mut surface, &mut app);
        control(&context, Role::ColumnHeader, &t!("common.preset_name"));
        assert!(context
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.value() == Some(t!("common.no_matching_presets").as_ref()) }));
    }

    #[test]
    fn sorting_filtered_rules_keeps_ties_and_edits_the_source_record() {
        struct Rules {
            apps: [(&'static str, bool); 4],
            profile: PowerSourceProfile,
        }

        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().children(|ui| {
                    sync_rule_profile(ui, self.profile);
                    let (rows, _) =
                        rule_toolbar(ui, &self.apps, |query, (name, _)| query.matches(name));
                    let rows = rows.sorted(ui, |index, _| TableSortKey::text(self.apps[index].0));
                    let columns = [
                        TableColumn::new("Application").sortable(),
                        TableColumn::new("Enabled").w(128),
                    ];
                    rule_table(ui, &columns, rows, 40, |row, index| {
                        let (name, enabled) = &mut self.apps[index];
                        row.text(*name);
                        row.cell(|ui| ui.checkbox(enabled, *name).changed());
                    });
                });
            }
        }

        let mut test = Harness::with(
            Setup::new()
                .size(480, 320)
                .theme(Theme::dark())
                .fonts(cpui::FontSet::default()),
            Rules {
                apps: ["Z app", "A app", "a APP", "hide"].map(|name| (name, false)),
                profile: PowerSourceProfile::PluggedIn,
            },
        );
        let search = test.get(Role::TextInput, &t!("common.search_rules"));
        assert!(test.ctx.accessibility_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: search.id,
            data: Some(ActionData::Value("app".into())),
        }));
        test.frame();
        let header = test.get(Role::ColumnHeader, "Application");
        assert!(header.node.bounds().is_some());
        let visible_names = |test: &Harness<Rules>| {
            test.all(Role::CheckBox)
                .into_iter()
                .map(|item| item.name().expect("rule name").to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(visible_names(&test), ["Z app", "A app", "a APP"]);
        let click_header = |test: &mut Harness<Rules>| {
            test.click_at(header.center());
            test.frame();
        };
        click_header(&mut test);
        assert_eq!(visible_names(&test), ["A app", "a APP", "Z app"]);
        let edited = test.get(Role::CheckBox, "a APP");
        assert!(test.ctx.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: edited.id,
            data: None,
        }));
        test.frame();
        assert_eq!(
            test.app.apps.map(|(_, enabled)| enabled),
            [false, false, true, false]
        );

        test.app.apps[1].0 = "Y app";
        test.frame();
        assert_eq!(visible_names(&test), ["Y app", "a APP", "Z app"]);

        test.app.profile = PowerSourceProfile::OnBattery;
        test.app.apps = ["M app", "Z app", "B app", "hide"].map(|name| (name, false));
        test.frame();
        assert_eq!(visible_names(&test), ["B app", "M app", "Z app"]);

        click_header(&mut test);
        assert_eq!(visible_names(&test), ["Z app", "M app", "B app"]);
        click_header(&mut test);
        assert_eq!(visible_names(&test), ["M app", "Z app", "B app"]);
    }

    #[test]
    fn rule_icon_cache_queues_each_absolute_path_once() {
        let mut icons = ExecutableIcons::default();
        let target = ExecutableSelector::from(r"C:\Apps\worker.exe");
        assert!(icons.bitmap(&target).is_none());
        assert!(icons.bitmap(&target).is_none());
        assert!(icons
            .bitmap(&ExecutableSelector::from("worker.exe"))
            .is_none());
        assert!(icons
            .bitmap(&ExecutableSelector::from_name("worker-*.exe").unwrap())
            .is_none());
        assert_eq!(icons.queued, [PathBuf::from(target.value())]);
        icons.retain(|_| false);
        assert!(icons.is_empty());
        assert!(icons.queued.is_empty());
    }

    #[test]
    fn pending_icons_follow_the_latest_display_without_replaying_retired_paths() {
        let path = Path::new(r"C:\Apps\visible.exe");
        let retired = Path::new(r"C:\Apps\retired.exe");
        let mut icons = ExecutableIcons::default();
        let bitmap = |n: u32| Bitmap::from_rgba(n, n, vec![255; (n * n * 4) as usize]);
        let dispatch = |icons: &mut ExecutableIcons| {
            assert!(!icons.load.pending());
            let (tx, rx) = std::sync::mpsc::channel();
            icons.load = Job::from_receiver(rx);
            (tx, std::mem::take(&mut icons.queued))
        };

        icons.poll(1.0, RULE_ICON_SIZE);
        assert!(icons.get(path).is_none());
        assert!(icons.get(retired).is_none());
        let (tx, batch) = dispatch(&mut icons);
        assert_eq!(batch, [path, retired]);
        icons.retain_paths([path].into_iter());
        icons.poll(2.0, RULE_ICON_SIZE);
        assert!(icons.get(retired).is_none());
        assert!(icons.get(path).is_none());
        assert!(icons.queued.is_empty());
        tx.send(Ok(batch.into_iter().map(|key| (key, bitmap(32))).collect()))
            .unwrap();
        icons.poll(2.0, RULE_ICON_SIZE);
        assert!(icons.is_empty());
        for _ in 0..2 {
            assert!(icons.get(path).is_none());
        }
        let (tx, batch) = dispatch(&mut icons);
        assert_eq!(batch, [path]);
        tx.send(Ok(vec![(path.into(), bitmap(48))])).unwrap();
        icons.poll(2.0, RULE_ICON_SIZE);
        assert_eq!(icons.get(path).unwrap().size(), (48, 48));
        assert!(icons.queued.is_empty());

        // Keep painting the last image. A return to the original monitor
        // before the replacement arrives needs no third load.
        icons.poll(3.0, RULE_ICON_SIZE);
        for _ in 0..2 {
            assert_eq!(icons.get(path).unwrap().size(), (48, 48));
        }
        let (tx, batch) = dispatch(&mut icons);
        assert_eq!(batch, [path]);
        tx.send(Ok(vec![(path.into(), bitmap(64))])).unwrap();
        icons.poll(2.25, RULE_ICON_SIZE);
        assert_eq!(icons.get(path).unwrap().size(), (48, 48));
        assert!(icons.queued.is_empty());
        icons.poll(3.0, RULE_ICON_SIZE);
        assert_eq!(icons.get(path).unwrap().size(), (48, 48));
        assert_eq!(icons.queued, [path]);
    }

    #[test]
    fn revisiting_display_sizes_reuses_only_live_images_within_the_view_budget() {
        let mut icons = ExecutableIcons::default();
        let paths: Vec<_> = (0..=ALTERNATE_ICON_LIMIT)
            .map(|index| PathBuf::from(format!(r"C:\Apps\{index}.exe")))
            .collect();
        let complete = |icons: &mut ExecutableIcons, scale| {
            let (tx, rx) = std::sync::mpsc::channel();
            icons.load = Job::from_receiver(rx);
            let n = icons.size.edge();
            let image = Bitmap::from_rgba(n, n, vec![255; (n * n * 4) as usize]);
            tx.send(Ok(icons
                .queued
                .drain(..)
                .map(|p| (p, image.clone()))
                .collect()))
                .unwrap();
            icons.poll(scale, RULE_ICON_SIZE);
        };
        for scale in [1.0, 2.0, 3.0] {
            icons.poll(scale, RULE_ICON_SIZE);
            for path in &paths {
                assert_eq!(icons.get(path).is_none(), scale == 1.0);
            }
            assert_eq!(icons.queued, paths);
            complete(&mut icons, scale);
            assert!(icons.alternates.len() <= ALTERNATE_ICON_LIMIT);
        }
        for scale in [2.0, 3.0, 2.0] {
            icons.poll(scale, RULE_ICON_SIZE);
            for path in &paths[1..] {
                assert_eq!(icons.get(path).unwrap().size().0, icons.size.edge());
            }
            assert!(icons.queued.is_empty());
        }
        assert_eq!(icons.get(&paths[0]).unwrap().size(), (64, 64));
        assert_eq!(icons.queued, paths[..1]);
        icons.retain(|_| false);
        assert!(icons.alternates.is_empty());
        assert!(icons.get(&paths[1]).is_none());
        assert_eq!(icons.queued, paths[1..2]);
    }

    #[test]
    fn failed_icon_requests_do_not_repeat_on_repaint_or_discard_a_usable_image() {
        let visible = Path::new(r"C:\Apps\visible.exe");
        let missing = Path::new(r"C:\Apps\missing.exe");
        let mut icons = ExecutableIcons::default();
        icons.seed(
            visible.into(),
            Bitmap::from_rgba(32, 32, vec![255; 32 * 32 * 4]),
        );
        icons.poll(2.0, RULE_ICON_SIZE);
        assert!(icons.get(visible).is_some());
        assert!(icons.get(missing).is_none());
        assert_eq!(icons.queued, [visible, missing]);
        let (tx, rx) = std::sync::mpsc::channel();
        icons.load = Job::from_receiver(rx);
        tx.send(Ok(icons
            .queued
            .drain(..)
            .map(|path| (path, None))
            .collect()))
            .unwrap();
        for scale in [2.0, 2.25, 1.0] {
            icons.poll(scale, RULE_ICON_SIZE);
            assert_eq!(icons.get(visible).unwrap().size(), (32, 32));
            assert!(icons.get(missing).is_none());
            assert!(icons.queued.is_empty());
        }
        icons.poll(3.0, RULE_ICON_SIZE);
        assert!(icons.get(missing).is_none());
        assert!(icons.get(visible).is_some());
        assert_eq!(icons.queued, [visible]);
    }

    #[test]
    fn app_rule_table_paints_cached_icons_only_for_matching_paths() {
        const PATH: &str = r"C:\Apps\worker.exe";
        const ICON_PIXEL: u32 = 0xffff_00ff;

        struct Rules {
            target: ExecutableSelector,
            icon: Option<Bitmap>,
        }

        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                app_rule_table(
                    ui,
                    &[TableColumn::new("Application")],
                    TableRows::all(1),
                    50,
                    |row, _, icons| {
                        icons.seed(PathBuf::from(PATH), self.icon.clone());
                        row.cell(|ui| icons.target(ui, &self.target));
                    },
                );
            }
        }

        let mut context = Context::new(Theme::dark());
        let mut surface = Offscreen::new(480.0, 280.0, 1.0).expect("app rule table surface");
        let mut rules = Rules {
            target: ExecutableSelector::from(PATH),
            icon: None,
        };
        for (icon, expected) in [
            (None, false),
            (
                Bitmap::from_rgba(32, 32, [255, 0, 255, 255].repeat(32 * 32)),
                true,
            ),
        ] {
            rules.icon = icon;
            surface.invalidate();
            assert!(context.frame(&mut surface, &mut rules).drawn);
            assert_eq!(surface.snapshot().pixels.contains(&ICON_PIXEL), expected);
        }

        rules.target = ExecutableSelector::from_name("worker*.exe").unwrap();
        surface.invalidate();
        assert!(context.frame(&mut surface, &mut rules).drawn);
        assert!(!surface.snapshot().pixels.contains(&ICON_PIXEL));
    }

    #[test]
    fn rule_table_preserves_layout_and_search_across_empty_states() {
        const APPS: [&str; 3] = ["HÉLPER.exe", "tool.exe", "héLPer-test.exe"];

        struct Rules(usize);
        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.column().w_fill().h_fill().gap(8).children(|ui| {
                    let (rows, _) =
                        rule_toolbar(ui, &APPS[..self.0], |query, app| query.matches(app));
                    rule_table(ui, &[TableColumn::new("App")], rows, 48, |row, index| {
                        row.text(APPS[index]);
                    });
                });
            }
        }

        let mut app = Rules(0);
        let mut context = Context::new(Theme::light());
        let mut surface = Offscreen::new(480.0, 300.0, 1.0).expect("compact rules surface");
        context.frame(&mut surface, &mut app);
        let layout = |context: &Context, search_disabled: bool| {
            let tree = context.accessibility();
            let control = |role, label: Option<&str>| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.role() == role && node.label() == label)
                    .map(|(_, node)| node)
                    .unwrap_or_else(|| panic!("missing {role:?} {label:?}"))
            };
            let search = control(Role::TextInput, Some(&t!("common.search_rules")));
            let add = control(Role::Button, Some(&t!("common.add_rule")));
            let header = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Label && node.value() == Some("App"))
                .map(|(_, node)| node)
                .expect("visible App header");
            let table = control(Role::Table, None);
            assert_eq!(search.is_disabled(), search_disabled);
            assert!(!add.is_disabled());
            [
                search.bounds(),
                add.bounds(),
                header.bounds(),
                table.bounds(),
            ]
        };
        let message = |context: &Context, key| {
            let text = t!(key);
            let tree = context.accessibility();
            let bounds = |role, value: Option<&str>| {
                tree.nodes
                    .iter()
                    .find(|(_, node)| node.role() == role && node.value() == value)
                    .and_then(|(_, node)| node.bounds())
                    .expect("visible empty state and table")
            };
            let label = bounds(Role::Label, Some(&text));
            let table = bounds(Role::Table, None);
            assert!(label.y0 >= table.y0 + 48.0);
            assert!(label.y1 <= table.y1);
        };
        let names = |context: &Context| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .filter_map(|(_, node)| APPS.into_iter().find(|&name| node.value() == Some(name)))
                .collect::<Vec<_>>()
        };
        let search = |context: &mut Context, value: &str| {
            let label = t!("common.search_rules");
            let (id, _) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::TextInput && node.label() == Some(&label))
                .expect("search rules field");
            assert!(context.accessibility_action(ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: id,
                data: Some(ActionData::Value(value.into())),
            }));
        };

        let empty_layout = layout(&context, true);
        message(&context, "common.no_custom_rules");
        app.0 = APPS.len();
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        assert_eq!(layout(&context, false), empty_layout);
        assert_eq!(names(&context), APPS);
        search(&mut context, "  Hélper  ");
        context.frame(&mut surface, &mut app);
        assert_eq!(names(&context), [APPS[0], APPS[2]]);

        search(&mut context, "missing.exe");
        context.frame(&mut surface, &mut app);
        let filtered_layout = layout(&context, false);
        // The clear button takes space inside the search field while text is present.
        assert_eq!(filtered_layout[1..], empty_layout[1..]);
        message(&context, "common.no_matching_rules");

        search(&mut context, "");
        context.frame(&mut surface, &mut app);
        assert_eq!(names(&context), APPS);

        search(&mut context, "tool");
        context.frame(&mut surface, &mut app);
        app.0 = 0;
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        message(&context, "common.no_custom_rules");
        app.0 = 1;
        surface.invalidate();
        context.frame(&mut surface, &mut app);
        assert_eq!(names(&context), [APPS[0]]);
    }

    #[test]
    fn rules_resize_with_the_window_and_keep_the_last_row_reachable() {
        struct Rules(usize);
        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().gap(12).children(|ui| {
                    ui.column().h(80);
                    let columns = [TableColumn::new("Rule")];
                    rule_table(ui, &columns, TableRows::all(self.0), 48, |row, index| {
                        row.text(format!("Rule {}", index + 1));
                    });
                });
            }
        }

        let mut test = Harness::with(
            Setup::new()
                .size(560, 470)
                .theme(Theme::dark())
                .motion(true)
                .fonts(cpui::FontSet::default()),
            Rules(30),
        );
        let small = test.only(Role::Table).node.bounds().expect("compact table");
        test.resize(560, 830);
        let table = test.only(Role::Table);
        let large = table.node.bounds().expect("tall table");
        assert_eq!(large.y0, small.y0);
        assert_eq!(large.y1 - small.y1, 360.0);

        assert!(test.ctx.accessibility_action(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: table.id,
            data: None,
        }));
        test.frame();
        test.key(Key::End);
        test.frame();
        let last = test.get(Role::Label, "Rule 30").node;
        assert_eq!(last.value(), Some("Rule 30"));
        let last = last.bounds().expect("last rule is visible");
        assert!(last.y0 >= large.y0 && last.y1 <= large.y1);
        assert_eq!(large.y1, 830.0);

        test.app.0 = 1;
        test.frame();
        assert_eq!(test.only(Role::Table).node.bounds(), Some(large));
    }

    #[test]
    fn focused_table_reaches_clipped_actions_and_leaves_input_keys_alone() {
        struct Rules(String);
        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.text_input(&mut self.0).aria_label("Filter");
                    ui.column().h(120);
                    let columns = [
                        TableColumn::new("Rule").w(782),
                        TableColumn::new("Actions").w(100),
                    ];
                    fitted_table(ui, &columns, TableRows::all(4), 48, |row, index| {
                        row.text(format!("Rule {}", index + 1));
                        row.cell(|ui| ui.button("Edit").clicked());
                    });
                    ui.column().h(120);
                });
            }
        }

        let mut app = Rules(String::new());
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(480.0, 320.0, 1.0).expect("table test surface");
        context.frame(&mut surface, &mut app);
        let node = |context: &Context, role| {
            context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == role)
                .expect("table test element")
        };
        let focus = |context: &mut Context, role| {
            assert!(context.accessibility_action(ActionRequest {
                action: Action::Focus,
                target_tree: TreeId::ROOT,
                target_node: node(context, role).0,
                data: None,
            }));
        };
        let bounds =
            |context: &Context, role| node(context, role).1.bounds().expect("element bounds");

        focus(&mut context, Role::Table);
        context.frame(&mut surface, &mut app);
        assert!(bounds(&context, Role::Button).x0 >= 480.0);
        context.input.push_key(Key::Down);
        context.frame(&mut surface, &mut app);
        context.input.push_key(Key::Down);
        context.frame(&mut surface, &mut app);
        assert_eq!(
            context
                .accessibility()
                .nodes
                .iter()
                .filter(|(_, node)| node.role() == Role::Row)
                .position(|(_, node)| node.is_selected() == Some(true)),
            Some(1),
        );
        context.input.pointer = Some((1.0, 16.0));
        context.input.scroll = 180.0;
        context.frame(&mut surface, &mut app);
        let initial = bounds(&context, Role::Table);
        assert!(initial.y0 < 0.0 && initial.y1 > 0.0);
        for _ in 0..12 {
            context.input.push_key(Key::Right);
            context.frame(&mut surface, &mut app);
        }
        assert_eq!(bounds(&context, Role::Table), initial);
        let panned = bounds(&context, Role::Button);
        assert!(panned.x1 <= 480.0);

        context.input.push_key(Key::Left);
        context.frame(&mut surface, &mut app);
        let left = bounds(&context, Role::Button);
        assert!(left.x0 > panned.x0 && left.y0 == panned.y0);

        focus(&mut context, Role::TextInput);
        context.frame(&mut surface, &mut app);
        let before = bounds(&context, Role::Button);
        context.input.push_key(Key::Right);
        context.frame(&mut surface, &mut app);
        assert_eq!(bounds(&context, Role::Button).x0, before.x0);
    }
}
