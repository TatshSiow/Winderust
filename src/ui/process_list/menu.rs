use std::borrow::Cow;

use cpui::{accesskit::Role, Font, IconName, Key, Place, Response, Sizing, Style, Ui};
use rust_i18n::t;

use crate::application::{
    priority_control::Kind,
    process_list_values::{
        menu::{efficiency_labels, priority_choices, Frame, Ticket},
        CurrentControls,
    },
};
use crate::ui::icons::overlay_icon;

use super::{
    actions::{priority_label, Action, PRIORITY_KINDS},
    presentation::{self, Request, Row},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Submenu {
    Efficiency,
    Priority,
    Values(Kind),
}

#[derive(Clone, Copy)]
enum Command<'frame> {
    Branch(Submenu),
    Action(Action),
    Choice(Option<Request<Ticket<'frame>>>),
}

pub(super) struct MenuItem<'frame> {
    label: Cow<'static, str>,
    command: Command<'frame>,
    enabled: bool,
    separator: bool,
    icon: Option<IconName>,
    current: Option<bool>,
}

impl<'frame> MenuItem<'frame> {
    fn choice(row: Row<Ticket<'frame>>) -> Self {
        let mut item = Self::new(
            row.label,
            Command::Choice(row.request),
            row.request.is_some(),
        );
        item.current = row.checked;
        item
    }

    pub(super) fn branch(label: Cow<'static, str>, submenu: Submenu, enabled: bool) -> Self {
        Self::new(label, Command::Branch(submenu), enabled).icon(match submenu {
            Submenu::Efficiency => IconName::Leaf,
            Submenu::Priority | Submenu::Values(Kind::DynamicBoost) => IconName::ArrowUp,
            Submenu::Values(Kind::Process) => IconName::Modules,
            Submenu::Values(Kind::Thread) => IconName::Diagram,
            Submenu::Values(Kind::Io) => IconName::HardDrive,
            Submenu::Values(Kind::Gpu) => IconName::Monitor,
            Submenu::Values(Kind::Memory) => IconName::Layers,
        })
    }

    pub(super) fn action(label: Cow<'static, str>, action: Action, enabled: bool) -> Self {
        Self::new(label, Command::Action(action), enabled)
    }

    fn new(label: Cow<'static, str>, command: Command<'frame>, enabled: bool) -> Self {
        Self {
            label,
            command,
            enabled,
            separator: false,
            icon: None,
            current: None,
        }
    }

    fn row<'ui>(&self, ui: &mut Ui<'ui>, draw: impl FnOnce(&mut Ui<'ui>) -> Response) -> Response {
        let stack = |ui: &mut Ui<'ui>| ui.stack().w_fill().children(draw);
        let Command::Action(action) = self.command else {
            return stack(ui);
        };
        // Stop Tree can disappear and Suspend may become Resume between frames.
        let flag = matches!(action, Action::Suspend(true) | Action::Stop(true));
        ui.key((std::mem::discriminant(&action), flag, self.enabled), stack)
    }

    pub(super) fn separated(mut self) -> Self {
        self.separator = true;
        self
    }

    pub(super) fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }
}

pub(super) enum Outcome {
    Open,
    Dismiss,
    Run(Action),
}

pub(super) struct Menu {
    anchor: (f32, f32),
    pointer: Option<(f32, f32)>,
    branch: Option<Submenu>,
    focus: Option<(usize, usize)>,
    focus_backdrop: bool,
    cancelled_press: bool,
    focused_choice: Option<(Option<Submenu>, usize, cpui::Id)>,
}

impl Menu {
    pub(super) fn new(anchor: (f32, f32), pointer: Option<(f32, f32)>, keyboard: bool) -> Self {
        Self {
            anchor,
            pointer,
            branch: None,
            focus: keyboard.then_some((0, 0)),
            focus_backdrop: !keyboard,
            cancelled_press: false,
            focused_choice: None,
        }
    }

    pub(super) fn needs_readback(&self) -> bool {
        self.branch.is_some()
    }

    pub(super) fn view(
        &mut self,
        ui: &mut Ui<'_>,
        root: &[MenuItem<'_>],
        expose_all_priority_values: bool,
        current: &CurrentControls,
        opacity: f32,
    ) -> Outcome {
        let pointer = ui.pointer();
        let moved = self.pointer != pointer;
        self.pointer = pointer;
        let outside = ui.key("process-menu-outside", |ui| {
            ui.overlay(Place::Fill).children(|ui| {
                ui.canvas(Sizing::FILL, Sizing::FILL)
                    .focusable()
                    .aria_role(Role::Menu)
                    .paint(|_| {})
            })
        });
        if ui.input().keys.contains(&Key::Escape)
            || outside.pressed()
            || outside.secondary_clicked()
        {
            return Outcome::Dismiss;
        }
        // Keep keyboard input inside a mouse-opened menu without selecting its first item.
        if std::mem::take(&mut self.focus_backdrop) {
            ui.focus(&outside);
        }
        let enabled = root.first().is_some_and(|item| item.enabled);
        let frame = Frame {
            current,
            advanced: expose_all_priority_values,
            enabled,
        };
        let middle: Vec<_> = match self.branch {
            Some(Submenu::Efficiency) => {
                presentation::efficiency(frame.efficiency(), current.efficiency_mode, enabled)
                    .into_iter()
                    .map(MenuItem::choice)
                    .collect()
            }
            Some(_) => PRIORITY_KINDS
                .into_iter()
                .map(|kind| {
                    MenuItem::branch(t!(priority_label(kind)), Submenu::Values(kind), enabled)
                })
                .collect(),
            None => Vec::new(),
        };
        let values: Vec<_> = match self.branch {
            Some(Submenu::Values(kind)) => {
                presentation::priorities(frame.priorities(kind), &current.priorities, enabled)
                    .map(MenuItem::choice)
                    .collect()
            }
            _ => Vec::new(),
        };
        let panels: [&[MenuItem<'_>]; 3] = [root, &middle, &values];
        let width = panel_widths(ui, root, expose_all_priority_values);
        let geometry = Geometry::new(ui, self.anchor, panels, self.branch, width);
        let priority_kind = match self.branch {
            Some(Submenu::Values(kind)) => Some(kind),
            _ => None,
        };
        let responses: Vec<_> = panels
            .iter()
            .enumerate()
            .take_while(|(_, items)| !items.is_empty())
            .map(|(level, items)| panel(ui, level, items, &geometry, opacity, priority_kind))
            .collect();
        // CPUI can retain pointer capture even if the pressed row disappears
        // for a frame. Restoring the same offer must not revive that press.
        // A release and a fresh press ending down deliver the old release first.
        let release_first = ui.input().pressed && ui.input().released && ui.input().down;
        let discard_release = self.cancelled_press && release_first;
        if ui.input().pressed {
            self.cancelled_press = false;
        }
        if ui.input().down && !responses.iter().flatten().any(Response::pressed) {
            self.cancelled_press = true;
        }
        self.retain_choice_focus(ui, &responses, root, enabled);
        if let Some((level, index)) = self.focus.take() {
            if let Some(response) = responses.get(level).and_then(|responses| {
                responses
                    .iter()
                    .zip(panels[level])
                    .skip(index)
                    .find_map(|(response, item)| item.enabled.then_some(response))
            }) {
                ui.focus(response);
                ui.scroll_into_view(response);
            }
        }

        if let Some((_, items)) = responses.split_last() {
            let active = items.len();
            self.tab(ui, active, &responses[active], panels[active]);
        }
        if ui.input().keys.contains(&Key::Left) {
            match self.branch {
                Some(Submenu::Values(kind)) => {
                    self.branch = Some(Submenu::Priority);
                    self.focus = PRIORITY_KINDS
                        .iter()
                        .position(|&candidate| candidate == kind)
                        .map(|index| (1, index));
                }
                Some(branch) => {
                    self.branch = None;
                    self.focus = root
                        .iter()
                        .position(|item| matches!(item.command, Command::Branch(value) if value == branch))
                        .map(|index| (0, index));
                }
                None => return Outcome::Open,
            }
            ui.request_repaint();
            return Outcome::Open;
        }

        for (level, entries) in responses.iter().enumerate() {
            for (response, item) in entries.iter().zip(panels[level]) {
                if (discard_release || self.cancelled_press) && response.released() {
                    continue;
                }
                let expand = ui.key_pressed_on(response, Key::Right);
                if item.enabled && (response.clicked() || expand) {
                    match item.command {
                        Command::Branch(branch) => {
                            self.branch = Some(branch);
                            self.focus = Some((level + 1, 0));
                            ui.request_repaint();
                            return Outcome::Open;
                        }
                        Command::Action(action) if response.clicked() => {
                            return Outcome::Run(action)
                        }
                        Command::Choice(Some(request)) if response.clicked() => {
                            let action = match request {
                                Request::Apply(key) => frame.resolve(key, false),
                                Request::Restore(key) => frame.resolve(key, true),
                            };
                            if let Some(action) = action {
                                return Outcome::Run(Action::Setting(action));
                            }
                        }
                        Command::Action(_) | Command::Choice(_) => {}
                    }
                }
                if moved && response.hovered() && level < 2 {
                    let adjacent = match item.command {
                        Command::Branch(Submenu::Priority)
                            if matches!(self.branch, Some(Submenu::Values(_))) =>
                        {
                            self.branch
                        }
                        Command::Branch(branch) => Some(branch),
                        Command::Action(_) if level == 0 => None,
                        Command::Action(_) | Command::Choice(_) => self.branch,
                    };
                    if self.branch != adjacent {
                        self.branch = adjacent;
                        ui.request_repaint();
                    }
                }
            }
        }
        Outcome::Open
    }

    // A live readback can flip Apply/Restore or Suspend/Resume. Re-focus only
    // after drawing, so the new operation never consumes the old activation.
    fn retain_choice_focus(
        &mut self,
        ui: &mut Ui<'_>,
        panels: &[Vec<Response>],
        root: &[MenuItem<'_>],
        enabled: bool,
    ) {
        let previous = self.focused_choice.take();
        let level = match self.branch {
            None => 0,
            Some(Submenu::Efficiency) if enabled => 1,
            Some(Submenu::Values(_)) if enabled => 2,
            _ => return,
        };
        let Some(rows) = panels.get(level) else {
            return;
        };
        let replaceable = |index: usize| {
            level != 0
                || root.get(index).is_some_and(|item| {
                    item.enabled && matches!(item.command, Command::Action(Action::Suspend(_)))
                })
        };
        if let Some(index) = rows.iter().position(Response::focused) {
            if replaceable(index) {
                self.focused_choice = Some((self.branch, index, rows[index].id()));
            }
        } else if let Some((old_branch, index, old_id)) = previous {
            if old_branch == self.branch
                && self.focus.is_none()
                && !ui.input().pressed
                && replaceable(index)
                && rows.get(index).is_some_and(|row| row.id() != old_id)
                && !panels.iter().flatten().any(Response::focused)
            {
                ui.focus(&rows[index]);
            }
        }
    }

    // CPUI gives menu items arrow navigation. Tab needs to stay in the active menu too.
    fn tab(
        &mut self,
        ui: &mut Ui<'_>,
        level: usize,
        responses: &[Response],
        items: &[MenuItem<'_>],
    ) {
        if !ui.input().keys.contains(&Key::Tab) {
            return;
        }
        let active: Vec<_> = responses
            .iter()
            .zip(items)
            .enumerate()
            .filter(|(_, (_, item))| item.enabled)
            .collect();
        if active.is_empty() {
            return;
        }
        let current = active
            .iter()
            .position(|(_, (response, _))| response.focused());
        let next = match (current, ui.input().shift) {
            (Some(current), false) => (current + 1) % active.len(),
            (Some(current), true) => (current + active.len() - 1) % active.len(),
            (None, false) => 0,
            (None, true) => active.len() - 1,
        };
        self.focus = Some((level, active[next].0));
        ui.request_repaint();
    }
}

struct Geometry {
    x: [f32; 3],
    y: [f32; 3],
    width: [f32; 3],
    max_height: f32,
    left: [bool; 2],
    compressed: bool,
}

fn panel_widths(ui: &Ui<'_>, root: &[MenuItem<'_>], advanced: bool) -> [f32; 3] {
    let theme = ui.theme();
    let font = Font::ui(theme.font_size);
    let row = Style::item(&theme, 0.0);
    let label_width = |label: &str| ui.font_system().measure(font, label).ceil();
    let decoration = theme.font_size + 2.0 + row.gap;
    let root_width = root
        .iter()
        .map(|item| {
            label_width(&item.label)
                + decoration * f32::from(item.icon.is_some())
                + decoration * f32::from(matches!(item.command, Command::Branch(_)))
        })
        .fold(0.0, f32::max);
    let branch_width = PRIORITY_KINDS
        .into_iter()
        .map(|kind| label_width(&t!(priority_label(kind))) + 2.0 * decoration)
        .chain(efficiency_labels().map(|(_, label)| label_width(&label) + decoration))
        .fold(0.0, f32::max);
    let value_width = PRIORITY_KINDS
        .into_iter()
        .flat_map(|kind| priority_choices(kind, advanced))
        .map(|value| label_width(&value.to_string()) + decoration)
        .fold(0.0, f32::max);
    // Panel border and padding, row padding, and the gap before CPUI's trailing spacer.
    let padding = 10.0 + row.padding.left + row.padding.right + row.gap;
    [root_width, branch_width, value_width].map(|width| (width + padding).max(104.0))
}

impl Geometry {
    fn new(
        ui: &Ui<'_>,
        (anchor_x, anchor_y): (f32, f32),
        panels: [&[MenuItem<'_>]; 3],
        branch: Option<Submenu>,
        width: [f32; 3],
    ) -> Self {
        const EDGE: f32 = 4.0;
        let (window_width, window_height) = ui.window_size();
        let available = (window_width - 2.0 * EDGE).max(0.0);
        let scale = (available / (width[0] + width[1])).min(1.0);
        let compressed = scale < 1.0 || width[2] > available;
        let width = [scale * width[0], scale * width[1], width[2].min(available)];
        let reach = width.iter().sum::<f32>().min(available);
        let start_right = anchor_x.min(window_width - EDGE - reach).max(EDGE);
        let end_left = anchor_x.max(EDGE + reach).min(window_width - EDGE);
        let left = (anchor_x - start_right).abs() > (end_left - anchor_x).abs();
        let (root_x, branch_x) = if left {
            (end_left - width[0], end_left - width[0] - width[1])
        } else {
            (start_right, start_right + width[0])
        };
        // Fold the third level back across the root when the full cascade will not fit.
        let branch_end = branch_x + width[1];
        let room_left = branch_x - EDGE;
        let room_right = window_width - EDGE - branch_end;
        let values_left = if left {
            room_left >= width[2] || room_left >= room_right
        } else {
            room_right < width[2] && room_left > room_right
        };
        let values_x = if values_left {
            branch_x - width[2]
        } else {
            branch_end
        }
        .clamp(EDGE, EDGE + available - width[2]);
        let max_height = (window_height - 2.0 * EDGE).max(0.0);
        let row = ui.theme().row_height;
        let fit_y = |y: f32, level: usize| {
            let separators = panels[level].iter().filter(|item| item.separator).count();
            let height =
                (10.0 + row * panels[level].len() as f32 + 9.0 * separators as f32).min(max_height);
            y.min(window_height - EDGE - height).max(EDGE)
        };
        let root_y = fit_y(anchor_y, 0);
        let branch_y = fit_y(
            root_y
                + if branch == Some(Submenu::Efficiency) {
                    0.0
                } else {
                    row
                },
            1,
        );
        let value_y = if let Some(Submenu::Values(kind)) = branch {
            let index = PRIORITY_KINDS
                .iter()
                .position(|&candidate| candidate == kind)
                .unwrap_or(0);
            fit_y(branch_y + index as f32 * row, 2)
        } else {
            root_y
        };
        Self {
            x: [root_x, branch_x, values_x],
            y: [root_y, branch_y, value_y],
            width,
            max_height,
            left: [left, values_left],
            compressed,
        }
    }
}

fn panel(
    ui: &mut Ui<'_>,
    level: usize,
    items: &[MenuItem<'_>],
    geometry: &Geometry,
    opacity: f32,
    priority_kind: Option<Kind>,
) -> Vec<Response> {
    let theme = ui.theme();
    let row_style = Style::item(&theme, 0.0);
    ui.key(("process-menu", level), |ui| {
        ui.overlay(Place::At(geometry.x[level], geometry.y[level]))
            .w(geometry.width[level])
            .opacity(opacity)
            .bg_surface()
            .border(1, theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .children(|ui| {
                ui.scroll()
                    .w_fill()
                    .max_h((geometry.max_height - 2.0).max(0.0))
                    .p(4)
                    .children(|ui| {
                        items
                            .iter()
                            .map(|item| {
                                if item.separator {
                                    ui.menu_separator();
                                }
                                item.row(ui, |ui| {
                                    let choice = matches!(item.command, Command::Choice(_));
                                    let menu_row = |ui: &mut Ui<'_>| {
                                        ui.menu_item(if choice { "" } else { &item.label })
                                            .disabled(!item.enabled)
                                            .when(choice, |row| row.aria_label(&item.label))
                                            .when_some(item.icon, |row, icon| row.icon(icon))
                                            .when_some(item.current, |row, current| {
                                                row.aria_value(t!(if current {
                                                    "process_list.status_active"
                                                } else {
                                                    "common.inactive"
                                                }))
                                            })
                                            .when(geometry.compressed, |row| {
                                                row.tooltip(&item.label)
                                            })
                                            .when(
                                                matches!(
                                                    item.command,
                                                    Command::Action(Action::Stop(_))
                                                ),
                                                |row| row.danger(),
                                            )
                                            .response()
                                    };
                                    // CPUI queues activations by widget ID. A position can
                                    // offer a different operation by the time input arrives.
                                    let response = if choice {
                                        let key = (
                                            priority_kind.map(|kind| kind as u8),
                                            &item.label,
                                            item.current == Some(true),
                                            item.enabled,
                                        );
                                        ui.key(key, menu_row)
                                    } else if matches!(
                                        item.command,
                                        Command::Action(Action::Suspend(true))
                                    ) {
                                        ui.with_theme(
                                            cpui::Theme {
                                                foreground: theme
                                                    .warning
                                                    .mix(theme.foreground, 0.35),
                                                ..theme
                                            },
                                            menu_row,
                                        )
                                    } else {
                                        menu_row(ui)
                                    };
                                    if choice {
                                        ui.row()
                                            .w_fill()
                                            .self_center()
                                            .items_center()
                                            .px(row_style.padding.left)
                                            .gap(row_style.gap)
                                            .opacity(if item.enabled {
                                                1.0
                                            } else {
                                                theme.disabled_opacity
                                            })
                                            .children(|ui| {
                                                // Hold the leading space even when this choice has no checkmark.
                                                ui.row().w(theme.font_size + 2.0).children(|ui| {
                                                    if item.current == Some(true) {
                                                        overlay_icon(
                                                            ui,
                                                            IconName::Check,
                                                            theme.font_size + 2.0,
                                                            theme.foreground,
                                                        );
                                                    }
                                                });
                                                ui.text(&item.label)
                                                    .aria_role(Role::GenericContainer)
                                                    .truncate();
                                            });
                                    }
                                    if matches!(item.command, Command::Branch(_)) {
                                        let chevron = if geometry.left[level] {
                                            IconName::ChevronLeft
                                        } else {
                                            IconName::ChevronRight
                                        };
                                        ui.row()
                                            .justify_self_end()
                                            .self_center()
                                            .pr(row_style.padding.right)
                                            .children(|ui| {
                                                overlay_icon(
                                                    ui,
                                                    chevron,
                                                    theme.font_size_sm + 2.0,
                                                    theme.muted_foreground,
                                                );
                                            });
                                    }
                                    response
                                })
                            })
                            .collect()
                    })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::process_list_values::menu::SettingAction;
    use cpui::{accesskit, App, Context, Offscreen, Theme};

    struct Fixture {
        menu: Menu,
        root: [MenuItem<'static>; 2],
        current: CurrentControls,
        suspend_width: f64,
        action: Option<Action>,
    }

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            let font = Font::ui(ui.theme().font_size);
            self.suspend_width = f64::from(ui.font_system().measure(font, &self.root[1].label));
            if let Outcome::Run(action) = self.menu.view(ui, &self.root, true, &self.current, 1.0) {
                self.action = Some(action);
            }
        }
    }

    #[test]
    fn menu_choices_keep_order_checks_and_requests_for_every_priority_and_efficiency_state() {
        crate::ui::test_both_languages(|_| verify_options());
    }

    fn verify_options() {
        use crate::application::process_list_values::is_default;

        fn resolve(frame: &Frame<'_>, row: &Row<Ticket<'_>>) -> Option<SettingAction> {
            match row.request? {
                Request::Apply(key) => frame.resolve(key, false),
                Request::Restore(key) => frame.resolve(key, true),
            }
        }

        for enabled in [false, true] {
            for observed in [None, Some(true), Some(false)] {
                let current = CurrentControls {
                    efficiency_mode: observed,
                    ..Default::default()
                };
                let frame = Frame {
                    current: &current,
                    advanced: false,
                    enabled,
                };
                let rows = presentation::efficiency(frame.efficiency(), observed, enabled);
                for (row, (value, label)) in rows.iter().zip(efficiency_labels()) {
                    let checked = observed.map(|v| v == value);
                    let action = if checked == Some(true) {
                        SettingAction::RestoreEfficiency(value)
                    } else {
                        SettingAction::Efficiency(value)
                    };
                    assert_eq!(row.label, label);
                    assert_eq!(row.checked, checked);
                    assert_eq!(row.request.is_some(), enabled);
                    assert_eq!(resolve(&frame, row), enabled.then_some(action));
                }
            }
            for advanced in [false, true] {
                for kind in PRIORITY_KINDS {
                    let mut visible = kind.choices(advanced);
                    visible.retain(|&value| !is_default(value));
                    assert!(!visible.is_empty());
                    for observed in std::iter::once(None).chain(visible.iter().copied().map(Some)) {
                        let current = CurrentControls {
                            priorities: observed.into_iter().collect(),
                            ..Default::default()
                        };
                        let frame = Frame {
                            current: &current,
                            advanced,
                            enabled,
                        };
                        let mut rows = presentation::priorities(
                            frame.priorities(kind),
                            &current.priorities,
                            enabled,
                        );
                        for &value in &visible {
                            let row = rows.next().unwrap();
                            let checked = observed == Some(value);
                            let action = if checked {
                                SettingAction::RestorePriority(value)
                            } else {
                                SettingAction::Priority(value)
                            };
                            assert_eq!(row.label, value.to_string());
                            assert_eq!(row.checked, Some(checked));
                            assert_eq!(row.request.is_some(), enabled);
                            assert_eq!(resolve(&frame, &row), enabled.then_some(action));
                        }
                        assert!(rows.next().is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn menu_keeps_the_label_clear_between_leading_state_and_trailing_chevron() {
        crate::ui::test_both_languages(|language| verify_layout(language.locale()));
    }

    fn verify_layout(locale: &str) {
        for (width, anchor, mut theme) in [(560., 24., Theme::dark()), (840., 816., Theme::light())]
        {
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(width, 470.0, 1.0).expect("process menu surface");
            let efficiency = t!("process_list.efficiency_mode");
            let suspend = t!("process_list.suspend_process");
            let enabled = t!("common.enabled");
            let active = t!("process_list.status_active");
            let mut app = Fixture {
                menu: Menu::new((anchor, 36.0), None, true),
                root: [
                    MenuItem::branch(efficiency.clone(), Submenu::Efficiency, true),
                    MenuItem::action(suspend.clone(), Action::Suspend(true), true)
                        .icon(IconName::Pause),
                ],
                current: CurrentControls {
                    efficiency_mode: Some(true),
                    ..Default::default()
                },
                suspend_width: 0.0,
                action: None,
            };
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            let bounds = |tree: &accesskit::TreeUpdate, role, label: &str| {
                tree.nodes
                    .iter()
                    .find_map(|(_, node)| {
                        (node.role() == role && node.label().unwrap_or_default() == label)
                            .then(|| node.bounds())
                            .flatten()
                    })
                    .expect("menu item bounds")
            };
            let tree = context.accessibility();
            let row = bounds(&tree, Role::MenuItem, &efficiency);
            let chevron = bounds(&tree, Role::GenericContainer, "");
            assert!(chevron.x0 > (row.x0 + row.x1) * 0.5 && chevron.x1 <= row.x1);
            let suspend_row = bounds(&tree, Role::MenuItem, &suspend);
            let item = Style::item(&theme, 0.0);
            let label_and_icon = app.suspend_width
                + f64::from(
                    item.padding.left + item.padding.right + item.gap + theme.font_size + 2.0,
                );
            assert!(
                suspend_row.x1 - suspend_row.x0 >= label_and_icon,
                "{locale} at {width}px: {suspend_row:?}, requires {label_and_icon}px"
            );
            let snapshot = surface.snapshot();
            assert!(
                (suspend_row.y0 as usize..suspend_row.y1 as usize).any(|y| {
                    (suspend_row.x0 as usize..suspend_row.x0 as usize + 30).any(|x| {
                        let pixel = snapshot.pixels[y * snapshot.width as usize + x];
                        let (r, g, b) = (pixel >> 16 & 255, pixel >> 8 & 255, pixel & 255);
                        r > g && g > b && r - b > 80
                    })
                }),
                "expected an amber Suspend icon in {locale}"
            );

            context.input.pointer = Some((
                ((chevron.x0 + chevron.x1) * 0.5) as f32,
                ((chevron.y0 + chevron.y1) * 0.5) as f32,
            ));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            assert!(app.menu.branch == Some(Submenu::Efficiency));
            let tree = context.accessibility();
            let row = bounds(&tree, Role::MenuItem, &enabled);
            assert!(tree.nodes.iter().any(|(_, node)| {
                node.role() == Role::MenuItem
                    && node.label() == Some(enabled.as_ref())
                    && node.value() == Some(active.as_ref())
            }));

            context.input.pointer = Some((
                (row.x0 as f32 + item.padding.left) + (theme.font_size + 2.0) * 0.5,
                ((row.y0 + row.y1) * 0.5) as f32,
            ));
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut app);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut app);
            assert_eq!(
                app.action.take(),
                Some(Action::Setting(SettingAction::RestoreEfficiency(true)))
            );

            let before = surface.snapshot().pixels.clone();
            app.current.efficiency_mode = Some(false);
            context.frame(&mut surface, &mut app);
            let after = surface.snapshot();
            let mut marker_changed = false;
            for y in row.y0 as usize..row.y1 as usize {
                for x in row.x0 as usize..row.x1 as usize {
                    let index = y * after.width as usize + x;
                    if before[index] != after.pixels[index] {
                        assert!(
                            x < row.x0 as usize + 30,
                            "state changed beyond leading icon"
                        );
                        marker_changed = true;
                    }
                }
            }
            assert!(marker_changed, "expected a visible current state mark");
            let left = (row.x0 + f64::from(item.padding.left)) as usize;
            let right = left + (theme.font_size + 2.0) as usize;
            for y in row.y0 as usize + 4..row.y1 as usize - 4 {
                let offset = y * after.width as usize;
                assert!(after.pixels[offset + left..offset + right]
                    .iter()
                    .all(|&pixel| pixel == after.pixels[offset + left - 1]));
            }
        }
    }

    fn choice_menu(current: CurrentControls) -> (Context, Offscreen, Fixture) {
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        context.set_window_focused(true);
        let surface = Offscreen::new(840.0, 470.0, 1.0).expect("process menu surface");
        let app = Fixture {
            menu: Menu::new((24.0, 36.0), None, true),
            root: [
                MenuItem::branch(
                    t!("process_list.efficiency_mode"),
                    Submenu::Efficiency,
                    true,
                ),
                MenuItem::branch(t!("nav.priority_control"), Submenu::Priority, true),
            ],
            current,
            suspend_width: 0.0,
            action: None,
        };
        (context, surface, app)
    }

    fn choice_node(context: &Context, label: &str) -> (accesskit::NodeId, accesskit::Node) {
        context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::MenuItem && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing menu item {label}"))
    }

    fn queue(context: &mut Context, target: accesskit::NodeId, action: accesskit::Action) {
        assert!(context.accessibility_action(accesskit::ActionRequest {
            action,
            target_tree: accesskit::TreeId::ROOT,
            target_node: target,
            data: None,
        }));
    }

    #[test]
    fn checked_options_request_restore_and_other_options_request_apply() {
        crate::ui::test_both_languages(|_| verify_activation());
    }

    fn verify_activation() {
        use crate::{application::priority_control::Value, config::ProcessPrioritySetting};

        let normal = Value::Process(ProcessPrioritySetting::Normal);
        let below_normal = Value::Process(ProcessPrioritySetting::BelowNormal);
        let (mut context, mut surface, mut app) = choice_menu(CurrentControls {
            priorities: vec![normal],
            efficiency_mode: Some(true),
            ..Default::default()
        });
        for (branch, label, expected) in [
            (
                Submenu::Values(Kind::Process),
                normal.to_string(),
                Action::Setting(SettingAction::RestorePriority(normal)),
            ),
            (
                Submenu::Values(Kind::Process),
                below_normal.to_string(),
                Action::Setting(SettingAction::Priority(below_normal)),
            ),
            (
                Submenu::Efficiency,
                t!("common.enabled").into_owned(),
                Action::Setting(SettingAction::RestoreEfficiency(true)),
            ),
            (
                Submenu::Efficiency,
                t!("common.disabled").into_owned(),
                Action::Setting(SettingAction::Efficiency(false)),
            ),
        ] {
            app.menu.branch = Some(branch);
            surface.invalidate();
            context.frame(&mut surface, &mut app);
            let (target, _) = choice_node(&context, &label);
            queue(&mut context, target, accesskit::Action::Click);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), Some(expected));
        }
    }

    #[test]
    fn queued_setting_clicks_require_the_same_intent_and_permission() {
        use crate::{application::priority_control::Value, config::ProcessPrioritySetting};

        crate::ui::test_both_languages(|_| {
            let normal = Value::Process(ProcessPrioritySetting::Normal);
            let observed = |checked| CurrentControls {
                priorities: (checked == Some(true))
                    .then_some(normal)
                    .into_iter()
                    .collect(),
                efficiency_mode: checked,
                ..Default::default()
            };
            for (branch, label, apply, restore) in [
                (
                    Submenu::Efficiency,
                    t!("common.enabled").into_owned(),
                    Action::Setting(SettingAction::Efficiency(true)),
                    Action::Setting(SettingAction::RestoreEfficiency(true)),
                ),
                (
                    Submenu::Values(Kind::Process),
                    normal.to_string(),
                    Action::Setting(SettingAction::Priority(normal)),
                    Action::Setting(SettingAction::RestorePriority(normal)),
                ),
            ] {
                let (mut context, mut surface, mut app) = choice_menu(observed(None));
                app.menu.branch = Some(branch);
                for (shown, delivered, enabled, expected) in [
                    (None, None, true, Some(apply)),
                    (None, Some(false), true, Some(apply)),
                    (Some(true), Some(true), true, Some(restore)),
                    (None, Some(true), true, None),
                    (Some(true), Some(false), true, None),
                    (None, None, false, None),
                    (Some(true), Some(true), false, None),
                ] {
                    app.current = observed(shown);
                    for item in &mut app.root {
                        item.enabled = true;
                    }
                    context.frame(&mut surface, &mut app);
                    let (target, row) = choice_node(&context, &label);
                    queue(&mut context, target, accesskit::Action::Focus);
                    context.frame(&mut surface, &mut app);
                    assert_eq!(context.accessibility().focus, target);
                    queue(&mut context, target, accesskit::Action::Click);
                    app.current = observed(delivered);
                    for item in &mut app.root {
                        item.enabled = enabled;
                    }
                    context.frame(&mut surface, &mut app);
                    assert_eq!(
                        app.action.take(),
                        expected,
                        "{label}: {shown:?} to {delivered:?}"
                    );
                    let (next, updated) = choice_node(&context, &label);
                    assert_eq!(updated.bounds(), row.bounds());
                    assert_eq!(updated.is_disabled(), !enabled);
                    if enabled {
                        assert_eq!(context.accessibility().focus, next);
                    }
                }
            }
        });
    }

    #[test]
    fn changed_setting_drops_a_held_press_but_keeps_keyboard_navigation() {
        crate::ui::test_both_languages(|_| {
            let (mut context, mut surface, mut app) = choice_menu(CurrentControls::default());
            app.menu.branch = Some(Submenu::Efficiency);
            app.menu.focus = Some((1, 0));
            context.frame(&mut surface, &mut app);
            let enabled = t!("common.enabled");
            let (target, row) = choice_node(&context, &enabled);
            assert_eq!(context.accessibility().focus, target);
            let bounds = row.bounds().unwrap();
            context.input.pointer = Some((
                ((bounds.x0 + bounds.x1) * 0.5) as f32,
                ((bounds.y0 + bounds.y1) * 0.5) as f32,
            ));
            context.frame(&mut surface, &mut app);
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(&mut surface, &mut app);
            app.current.efficiency_mode = Some(true);
            context.frame(&mut surface, &mut app);
            (context.input.released, context.input.down) = (true, false);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), None);

            context.input.pointer = None;
            app.menu.focus = Some((1, 0));
            context.frame(&mut surface, &mut app);
            app.current.efficiency_mode = Some(false);
            context.input.keys.push(Key::Enter);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), None);
            assert_eq!(
                context.accessibility().focus,
                choice_node(&context, &enabled).0
            );
            context.input.keys.push(Key::Down);
            context.frame(&mut surface, &mut app);
            assert_eq!(
                context.accessibility().focus,
                choice_node(&context, &t!("common.disabled")).0
            );
            context.input.keys.push(Key::Enter);
            context.frame(&mut surface, &mut app);
            assert_eq!(
                app.action.take(),
                Some(Action::Setting(SettingAction::RestoreEfficiency(false)))
            );
        });
    }

    fn offer_suspend(suspend: bool, enabled: bool) -> MenuItem<'static> {
        let label = t!(if suspend {
            "process_list.suspend_process"
        } else {
            "process_list.resume_process"
        });
        MenuItem::action(label, Action::Suspend(suspend), enabled)
            .icon(if suspend {
                IconName::Pause
            } else {
                IconName::Play
            })
            .separated()
    }

    #[test]
    fn queued_root_click_requires_the_same_action_and_permission() {
        crate::ui::test_both_languages(|_| {
            // The selection stays open. Only the live action for that generation changes.
            for suspend in [true, false] {
                for (next, enabled, expected) in [
                    (suspend, true, Some(Action::Suspend(suspend))),
                    (!suspend, true, None),
                    (suspend, false, None),
                ] {
                    let (mut context, mut surface, mut app) =
                        choice_menu(CurrentControls::default());
                    app.root[1] = offer_suspend(suspend, true);
                    context.frame(&mut surface, &mut app);
                    let (target, _) = choice_node(&context, &app.root[1].label);
                    queue(&mut context, target, accesskit::Action::Click);
                    app.root[1] = offer_suspend(next, enabled);
                    context.frame(&mut surface, &mut app);
                    assert_eq!(
                        app.action.take(),
                        expected,
                        "{suspend} to {next}, enabled={enabled}"
                    );
                }
            }
            // A child may exit while the menu is open, moving another command up a row.
            let (mut context, mut surface, mut app) = choice_menu(CurrentControls::default());
            app.root[1] = MenuItem::action(
                t!("process_list.stop_process_tree"),
                Action::Stop(true),
                true,
            );
            context.frame(&mut surface, &mut app);
            let (target, _) = choice_node(&context, &app.root[1].label);
            queue(&mut context, target, accesskit::Action::Click);
            app.root[1] = MenuItem::action(
                t!("process_list.open_rule_details"),
                Action::RuleDetails,
                true,
            );
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), None);
        });
    }

    fn hold_suspend(suspend: bool) -> (Context, Offscreen, Fixture) {
        let (mut context, mut surface, mut app) = choice_menu(CurrentControls::default());
        app.root[1] = offer_suspend(suspend, true);
        context.frame(&mut surface, &mut app);
        let (_, row) = choice_node(&context, &app.root[1].label);
        let bounds = row.bounds().unwrap();
        context.input.pointer = Some((
            (bounds.x0 + 12.) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        ));
        context.frame(&mut surface, &mut app);
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut app);
        (context, surface, app)
    }

    #[test]
    fn coalesced_root_release_cannot_revive_a_cancelled_press() {
        crate::ui::test_both_languages(|_| {
            for suspend in [false, true] {
                let (mut context, mut surface, mut app) = hold_suspend(suspend);
                app.root[1] = offer_suspend(suspend, false);
                context.frame(&mut surface, &mut app);
                app.root[1] = offer_suspend(suspend, true);
                context.frame(&mut surface, &mut app);

                // The first release belongs to the cancelled press. The new press is still down.
                context.input.pressed = true;
                context.input.released = true;
                context.input.down = true;
                context.frame(&mut surface, &mut app);
                assert_eq!(app.action.take(), None);
                context.input.released = true;
                context.input.down = false;
                context.frame(&mut surface, &mut app);
                assert_eq!(app.action.take(), Some(Action::Suspend(suspend)));
                context.frame(&mut surface, &mut app);
                assert_eq!(app.action.take(), None);

                context.input.pressed = true;
                context.input.released = true;
                context.input.down = false;
                context.frame(&mut surface, &mut app);
                assert_eq!(app.action.take(), Some(Action::Suspend(suspend)));
            }
        });
    }

    #[test]
    fn held_root_press_requires_the_same_action_and_permission() {
        crate::ui::test_both_languages(|_| {
            for suspend in [true, false] {
                for (next, enabled, expected) in [
                    (suspend, true, Some(Action::Suspend(suspend))),
                    (!suspend, true, None),
                    (suspend, false, None),
                ] {
                    let (mut context, mut surface, mut app) = hold_suspend(suspend);
                    app.root[1] = offer_suspend(next, enabled);
                    context.frame(&mut surface, &mut app);
                    (context.input.released, context.input.down) = (true, false);
                    context.frame(&mut surface, &mut app);
                    assert_eq!(
                        app.action.take(),
                        expected,
                        "{suspend} to {next}, enabled={enabled}"
                    );
                }
            }
        });
    }

    #[test]
    fn changed_root_action_keeps_keyboard_navigation_without_replaying_enter() {
        crate::ui::test_both_languages(|_| {
            let (mut context, mut surface, mut app) = choice_menu(CurrentControls::default());
            app.root[1] = offer_suspend(true, true);
            app.menu.focus = Some((0, 1));
            context.frame(&mut surface, &mut app);
            context.frame(&mut surface, &mut app);
            assert_eq!(
                context.accessibility().focus,
                choice_node(&context, &app.root[1].label).0
            );
            app.root[1] = offer_suspend(false, true);
            context.input.keys.push(Key::Enter);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), None);
            assert_eq!(
                context.accessibility().focus,
                choice_node(&context, &app.root[1].label).0
            );
            for (key, index) in [(Key::Up, 0), (Key::Down, 1)] {
                context.input.keys.push(key);
                context.frame(&mut surface, &mut app);
                assert_eq!(
                    context.accessibility().focus,
                    choice_node(&context, &app.root[index].label).0
                );
            }
            context.input.keys.push(Key::Enter);
            context.frame(&mut surface, &mut app);
            assert_eq!(app.action.take(), Some(Action::Suspend(false)));
        });
    }

    #[test]
    fn held_root_press_is_invalidated_by_a_transient_permission_gap() {
        crate::ui::test_both_languages(|_| {
            for suspend in [true, false] {
                let (mut context, mut surface, mut app) = hold_suspend(suspend);
                let (target, _) = choice_node(&context, &app.root[1].label);
                // Lose the offer for one paint before restoring the same operation.
                app.root[1] = offer_suspend(suspend, false);
                context.frame(&mut surface, &mut app);
                let (unavailable, row) = choice_node(&context, &app.root[1].label);
                assert!(row.is_disabled());
                assert_ne!(target, unavailable);
                app.root[1] = offer_suspend(suspend, true);
                context.frame(&mut surface, &mut app);
                assert!(!choice_node(&context, &app.root[1].label).1.is_disabled());
                (context.input.released, context.input.down) = (true, false);
                context.frame(&mut surface, &mut app);
                assert_eq!(
                    app.action.take(),
                    None,
                    "held input survived permission loss"
                );
                let (current, _) = choice_node(&context, &app.root[1].label);
                queue(&mut context, current, accesskit::Action::Click);
                context.frame(&mut surface, &mut app);
                assert_eq!(app.action.take(), Some(Action::Suspend(suspend)));
            }
        });
    }
}
