use cpui::{Edges, IconName, Motion, Place, Side, ToastPosition, Tone, Ui};
use std::{borrow::Cow, fmt::Display, time::Duration};

use super::table::SCROLLBAR_GUTTER;

const TOAST_WIDTH: f32 = 360.0;
const MAX_TOAST_WIDTH: f32 = 420.0;
const TOAST_MARGIN: f32 = 16.0;
const TOAST_ENTRANCE: f32 = 24.0;
const BOTTOM_INSET: f32 = TOAST_MARGIN + SCROLLBAR_GUTTER as f32;

fn width(ui: &Ui<'_>) -> f32 {
    (TOAST_WIDTH * ui.theme().text_scale)
        .min(MAX_TOAST_WIDTH)
        .min((ui.window_size().0 - 2.0 * TOAST_MARGIN).max(0.0))
}

/// `None` holds the toast stack in place while the action card fades.
pub(super) fn position(ui: &mut Ui<'_>, reserve: Option<f32>, animate: bool) -> f32 {
    let (last_reserve, last_inset) = ui.local("toast-stack", || (0.0, 0.0));
    let span = reserve.filter(|&value| value > 0.0).unwrap_or(last_reserve);
    // CPUI scales transition duration by the distance between its targets.
    let duration = if animate { 0.167 / span.max(1.0) } else { 0.0 };
    let motion = Motion::new(duration).cubic_bezier(0.2, 0.0, 0.0, 1.0);
    let inset = ui.animate_with("toast-stack-inset", reserve.unwrap_or(last_inset), motion);
    ui.local_mut(
        "toast-stack",
        || (span, inset),
        |state| *state = (span, inset),
    );
    set_bottom(ui, BOTTOM_INSET + inset);
    inset
}

fn set_bottom(ui: &mut Ui<'_>, bottom: f32) {
    let side = ((ui.window_size().0 - width(ui)) * 0.5 - TOAST_MARGIN).max(0.0);
    ui.set_toast_position(ToastPosition::BottomCenter);
    ui.set_toast_insets(Edges {
        bottom: bottom - TOAST_MARGIN,
        left: side,
        right: side,
        ..Edges::default()
    });
}

pub(super) fn avoid_footer(ui: &mut Ui<'_>, footer: cpui::Rect) {
    let height = ui.window_size().1;
    let toast_height = ui.theme().control_height + 2.0 * ui.theme().spacing;
    if footer.h > 0.0 && height - footer.y - footer.h < BOTTOM_INSET + toast_height {
        set_bottom(ui, height - footer.y + ui.theme().spacing);
    }
}

pub(super) fn inline_actions(ui: &Ui<'_>) -> bool {
    width(ui) >= 300.0 * ui.theme().text_scale
}

pub(super) fn action_card(
    ui: &mut Ui<'_>,
    shown: f32,
    open: bool,
    rows: u8,
    content: impl FnOnce(&mut Ui<'_>),
) {
    let theme = ui.theme();
    let padding = theme.spacing * 1.5;
    let rows = f32::from(rows);
    let height = rows * theme.control_height + (rows - 1.0) * theme.spacing + 2.0 * padding;
    let width = width(ui);
    let x = (ui.window_size().0 - width) * 0.5;
    // Leave room for native toasts to enter from below without crossing the card.
    let reserve = height
        + if theme.motion > 0.0 {
            TOAST_ENTRANCE
        } else {
            theme.spacing
        };
    let inset = position(ui, open.then_some(reserve), open);
    let slide = (reserve - inset).max(0.0) + 8.0 * (1.0 - shown);
    ui.overlay(Place::Edge(Side::Bottom))
        .w(width)
        .h(height)
        .p(padding)
        .gap(theme.spacing)
        .bg_surface()
        .bordered()
        .rounded_lg()
        .shadow_lg()
        .opacity(shown)
        .offset(x, slide - BOTTOM_INSET)
        .children(content);
}

pub(super) fn action_title(ui: &mut Ui<'_>, icon: IconName, title: &str) {
    let theme = ui.theme();
    ui.row()
        .w_fill()
        .h(theme.control_height)
        .gap(theme.spacing)
        .items_center()
        .children(|ui| {
            ui.icon(icon).text_color(theme.muted_foreground);
            ui.text(title).font_semibold().truncate();
        });
}

pub(super) fn error(ui: &mut Ui<'_>, message: impl Display) {
    report(ui, &message.to_string(), Tone::Danger);
}

pub(super) fn warning(ui: &mut Ui<'_>, message: impl Display) {
    report(ui, &message.to_string(), Tone::Warning);
}

pub(super) fn success(ui: &mut Ui<'_>, message: &str) {
    report(ui, message, Tone::Success);
}

pub(super) fn report(ui: &mut Ui<'_>, message: &str, tone: Tone) {
    show(ui, message, tone, None);
}

fn show(ui: &mut Ui<'_>, message: &str, tone: Tone, source: Option<&'static str>) {
    ui.set_toast_position(ToastPosition::BottomCenter);
    let (title, detail) = message.split_once('\n').unwrap_or((message, ""));
    let toast = ui
        .toast(compact(title, 150))
        .tone(tone)
        .duration(Duration::from_secs(5));
    let toast = match source {
        Some(source) => toast.key(source),
        None => toast.key(message),
    };
    if !detail.trim().is_empty() {
        toast.description(compact(detail.trim_end(), 240));
    }
}

fn compact(text: &str, limit: usize) -> Cow<'_, str> {
    if text.len() <= limit && text.lines().take(7).count() <= 6 {
        return Cow::Borrowed(text);
    }
    // Keep the diagnostic location and final reason visible in a compact window.
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.len() <= limit {
        return Cow::Owned(joined);
    }
    let head = limit / 2;
    let tail = limit - head - 1;
    let head_end = joined.floor_char_boundary(head);
    let tail_start = joined.ceil_char_boundary(joined.len() - tail);
    Cow::Owned(format!("{}…{}", &joined[..head_end], &joined[tail_start..]))
}

#[derive(Default)]
pub(super) struct Observed(Option<String>);

impl Observed {
    pub(super) fn update(
        &mut self,
        ui: &mut Ui<'_>,
        source: &'static str,
        message: Option<&str>,
        tone: Tone,
    ) {
        if self.0.as_deref() == message {
            return;
        }
        self.0 = message.map(str::to_owned);
        if let Some(message) = message {
            show(ui, message, tone, Some(source));
        }
    }
}

#[test]
fn toasts_expire_after_five_seconds() {
    use cpui::{accesskit::Role, App, Context, Offscreen, Theme};
    use std::time::Instant;

    struct Fixture(Option<Tone>);

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            position(ui, Some(0.0), false);
            if let Some(tone) = self.0.take() {
                report(ui, "Test message", tone);
            }
        }
    }

    for tone in [Tone::Success, Tone::Warning, Tone::Danger] {
        let mut fixture = Fixture(Some(tone));
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("toast test surface");
        let start = Instant::now();

        for (ms, visible) in [(0, true), (4_999, true), (5_000, false)] {
            context.input.time = Some(start + Duration::from_millis(ms));
            surface.invalidate();
            context.frame(&mut surface, &mut fixture);
            let tree = context.accessibility();
            let found = tree.nodes.iter().find(|(_, node)| {
                node.role() == Role::Status && node.label() == Some("Test message")
            });
            assert_eq!(found.is_some(), visible, "{tone:?} at {ms} ms");
            if let Some((_, toast)) = found.filter(|_| ms == 4_999) {
                let bounds = toast.bounds().expect("visible toast bounds");
                assert!(((bounds.x0 + bounds.x1) / 2.0 - 280.0).abs() <= 1.0);
                assert_eq!(bounds.y1, 470.0 - f64::from(BOTTOM_INSET));
            }
        }
    }
}
