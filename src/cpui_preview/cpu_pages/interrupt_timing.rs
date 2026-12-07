use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use cpui::{Align, FileDialog, TableColumn, Ui};
use rust_i18n::t;

use crate::backend::interrupt_timing::{
    export_report, CaptureUpdate, InterruptKind, InterruptTimingCapture, InterruptTimingError,
    InterruptTimingReport,
};
use crate::cpui_preview::{
    settings_pages::{setting_row, settings_card},
    table::fitted_table,
};

use crate::platform::windows::local_clock::local_date_today;

const EXPORT: &str = "cpui-interrupt-timing-export";
const REPORT_ROW_HEIGHT: i32 = 30;

#[derive(Default)]
enum Export {
    #[default]
    Ready,
    Writing(Receiver<Result<(), String>>),
    Saved,
    Failed(String),
}

#[derive(Default)]
pub(super) struct Editor {
    capture: Option<InterruptTimingCapture>,
    report: Option<InterruptTimingReport>,
    error: Option<InterruptTimingError>,
    cancelling: bool,
    export: Export,
}

impl Editor {
    pub(super) fn view(&mut self, ui: &mut Ui<'_>) {
        let writing = self.export_writing();
        settings_card(ui).children(|ui| {
            let status = setting_row(
                ui,
                &t!("interrupt_timing.title"),
                Some(&t!("interrupt_timing.title_help")),
                |ui| match &mut self.capture {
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
                            match InterruptTimingCapture::start() {
                                Ok(queued) => *capture = Some(queued),
                                Err(error) => self.error = Some(log_failure(error)),
                            }
                        }
                        if capture.is_some() {
                            Some(if self.error.is_some() {
                                "interrupt_timing.timed_out_cleanup"
                            } else {
                                "interrupt_timing.capturing"
                            })
                        } else {
                            self.error.as_ref().map(error_key)
                        }
                    }
                },
            );
            if let Some(status) = status {
                let status = t!(status);
                ui.text(if self.report.is_some() && self.error.is_some() {
                    t!("interrupt_timing.previous_report_status", status = status)
                } else {
                    status
                })
                .muted();
            }
            if let Some(report) = self
                .report
                .as_ref()
                .filter(|_| self.capture.is_none() || self.error.is_some())
            {
                match &self.export {
                    Export::Ready => {}
                    Export::Writing(_) => {
                        ui.text(t!("interrupt_timing.export_saving")).muted();
                    }
                    Export::Saved => {
                        ui.text(t!("interrupt_timing.export_saved")).muted();
                    }
                    Export::Failed(error) => {
                        ui.alert(error).danger();
                    }
                }
                ui.separator();
                if render_report(ui, report, writing) {
                    ui.show_file_dialog(
                        EXPORT,
                        FileDialog::save_file()
                            .title(t!("interrupt_timing.export_report"))
                            .file_name(format!(
                                "winderust_interrupt_timing_{}.json",
                                local_date_today()
                            ))
                            .filter(t!("interrupt_timing.report_files"), &["json"]),
                    );
                }
            }
        });
    }

    pub(super) fn export_writing(&self) -> bool {
        matches!(self.export, Export::Writing(_))
    }

    pub(super) fn export_error(&self) -> Option<&str> {
        match &self.export {
            Export::Failed(error) => Some(error),
            _ => None,
        }
    }

    pub(super) fn poll(&mut self, ui: &Ui<'_>) {
        if let Export::Writing(result) = &self.export {
            let completed = match result.try_recv() {
                Ok(Ok(())) => Some(Export::Saved),
                Ok(Err(error)) => Some(export_failure(&error)),
                Err(TryRecvError::Disconnected) => Some(export_failure(&t!("common.unavailable"))),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(completed) = completed {
                self.export = completed;
            }
        } else if let (Some([path]), Some(report)) = (ui.file_dialog_result(EXPORT), &self.report) {
            self.export = export_async(ui, path.clone(), report.clone());
        }

        match self.capture.as_mut().and_then(InterruptTimingCapture::poll) {
            None => {}
            Some(CaptureUpdate::CleanupPending(error)) => {
                self.cancelling = true;
                self.error = Some(log_failure(error));
            }
            Some(CaptureUpdate::Finished(result)) => {
                self.capture = None;
                match result {
                    Ok(report) if !self.cancelling => {
                        self.report = Some(report);
                        self.export = Export::Ready;
                    }
                    Ok(_) | Err(InterruptTimingError::Cancelled) if self.cancelling => {
                        if self.error.is_none() {
                            self.error = Some(InterruptTimingError::Cancelled);
                        }
                    }
                    Err(error) => self.error = Some(log_failure(error)),
                    Ok(_) => {}
                }
                self.cancelling = false;
            }
        }
    }

    pub(super) fn take_capture(&mut self) -> Option<InterruptTimingCapture> {
        let mut capture = self.capture.take()?;
        capture.cancel();
        Some(capture)
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        self.take_capture().map_or(Ok(()), |capture| {
            capture.finish().map_err(|error| error.to_string())
        })
    }
}

fn export_async(ui: &Ui<'_>, path: PathBuf, report: InterruptTimingReport) -> Export {
    let (send, result) = mpsc::channel();
    let wake = ui.waker();
    match thread::Builder::new()
        .name("winderust-interrupt-timing-export".into())
        .spawn(move || {
            let _ = send.send(export_report(&path, &report));
            wake.wake();
        }) {
        Ok(_) => Export::Writing(result),
        Err(error) => export_failure(&error.to_string()),
    }
}

fn export_failure(error: &str) -> Export {
    Export::Failed(t!("interrupt_timing.export_failed", error = error).into_owned())
}

fn log_failure(error: InterruptTimingError) -> InterruptTimingError {
    if matches!(
        error,
        InterruptTimingError::Worker(_)
            | InterruptTimingError::Capture(_)
            | InterruptTimingError::Cleanup(_)
            | InterruptTimingError::TimedOut(_)
    ) {
        crate::backend::diagnostics::error(
            "interrupt_timing.ui.capture_failed",
            format_args!("Interrupt Timing failed with {error}"),
        );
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
    let incomplete =
        report.events_lost != 0 || report.buffers_lost != 0 || report.invalid_intervals != 0;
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
                    let columns = [
                        TableColumn::new(&cpu),
                        TableColumn::new(&dpc).align(Align::End),
                        TableColumn::new(&isr).align(Align::End),
                    ];
                    fitted_table(
                        ui,
                        &columns,
                        processors.len(),
                        320,
                        REPORT_ROW_HEIGHT,
                        |row, index| {
                            let value = &processors[index];
                            row.text(value.cpu);
                            row.text(format_args!("{:.3}", value.dpc_ms));
                            row.text(format_args!("{:.3}", value.isr_ms));
                        },
                    );
                });
        }
    } else if !report.modules.is_empty() {
        ui.field(t!("interrupt_timing.per_cpu")).children(|ui| {
            ui.text(t!("common.unavailable")).muted();
        });
    }
    export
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
        TableColumn::new(&module),
        TableColumn::new(&kind).w(112),
        TableColumn::new(&count).w(64).align(Align::End),
        TableColumn::new(&longest).w(86).align(Align::End),
        TableColumn::new(&total).w(80).align(Align::End),
    ];
    fitted_table(
        ui,
        &columns,
        report.modules.len(),
        520,
        REPORT_ROW_HEIGHT,
        |row, index| {
            let timing = &report.modules[index];
            let unknown = t!("interrupt_timing.unknown_module");
            let module = timing.module.as_deref().unwrap_or(&unknown);
            row.text(module).truncate().tooltip(module);
            let kind = t!(match timing.kind {
                InterruptKind::Dpc => "interrupt_timing.dpc",
                InterruptKind::Isr => "interrupt_timing.isr",
                InterruptKind::ThreadedDpc => "interrupt_timing.threaded_dpc",
            });
            row.text(&kind).truncate().tooltip(&kind);
            row.text(timing.count);
            row.text(format_args!("{:.3}", timing.max_inclusive_ms));
            row.text(format_args!("{:.3}", timing.total_inclusive_ms));
        },
    );
}

fn timeline_table(ui: &mut Ui<'_>, report: &InterruptTimingReport) {
    let elapsed = t!("interrupt_timing.elapsed");
    let dpc = t!("interrupt_timing.dpc_ms");
    let isr = t!("interrupt_timing.isr_ms");
    let threaded = t!("interrupt_timing.threaded_dpc_ms");
    let columns = [
        TableColumn::new(&elapsed),
        TableColumn::new(&dpc).align(Align::End),
        TableColumn::new(&isr).align(Align::End),
        TableColumn::new(&threaded).w(140).align(Align::End),
    ];
    fitted_table(
        ui,
        &columns,
        report.timeline.len(),
        460,
        REPORT_ROW_HEIGHT,
        |row, second| {
            let timing = &report.timeline[second];
            row.text(t!(
                "interrupt_timing.second_range",
                start = second,
                end = second + 1
            ));
            row.text(format_args!("{:.3}", timing.dpc_ms));
            row.text(format_args!("{:.3}", timing.isr_ms));
            row.text(format_args!("{:.3}", timing.threaded_dpc_ms));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{
        accesskit::{Action, ActionRequest, Role, TreeId},
        App, Context, Key, Offscreen, Theme,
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

    #[test]
    fn capture_warns_before_results_and_keeps_the_previous_report_on_cleanup() {
        let (capture, result) = InterruptTimingCapture::expired_for_test();
        let mut editor = Editor {
            capture: Some(capture),
            report: Some(report(true)),
            ..Editor::default()
        };
        let mut context = Context::new(Theme::dark());
        let mut surface = Offscreen::new(560.0, 640.0, 1.0).expect("create diagnostic surface");
        context.frame(&mut surface, &mut editor);
        let tree = context.accessibility();
        let find = |label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let status = t!("interrupt_timing.timed_out_cleanup");
        find(&t!(
            "interrupt_timing.previous_report_status",
            status = status
        ));
        let warning = find(&t!("interrupt_timing.capture_quality"));
        let results = find(&t!("interrupt_timing.top_routine_modules"));
        assert!(warning.y0 < results.y0);
        find(&t!("interrupt_timing.longest"));
        find(&t!("common.unavailable"));

        result
            .send(Err(InterruptTimingError::Cancelled))
            .expect("finish fake capture");
        surface.invalidate();
        context.frame(&mut surface, &mut editor);
        assert!(editor.capture.is_none());
        assert_eq!(editor.report, Some(report(true)));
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
            report: Some(report),
            ..Editor::default()
        };
        let mut theme = Theme::dark();
        theme.motion = 0.0;
        let mut context = Context::new(theme);
        let mut surface = Offscreen::new(300.0, 960.0, 1.0).expect("narrow report surface");
        context.frame(&mut surface, &mut editor);

        let request = |context: &mut Context, action, target_node| {
            assert!(context.accessibility_action(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node,
                data: None,
            }));
        };
        for label in [
            t!("interrupt_timing.timeline"),
            t!("interrupt_timing.per_cpu"),
        ] {
            let (id, _) = context
                .accessibility()
                .nodes
                .into_iter()
                .find(|(_, node)| {
                    node.role() == Role::Button && node.label() == Some(label.as_ref())
                })
                .expect("report section toggle");
            request(&mut context, Action::Click, id);
            context.frame(&mut surface, &mut editor);
        }
        let tables: Vec<_> = context
            .accessibility()
            .nodes
            .into_iter()
            .filter_map(|(id, node)| (node.role() == Role::Table).then_some(id))
            .collect();
        assert_eq!(tables.len(), 3);
        for id in tables {
            let bounds = |context: &Context| {
                context
                    .accessibility()
                    .nodes
                    .into_iter()
                    .find_map(|(node_id, node)| (node_id == id).then(|| node.bounds()).flatten())
                    .expect("report table bounds")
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
            report: Some(report(false)),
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
        assert!(editor
            .export_error()
            .is_some_and(|error| error.contains("fixture error")));
        assert_eq!(editor.report, Some(report(false)));
    }
}
