mod comparison;
mod timeline;

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use cpui::{FileDialog, Ui};
use rust_i18n::t;

use super::{setting_row, setting_select, settings_card, stateful_dialog};
use crate::{
    application::frame_report::{import, target_label, ImportError, Selection},
    metric_values::frame_report::{FrameReport, Span, BUDGET_FPS},
    ui::{job::Job, widgets::dialog_footer},
};

pub(super) const DIALOG: &str = "frame-report";
const OPEN: &str = "frame-report-csv";

#[derive(Default)]
pub(super) struct Editor {
    job: Job<Result<Loaded, ImportError>>,
    cancel: Option<Arc<AtomicBool>>,
    loaded: Option<Loaded>,
    error: Option<ImportError>,
    import_number: u64,
    comparison: comparison::Editor,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Editor {
    fn cancel(&mut self) {
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn start(&mut self, ui: &Ui<'_>, path: PathBuf) {
        self.error = None;
        let flag = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&flag);
        if self
            .job
            .start(ui, move || {
                Ok(import(&path, &stop).map(|report| {
                    let file = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    Loaded::new(file, report)
                }))
            })
            .is_ok()
        {
            self.cancel = Some(flag);
        } else {
            self.error = Some(ImportError::Read);
        }
    }

    pub(super) fn poll(&mut self, ui: &Ui<'_>) {
        if !self.job.pending() {
            return;
        }
        if !ui.is_dialog_open(DIALOG) {
            self.cancel();
        }
        if let Some(done) = self.job.take() {
            // Cancellation wins even when a successful result is already queued.
            if self.cancel.take().is_some() {
                match done.unwrap_or(Err(ImportError::Read)) {
                    Ok(mut report) => {
                        if let Some(previous) = &self.loaded {
                            report.budget = previous.budget;
                        }
                        self.import_number += 1;
                        self.loaded = Some(report);
                    }
                    Err(ImportError::Cancelled) => {}
                    Err(error) => self.error = Some(error),
                }
            }
        }
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>) {
        if settings_card(ui).children(|ui| {
            setting_row(ui, &t!("frame_report.title"), None, |ui| {
                ui.button(t!("frame_report.open")).outline().clicked()
            })
        }) {
            ui.open_dialog(DIALOG);
        }
        let height = (ui.window_size().1 - 212.0).clamp(110.0, 600.0);
        stateful_dialog(ui, DIALOG, t!("frame_report.title"), |ui, open| {
            if open && !self.job.pending() {
                if let Some([path]) = ui.file_dialog_result(OPEN) {
                    self.start(ui, path.clone());
                }
            }
            ui.column().w_fill().gap(12).disabled(!open).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if self.job.pending() {
                        ui.text(t!("frame_report.loading")).w_fill().muted();
                        if ui
                            .button(t!("common.cancel"))
                            .disabled(self.cancel.is_none())
                            .clicked()
                        {
                            self.cancel();
                        }
                    } else {
                        ui.text(t!("frame_report.schema")).w_fill().muted();
                        if ui.button(t!("frame_report.import")).primary().clicked() {
                            ui.show_file_dialog(
                                OPEN,
                                FileDialog::open_file()
                                    .title(t!("frame_report.import"))
                                    .filter("PresentMon CSV", &["csv"]),
                            );
                        }
                    }
                });
                ui.scroll().w_fill().gap(8).max_h(height).children(|ui| {
                    if let Some(error) = &self.error {
                        ui.text(match error {
                            ImportError::Read => t!("frame_report.read"),
                            ImportError::Limit => t!("frame_report.limit"),
                            ImportError::Header => t!("frame_report.header"),
                            ImportError::Record(n) => t!("frame_report.record", line = n),
                            ImportError::Ambiguous => t!("frame_report.ambiguous"),
                            ImportError::Empty => t!("frame_report.empty"),
                            ImportError::Cancelled => t!("common.cancel"),
                        });
                    }
                    if let Some(loaded) = &mut self.loaded {
                        if self.error.is_some() || self.job.pending() {
                            ui.text(t!("frame_report.previous")).muted();
                        }
                        let selected = loaded
                            .target
                            .map(|i| loaded.selection(self.import_number, i));
                        self.comparison.baseline(ui, selected);
                        loaded.view(
                            ui,
                            self.import_number,
                            &mut self.comparison,
                            !self.job.pending(),
                        );
                    } else {
                        ui.text(t!("frame_report.instructions"));
                    }
                });
                if dialog_footer(ui, |ui| {
                    if let Some(loaded) = &self.loaded {
                        if !self.job.pending() {
                            loaded.copy_summary(ui, self.import_number);
                        }
                    }
                    ui.button(t!("common.close")).outline().clicked()
                }) {
                    self.cancel();
                    ui.close_dialog(DIALOG);
                }
            });
        });
    }
}

struct Loaded {
    file: String,
    report: FrameReport,
    targets: Vec<(Option<usize>, String)>,
    target: Option<usize>,
    display: bool,
    span: usize,
    budget: usize,
}

impl Loaded {
    fn copy_summary(&self, ui: &mut Ui<'_>, import: u64) {
        let Some(target) = self.target else { return };
        let selection = self.selection(import, target);
        if selection.available(&self.report)
            && ui.key(("copy", selection, self.budget), |ui| {
                ui.button(t!("frame_report.copy")).outline().clicked()
            })
        {
            if let Some(summary) = selection.summary(&self.report, self.budget) {
                ui.copy_text(summary);
            }
        }
    }

    fn selection(&self, import: u64, stream: usize) -> Selection {
        Selection {
            import,
            stream,
            display: self.display,
            span: self.span,
        }
    }

    fn new(file: String, report: FrameReport) -> Self {
        let target = (report.streams.len() == 1).then_some(0);
        let mut targets = vec![(None, "—".into())];
        for (i, s) in report.streams.iter().enumerate() {
            targets.push((Some(i), target_label(s)));
        }
        Self {
            file,
            report,
            targets,
            target,
            display: false,
            span: 0,
            budget: 1,
        }
    }

    fn view(
        &mut self,
        ui: &mut Ui<'_>,
        import: u64,
        comparison: &mut comparison::Editor,
        ready: bool,
    ) {
        ui.text(format_args!("#{import} · {}", self.file))
            .font_semibold()
            .truncate()
            .tooltip(&self.file);
        if self.report.unidentified != 0 {
            ui.text(t!(
                "frame_report.unidentified",
                count = self.report.unidentified
            ))
            .muted();
        }
        let old = (self.target, self.display);
        if self.report.streams.len() > 1 {
            let label = t!("frame_report.target");
            ui.field(&label).children(|ui| {
                ui.select(&mut self.target, &self.targets)
                    .aria_label(&label)
                    .w_fill();
            });
        }
        let Some(i) = self.target else {
            return;
        };
        let s = &self.report.streams[i];
        let target = &self.targets[i + 1].1;
        ui.text(target).truncate().tooltip(target);
        if self.report.display_tracked {
            setting_select(
                ui,
                "frame_report.metric",
                &mut self.display,
                &[
                    (false, t!("frame_report.present")),
                    (true, t!("frame_report.display")),
                ],
            );
        } else {
            ui.text(t!("frame_report.present_only")).muted();
        }
        if old != (self.target, self.display) {
            self.span = 0;
        }
        let series = if self.display { &s.display } else { &s.present };
        if series.spans.len() > 1 {
            let options: Vec<_> = (1..=series.spans.len()).map(|n| (n - 1, n)).collect();
            setting_select(ui, "frame_report.span", &mut self.span, &options);
        }
        if let Some(span) = series.spans.get(self.span) {
            let selection = self.selection(import, i);
            if ready {
                comparison.controls(ui, self, selection);
            }
            window(ui, span);
            budget_picker(ui, &mut self.budget);
            if !comparison.table(ui, selection, span, self.budget) {
                summary(ui, span, self.budget);
            }
            timeline::view(ui, span, BUDGET_FPS[self.budget]);
        } else {
            ui.text(t!("frame_report.empty"));
        }
        ui.separator();
        ui.text(t!(
            "frame_report.continuity",
            spans = series.spans.len(),
            invalid = series.invalid,
            resets = series.resets
        ));
        if self.report.display_tracked {
            ui.text(t!(
                "frame_report.missing_display",
                count = s.missing_display
            ));
        }
        if self.report.labeled {
            ui.text(t!(
                "frame_report.types",
                generated = s.generated,
                unknown = s.unknown
            ));
        } else {
            ui.text(t!("frame_report.mixed"));
        }
        ui.text(t!("frame_report.limits")).text_sm().muted();
    }
}

fn window(ui: &mut Ui<'_>, s: &Span) {
    let num = |v: f64| format!("{v:.2}");
    ui.text(t!(
        "frame_report.window",
        start = num(s.start_ms),
        end = num(s.end_ms)
    ))
    .muted();
    ui.text(t!(
        "frame_report.mean",
        fps = num(s.fps),
        count = s.count,
        elapsed = num(s.elapsed_ms)
    ))
    .font_semibold();
    if s.count < 1000 {
        ui.text(t!("frame_report.short")).text_sm().w_fill().muted();
    }
}

fn budget_picker(ui: &mut Ui<'_>, budget: &mut usize) {
    let choices = std::array::from_fn::<_, { BUDGET_FPS.len() }, _>(|i| {
        let fps = BUDGET_FPS[i];
        (i, format!("{fps} FPS · {:.2} ms", 1000.0 / f64::from(fps)))
    });
    setting_select(ui, "frame_report.budget", budget, &choices);
}

fn summary(ui: &mut Ui<'_>, s: &Span, budget: usize) {
    let num = |v: f64| format!("{v:.2}");
    let low = |v: Option<f64>| v.map_or_else(|| "—".into(), num);
    ui.text(t!(
        "frame_report.times",
        p50 = num(s.p50_ms),
        p95 = num(s.p95_ms),
        p99 = num(s.p99_ms)
    ));
    ui.text(t!(
        "frame_report.low",
        one = low(s.low_1),
        tenth = low(s.low_01)
    ));
    let n = s.over_budget[budget];
    ui.text(t!(
        "frame_report.long",
        count = n,
        percent = num(100.0 * n as f64 / s.count as f64)
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metric_values::frame_report::{Series, Stream};
    use cpui::{accesskit::Role, App, Color, FileDialogKind, Theme};
    use cpui_test::{Harness, Setup};
    use std::sync::mpsc;

    impl App for Editor {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.poll(ui);
            self.view(ui);
        }
    }

    fn loaded(file: &str, chains: u64) -> Loaded {
        let streams = (1..=chains)
            .map(|chain| Stream {
                application: "game.exe".into(),
                pid: 42,
                chain,
                runtime: "DXGI".into(),
                generated: 0,
                unknown: 0,
                missing_display: 0,
                present: Series {
                    spans: vec![Span {
                        start_ms: 0.0,
                        end_ms: 1000.0,
                        count: 100,
                        elapsed_ms: 1000.0,
                        fps: 100.0,
                        p50_ms: 10.0,
                        p95_ms: 10.0,
                        p99_ms: 10.0,
                        low_1: Some(100.0),
                        low_01: None,
                        over_budget: [0; BUDGET_FPS.len()],
                        peaks_ms: vec![10.0; 100].into_boxed_slice(),
                    }],
                    ..Default::default()
                },
                display: Series::default(),
            })
            .collect();
        Loaded::new(
            file.into(),
            FrameReport {
                streams,
                unidentified: 0,
                labeled: true,
                display_tracked: true,
            },
        )
    }

    #[test]
    fn timeline_follows_the_selected_target_budget_and_cadence_in_both_languages() {
        crate::ui::test_both_languages(|language| {
            let mut report = loaded("a.csv", 2);
            report.report.streams[0].present.spans.clear();
            let second = report.targets[2].1.clone();
            let mut h = Harness::with(Setup::new().size(540, 920), Editor::default());
            h.app.loaded = Some(report);
            h.ctx.set_locale(crate::ui::locale(language));
            h.frame();
            h.click(Role::Button, &t!("frame_report.open"));
            h.frame();
            let title = t!("frame_report.timeline");
            assert!(h.find(Role::Image, &title).is_none());
            let copy = t!("frame_report.copy");
            assert!(h.find(Role::Button, &copy).is_none());
            h.click(Role::ComboBox, &t!("frame_report.target"));
            h.click(Role::ListBoxOption, &second);
            h.frame();
            let detail = t!("frame_report.peak", peak = "10.00", index = 1);
            for ms in ["16.67", "33.33"] {
                if ms == "33.33" {
                    h.click(Role::ComboBox, &t!("frame_report.budget"));
                    h.click(Role::ListBoxOption, "30 FPS · 33.33 ms");
                    h.frame();
                }
                let scale = t!("frame_report.scale", top = ms, budget = ms);
                let value = format!("{detail} {scale}");
                let image = h.get(Role::Image, &title);
                assert_eq!(image.node.value(), Some(value.as_str()));
                assert!(image.rect().w > 0.0 && image.rect().right() <= 540.0);
                let text = h.click(Role::Button, &copy).clipboard.unwrap();
                let summary: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(summary["stream"], 2);
                assert_eq!(summary["budget_fps"], if ms == "16.67" { 60 } else { 30 });
                assert!(!text.contains("game.exe") && !text.contains("a.csv"));
                assert!(h.frame().clipboard.is_none());
            }
            h.click(Role::ComboBox, &t!("frame_report.metric"));
            h.click(Role::ListBoxOption, &t!("frame_report.display"));
            h.frame();
            assert!(h.find(Role::Image, &title).is_none());
            assert!(h.find(Role::Label, &t!("frame_report.empty")).is_some());
            assert!(h.find(Role::Button, &copy).is_none());
        });
    }

    #[test]
    fn timeline_keeps_the_last_partial_group_and_budget_visible_in_monochrome() {
        struct Plot(Span);
        impl App for Plot {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                timeline::view(ui, &self.0, 30);
            }
        }
        let mut span = loaded("a.csv", 1).report.streams[0].present.spans.remove(0);
        span.count = 121;
        span.peaks_ms = vec![10.0; 61].into_boxed_slice();
        span.peaks_ms[60] = 50.0;
        let theme = Theme {
            background: Color::hex(0x000000),
            surface: Color::hex(0x000000),
            foreground: Color::hex(0xffffff),
            muted_foreground: Color::hex(0xffffff),
            ..Theme::dark()
        };
        let mut h = Harness::with(Setup::new().size(242, 280).theme(theme), Plot(span));
        h.frame();
        let image = h.get(Role::Image, &t!("frame_report.timeline"));
        assert!(image.node.value().unwrap().contains("#121"));
        let rect = image.rect();
        let snapshot = h.snapshot();
        let lit = |x: usize, y: usize| {
            let offset = (rect.y as usize + y) * snapshot.width as usize + rect.x as usize + x;
            snapshot.pixels[offset] & 0xff > 0x30
        };
        let width = rect.w as usize;
        // The final one-interval bar reaches the top. The others reach only 10/50.
        assert!((width - 3..width).any(|x| lit(x, 12)));
        assert!(!(0..width - 3).any(|x| lit(x, 12)));
        // At 30 FPS the budget crosses two-thirds of the way up the 50 ms scale.
        let dashes = (0..width).filter(|&x| (26..=28).any(|y| lit(x, y))).count();
        assert!((width / 3..width * 9 / 10).contains(&dashes));
    }

    #[test]
    fn file_picker_and_cancelled_completion_preserve_the_report_in_both_languages() {
        crate::ui::test_both_languages(|language| {
            let mut h = Harness::new(Editor::default());
            h.ctx.set_locale(crate::ui::locale(language));
            h.frame();
            h.click(Role::Button, &t!("frame_report.open"));
            let output = h.click(Role::Button, &t!("frame_report.import"));
            let (id, picker) = output.file_dialog.expect("open CSV");
            assert_eq!(picker.kind, FileDialogKind::OpenFile);
            assert_eq!(picker.filters[0].extensions, ["csv"]);
            h.ctx.input.file_dialog = Some((id, Vec::new()));
            h.frame();
            assert!(!h.app.job.pending());

            let (sender, receiver) = mpsc::channel();
            h.app.job = Job::from_receiver(receiver);
            h.app.cancel = Some(Arc::new(AtomicBool::new(false)));
            let mut first = loaded("a.csv", 1);
            first.report.unidentified = 2;
            first.report.streams[0].present.invalid = 3;
            first.report.streams[0].present.spans[0].over_budget[1] = 1;
            assert!(sender.send(Ok(Ok(first))).is_ok());
            h.frame();
            let summary = t!(
                "frame_report.mean",
                fps = "100.00",
                count = 100,
                elapsed = "1000.00"
            );
            assert!(h
                .ctx
                .accessibility()
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(summary.as_ref())
                    || node.value() == Some(summary.as_ref())));

            h.resize(760, 920);
            h.click(Role::Button, &t!("frame_report.pin"));
            h.frame();
            let clear = t!("frame_report.clear");
            assert!(h.find(Role::Button, &clear).is_some());
            let (sender, receiver) = mpsc::channel();
            h.app.job = Job::from_receiver(receiver);
            let stop = Arc::new(AtomicBool::new(false));
            h.app.cancel = Some(stop.clone());
            h.frame();
            h.click(Role::Button, &t!("common.cancel"));
            assert!(stop.load(Ordering::Relaxed));
            assert!(h.find(Role::Button, &t!("frame_report.copy")).is_none());
            let next = loaded("b.csv", 2);
            assert_eq!(next.target, None, "multiple swap chains require a choice");
            assert!(sender.send(Ok(Ok(next))).is_ok());
            h.frame();
            assert_eq!(h.app.loaded.as_ref().unwrap().file, "a.csv");
            assert!(!h.app.job.pending());
            assert_eq!(h.app.import_number, 1);
            assert!(h.find(Role::Button, &clear).is_some());
            let compare = t!("frame_report.compare");
            assert!(h.find(Role::Button, &compare).is_none());

            // A second import can have the same filename and stream IDs. Do not auto-compare.
            let mut next = loaded("a.csv", 1);
            let span = &mut next.report.streams[0].present.spans[0];
            span.fps = 80.0;
            span.count = 1_000;
            span.over_budget[1] = 10;
            span.elapsed_ms = 12_500.0;
            span.end_ms = span.elapsed_ms;
            span.low_1 = Some(80.0);
            span.low_01 = Some(80.0);
            span.peaks_ms = vec![12.5; 112].into_boxed_slice();
            let (sender, receiver) = mpsc::channel();
            h.app.job = Job::from_receiver(receiver);
            h.app.cancel = Some(Arc::new(AtomicBool::new(false)));
            assert!(sender.send(Ok(Ok(next))).is_ok());
            h.frame();
            assert_eq!(h.app.import_number, 2);
            let warnings = [
                t!("frame_report.short"),
                t!("frame_report.unidentified", count = 2),
                t!(
                    "frame_report.continuity",
                    spans = 1,
                    invalid = 3,
                    resets = 0
                ),
            ];
            for warning in &warnings {
                h.get(Role::Label, warning);
            }
            assert!(h.find(Role::Button, &compare).is_some());
            assert!(h
                .find(Role::Label, &t!("frame_report.difference"))
                .is_none());
            h.click(Role::Button, &compare);
            h.frame();
            let counts = |baseline: usize, selected: usize| {
                t!(
                    "frame_report.over_counts",
                    baseline = baseline,
                    baseline_total = 100,
                    selected = selected,
                    selected_total = 1000
                )
            };
            h.get(Role::Label, &counts(1, 10));
            let tree = h.ctx.accessibility();
            let title = t!("frame_report.timeline");
            let mut plots = tree.nodes.iter().filter(|(_, node)| {
                node.role() == Role::Image && node.label() == Some(title.as_ref())
            });
            let (_, plot) = plots.next().expect("selected span timeline");
            assert!(plot.value().unwrap().contains("12.50"));
            assert!(
                plots.next().is_none(),
                "the pin must not draw a second chart"
            );
            for text in [
                "#1 · a.csv",
                "#2 · a.csv",
                t!("frame_report.difference").as_ref(),
                "-20.00",
            ] {
                assert!(
                    tree.nodes
                        .iter()
                        .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text)),
                    "missing {text}"
                );
            }
            h.click(Role::ComboBox, &t!("frame_report.budget"));
            h.click(Role::ListBoxOption, "30 FPS · 33.33 ms");
            h.frame();
            h.get(Role::Label, &counts(0, 0));
            let text = h
                .click(Role::Button, &t!("frame_report.copy"))
                .clipboard
                .unwrap();
            let summary: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(summary["import"], 2);
            assert_eq!(summary["intervals"], 1_000);
            assert_eq!(summary["capture_unidentified_rows"], 0);
            h.click(Role::Button, &clear);
            h.frame();
            assert!(h.find(Role::Label, &counts(0, 0)).is_none());
            for warning in &warnings {
                assert!(h.find(Role::Label, warning).is_none());
            }
            assert!(h.find(Role::Button, &t!("frame_report.pin")).is_some());
        });
    }
}
