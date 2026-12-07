use cpui::{Key, Response, Sizing, Style, TableColumn, TableResponse, TableRow, Ui};

use super::workspace::SETTINGS_NOTICE_CLEARANCE;

pub(super) const SCROLLBAR_GUTTER: i32 = 10;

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
    rows: usize,
    min_width: i32,
    row_height: i32,
    render: impl FnMut(&mut TableRow<'_, 'a>, usize),
) {
    // CPUI uses one header row and 3 px for the frame and separator.
    ui.column()
        .w_fill()
        .h_fill()
        .min_h(2 * row_height + 3 + SCROLLBAR_GUTTER)
        .children(|ui| {
            let table = selected_table(
                ui,
                columns,
                rows,
                min_width,
                row_height,
                Sizing::FILL,
                render,
            )
            .response();
            if ui.key_pressed_on(&table, Key::End) {
                // Reveal the last row above the floating notice, even with keyboard-only input.
                let (_, end) = ui
                    .row()
                    .style(Style::row().w(0).h(0).offset(0, SETTINGS_NOTICE_CLEARANCE))
                    .children_with_response(|_| ());
                ui.scroll_into_view(&end);
            }
        });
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
        accesskit::{Action, ActionRequest, Role, TreeId},
        App, Context, Offscreen, Theme,
    };

    #[test]
    fn rules_resize_with_the_window_and_keep_the_last_row_reachable() {
        struct Rules(usize);
        impl App for Rules {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                ui.scroll().w_fill().h_fill().gap(12).children(|ui| {
                    ui.column().h(80);
                    let columns = [TableColumn::new("Rule")];
                    rule_table(ui, &columns, self.0, 440, 48, |row, index| {
                        row.text(format!("Rule {}", index + 1));
                    });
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
