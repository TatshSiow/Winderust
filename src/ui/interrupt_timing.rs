use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

use cpui::{Align, FileDialog, TableColumn, Ui};
use rust_i18n::t;

use crate::application::interrupt_timing::{
    export_filename, export_report, CompletedReports, InterruptTimingCapture, StartCapture,
};
use crate::metric_values::interrupt_timing::{
    CaptureUpdate, InterruptKind, InterruptTimingError, InterruptTimingReport, TimingComparison,
};
use crate::ui::{
    notifications,
    table::{fitted_table, table_fill_width, TableRows, TableSortKey},
    widgets::{dialog_footer, setting_row, settings_card, stateful_dialog},
};

const DIALOG: &str = "interrupt-timing";
const EXPORT: &str = "cpui-interrupt-timing-export";
const REPORT_ROW_HEIGHT: i32 = 30;

pub(super) fn modal_open(ui: &Ui<'_>) -> bool {
    ui.is_dialog_open(DIALOG)
}

#[derive(Default)]
enum Export {
    #[default]
    Ready,
    Writing(Receiver<Result<(), String>>),
}

pub(super) struct Editor {
    start_capture: StartCapture,
    capture: Option<InterruptTimingCapture>,
    reports: CompletedReports,
    error: Option<InterruptTimingError>,
    cancelling: bool,
    export: Export,
}

#[cfg(test)]
pub(super) fn unexpected_capture() -> Result<InterruptTimingCapture, InterruptTimingError> {
    panic!("unexpected Interrupt Timing capture in UI test")
}

#[cfg(test)]
impl Default for Editor {
    fn default() -> Self {
        Self::new(unexpected_capture)
    }
}

impl Editor {
    #[cfg(test)]
    pub(super) fn with_test_capture(capture: InterruptTimingCapture) -> Self {
        Self {
            capture: Some(capture),
            ..Self::default()
        }
    }

    pub(super) fn new(start_capture: StartCapture) -> Self {
        Self {
            start_capture,
            capture: None,
            reports: CompletedReports::default(),
            error: None,
            cancelling: false,
            export: Export::Ready,
        }
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>) {
        let open = settings_card(ui).children(|ui| {
            setting_row(ui, &t!("interrupt_timing.title"), None, |ui| {
                ui.button(t!("interrupt_timing.open")).outline().clicked()
            })
        });
        if open {
            ui.open_dialog(DIALOG);
        }
        // Keep the capture controls and Close button visible when the report scrolls.
        let report_height = (ui.window_size().1 - 256.0).clamp(120.0, 600.0);
        stateful_dialog(ui, DIALOG, t!("interrupt_timing.title"), |ui, open| {
            ui.column().w_fill().gap(12).disabled(!open).children(|ui| {
                let writing = self.export_writing();
                let status = ui.row().w_fill().gap(12).items_center().children(|ui| {
                    ui.text(t!("interrupt_timing.title_help")).w_fill().muted();
                    self.capture_control(ui, writing)
                });
                if let Some(status) = status {
                    ui.text(t!(status)).muted();
                }
                if let Some(report) = self
                    .reports
                    .latest()
                    .filter(|_| self.capture.is_none() || self.error.is_some())
                {
                    ui.separator();
                    ui.scroll()
                        .w_fill()
                        .max_h(report_height)
                        .gap(8)
                        .children(|ui| self.report_body(ui, report, writing));
                }
                if dialog_footer(ui, |ui| ui.button(t!("common.close")).outline().clicked()) {
                    ui.close_dialog(DIALOG);
                }
            });
        });
    }

    fn capture_control(&mut self, ui: &mut Ui<'_>, writing: bool) -> Option<&'static str> {
        match &mut self.capture {
            Some(capture) if self.error.is_none() => {
                if ui
                    .button(t!("common.cancel"))
                    .disabled(self.cancelling)
                    .clicked()
                {
                    self.cancelling = true;
                    capture.cancel();
                }
                Some(if self.cancelling {
                    "interrupt_timing.cancelling"
                } else {
                    "interrupt_timing.capturing"
                })
            }
            capture => {
                if ui
                    .button(t!("interrupt_timing.run"))
                    .primary()
                    .disabled(capture.is_some() || writing)
                    .clicked()
                {
                    self.error = None;
                    match (self.start_capture)() {
                        Ok(queued) => *capture = Some(queued),
                        Err(error) => self.error = Some(report_failure(ui, error)),
                    }
                }
                if capture.is_some() {
                    Some(if self.error.is_some() {
                        "interrupt_timing.timed_out_cleanup"
                    } else {
                        "interrupt_timing.capturing"
                    })
                } else {
                    matches!(self.error, Some(InterruptTimingError::Cancelled))
                        .then_some("interrupt_timing.cancelled")
                }
            }
        }
    }

    fn report_body(&self, ui: &mut Ui<'_>, report: &InterruptTimingReport, writing: bool) {
        if self.error.is_some() {
            ui.text(t!("interrupt_timing.previous_report")).muted();
        }
        if writing {
            ui.text(t!("interrupt_timing.export_saving")).muted();
        }
        if render_report(ui, report, writing) {
            ui.show_file_dialog(
                EXPORT,
                FileDialog::save_file()
                    .title(t!("interrupt_timing.export_report"))
                    .file_name(export_filename())
                    .filter(t!("interrupt_timing.report_files"), &["json"]),
            );
        }
        if self.reports.has_previous() {
            ui.collapsible(t!("interrupt_timing.compare"))
                .children(|ui| {
                    if let Some(comparison) = self.reports.comparison() {
                        comparison_table(ui, comparison);
                    }
                });
        }
    }

    pub(super) fn export_writing(&self) -> bool {
        matches!(self.export, Export::Writing(_))
    }

    pub(super) fn poll(&mut self, ui: &mut Ui<'_>) {
        if let Export::Writing(result) = &self.export {
            match result.try_recv() {
                Ok(Ok(())) => {
                    self.export = Export::Ready;
                    notifications::success(ui, &t!("interrupt_timing.export_saved"));
                }
                Ok(Err(error)) => self.export = export_failure(ui, &error),
                Err(TryRecvError::Disconnected) => {
                    self.export = export_failure(ui, &t!("common.unavailable"));
                }
                Err(TryRecvError::Empty) => {}
            }
        } else if let (Some([path]), Some(report)) =
            (ui.file_dialog_result(EXPORT), self.reports.latest())
        {
            self.export = export_async(ui, path.clone(), report.clone());
        }

        match self.capture.as_mut().and_then(InterruptTimingCapture::poll) {
            None => {}
            Some(CaptureUpdate::CleanupPending(error)) => {
                self.cancelling = true;
                self.error = Some(report_failure(ui, error));
            }
            Some(CaptureUpdate::Finished(result)) => {
                self.capture = None;
                match result {
                    Ok(report) if !self.cancelling => {
                        self.reports.record(report);
                        self.export = Export::Ready;
                        notifications::success(ui, &t!("interrupt_timing.capture_completed"));
                    }
                    Ok(_) | Err(InterruptTimingError::Cancelled) if self.cancelling => {
                        if self.error.is_none() {
                            self.error = Some(InterruptTimingError::Cancelled);
                        }
                    }
                    Err(error) => self.error = Some(report_failure(ui, error)),
                    Ok(_) => {}
                }
                self.cancelling = false;
            }
        }
    }

    /// Returns whether the exit worker now owns the capture result.
    pub(super) fn take_capture(
        &mut self,
        spawn: impl FnOnce(Option<Receiver<InterruptTimingCapture>>) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        if self.capture.is_none() {
            spawn(None)?;
            return Ok(false);
        }
        // Keep the sole result receiver in the editor until the exit worker exists.
        let (tx, rx) = mpsc::channel();
        spawn(Some(rx))?;
        let Some(mut capture) = self.capture.take() else {
            return Err(std::io::Error::other("Missing Interrupt Timing capture."));
        };
        capture.cancel();
        if let Err(mpsc::SendError(capture)) = tx.send(capture) {
            self.capture = Some(capture);
            self.cancelling = true;
            return Err(std::io::Error::other(
                "Shutdown worker did not accept capture.",
            ));
        }
        Ok(true)
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        self.capture.take().map_or(Ok(()), |capture| {
            capture.finish().map_err(|error| error.to_string())
        })
    }
}

fn export_async(ui: &mut Ui<'_>, path: PathBuf, report: InterruptTimingReport) -> Export {
    let (send, result) = mpsc::channel();
    let wake = ui.waker();
    match thread::Builder::new()
        .name("winderust-interrupt-timing-export".into())
        .spawn(move || {
            let _ = send.send(export_report(&path, &report));
            wake.wake();
        }) {
        Ok(_) => Export::Writing(result),
        Err(error) => export_failure(ui, &error.to_string()),
    }
}

fn export_failure(ui: &mut Ui<'_>, error: &str) -> Export {
    notifications::error(ui, t!("interrupt_timing.export_failed", error = error));
    Export::Ready
}

fn report_failure(ui: &mut Ui<'_>, error: InterruptTimingError) -> InterruptTimingError {
    if matches!(
        error,
        InterruptTimingError::Worker(_)
            | InterruptTimingError::Capture(_)
            | InterruptTimingError::Cleanup(_)
            | InterruptTimingError::TimedOut(_)
    ) {
        crate::application::diagnostics::error(
            "interrupt_timing.ui.capture_failed",
            format_args!("Interrupt Timing failed with {error}"),
        );
    }
    if !matches!(error, InterruptTimingError::Cancelled) {
        notifications::error(ui, t!(error_key(&error)));
    }
    error
}

fn error_key(error: &InterruptTimingError) -> &'static str {
    match error {
        InterruptTimingError::AccessDenied => "interrupt_timing.access_denied",
        InterruptTimingError::InUse => "interrupt_timing.in_use",
        InterruptTimingError::Cancelled => "interrupt_timing.cancelled",
        InterruptTimingError::TimedOut(_) => "interrupt_timing.timed_out",
        InterruptTimingError::Cleanup(_) => "interrupt_timing.cleanup_failed",
        InterruptTimingError::Worker(_) | InterruptTimingError::Capture(_) => {
            "interrupt_timing.failed"
        }
    }
}

fn render_report(ui: &mut Ui<'_>, report: &InterruptTimingReport, writing: bool) -> bool {
    let incomplete = report.incomplete();
    if incomplete {
        ui.alert(t!("interrupt_timing.capture_quality")).warning();
        report_counts(
            ui,
            [
                ("interrupt_timing.lost_events", report.events_lost as usize),
                (
                    "interrupt_timing.lost_buffers",
                    report.buffers_lost as usize,
                ),
                (
                    "interrupt_timing.invalid_intervals",
                    report.invalid_intervals,
                ),
            ],
        );
    }
    let title = if report.modules.is_empty() {
        if incomplete {
            "interrupt_timing.no_retained_samples"
        } else {
            "interrupt_timing.no_samples"
        }
    } else {
        "interrupt_timing.top_routine_modules"
    };
    let export = setting_row(ui, &t!(title), None, |ui| {
        ui.button(t!("interrupt_timing.export_report"))
            .outline()
            .disabled(writing)
            .clicked()
    });
    if !report.modules.is_empty() {
        module_table(ui, report);
    }
    report_counts(
        ui,
        [
            (
                "interrupt_timing.incomplete_intervals",
                report.incomplete_intervals,
            ),
            (
                "interrupt_timing.invalid_images",
                report.invalid_image_records,
            ),
            (
                "interrupt_timing.unresolved_modules",
                report.unresolved_attribution,
            ),
        ],
    );
    if !report.modules.is_empty() {
        ui.collapsible(t!("interrupt_timing.timeline"))
            .children(|ui| timeline_table(ui, report));
    }
    if let Some(processors) = &report.per_cpu {
        if processors
            .iter()
            .any(|cpu| cpu.dpc_count != 0 || cpu.isr_count != 0)
        {
            ui.collapsible(t!("interrupt_timing.per_cpu"))
                .children(|ui| {
                    let cpu = t!("interrupt_timing.logical_cpu");
                    let dpc = t!("interrupt_timing.dpc_ms");
                    let isr = t!("interrupt_timing.isr_ms");
                    let width = table_fill_width(ui, 320.0, 90.0);
                    let columns = [
                        TableColumn::new(&cpu).sortable().w(width),
                        TableColumn::new(&dpc).sortable().w(width).align(Align::End),
                        TableColumn::new(&isr).sortable().w(width).align(Align::End),
                    ];
                    let rows = TableRows::all(processors.len()).sorted(ui, |index, column| {
                        let value = &processors[index];
                        match column {
                            0 => TableSortKey::number(value.cpu),
                            1 => timing_sort_key(value.dpc_ms),
                            2 => timing_sort_key(value.isr_ms),
                            _ => TableSortKey::Empty,
                        }
                    });
                    fitted_table(ui, &columns, rows, REPORT_ROW_HEIGHT, |row, index| {
                        let value = &processors[index];
                        row.text(value.cpu);
                        row.text(format_args!("{:.3}", value.dpc_ms));
                        row.text(format_args!("{:.3}", value.isr_ms));
                    });
                });
        }
    } else if !report.modules.is_empty() {
        ui.field(t!("interrupt_timing.per_cpu")).children(|ui| {
            ui.text(t!("common.unavailable")).muted();
        });
    }
    export
}

fn comparison_table(ui: &mut Ui<'_>, comparison: TimingComparison) {
    ui.text(t!("interrupt_timing.comparison_scope")).muted();
    if comparison.change.is_none() {
        ui.alert(t!("interrupt_timing.change_withheld")).warning();
    }
    if comparison.excluded_boundaries {
        ui.text(t!("interrupt_timing.comparison_boundary")).muted();
    }
    if comparison.missing_attribution {
        ui.text(t!("interrupt_timing.comparison_attribution"))
            .muted();
    }
    let kind = t!("interrupt_timing.kind");
    let previous = t!("interrupt_timing.previous_ms");
    let latest = t!("interrupt_timing.latest_ms");
    let change = t!("interrupt_timing.change_ms");
    let width = table_fill_width(ui, 500.0, 102.0);
    let columns = [
        TableColumn::new(&kind).w(122),
        TableColumn::new(&previous).w(width).align(Align::End),
        TableColumn::new(&latest).w(width).align(Align::End),
        TableColumn::new(&change).w(width).align(Align::End),
    ];
    let labels = [
        "interrupt_timing.dpc",
        "interrupt_timing.isr",
        "interrupt_timing.threaded_dpc",
    ];
    fitted_table(
        ui,
        &columns,
        TableRows::all(labels.len()),
        REPORT_ROW_HEIGHT,
        |row, i| {
            row.text(t!(labels[i]));
            row.text(format_args!("{:.3}", comparison.previous[i]));
            row.text(format_args!("{:.3}", comparison.latest[i]));
            if let Some(delta) = comparison.change {
                row.text(format_args!("{:+.3}", delta[i]));
            } else {
                row.text(t!("common.unavailable"));
            }
        },
    );
}

fn report_counts(ui: &mut Ui<'_>, counts: [(&str, usize); 3]) {
    for (key, count) in counts {
        if count != 0 {
            ui.text(t!(key, count = count)).muted();
        }
    }
}

fn module_table(ui: &mut Ui<'_>, report: &InterruptTimingReport) {
    let module = t!("interrupt_timing.routine_module");
    let kind = t!("interrupt_timing.kind");
    let count = t!("interrupt_timing.count");
    let longest = t!("interrupt_timing.longest");
    let total = t!("interrupt_timing.total");
    let columns = [
        TableColumn::new(&module)
            .sortable()
            .w(table_fill_width(ui, 520.0, 104.0)),
        TableColumn::new(&kind).sortable().w(112),
        TableColumn::new(&count).sortable().w(64).align(Align::End),
        TableColumn::new(&longest)
            .sortable()
            .w(86)
            .align(Align::End),
        TableColumn::new(&total).sortable().w(80).align(Align::End),
    ];
    let unknown = t!("interrupt_timing.unknown_module");
    let kind_key = |kind| match kind {
        InterruptKind::Dpc => "interrupt_timing.dpc",
        InterruptKind::Isr => "interrupt_timing.isr",
        InterruptKind::ThreadedDpc => "interrupt_timing.threaded_dpc",
    };
    let rows = TableRows::all(report.modules.len()).sorted(ui, |index, column| {
        let timing = &report.modules[index];
        match column {
            0 => TableSortKey::text(timing.module.as_deref().unwrap_or(&unknown)),
            1 => TableSortKey::text(t!(kind_key(timing.kind))),
            2 => TableSortKey::Number(timing.count as u128),
            3 => timing_sort_key(timing.max_inclusive_ms),
            4 => timing_sort_key(timing.total_inclusive_ms),
            _ => TableSortKey::Empty,
        }
    });
    fitted_table(ui, &columns, rows, REPORT_ROW_HEIGHT, |row, index| {
        let timing = &report.modules[index];
        let module = timing.module.as_deref().unwrap_or(&unknown);
        row.text(module).truncate().tooltip(module);
        let kind = t!(kind_key(timing.kind));
        row.text(&kind).truncate().tooltip(&kind);
        row.text(timing.count);
        row.text(format_args!("{:.3}", timing.max_inclusive_ms));
        row.text(format_args!("{:.3}", timing.total_inclusive_ms));
    });
}

fn timing_sort_key(ms: f64) -> TableSortKey {
    Duration::try_from_secs_f64(ms / 1_000.0).map_or(TableSortKey::Empty, |duration| {
        TableSortKey::Number(duration.as_nanos())
    })
}

fn timeline_table(ui: &mut Ui<'_>, report: &InterruptTimingReport) {
    let elapsed = t!("interrupt_timing.elapsed");
    let dpc = t!("interrupt_timing.dpc_ms");
    let isr = t!("interrupt_timing.isr_ms");
    let threaded = t!("interrupt_timing.threaded_dpc_ms");
    let width = table_fill_width(ui, 460.0, 86.0);
    let columns = [
        TableColumn::new(&elapsed).sortable().w(width),
        TableColumn::new(&dpc).sortable().w(width).align(Align::End),
        TableColumn::new(&isr).sortable().w(width).align(Align::End),
        TableColumn::new(&threaded)
            .sortable()
            .w(140)
            .align(Align::End),
    ];
    let rows = TableRows::all(report.timeline.len()).sorted(ui, |index, column| {
        let timing = &report.timeline[index];
        match column {
            0 => TableSortKey::Number(index as u128),
            1 => timing_sort_key(timing.dpc_ms),
            2 => timing_sort_key(timing.isr_ms),
            3 => timing_sort_key(timing.threaded_dpc_ms),
            _ => TableSortKey::Empty,
        }
    });
    fitted_table(ui, &columns, rows, REPORT_ROW_HEIGHT, |row, second| {
        let timing = &report.timeline[second];
        row.text(t!(
            "interrupt_timing.second_range",
            start = second,
            end = second + 1
        ));
        row.text(format_args!("{:.3}", timing.dpc_ms));
        row.text(format_args!("{:.3}", timing.isr_ms));
        row.text(format_args!("{:.3}", timing.threaded_dpc_ms));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Action, ActionRequest, NodeId, Role, TreeId},
        App, Context, FileDialogKind, FrameOutput, Key, Offscreen, Theme,
    };

    impl App for Editor {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            self.poll(ui);
            ui.scroll().w_fill().h_fill().children(|ui| self.view(ui));
        }
    }

    fn report(with_samples: bool) -> InterruptTimingReport {
        let modules = if with_samples {
            serde_json::json!([{
                "kind": "ISR",
                "module": "example.sys",
                "count": 2,
                "total_inclusive_ms": 0.4,
                "max_inclusive_ms": 0.3,
            }])
        } else {
            serde_json::json!([])
        };
        let timeline =
            vec![serde_json::json!({"dpc_ms": 0.0, "isr_ms": 0.0, "threaded_dpc_ms": 0.0}); 5];
        serde_json::from_value(serde_json::json!({
            "events_lost": 1,
            "buffers_lost": 0,
            "invalid_intervals": 0,
            "incomplete_intervals": 0,
            "invalid_image_records": 0,
            "unresolved_attribution": 0,
            "modules": modules,
            "per_cpu": null,
            "timeline": timeline,
        }))
        .expect("valid Interrupt Timing report")
    }

    fn reports(report: InterruptTimingReport) -> CompletedReports {
        let mut history = CompletedReports::default();
        history.record(report);
        history
    }

    fn request(context: &mut Context, action: Action, target_node: NodeId) {
        assert!(context.accessibility_action(ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node,
            data: None,
        }));
    }

    fn click(
        context: &mut Context,
        surface: &mut Offscreen,
        editor: &mut Editor,
        label: &str,
    ) -> FrameOutput {
        let (id, _) = context
            .accessibility()
            .nodes
            .into_iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {label} button"));
        request(context, Action::Click, id);
        context.frame(surface, editor)
    }

    #[test]
    fn capture_warns_before_results_and_keeps_the_previous_report_on_cleanup() {
        let [(capture, result), (other, queued)] =
            [(); 2].map(|_| InterruptTimingCapture::expired_for_test());
        let mut shutdown = Editor {
            capture: Some(other),
            ..Editor::default()
        };
        queued
            .send(Err(InterruptTimingError::Cleanup(
                "failed lease cleanup".into(),
            )))
            .unwrap();
        let fail = |editor: &mut Editor| {
            let error = editor
                .take_capture(|_| Err(std::io::Error::other("spawn denied")))
                .unwrap_err();
            assert_eq!(error.to_string(), "spawn denied");
            assert!(editor.capture.is_some(), "spawn failure lost the capture");
        };
        fail(&mut shutdown);
        assert!(shutdown
            .finish()
            .unwrap_err()
            .contains("failed lease cleanup"));
        assert!(shutdown.finish().is_ok());

        let mut editor = Editor {
            capture: Some(capture),
            reports: reports(report(true)),
            ..Editor::default()
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(560.0, 470.0, 1.0).expect("create diagnostic surface");
        context.frame(&mut surface, &mut editor);
        assert!(context.accessibility().nodes.iter().all(|(_, node)| {
            node.role() != Role::Dialog
                && node.label() != Some(t!("interrupt_timing.run").as_ref())
                && node.label() != Some(t!("interrupt_timing.title_help").as_ref())
                && node.label() != Some(t!("interrupt_timing.top_routine_modules").as_ref())
        }));
        click(
            &mut context,
            &mut surface,
            &mut editor,
            &t!("interrupt_timing.open"),
        );
        let tree = context.accessibility();
        let find = |label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        find(&t!("interrupt_timing.timed_out_cleanup"));
        find(&t!("interrupt_timing.previous_report"));
        let warning = find(&t!("interrupt_timing.capture_quality"));
        let results = find(&t!("interrupt_timing.top_routine_modules"));
        assert!(warning.y0 < results.y0);
        find(&t!("interrupt_timing.longest"));
        find(&t!("common.unavailable"));
        let close = find(&t!("common.close"));
        assert!(close.y1 <= 454.0, "Close button is at {close:?}");
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == Role::Dialog
                && node.label() == Some(t!("interrupt_timing.title").as_ref())
        }));

        let export = click(
            &mut context,
            &mut surface,
            &mut editor,
            &t!("interrupt_timing.export_report"),
        );
        let (id, dialog) = export.file_dialog.expect("native report export request");
        assert_eq!(dialog.kind, FileDialogKind::SaveFile);
        assert_eq!(dialog.filters[0].extensions, ["json"]);
        context.input.file_dialog = Some((id, Vec::new()));
        context.frame(&mut surface, &mut editor);

        click(&mut context, &mut surface, &mut editor, &t!("common.close"));
        assert!(context.accessibility().nodes.iter().all(|(_, node)| {
            node.role() != Role::Dialog
                && node.label() != Some(t!("interrupt_timing.export_report").as_ref())
        }));
        assert!(editor.capture.is_some());

        fail(&mut editor);
        result
            .send(Err(InterruptTimingError::Cancelled))
            .expect("finish fake capture");
        surface.invalidate();
        context.frame(&mut surface, &mut editor);
        assert!(editor.capture.is_none());
        assert_eq!(editor.reports.latest(), Some(&report(true)));
        assert!(!editor.reports.has_previous());

        // The worker can start and drop the handoff receiver before accepting ownership.
        for queued in [
            None,
            Some(InterruptTimingError::Cleanup("failed stop".into())),
        ] {
            let (capture, result) = InterruptTimingCapture::expired_for_test();
            editor.capture = Some(capture);
            editor.error = None;
            if let Some(error) = &queued {
                result.send(Err(error.clone())).unwrap();
            }
            assert!(editor
                .take_capture(|handoff| {
                    drop(handoff.expect("capture handoff receiver"));
                    Ok(())
                })
                .is_err());
            assert!(editor.capture.is_some() && editor.cancelling);
            if queued.is_none() {
                result.send(Ok(report(false))).unwrap();
            }
            surface.invalidate();
            context.frame(&mut surface, &mut editor);
            assert!(editor.capture.is_none() && !editor.cancelling);
            assert_eq!(
                editor.error,
                Some(queued.unwrap_or(InterruptTimingError::Cancelled))
            );
            assert_eq!(editor.reports.latest(), Some(&report(true)));
            assert!(!editor.reports.has_previous());
        }
    }

    #[test]
    fn comparison_uses_only_the_last_two_completed_timelines() {
        let mut first = report(true);
        first.events_lost = 0;
        first.timeline[0].dpc_ms = 0.5;
        first.timeline[4].dpc_ms = 0.25;
        first.timeline[1].isr_ms = 0.4;
        let mut second = first.clone();
        second.timeline[0].dpc_ms = 0.0;
        second.timeline[4].threaded_dpc_ms = 1.25;
        second.incomplete_intervals = 1;
        second.unresolved_attribution = 1;
        let mut completed = reports(first.clone());
        assert!(completed.comparison().is_none());
        completed.record(second.clone());
        let comparison = completed.comparison().unwrap();
        assert_eq!(comparison.previous, [0.75, 0.4, 0.0]);
        assert_eq!(comparison.latest, [0.25, 0.4, 1.25]);
        assert_eq!(comparison.change, Some([-0.5, 0.0, 1.25]));
        assert!(comparison.excluded_boundaries && comparison.missing_attribution);

        for (events, buffers, invalid) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            let mut partial = first.clone();
            partial.events_lost = events;
            partial.buffers_lost = buffers;
            partial.invalid_intervals = invalid;
            completed.record(partial);
            assert!(completed.comparison().unwrap().change.is_none());
            completed.record(first.clone());
            assert!(completed.comparison().unwrap().change.is_none());
        }
        completed.record(first);
        let comparison = completed.comparison().unwrap();
        assert_eq!(comparison.change, Some([0.0; 3]));
        assert!(!comparison.excluded_boundaries && !comparison.missing_attribution);
    }

    #[test]
    fn completed_capture_comparison_is_available_in_both_languages() {
        crate::ui::test_both_languages(|_| {
            let mut before = report(true);
            before.events_lost = 0;
            before.timeline[1].isr_ms = 0.4;
            let mut after = before.clone();
            after.timeline[4].dpc_ms = 1.25;
            let (capture, result) = InterruptTimingCapture::expired_for_test();
            result.send(Ok(after)).unwrap();
            let mut editor = Editor {
                capture: Some(capture),
                reports: reports(before),
                ..Editor::default()
            };
            let mut theme = Theme::light();
            theme.motion = 0.0;
            let mut context = Context::new(theme);
            let mut surface = Offscreen::new(560.0, 820.0, 1.0).unwrap();
            context.frame(&mut surface, &mut editor);
            click(
                &mut context,
                &mut surface,
                &mut editor,
                &t!("interrupt_timing.open"),
            );
            click(
                &mut context,
                &mut surface,
                &mut editor,
                &t!("interrupt_timing.compare"),
            );
            let tree = context.accessibility();
            for label in [
                t!("interrupt_timing.change_ms").as_ref(),
                "+1.250",
                t!("common.close").as_ref(),
            ] {
                assert!(tree.nodes.iter().any(|(_, node)| node.label() == Some(label) || node.value() == Some(label)), "missing {label}");
            }
        });
    }

    #[test]
    fn report_tables_scroll_horizontally_when_focused() {
        let mut report = report(true);
        report.per_cpu = Some(
            serde_json::from_value(serde_json::json!([{
                "cpu": 0,
                "dpc_count": 1,
                "dpc_ms": 0.25,
                "isr_count": 2,
                "isr_ms": 0.4,
            }]))
            .expect("valid Per-CPU results"),
        );
        let mut editor = Editor {
            reports: reports(report),
            ..Editor::default()
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(300.0, 960.0, 1.0).expect("narrow report surface");
        context.frame(&mut surface, &mut editor);
        click(
            &mut context,
            &mut surface,
            &mut editor,
            &t!("interrupt_timing.open"),
        );

        for label in [
            t!("interrupt_timing.timeline"),
            t!("interrupt_timing.per_cpu"),
        ] {
            click(&mut context, &mut surface, &mut editor, &label);
        }
        let tables: Vec<_> = context
            .accessibility()
            .nodes
            .into_iter()
            .filter_map(|(id, node)| (node.role() == Role::Table).then_some(id))
            .collect();
        assert_eq!(tables.len(), 3);
        for id in tables {
            let tree = context.accessibility();
            let table = tree
                .nodes
                .iter()
                .find_map(|(node_id, node)| (node_id == &id).then(|| node.bounds()).flatten())
                .expect("report table bounds");
            let (header, _) = tree
                .nodes
                .iter()
                .find(|(_, node)| {
                    node.role() == Role::ColumnHeader
                        && node
                            .bounds()
                            .is_some_and(|bounds| bounds.y0 >= table.y0 && bounds.y1 <= table.y1)
                })
                .expect("report table header");
            let bounds = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find_map(|(node_id, node)| {
                        (node_id == *header).then(|| node.bounds()).flatten()
                    })
                    .expect("report header bounds")
            };
            request(&mut context, Action::Focus, id);
            context.frame(&mut surface, &mut editor);
            let before = bounds(&context);
            context.input.push_key(Key::Right);
            context.frame(&mut surface, &mut editor);
            let after = bounds(&context);
            assert!(after.x0 < before.x0 && after.y0 == before.y0);
        }
    }

    #[test]
    fn export_stays_pending_until_a_result_and_preserves_the_report() {
        let (send, result) = mpsc::channel();
        let mut editor = Editor {
            export: Export::Writing(result),
            reports: reports(report(false)),
            ..Editor::default()
        };
        let mut context = Context::new(Theme::dark());
        let mut surface = Offscreen::new(560.0, 640.0, 1.0).expect("create export surface");
        context.frame(&mut surface, &mut editor);
        assert!(editor.export_writing());

        send.send(Err("fixture error".to_owned()))
            .expect("finish fake export");
        surface.invalidate();
        context.frame(&mut surface, &mut editor);
        assert!(!editor.export_writing());
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Status
                && node
                    .label()
                    .is_some_and(|label| label.contains("fixture error"))
        }));
        assert_eq!(editor.reports.latest(), Some(&report(false)));

        let (send, result) = mpsc::channel();
        editor.export = Export::Writing(result);
        send.send(Ok(())).expect("complete fake export");
        surface.invalidate();
        context.frame(&mut surface, &mut editor);
        assert!(!editor.export_writing());
        assert!(context.accessibility().nodes.iter().any(|(_, node)| {
            node.role() == Role::Status
                && node.label() == Some(t!("interrupt_timing.export_saved").as_ref())
        }));
    }
}
