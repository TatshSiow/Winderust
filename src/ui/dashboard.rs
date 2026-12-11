use super::colors::{contrast_ratio, relative_luminance};
use super::widgets::settings_card;
use crate::action_log::ActionLogEntry;
use crate::application::action_log_values::{
    action_log_feature_label, action_log_result_label, action_log_time_label,
};
use crate::application::dashboard_values::{
    cpu_frequency_label, io_rate_label, memory_available_value_label, memory_range_label,
    memory_usage_value_label, metric_value_parts, usage_percentage_label,
};
use crate::backend::dashboard_metrics::{ChargingStatus, Sample, SampleTimestamp, MAX_SAMPLE_GAP};
use crate::memory_units::capacity_label;
use crate::platform::windows::local_clock::local_time;
use cpui::{
    accesskit::Role, Color, Container, Key, Painter, Path, Place, Rect, Sizing, StrokeStyle, Style,
    Theme, Ui,
};
use jiff::Timestamp;
use rust_i18n::t;
use std::{
    collections::VecDeque,
    ops::Range,
    time::{Duration, Instant},
};

const HISTORY_WINDOW: Duration = Duration::from_secs(60);
const METRIC_CARD_HEIGHT: u32 = 118;
const WIDE_METRIC_CARD_WIDTH: f32 = 216.0;
const METRIC_READOUT_HEIGHT: u32 = 42;
const COMPACT_PLOT_HEIGHT: u32 = 42;
const WIDE_PLOT_HEIGHT: u32 = 80;
const STATUS_STRIP_MIN_ROW_WIDTH: f32 = 900.0;
const STATUS_STRIP_MIN_PAIR_WIDTH: f32 = 480.0;
const STATUS_CARD_GAP: i32 = 8;
const STATUS_CARD_PADDING_X: i32 = 12;

fn status_card<'u, 'a>(ui: &'u mut Ui<'a>) -> Container<'u, 'a> {
    let min_height = ui.theme().control_height_sm + 8.0;
    settings_card(ui)
        .flex_row()
        .px(STATUS_CARD_PADDING_X)
        .py(4)
        .gap(8)
        .min_h(min_height)
        .items_center()
}

#[derive(Default)]
pub(super) struct Dashboard {
    latest: Sample,
    history: VecDeque<Sample>,
    inspection: Option<(Chart, Instant)>,
}

impl Dashboard {
    pub(super) fn status_cards(
        &self,
        ui: &mut Ui<'_>,
        current_plan: &str,
        latest_action: Option<&ActionLogEntry>,
    ) -> bool {
        let charging_status = t!(match self.latest.charging_status {
            ChargingStatus::Collecting => "dashboard.collecting",
            ChargingStatus::Unavailable => "common.unavailable",
            ChargingStatus::Charging => "dashboard.charging",
            ChargingStatus::PluggedIn => "power_source.plugged_in",
            ChargingStatus::OnBattery => "power_source.on_battery",
        });
        let width = ui.available_width() / ui.theme().text_scale.max(1.0);
        let cards = if width >= STATUS_STRIP_MIN_ROW_WIDTH {
            ui.row()
        } else if width >= STATUS_STRIP_MIN_PAIR_WIDTH {
            ui.grid_cols(2)
        } else {
            ui.column()
        };
        let cards = cards.w_fill().gap(STATUS_CARD_GAP).items_stretch();
        cards.children(|ui| {
            for (label, value) in [
                (t!("dashboard.charging_status"), charging_status.as_ref()),
                (t!("common.current_power_plan"), current_plan),
            ] {
                status_card(ui).children(|ui| {
                    ui.text(label).text_sm().font_semibold();
                    ui.text(value)
                        .w_fill()
                        .text_sm()
                        .muted()
                        .truncate()
                        .tooltip(value);
                });
            }
            let activity_card = status_card(ui).w(Sizing::Grow(2.0)).col_span(2);
            activity_card.children(|ui| {
                ui.text(t!("dashboard.recent_activity"))
                    .text_sm()
                    .font_semibold();
                let description = latest_action.map_or_else(
                    || t!("action_log.empty").into_owned(),
                    |entry| {
                        format!(
                            "{} · {} · {}",
                            action_log_feature_label(entry.feature),
                            action_log_result_label(entry.result),
                            entry.reason
                        )
                    },
                );
                ui.text(&description)
                    .w_fill()
                    .text_sm()
                    .muted()
                    .truncate()
                    .when_some(latest_action, |text, entry| {
                        text.tooltip(format_args!(
                            "{} · {description}",
                            action_log_time_label(entry.timestamp_epoch_ms)
                        ))
                    });
                ui.button(t!("dashboard.view_log")).link().small().clicked()
            })
        })
    }

    pub(super) fn record(&mut self, sample: Sample) {
        self.latest = sample;
        if let Some(timestamp) = sample.captured_at {
            self.history.retain(|entry| {
                entry.captured_at.is_some_and(|entry| {
                    timestamp.instant.duration_since(entry.instant) <= HISTORY_WINDOW
                })
            });
            self.history.push_back(sample);
        }
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, contrast: bool) {
        self.view_at(ui, Instant::now(), contrast);
    }

    fn view_at(&mut self, ui: &mut Ui<'_>, now: Instant, contrast: bool) {
        let end = self.latest.captured_at.map(|at| at.instant);
        let overdue = end.is_some_and(|end| now.duration_since(end) > MAX_SAMPLE_GAP);
        let timeline = Timeline::new(
            &self.history,
            if overdue { now } else { end.unwrap_or(now) },
            self.latest.cpu.base_frequency_mhz,
        );
        if self
            .inspection
            .is_some_and(|(_, instant)| timeline.sample_at(instant).is_none())
        {
            self.inspection = None;
        }
        let latest = if overdue {
            Sample::default()
        } else {
            self.latest
        };
        let wide = (ui.available_width() - 24.0) / 4.0 >= WIDE_METRIC_CARD_WIDTH;
        let style = ChartStyle {
            colors: chart_colors(&ui.theme(), contrast),
            contrast,
        };
        ui.grid_cols(4).gap(8).children(|ui| {
            for chart in [Chart::Cpu, Chart::Memory, Chart::Disk, Chart::Network] {
                chart.card(ui, latest, &timeline, &mut self.inspection, wide, style);
            }
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Chart {
    Cpu,
    Memory,
    Disk,
    Network,
}

type Details = [Option<(&'static str, String)>; 2];

#[derive(Clone, Copy)]
struct ChartStyle {
    colors: [Color; 2],
    contrast: bool,
}

impl Chart {
    fn card(
        self,
        ui: &mut Ui<'_>,
        latest: Sample,
        timeline: &Timeline<'_>,
        inspection: &mut Option<(Self, Instant)>,
        wide: bool,
        style: ChartStyle,
    ) {
        let inspected = inspection
            .filter(|(chart, _)| *chart == self)
            .and_then(|(_, at)| timeline.sample_at(at));
        let (title, value, _) = self.current_values(&latest);
        let maximum = self.maximum(timeline);
        let accessibility_value = inspected
            .map(|sample| self.readout(timeline, sample, false))
            .unwrap_or_else(|| value.clone());
        let plot_height = if wide {
            WIDE_PLOT_HEIGHT
        } else {
            COMPACT_PLOT_HEIGHT
        };
        settings_card(ui)
            .p(8)
            .gap(2)
            .h(METRIC_CARD_HEIGHT)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(6).children(|ui| {
                    ui.column()
                        .size(6, 6)
                        .rounded(3)
                        .bg(style.colors[0])
                        .children(|_| {});
                    ui.text(t!(title))
                        .text_size(13)
                        .font_semibold()
                        .w_fill()
                        .truncate();
                    if wide {
                        let ceiling = match self {
                            Self::Cpu => Some("100%".to_owned()),
                            Self::Memory => latest.memory.total_physical_bytes.map(capacity_label),
                            Self::Disk | Self::Network => {
                                maximum.map(|value| io_rate_label(Some(value)))
                            }
                        };
                        if let Some(ceiling) = ceiling {
                            ui.text(ceiling).text_size(11).muted();
                        }
                    }
                });
                let body = if wide {
                    ui.row().gap(6).items_center()
                } else {
                    ui.column()
                };
                let plot = body.w_fill().children(|ui| {
                    let width = if wide { 108.into() } else { Sizing::FILL };
                    ui.column()
                        .w(width)
                        .h(METRIC_READOUT_HEIGHT)
                        .overflow_hidden()
                        .children(|ui| {
                            self.card_values(ui, latest, timeline, inspected, &value);
                        });
                    ui.stack().w_fill().h(plot_height).children(|ui| {
                        let pointer = ui.pointer();
                        let mut hover = None;
                        let plot = ui
                            .canvas(Sizing::FILL, plot_height)
                            .keys(&[Key::Left, Key::Right, Key::Escape])
                            .aria_role(Role::Image)
                            .aria_label(t!(title))
                            .aria_value(&accessibility_value)
                            .paint(|painter| {
                                let rect = painter.response().rect();
                                if let Some((x, _)) = pointer.filter(|&(x, y)| rect.contains(x, y))
                                {
                                    hover = Some(timeline.hover((x - rect.x) / rect.w));
                                }
                                let hovered = hover
                                    .as_ref()
                                    .and_then(|(_, sample)| *sample)
                                    .filter(|sample| self.has_reading(timeline, sample));
                                self.draw(
                                    painter,
                                    timeline,
                                    hovered.or(inspected),
                                    maximum.unwrap_or(1.0),
                                    style,
                                );
                            });
                        if let Some((range, sample)) = hover {
                            let rect = plot.rect();
                            // CPUI redraws on a hit-target change, even when the pointer stays on the plot.
                            let (_, target) = ui
                                .row()
                                .style(
                                    Style::row()
                                        .w((range.end - range.start) * rect.w)
                                        .h(plot_height)
                                        .offset(range.start * rect.w, 0),
                                )
                                .children_with_response(|_| {});
                            if let Some(sample) = sample.filter(|sample| {
                                target.hovered() && self.has_reading(timeline, sample)
                            }) {
                                let theme = ui.theme();
                                ui.overlay(Place::Below(target.rect()))
                                    .style(
                                        Style::column()
                                            .gap(3)
                                            .p(8)
                                            .bg(theme.tooltip)
                                            .rounded(theme.radius_sm),
                                    )
                                    .children(|ui| {
                                        for line in self.readout(timeline, sample, true).lines() {
                                            let label = line
                                                .strip_prefix(series_marker(true, 0))
                                                .or_else(|| {
                                                    line.strip_prefix(series_marker(true, 1))
                                                })
                                                .unwrap_or(line);
                                            ui.text(line)
                                                .text_sm()
                                                .aria_value(label)
                                                .text_color(theme.tooltip_foreground);
                                        }
                                    });
                            }
                            if target.clicked() {
                                ui.focus(&plot);
                            }
                        }
                        plot
                    })
                });
                let direction = if ui.key_pressed_on(&plot, Key::Left) {
                    Some(false)
                } else if ui.key_pressed_on(&plot, Key::Right) {
                    Some(true)
                } else {
                    None
                };
                let next = if let Some(newer) = direction {
                    self.step(timeline, inspected, newer)
                        .map(|instant| (self, instant))
                } else if ui.key_pressed_on(&plot, Key::Escape) && inspected.is_some() {
                    None
                } else {
                    *inspection
                };
                if *inspection != next {
                    *inspection = next;
                    ui.request_repaint();
                }
            });
    }

    fn card_values(
        self,
        ui: &mut Ui<'_>,
        latest: Sample,
        timeline: &Timeline<'_>,
        inspected: Option<&Sample>,
        value: &str,
    ) {
        if let Some(sample) = inspected {
            ui.text(sample_time(sample))
                .text_size(11)
                .muted()
                .truncate();
            for (series, detail) in self.series_values(timeline, sample).into_iter().enumerate() {
                if let Some((label, value)) = detail {
                    let marker = series_marker(self != Self::Memory, series);
                    let detail = format!("{} · {value}", t!(label));
                    ui.text(format_args!("{marker}{detail}"))
                        .text_size(11)
                        .truncate()
                        .aria_value(&detail)
                        .tooltip(&detail);
                }
            }
        } else {
            let (number, unit) = metric_value_parts(value);
            ui.row().gap(4).items_baseline().children(|ui| {
                ui.text(number)
                    .text_size(if unit.is_empty() { 14 } else { 22 })
                    .truncate()
                    .tooltip(value);
                if !unit.is_empty() {
                    ui.text(unit).text_size(12).muted();
                }
            });
            let secondary = match self {
                Self::Cpu => latest
                    .cpu
                    .frequency_mhz
                    .map(|mhz| cpu_frequency_label(Some(mhz))),
                Self::Memory => latest
                    .memory
                    .used_physical_bytes
                    .zip(latest.memory.total_physical_bytes)
                    .map(|_| memory_usage_value_label(latest.memory)),
                Self::Disk | Self::Network => None,
            };
            if let Some(secondary) = secondary {
                ui.text(&secondary)
                    .text_size(11)
                    .muted()
                    .truncate()
                    .tooltip(&secondary);
            }
        }
    }

    fn current_values(self, sample: &Sample) -> (&'static str, String, Details) {
        match self {
            Chart::Cpu => (
                "dashboard.by_cpu_load",
                usage_percentage_label(sample.cpu.percent),
                [
                    Some((
                        "dashboard.cpu_frequency",
                        cpu_frequency_label(sample.cpu.frequency_mhz),
                    )),
                    None,
                ],
            ),
            Chart::Memory => (
                "dashboard.memory_usage",
                usage_percentage_label(sample.memory.percent),
                [
                    Some((
                        "dashboard.memory_used",
                        memory_usage_value_label(sample.memory),
                    )),
                    Some((
                        "dashboard.memory_available",
                        memory_available_value_label(sample.memory),
                    )),
                ],
            ),
            Chart::Disk => (
                "dashboard.io_usage",
                io_rate_label(sample.io.bytes_per_second),
                [
                    Some((
                        "dashboard.io_read",
                        io_rate_label(sample.io.read_bytes_per_second),
                    )),
                    Some((
                        "dashboard.io_write",
                        io_rate_label(sample.io.write_bytes_per_second),
                    )),
                ],
            ),
            Chart::Network => (
                "dashboard.network_usage",
                io_rate_label(sample.network.bytes_per_second),
                [
                    Some((
                        "dashboard.network_download",
                        io_rate_label(sample.network.download_bytes_per_second),
                    )),
                    Some((
                        "dashboard.network_upload",
                        io_rate_label(sample.network.upload_bytes_per_second),
                    )),
                ],
            ),
        }
    }

    fn readings(self, timeline: &Timeline<'_>, sample: &Sample) -> [Option<f64>; 2] {
        let values = match self {
            Self::Cpu => [
                sample.cpu.percent.map(f64::from),
                sample.cpu.frequency_mhz.map(|frequency| {
                    let range = f64::from(
                        timeline
                            .peak_frequency
                            .saturating_sub(timeline.base_frequency),
                    );
                    let above_base = f64::from(frequency.saturating_sub(timeline.base_frequency));
                    100.0 * above_base / range.max(1.0)
                }),
            ],
            Self::Memory => [sample.memory.percent.map(f64::from), None],
            Self::Disk => [
                sample.io.read_bytes_per_second,
                sample.io.write_bytes_per_second,
            ],
            Self::Network => [
                sample.network.download_bytes_per_second,
                sample.network.upload_bytes_per_second,
            ],
        };
        values.map(|value| value.filter(|value| value.is_finite()))
    }

    fn has_reading(self, timeline: &Timeline<'_>, sample: &Sample) -> bool {
        self.readings(timeline, sample)
            .into_iter()
            .any(|value| value.is_some())
    }

    fn series_values(self, timeline: &Timeline<'_>, sample: &Sample) -> Details {
        let (title, current, details) = self.current_values(sample);
        let series = match self {
            Self::Cpu => [Some((title, current)), details.into_iter().next().flatten()],
            Self::Memory => [Some((title, current)), None],
            Self::Disk | Self::Network => details,
        };
        let readings = self.readings(timeline, sample);
        let mut readings = readings.into_iter();
        series.map(|value| {
            let available = readings.next().flatten().is_some();
            value.map(|(name, value)| {
                (
                    name,
                    if available {
                        value
                    } else {
                        t!("common.unavailable").into_owned()
                    },
                )
            })
        })
    }

    fn readout(self, timeline: &Timeline<'_>, sample: &Sample, show_markers: bool) -> String {
        use std::fmt::Write;

        let mut text = sample_time(sample);
        for (series, detail) in self.series_values(timeline, sample).into_iter().enumerate() {
            if let Some((name, value)) = detail {
                let marker = series_marker(show_markers && self != Self::Memory, series);
                let _ = write!(text, "\n{marker}{} · {value}", t!(name));
            }
        }
        if self == Self::Memory {
            let memory = sample.memory;
            let commit = memory.system_commit.map_or_else(
                || t!("common.unknown").into_owned(),
                |commit| memory_range_label(commit.committed_bytes, commit.limit_bytes),
            );
            let _ = write!(
                text,
                "\n{} · {}\n{} · {}\n{}",
                t!("dashboard.memory_used"),
                memory_usage_value_label(memory),
                t!("dashboard.memory_available"),
                memory_available_value_label(memory),
                t!("dashboard.memory_committed", amount = commit),
            );
        }
        text
    }

    fn step(
        self,
        timeline: &Timeline<'_>,
        sample: Option<&Sample>,
        newer: bool,
    ) -> Option<Instant> {
        let mut timestamps = timeline.samples().filter_map(|(_, at, observed)| {
            self.has_reading(timeline, observed).then_some(at.instant)
        });
        match sample.and_then(|sample| sample.captured_at) {
            None => timestamps.next_back(),
            Some(at) if newer => timestamps
                .find(|&time| time > at.instant)
                .or(Some(at.instant)),
            Some(at) => timestamps
                .rfind(|&time| time < at.instant)
                .or(Some(at.instant)),
        }
    }

    fn maximum(self, timeline: &Timeline<'_>) -> Option<f64> {
        if matches!(self, Self::Cpu | Self::Memory) {
            return Some(100.0);
        }
        let peak = timeline
            .samples()
            .filter_map(|(_, _, sample)| {
                let [first, second] = self.readings(timeline, sample);
                (first.is_some() || second.is_some())
                    .then(|| first.unwrap_or_default() + second.unwrap_or_default())
            })
            .reduce(f64::max)?
            .max(1.0);
        let decade = 10_f64.powf(peak.log10().floor());
        Some(
            [decade, 2.0 * decade, 5.0 * decade, 10.0 * decade]
                .into_iter()
                .find(|&ceiling| ceiling >= peak)
                .unwrap_or(peak),
        )
    }

    fn draw(
        self,
        painter: &mut Painter<'_>,
        timeline: &Timeline<'_>,
        selected: Option<&Sample>,
        maximum: f64,
        style: ChartStyle,
    ) {
        let (width, height) = painter.size();
        if width < 2.0 || height < 2.0 {
            return;
        }
        let width = width - 1.0;
        let height = height - 1.0;
        let theme = painter.theme();
        let grid_color = theme.border;
        let secondary = theme.muted_foreground;
        if !style.contrast {
            for y in [0.0, height] {
                painter.line((0.0, y), (width, y), 1.0, grid_color);
            }
        }
        let plot_y = |value: f64| (1.0 - (value / maximum).clamp(0.0, 1.0) as f32) * height;

        for (series, color) in style.colors.into_iter().enumerate() {
            let dashed = series == 1;
            let mut path = dashed.then(Path::new);
            let mut previous = None;
            for (fraction, at, sample) in timeline.samples() {
                let point = self.readings(timeline, sample)[series]
                    .map(|value| (at.instant, (fraction * width, plot_y(value))));
                match (previous, point) {
                    (Some((previous_time, from)), Some((time, to)))
                        if time.duration_since(previous_time) <= MAX_SAMPLE_GAP =>
                    {
                        if let Some(path) = &mut path {
                            path.line_to(to.0, to.1);
                        } else {
                            painter.line(from, to, 1.5, color);
                        }
                    }
                    (_, Some((_, point))) => {
                        if let Some(path) = &mut path {
                            path.move_to(point.0, point.1);
                        }
                        draw_marker(painter, point, 1.0, 1.0, color, dashed);
                    }
                    _ => {}
                }
                previous = point;
            }
            if let Some(path) = path.filter(|path| !path.is_empty()) {
                painter.stroke_path(&path, StrokeStyle::new(1.5).dash(&[4.0, 3.0], 0.0), color);
            }
        }
        if let Some((sample, at)) =
            selected.and_then(|sample| sample.captured_at.map(|at| (sample, at)))
        {
            let x = timeline.position(at.instant) * width;
            for y in (0..height as u32).step_by(8) {
                let y = y as f32;
                painter.line((x, y), (x, (y + 4.0).min(height)), 1.0, secondary);
            }
            for (series, (value, color)) in self
                .readings(timeline, sample)
                .into_iter()
                .zip(style.colors)
                .enumerate()
            {
                if let Some(value) = value {
                    draw_marker(
                        painter,
                        (
                            x.clamp(3.0, width.max(6.0) - 3.0),
                            plot_y(value).clamp(3.0, height - 3.0),
                        ),
                        3.0,
                        2.0,
                        color,
                        series == 1,
                    );
                }
            }
        }
    }
}

fn chart_colors(theme: &Theme, contrast: bool) -> [Color; 2] {
    if contrast {
        return [theme.foreground; 2];
    }
    let surface = relative_luminance(theme.surface);
    let ink = if contrast_ratio(surface, 0.0) > contrast_ratio(surface, 1.0) {
        Color::hex(0x000000)
    } else {
        Color::hex(0xffffff)
    };
    // Allow for rounding to the colors painted on the chart surface.
    let readable = |luminance| contrast_ratio(luminance, surface) >= 3.05;
    let accent = theme.accent;
    let primary = [accent, accent.mix(ink, 0.5)]
        .into_iter()
        .find(|&color| readable(relative_luminance(color)))
        .unwrap_or(ink);
    let primary_luminance = relative_luminance(primary);
    let secondary = [
        primary.mix(theme.surface, 0.40),
        primary.mix(ink, 0.55),
        theme.muted_foreground,
    ]
    .into_iter()
    .find(|&color| {
        let luminance = relative_luminance(color);
        readable(luminance) && contrast_ratio(luminance, primary_luminance) >= 1.6
    })
    .unwrap_or(ink);
    [primary, secondary]
}

fn series_marker(show: bool, series: usize) -> &'static str {
    if !show {
        ""
    } else if series == 0 {
        "● "
    } else {
        "■ "
    }
}

fn draw_marker(
    painter: &mut Painter<'_>,
    (x, y): (f32, f32),
    radius: f32,
    stroke: f32,
    color: Color,
    square: bool,
) {
    if square {
        painter.rect(
            Rect::new(x - radius, y - radius, radius * 2.0, radius * 2.0),
            color,
        );
    } else {
        painter.circle((x, y), radius, stroke, color);
    }
}

struct Timeline<'a> {
    history: &'a VecDeque<Sample>,
    end: Instant,
    base_frequency: u32,
    peak_frequency: u32,
}

impl<'a> Timeline<'a> {
    fn new(history: &'a VecDeque<Sample>, end: Instant, base_frequency: Option<u32>) -> Self {
        let mut timeline = Self {
            history,
            end,
            base_frequency: 0,
            peak_frequency: 0,
        };
        let frequencies = || {
            timeline
                .samples()
                .filter_map(|(_, _, sample)| sample.cpu.frequency_mhz)
        };
        let low = base_frequency.or_else(|| frequencies().min()).unwrap_or(0);
        let peak = frequencies().max().unwrap_or(0);
        timeline.base_frequency = low;
        timeline.peak_frequency = peak;
        timeline
    }

    fn position(&self, at: Instant) -> f32 {
        let age = self.end.duration_since(at).as_secs_f32();
        1.0 - age / HISTORY_WINDOW.as_secs_f32()
    }

    fn samples(&self) -> impl DoubleEndedIterator<Item = (f32, SampleTimestamp, &'a Sample)> + '_ {
        self.history.iter().filter_map(|sample| {
            let at = sample.captured_at?;
            let position = self.position(at.instant);
            (position >= 0.0).then_some((position, at, sample))
        })
    }

    fn sample_at(&self, instant: Instant) -> Option<&'a Sample> {
        self.samples()
            .find_map(|(_, at, sample)| (at.instant == instant).then_some(sample))
    }

    fn hover(&self, position: f32) -> (Range<f32>, Option<&'a Sample>) {
        let radius = MAX_SAMPLE_GAP.as_secs_f32() / (2.0 * HISTORY_WINDOW.as_secs_f32());
        let mut samples = self.samples().peekable();
        let mut left = 0.0_f32;
        let mut previous = None;
        while let Some((center, _, sample)) = samples.next() {
            let start = previous
                .map_or(center - radius, |prev| {
                    f32::midpoint(prev, center).max(center - radius)
                })
                .max(0.0);
            if position < start {
                return (left..start, None);
            }
            let end = samples
                .peek()
                .map_or(center + radius, |(next, _, _)| {
                    center.midpoint(*next).min(center + radius)
                })
                .min(1.0);
            if position < end || (position == 1.0 && end == 1.0) {
                return (start..end, Some(sample));
            }
            left = end;
            previous = Some(center);
        }
        (left..1.0, None)
    }
}

fn sample_time(sample: &Sample) -> String {
    sample
        .captured_at
        .and_then(|at| Timestamp::try_from(at.wall).ok())
        .and_then(|instant| local_time(instant).ok())
        .map_or_else(
            || t!("common.unavailable").into_owned(),
            |local| local.strftime("%H:%M:%S").to_string(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn status_cards_keep_their_proportions_and_wrap() {
        struct Strip(Dashboard);

        impl cpui::App for Strip {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.status_cards(ui, "Balanced", None);
            }
        }

        crate::ui::test_both_languages(|language| {
            let mut app = Strip(Dashboard::default());
            app.0.latest.charging_status = ChargingStatus::OnBattery;
            for (width, scale) in [(900.0, 1.0), (1440.0, 1.5), (560.0, 1.0), (560.0, 2.25)] {
                let mut surface = cpui::Offscreen::new(width, 240.0, 1.0).expect("status surface");
                let mut context = cpui::Context::new(Theme::dark());
                context.set_locale(crate::ui::locale(language));
                context.set_text_scale(cpui::TextScale::Fixed(scale));
                context.frame(&mut surface, &mut app);
                context.frame(&mut surface, &mut app);
                let tree = context.accessibility();
                let bounds = |label: &str| {
                    tree.nodes
                        .iter()
                        .find(|(_, node)| [node.label(), node.value()].contains(&Some(label)))
                        .and_then(|(_, node)| node.bounds())
                        .unwrap_or_else(|| panic!("missing {label} at {width}px and {scale}x text"))
                };
                let charging = bounds(&t!("dashboard.charging_status"));
                let plan = bounds(&t!("common.current_power_plan"));
                let activity = bounds(&t!("dashboard.recent_activity"));
                let log = bounds(&t!("dashboard.view_log"));
                bounds(&t!("power_source.on_battery"));
                bounds("Balanced");
                assert!(log.x1 <= f64::from(width));
                if width >= 900.0 {
                    let gap = f64::from(STATUS_CARD_GAP);
                    let quarter = (f64::from(width) - 2.0 * gap) / 4.0;
                    assert!((plan.x0 - charging.x0 - quarter - gap).abs() <= 1.0);
                    assert!((activity.x0 - charging.x0 - 2.0 * (quarter + gap)).abs() <= 1.0);

                    let snapshot = surface.snapshot();
                    let y = ((log.y0 + log.y1) * 0.5) as usize;
                    let pixel = |x| snapshot.pixels[y * snapshot.width as usize + x];
                    let background = *snapshot.pixels.last().expect("surface pixels");
                    let padding = f64::from(STATUS_CARD_PADDING_X);
                    for x in [plan.x0, activity.x0] {
                        let edge = x - padding;
                        assert_eq!(pixel((edge - gap * 0.5) as usize), background);
                        assert_ne!(pixel((edge + padding * 0.5) as usize), background);
                    }
                } else {
                    assert!(plan.y1 <= activity.y0);
                    assert_eq!(charging.y1 <= plan.y0, scale > 1.0);
                }
            }
        });
    }

    #[test]
    fn chart_colors_follow_the_accent_and_keep_both_series_readable() {
        use crate::application::appearance_values::ACCENT_PALETTE;

        for base in [Theme::light(), Theme::dark()] {
            let surface = relative_luminance(base.surface);
            for seed in ACCENT_PALETTE
                .into_iter()
                .chain([0, 0xffffff, 0x888888, 0x0000ff, 0xff0000])
            {
                let accent = Color::hex(seed);
                let theme = base.with_accent(accent);
                let [primary, secondary] = chart_colors(&theme, false);
                if contrast_ratio(surface, relative_luminance(accent)) >= 3.05 {
                    assert_eq!(primary, accent);
                }
                let [first, second] = [primary, secondary].map(relative_luminance);
                assert!(contrast_ratio(surface, first) >= 3.0, "{seed:06X} primary");
                assert!(
                    contrast_ratio(surface, second) >= 3.0,
                    "{seed:06X} secondary"
                );
                assert!(contrast_ratio(first, second) >= 1.6, "{seed:06X} pair");
                assert_eq!(chart_colors(&theme, true), [theme.foreground; 2]);
            }
        }
    }

    #[test]
    fn charts_render_the_primary_solid_and_secondary_dashed() {
        struct Plot {
            samples: VecDeque<Sample>,
            end: Instant,
            contrast: bool,
        }

        impl cpui::App for Plot {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                let timeline = Timeline::new(&self.samples, self.end, None);
                let style = ChartStyle {
                    colors: chart_colors(&ui.theme(), self.contrast),
                    contrast: self.contrast,
                };
                ui.canvas(200, 65).paint(|painter| {
                    Chart::Disk.draw(painter, &timeline, None, 100.0, style);
                });
            }
        }

        let end = Instant::now();
        let samples: VecDeque<_> = (0..=60)
            .rev()
            .map(|seconds| {
                let age = Duration::from_secs(seconds);
                let mut sample = Sample {
                    captured_at: Some(SampleTimestamp {
                        instant: end - age,
                        wall: SystemTime::now() - age,
                    }),
                    ..Sample::default()
                };
                sample.io.read_bytes_per_second = Some(75.0);
                sample.io.write_bytes_per_second = Some(25.0);
                sample
            })
            .collect();
        let theme = Theme {
            background: Color::hex(0x000000),
            foreground: Color::hex(0xffffff),
            ..Theme::dark()
        };
        for contrast in [false, true] {
            let mut surface = cpui::Offscreen::new(200.0, 65.0, 1.0).expect("chart surface");
            let mut context = cpui::Context::new(theme);
            context.frame(
                &mut surface,
                &mut Plot {
                    samples: samples.clone(),
                    end,
                    contrast,
                },
            );
            let snapshot = surface.snapshot();
            let painted = |y: usize| {
                (30..170)
                    .filter(|x| {
                        (y - 1..=y + 1).any(|y| {
                            let pixel = snapshot.pixels[y * snapshot.width as usize + x];
                            pixel & 0xff > 0x30
                        })
                    })
                    .count()
            };
            assert_eq!(painted(16), 140);
            assert!((40..120).contains(&painted(48)));
        }
    }

    #[test]
    fn chart_pointer_tracks_samples_and_gaps_and_keyboard_skips_unavailable_readings() {
        struct ChartApp(Dashboard, Instant);

        impl cpui::App for ChartApp {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                self.0.view_at(ui, self.1, false);
            }
        }

        let mut surface = cpui::Offscreen::new(640.0, 420.0, 1.0).expect("chart surface");
        let mut context = cpui::Context::new(cpui::Theme::light());
        let end = Instant::now();
        let mut app = ChartApp(Dashboard::default(), end);
        for (seconds, percent) in [(8, Some(20.0)), (7, None), (6, Some(70.0)), (0, Some(30.0))] {
            let age = Duration::from_secs(seconds);
            let mut sample = Sample {
                captured_at: Some(SampleTimestamp {
                    instant: end - age,
                    wall: SystemTime::now() - age,
                }),
                ..Sample::default()
            };
            sample.cpu.percent = percent;
            app.0.record(sample);
        }
        let timeline = Timeline::new(&app.0.history, end, None);
        assert_eq!(
            timeline.hover(1.0).1.and_then(|sample| sample.cpu.percent),
            Some(30.0)
        );
        context.frame(&mut surface, &mut app);

        let cpu_label = t!("dashboard.by_cpu_load");
        let plot = context
            .accessibility()
            .nodes
            .into_iter()
            .find_map(|(_, node)| {
                (node.role() == Role::Image && node.label() == Some(cpu_label.as_ref()))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("CPU chart bounds");
        let hovered_value = |context: &cpui::Context, percent: f32| {
            let label = format!("{cpu_label} · {percent:.1}%");
            context
                .accessibility()
                .nodes
                .into_iter()
                .any(|(_, node)| node.value() == Some(label.as_str()))
        };
        for (age, percent) in [
            (8.0, Some(20.0)),
            (7.0, None),
            (6.0, Some(70.0)),
            (3.0, None),
        ] {
            context.input.pointer = Some((
                (plot.x1 - plot.width() * age / 60.0) as f32,
                (plot.y0 + plot.height() / 2.0) as f32,
            ));
            assert!(
                context.hover_changed(),
                "pointer moved to {age} seconds ago"
            );
            context.frame(&mut surface, &mut app);
            assert_eq!(
                hovered_value(&context, 20.0),
                percent == Some(20.0),
                "{age}s"
            );
            assert_eq!(
                hovered_value(&context, 70.0),
                percent == Some(70.0),
                "{age}s"
            );
        }

        context.input.pointer = None;
        context.input.push_key(Key::Tab);
        context.frame(&mut surface, &mut app);
        for age in [0, 6, 8] {
            context.input.push_key(Key::Left);
            context.frame(&mut surface, &mut app);
            assert!(app.0.inspection.is_some_and(|(chart, at)| {
                chart == Chart::Cpu && at == end - Duration::from_secs(age)
            }));
        }
        context.input.push_key(Key::Escape);
        context.frame(&mut surface, &mut app);
        assert!(app.0.inspection.is_none());
    }
}
