use cpui::{Edges, ToastPosition, Tone, Ui};
use std::{borrow::Cow, fmt::Display, time::Duration};

const MAX_TOAST_WIDTH: f32 = 420.0;
const TOAST_MARGIN: f32 = 16.0;
const TOAST_ENTRANCE: f32 = 24.0;

pub(super) fn position(ui: &mut Ui<'_>, chrome_height: f32) {
    let side = ((ui.window_size().0 - MAX_TOAST_WIDTH) * 0.5 - TOAST_MARGIN).max(0.0);
    ui.set_toast_position(ToastPosition::TopCenter);
    ui.set_toast_insets(Edges {
        // CPUI adds its own margin and slides the card in from 24 px above it.
        top: chrome_height + TOAST_ENTRANCE - TOAST_MARGIN,
        left: side,
        right: side,
        ..Edges::default()
    });
}

pub(super) fn error(ui: &mut Ui<'_>, message: impl Display) {
    report(ui, &message.to_string(), Tone::Danger);
}

pub(super) fn warning(ui: &mut Ui<'_>, message: impl Display) {
    report(ui, &message.to_string(), Tone::Warning);
}

pub(super) fn report(ui: &mut Ui<'_>, message: &str, tone: Tone) {
    show(ui, message, tone, None);
}

fn show(ui: &mut Ui<'_>, message: &str, tone: Tone, source: Option<&'static str>) {
    ui.set_toast_position(ToastPosition::TopCenter);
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

    const CHROME_HEIGHT: f32 = 96.0;

    impl App for Fixture {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            position(ui, CHROME_HEIGHT);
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
                assert!(bounds.y0 >= f64::from(CHROME_HEIGHT) && bounds.y1 < 235.0);
            }
        }
    }
}
