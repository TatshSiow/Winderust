use std::{
    borrow::Cow,
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use cpui::{
    Bitmap, IconName, Key, Response, Sizing, Style, TableColumn, TableResponse, TableRow, Ui,
};
use rust_i18n::t;

use super::{icons::executable_icon, job::Job, workspace::SETTINGS_NOTICE_CLEARANCE};
use crate::{backend::diagnostics, config::ExecutableSelector};

pub(super) fn rule_enabled(ui: &mut Ui<'_>, enabled: &mut bool) {
    let label = t!("common.enable");
    ui.checkbox(enabled, "").aria_label(&label).tooltip(&label);
}

pub(super) fn rule_notify(ui: &mut Ui<'_>, notify: &mut bool) {
    ui.checkbox(notify, "")
        .aria_label(t!("common.notify"))
        .tooltip(t!("common.notify_rule"));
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
    ui.row().gap(4).items_center().children(|ui| {
        let label = t!("common.edit");
        let edit = ui
            .button("")
            .icon(IconName::Edit)
            .icon_only()
            .ghost()
            .small()
            .aria_label(&label)
            .tooltip(&label)
            .clicked();
        (edit, rule_remove(ui))
    })
}

const RULE_ICON_SIZE: i32 = 18;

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
    let (name, detail) = if let Some(path) = target.exact_path() {
        let name = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path);
        (name, (name != path).then_some(Cow::Borrowed(path)))
    } else {
        (target.value(), Some(t!("common.any_path")))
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
                    .tooltip(&detail);
            }
        });
    });
}

#[derive(Default)]
pub(super) struct ExecutableIcons {
    by_path: HashMap<PathBuf, Option<Bitmap>>,
    queued: Vec<PathBuf>,
    load: Job<Vec<(PathBuf, Option<Bitmap>)>>,
}

impl ExecutableIcons {
    pub(super) fn poll(&mut self) {
        match self.load.take() {
            Some(Ok(icons)) => {
                for (path, icon) in icons {
                    if let Some(cached) = self.by_path.get_mut(&path) {
                        *cached = icon;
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
        if let Err(error) = self.load.start(ui, move || {
            Ok(paths
                .into_iter()
                .map(|path| {
                    let icon = executable_icon(&path);
                    (path, icon)
                })
                .collect())
        }) {
            diagnostics::error("ui.app_icons.start_failed", &error);
        }
    }

    pub(super) fn retain(&mut self, mut is_present: impl FnMut(&Path) -> bool) {
        self.by_path.retain(|path, _| is_present(path));
        self.queued.retain(|path| self.by_path.contains_key(path));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }

    pub(super) fn get(&mut self, path: &Path) -> Option<&Bitmap> {
        if !path.is_absolute() {
            return None;
        }
        if !self.by_path.contains_key(path) {
            // Record missing and in-flight paths so repainting never repeats a failed lookup.
            self.by_path.insert(path.to_path_buf(), None);
            self.queued.push(path.to_path_buf());
        }
        self.by_path.get(path).and_then(Option::as_ref)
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

pub(super) enum RuleRows {
    All(usize),
    Filtered { text: String, indices: Vec<usize> },
}

pub(super) fn rule_toolbar<T>(
    ui: &mut Ui<'_>,
    rules: &[T],
    matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
) -> (RuleRows, bool) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        let rows = rule_search(ui, rules, matches);
        ui.spacer();
        let add = ui.button(t!("common.add_rule")).primary().clicked();
        (rows, add)
    })
}

fn rule_search<T>(
    ui: &mut Ui<'_>,
    rules: &[T],
    mut matches: impl FnMut(&RuleQuery<'_>, &T) -> bool,
) -> RuleRows {
    let mut search = ui.local("rule-search", String::new);
    let empty = rules.is_empty();
    let reset = empty && !search.is_empty();
    if reset {
        search.clear();
    }
    let label = t!("common.search_rules");
    let changed = ui.column().w_fill().max_w(280).children(|ui| {
        ui.text_input(&mut search)
            .aria_label(&label)
            .placeholder(&label)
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
        return RuleRows::All(rules.len());
    }
    let text = text.to_lowercase();
    let indices = rules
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
    RuleRows::Filtered { text, indices }
}

pub(super) fn scroll_table<'a>(
    ui: &mut Ui<'a>,
    min_width: f32,
    height: Sizing,
    keyboard_scroll: bool,
    render: impl FnOnce(&mut Ui<'a>) -> TableResponse,
) -> (TableResponse, Response) {
    ui.stack().w_fill().h(height).children_with_response(|ui| {
        let (_, viewport) = ui.row().w_fill().h(0).children_with_response(|_| ());
        ui.scroll()
            .flex_row()
            .w_fill()
            .h(height)
            .pb(SCROLLBAR_GUTTER)
            .children(|ui| {
                ui.stack()
                    .w_fill()
                    .min_w(min_width)
                    .h(height)
                    .children(|ui| {
                        let result = render(ui);
                        let table = result.response();
                        let body = table.rect();
                        let view = viewport.rect();
                        if keyboard_scroll && view.w > 0.0 && body.w > view.w {
                            let step = 96.0_f32.min(view.w * 0.5);
                            let x = if ui.key_pressed_on(&table, Key::Left) {
                                Some((view.x - body.x - step).max(0.0))
                            } else if ui.key_pressed_on(&table, Key::Right) {
                                Some((view.x + view.w - body.x + step).min(body.w))
                            } else {
                                None
                            };
                            if let Some(x) = x {
                                // shortcut: CPUI reveals on both axes, keep the anchor near the visible
                                // table body until CPUI exposes axis-specific scrolling.
                                let y = (ui.window_size().1 * 0.5 - body.y).clamp(0.0, body.h);
                                let (_, target) = ui
                                    .row()
                                    .style(Style::row().w(0).h(0).offset(x, y))
                                    .children_with_response(|_| ());
                                ui.scroll_into_view(&target);
                            }
                        }
                        result
                    })
            })
    })
}

pub(super) fn fitted_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: usize,
    min_width: i32,
    row_height: i32,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    selected_table(
        ui,
        columns,
        rows,
        min_width,
        row_height,
        Sizing::Fit,
        render,
    );
}

pub(super) fn rule_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: RuleRows,
    min_width: i32,
    row_height: i32,
    mut render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    let (search, indices, count) = match &rows {
        RuleRows::All(count) => (None, None, *count),
        RuleRows::Filtered { text, indices } => {
            (Some(text.as_str()), Some(indices.as_slice()), indices.len())
        }
    };

    // CPUI uses one header row and 3 px for the frame and separator.
    ui.key(search, |ui| {
        ui.column()
            .w_fill()
            .h_fill()
            .min_h(2 * row_height + 3 + SCROLLBAR_GUTTER)
            .children(|ui| {
                let table = ui.stack().w_fill().h_fill().children(|ui| {
                    let table = selected_table(
                        ui,
                        columns,
                        count,
                        min_width,
                        row_height,
                        Sizing::FILL,
                        |row, visible_index| {
                            let source_index =
                                indices.map_or(visible_index, |indices| indices[visible_index]);
                            render(row, source_index);
                        },
                    )
                    .response();
                    if count == 0 {
                        let message = if search.is_some() {
                            t!("common.no_matching_rules")
                        } else {
                            t!("common.no_custom_rules")
                        };
                        // Keep the message below the header in viewport coordinates.
                        ui.row()
                            .w_fill()
                            .pt(row_height + 2)
                            .h(2 * row_height + 2)
                            .items_center()
                            .justify_center()
                            .children(|ui| {
                                ui.text(message).muted();
                            });
                    }
                    table
                });
                if count > 0 && ui.key_pressed_on(&table, Key::End) {
                    // Reveal the last row above the floating notice, even with keyboard-only input.
                    let (_, end) = ui
                        .row()
                        .style(Style::row().w(0).h(0).offset(0, SETTINGS_NOTICE_CLEARANCE))
                        .children_with_response(|_| ());
                    ui.scroll_into_view(&end);
                }
            });
    });
}

pub(super) fn app_rule_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: RuleRows,
    min_width: i32,
    row_height: i32,
    mut render: impl FnMut(&mut TableRow<'_, 'a>, usize, &mut ExecutableIcons),
) {
    let cache = ui.local("app-rule-icons", || {
        Rc::new(RefCell::new(ExecutableIcons::default()))
    });
    let mut icons = cache.borrow_mut();
    icons.poll();
    rule_table(ui, columns, rows, min_width, row_height, |row, index| {
        render(row, index, &mut icons);
    });
    icons.start_queued(ui);
}

fn selected_table<'a>(
    ui: &mut Ui<'a>,
    columns: &[TableColumn<'_>],
    rows: usize,
    min_width: i32,
    row_height: i32,
    height: Sizing,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) -> TableResponse {
    scroll_table(ui, min_width as f32, height, true, |ui| {
        let mut selected = ui.local("selected-row", || None::<usize>);
        selected = selected.filter(|&index| index < rows);
        let mut table = ui
            .table(columns, rows)
            .row_height(row_height)
            .selected(&mut selected);
        if height != Sizing::Fit {
            table = table.h(height);
        }
        let result = table.show(render);
        ui.local_mut("selected-row", || None, |row| *row = selected);
        result
    })
    .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Action, ActionData, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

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
                    RuleRows::All(1),
                    320,
                    50,
                    |row, _, icons| {
                        icons.by_path.insert(PathBuf::from(PATH), self.icon.clone());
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
            (Bitmap::from_rgba(1, 1, vec![255, 0, 255, 255]), true),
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
                    rule_table(
                        ui,
                        &[TableColumn::new("App")],
                        rows,
                        440,
                        48,
                        |row, index| {
                            row.text(APPS[index]);
                        },
                    );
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
                    rule_table(
                        ui,
                        &columns,
                        RuleRows::All(self.0),
                        440,
                        48,
                        |row, index| {
                            row.text(format!("Rule {}", index + 1));
                        },
                    );
                });
            }
        }

        let mut app = Rules(30);
        let mut context = Context::new(Theme::dark());
        let mut compact = Offscreen::new(560.0, 470.0, 1.0).expect("compact rules surface");
        let mut tall = Offscreen::new(560.0, 830.0, 1.0).expect("tall rules surface");
        let table = |context: &Context| {
            let (id, node) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| node.role() == Role::Table)
                .expect("rules table");
            (id, node.bounds().expect("table bounds"))
        };

        context.frame(&mut compact, &mut app);
        let (_, small) = table(&context);
        context.frame(&mut tall, &mut app);
        let (id, large) = table(&context);
        assert_eq!(large.y0, small.y0);
        assert_eq!(large.y1 - small.y1, 360.0);

        assert!(context.accessibility_action(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: id,
            data: None,
        }));
        context.frame(&mut tall, &mut app);
        context.input.push_key(Key::End);
        context.frame(&mut tall, &mut app);
        context.frame(&mut tall, &mut app);
        let last = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.value() == Some("Rule 30"))
            .and_then(|(_, node)| node.bounds())
            .expect("last rule is visible");
        assert!(last.y0 >= large.y0 && last.y1 <= large.y1);
        assert_eq!(large.y1, 830.0 - f64::from(SCROLLBAR_GUTTER));

        app.0 = 1;
        tall.invalidate();
        context.frame(&mut tall, &mut app);
        let (_, single) = table(&context);
        assert_eq!(single, large);
    }

    #[test]
    fn focused_table_reaches_clipped_actions_and_leaves_input_keys_alone() {
        struct Rules(String);
        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.text_input(&mut self.0).aria_label("Filter");
                    ui.column().h(120);
                    let columns = [TableColumn::new("Rule"), TableColumn::new("Actions").w(100)];
                    fitted_table(ui, &columns, 4, 920, 48, |row, index| {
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
        for _ in 0..5 {
            context.input.push_key(Key::Right);
            context.frame(&mut surface, &mut app);
        }
        let panned = bounds(&context, Role::Table);
        assert!(panned.x0 < initial.x0 && panned.y0 == initial.y0);
        assert!(bounds(&context, Role::Button).x1 <= 480.0);

        context.input.push_key(Key::Left);
        context.frame(&mut surface, &mut app);
        let left = bounds(&context, Role::Table);
        assert!(left.x0 > panned.x0 && left.y0 == panned.y0);

        focus(&mut context, Role::TextInput);
        context.frame(&mut surface, &mut app);
        let before = bounds(&context, Role::Table);
        context.input.push_key(Key::Right);
        context.frame(&mut surface, &mut app);
        assert_eq!(bounds(&context, Role::Table).x0, before.x0);
    }
}
