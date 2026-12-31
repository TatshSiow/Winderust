use cpui::{accesskit::Role, Painter, Rect, Sizing, Ui};
use rust_i18n::t;

use crate::metric_values::frame_report::{Span, TIMELINE_BARS};

pub(super) fn view(ui: &mut Ui<'_>, span: &Span, fps: u16) {
    let Some((index, &peak)) = span
        .peaks_ms
        .iter()
        .enumerate()
        .rev()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
    else {
        return;
    };
    let group = span.count.div_ceil(TIMELINE_BARS);
    let first = index * group + 1;
    let last = ((index + 1) * group).min(span.count);
    let budget = 1000.0 / f64::from(fps);
    let top = peak.max(budget);
    let title = t!("frame_report.timeline");
    let scale = t!(
        "frame_report.scale",
        top = format!("{top:.2}"),
        budget = format!("{budget:.2}")
    );
    let peak = format!("{peak:.2}");
    let detail = if group == 1 {
        t!("frame_report.peak", peak = peak, index = first)
    } else {
        let range = if first == last {
            format!("#{first}")
        } else {
            format!("#{first}–#{last}")
        };
        t!(
            "frame_report.grouped_peak",
            peak = peak,
            size = group,
            range = range
        )
    };

    ui.column().w_fill().gap(4).children(|ui| {
        ui.text(&title).font_semibold().w_fill();
        ui.text(&scale).text_sm().muted().w_fill();
        ui.canvas(Sizing::FILL, 80)
            .pointer_events_none()
            .aria_role(Role::Image)
            .aria_label(&title)
            .aria_value(format_args!("{detail} {scale}"))
            .paint(|p| draw(p, span, group, top, budget));
        if span.count > 1 {
            ui.row().w_fill().children(|ui| {
                ui.text("1").text_sm().muted();
                ui.spacer();
                ui.text(t!("frame_report.ordinal")).text_sm().muted();
                ui.spacer();
                ui.text(span.count).text_sm().muted();
            });
        }
        ui.text(detail).text_sm().w_fill();
    });
}

fn draw(p: &mut Painter<'_>, span: &Span, group: usize, top: f64, budget: f64) {
    let (width, height) = p.size();
    if width < 2.0 || height < 6.0 {
        return;
    }
    let theme = *p.theme();
    let bottom = height - 2.0;
    let y = |ms: f64| bottom - (ms / top) as f32 * (bottom - 2.0);
    // The last bucket can be shorter. Place it by interval number, not bucket index.
    let x = |n: usize| n.min(span.count) as f32 / span.count as f32 * width;
    for (i, &ms) in span.peaks_ms.iter().enumerate() {
        let left = x(i * group);
        let right = x((i + 1) * group);
        let w = ((right - left) * 0.75).clamp(1.0, 14.0);
        let start = ((left + right - w) * 0.5).clamp(0.0, width - w);
        p.rect(
            Rect::new(start, y(ms), w, bottom - y(ms)),
            theme.muted_foreground,
        );
    }
    // Outline the dashes so the budget remains legible even in monochrome.
    let line = y(budget);
    for x in (0..width as usize).step_by(10) {
        let from = (x as f32, line);
        let to = ((x as f32 + 6.0).min(width), line);
        p.line(from, to, 4.0, theme.surface);
        p.line(from, to, 1.5, theme.foreground);
    }
}
