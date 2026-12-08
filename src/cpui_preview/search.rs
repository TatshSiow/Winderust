use super::icons::page_icon;
use super::widgets::reveal_progress;
use crate::application::navigation::{
    navigation_search_choices, search_selection, workspace_sections, Page, SearchScope,
};
use cpui::{IconName, Key, Place, Response, Side, Theme, Ui};
use rust_i18n::t;

const RESULT_HEIGHT: f32 = 36.0;

fn field_theme(mut theme: Theme) -> Theme {
    if theme.border != theme.foreground {
        // Keep the field boundary and placeholder visible against the caption.
        theme.border = theme.surface.mix(theme.foreground, 0.48);
        theme.border_strong = theme.border.mix(theme.foreground, 0.2);
        theme.surface = theme.surface.mix(theme.foreground, 0.07);
        theme.muted_foreground = theme.foreground.mix(theme.surface, 0.2);
    }
    theme
}

#[derive(Default)]
pub(super) struct Editor {
    query: String,
    scope: SearchScope,
    selected: usize,
    open: bool,
    focus_input: bool,
}

impl Editor {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn open(&mut self) {
        self.focus_input = true;
        self.open = true;
    }

    pub(super) fn field(
        &mut self,
        ui: &mut Ui<'_>,
        width: f32,
        available: bool,
    ) -> (Response, Response) {
        let (input, field) = ui.row().w(width).children_with_response(|ui| {
            let label = t!("dashboard.search_placeholder");
            ui.with_theme(field_theme(ui.theme()), |ui| {
                ui.text_input(&mut self.query)
                    .placeholder(&label)
                    .aria_label(&label)
                    .icon(IconName::Search)
                    .w_fill()
                    .clearable()
                    .disabled(!available)
                    .response()
            })
        });
        if available
            && !self.open
            && (input.changed()
                || input.clicked()
                || field.pressed()
                || field.clicked()
                || ui.key_pressed_on(&input, Key::Enter))
        {
            self.open();
        }
        if std::mem::take(&mut self.focus_input) {
            ui.focus(&input);
        }
        (input, field)
    }

    pub(super) fn panel(
        &mut self,
        ui: &mut Ui<'_>,
        input: &Response,
        width: f32,
        title_height: f32,
        advanced: bool,
    ) -> Option<Page> {
        let shown = reveal_progress(ui, "function-search", self.open);
        if !self.open {
            return None;
        }
        let (window_width, window_height) = ui.window_size();
        let scrim = ui.theme().scrim;
        let (_, backdrop) = ui
            .overlay(Place::Edge(Side::Bottom))
            .w(window_width)
            .h((window_height - title_height).max(0.0))
            .bg(scrim)
            .children_with_response(|_| {});
        if backdrop.pressed()
            || backdrop.clicked()
            || (ui.input().preedit.is_empty() && ui.key_pressed(Key::Escape))
        {
            self.close(ui);
            return None;
        }
        let height = (window_height - title_height - 80.0).clamp(100.0, 288.0);
        let page = ui
            .overlay(Place::At(
                (window_width - width) / 2.0,
                title_height + 4.0 * shown,
            ))
            .w(width)
            .p(12)
            .gap(8)
            .bg_surface()
            .bordered()
            .rounded_md()
            .opacity(shown)
            .children(|ui| {
                let scopes = std::iter::once(SearchScope::default())
                    .chain(
                        workspace_sections(advanced)
                            .map(|section| SearchScope(Some(section.landing_page))),
                    )
                    .map(|scope| (scope, scope.to_string()))
                    .collect::<Vec<_>>();
                let filter = t!("dashboard.search_filter");
                let (scope_changed, dismiss) =
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text(&filter).muted();
                        let scope_changed = ui
                            .select(&mut self.scope, &scopes)
                            .w_fill()
                            .aria_label(&filter)
                            .changed();
                        (scope_changed, ui.button("Esc").ghost().clicked())
                    });
                if dismiss {
                    self.close(ui);
                    return None;
                }

                let results = navigation_search_choices(&self.query, advanced, self.scope);
                let mut scroll = scope_changed || input.changed();
                if scroll {
                    self.selected = 0;
                }
                if results.is_empty() {
                    if !self.query.trim().is_empty() {
                        ui.text(t!("dashboard.no_matching_functions")).muted();
                    }
                    return None;
                }
                let editing = ui.input();
                if !editing.command && !editing.shift && editing.preedit.is_empty() {
                    for key in [Key::Up, Key::Down] {
                        if ui.key_pressed_on(input, key) {
                            self.selected =
                                search_selection(self.selected, results.len(), key == Key::Down);
                            scroll = true;
                        }
                    }
                    if ui.key_pressed_on(input, Key::Enter) {
                        return results.get(self.selected).copied();
                    }
                }
                let mut page = None;
                let list = ui
                    .list(results.len())
                    .row_height(RESULT_HEIGHT)
                    .h(height.min(results.len() as f32 * RESULT_HEIGHT))
                    .show(|ui, row| {
                        let result = results[row];
                        let label = if result == result.section_landing_page() {
                            result.label()
                        } else {
                            format!("{} · {}", result.label(), result.section_label())
                        };
                        let mut active = self.selected;
                        let response = ui
                            .sidebar_item(&mut active, row, label)
                            .icon(page_icon(result))
                            .response();
                        if response.clicked()
                            || response.changed()
                            || ui.key_pressed_on(&response, Key::Enter)
                            || ui.key_pressed_on(&response, Key::Space)
                        {
                            page = Some(result);
                        }
                    });
                if scroll {
                    ui.scroll_to_row(&list, self.selected);
                }
                page
            });
        if page.is_some() {
            self.close(ui);
        }
        page
    }

    pub(super) fn close(&mut self, ui: &mut Ui<'_>) {
        *self = Self::default();
        ui.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{App, Color, Context, Offscreen};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Search {
        editor: Editor,
        open: bool,
        selected: Option<Page>,
    }

    #[test]
    fn title_search_has_readable_placeholder_and_visible_boundary() {
        let lightness = |color: Color| {
            [color.r, color.g, color.b]
                .into_iter()
                .zip([0.2126, 0.7152, 0.0722])
                .map(|(channel, weight)| {
                    let linear = if channel <= 0.04045 {
                        channel / 12.92
                    } else {
                        ((channel + 0.055) / 1.055).powf(2.4)
                    };
                    weight * linear
                })
                .sum::<f32>()
        };
        let contrast = |a, b| {
            let (a, b) = (lightness(a) + 0.05, lightness(b) + 0.05);
            a.max(b) / a.min(b)
        };
        for caption in [Theme::light(), Theme::dark()] {
            let field = field_theme(caption);
            assert!(contrast(field.muted_foreground, field.surface) >= 4.5);
            assert!(contrast(field.border, caption.surface) >= 3.0);
        }
    }

    #[test]
    fn search_results_enter_below_the_field_without_delaying_focus() {
        for motion in [0.0, 0.1] {
            let mut theme = Theme::dark();
            theme.motion = motion;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create search surface");
            let mut search = Search::default();
            let start = Instant::now();
            let mut frame = |search: &mut Search, tick: u64| {
                context.input.time = Some(start + Duration::from_millis(16 * tick));
                surface.invalidate();
                context.frame(&mut surface, search);
                let tree = context.accessibility();
                let filter = tree.nodes.iter().find_map(|(_, node)| {
                    (node.label() == Some(t!("dashboard.search_filter").as_ref()))
                        .then(|| node.bounds())
                        .flatten()
                });
                let focused = tree.nodes.iter().any(|(id, node)| {
                    *id == tree.focus
                        && node.label() == Some(t!("dashboard.search_placeholder").as_ref())
                });
                (filter, focused)
            };
            assert!(frame(&mut search, 0).0.is_none());
            search.open = true;
            let (entering, focused) = frame(&mut search, 1);
            assert!(focused, "Search accepts input during its first frame");
            let entering = entering.expect("entering results");
            for tick in 2..16 {
                frame(&mut search, tick);
            }
            let settled = frame(&mut search, 16).0.expect("settled results");
            assert_eq!(entering.x0, settled.x0);
            assert!(entering.y0 >= 36.0);
            assert_eq!(entering.y0 < settled.y0, motion > 0.0);
        }
    }

    impl App for Search {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if std::mem::take(&mut self.open) {
                self.editor.open();
            }
            let width = 280.0;
            let input = ui
                .row()
                .w_fill()
                .h(36)
                .center()
                .children(|ui| self.editor.field(ui, width, true).0);
            if let Some(page) = self.editor.panel(ui, &input, width, 36.0, true) {
                self.selected = Some(page);
            }
        }
    }

    #[test]
    fn search_navigates_from_the_input_and_resets_when_reopened() {
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create search surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut search = Search {
            open: true,
            ..Search::default()
        };
        context.frame(&mut surface, &mut search);
        context.input.text.push_str("process");
        context.frame(&mut surface, &mut search);
        assert_eq!(search.editor.query, "process");
        let results = navigation_search_choices("process", true, SearchScope::default());
        context.input.push_key(Key::Down);
        context.frame(&mut surface, &mut search);
        assert_eq!(search.editor.selected, 1);
        context.input.push_key(Key::Enter);
        context.frame(&mut surface, &mut search);
        assert_eq!(search.selected, Some(results[1]));

        search.open = true;
        surface.invalidate();
        context.frame(&mut surface, &mut search);
        assert!(search.editor.query.is_empty());
        assert_eq!(search.editor.selected, 0);
        assert_eq!(search.editor.scope, SearchScope::default());
    }

    #[test]
    fn field_click_opens_aligned_results_and_workspace_press_clears_focus() {
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create search surface");
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut search = Search::default();
        context.frame(&mut surface, &mut search);
        let bounds = |context: &Context, label: &str| {
            context.accessibility().nodes.iter().find_map(|(_, node)| {
                (node.label() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
        };
        let input = bounds(&context, &t!("dashboard.search_placeholder")).expect("Search field");
        let input_focused = |context: &Context| {
            let tree = context.accessibility();
            tree.nodes.iter().any(|(id, node)| {
                *id == tree.focus
                    && node.label() == Some(t!("dashboard.search_placeholder").as_ref())
            })
        };
        let field_center = (
            ((input.x0 + input.x1) * 0.5) as f32,
            ((input.y0 + input.y1) * 0.5) as f32,
        );
        let click_field = |surface: &mut Offscreen, search: &mut Search, context: &mut Context| {
            context.input.pointer = Some(field_center);
            (context.input.pressed, context.input.down) = (true, true);
            context.frame(surface, search);
            (context.input.released, context.input.down) = (true, false);
            context.frame(surface, search);
        };
        click_field(&mut surface, &mut search, &mut context);
        assert!(search.editor.is_open());
        assert!(input_focused(&context));
        let filter = bounds(&context, &t!("dashboard.search_filter")).expect("Search filter");
        assert!(filter.y0 >= 40.0 && filter.y0 < 80.0);
        assert!(filter.x0 >= 140.0 && filter.x1 <= 420.0);
        context.input.pointer = Some((32.0, 300.0));
        (context.input.pressed, context.input.down) = (true, true);
        context.frame(&mut surface, &mut search);
        assert!(!search.editor.is_open(), "outside press dismisses Search");
        assert!(!input_focused(&context));

        (context.input.released, context.input.down) = (true, false);
        context.input.text.push_str("process");
        context.frame(&mut surface, &mut search);
        assert!(!search.editor.is_open());
        assert!(search.editor.query.is_empty());
        assert!(search.selected.is_none());

        click_field(&mut surface, &mut search, &mut context);
        assert!(search.editor.is_open());
        assert!(input_focused(&context));
    }
}
