//! Exit confirmation and asynchronous shutdown feedback for the workspace.

use super::Workspace;
use crate::ui::{notifications, widgets::dialog_footer};
use cpui::{ButtonVariant, Ui};
use rust_i18n::t;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

pub(super) const EXIT_DIALOG: &str = "workspace-exit";
pub(super) const EXIT_DELAY_NOTICE_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitAction {
    Exit,
    SaveAndExit,
    ExitWithoutSaving,
}

pub(super) enum Shutdown {
    Restoring {
        done: mpsc::Receiver<Result<(), String>>,
        capture_handed_off: bool,
        action: ExitAction,
        notice_at: Instant,
    },
    Confirmed,
    Unconfirmed,
}

fn report_unconfirmed_capture() {
    crate::application::diagnostics::shutdown_warning(
        "interrupt_timing.capture.finish_unconfirmed",
        "Exit worker did not confirm Interrupt Timing cleanup before workspace shutdown.",
    );
}

impl Workspace {
    pub(super) fn finish_exit_capture(&mut self) {
        if let Some(Shutdown::Restoring {
            done,
            capture_handed_off: true,
            ..
        }) = &self.shutdown
        {
            // Session end can skip the final render. The worker logs capture errors before
            // sending its result, but Host can flush diagnostics before a late reply.
            if done.try_recv().is_err() {
                report_unconfirmed_capture();
            }
        } else if let Err(error) = self.interrupt_timing.finish() {
            crate::application::diagnostics::shutdown_warning(
                "interrupt_timing.capture.finish_failed",
                error,
            );
        }
    }

    pub(super) fn render_shutdown(&mut self, ui: &mut Ui<'_>) -> bool {
        if let Some(shutdown) = &self.shutdown {
            if let Shutdown::Restoring {
                done,
                capture_handed_off,
                ..
            } = shutdown
            {
                match done.try_recv() {
                    Ok(Ok(())) => {
                        // CPUI can render again before honoring the quit request.
                        self.shutdown = Some(Shutdown::Confirmed);
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Ok(Err(error)) => {
                        crate::application::diagnostics::shutdown_warning(
                            "application.exit.unconfirmed",
                            error,
                        );
                        self.shutdown = Some(Shutdown::Unconfirmed);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if *capture_handed_off {
                            report_unconfirmed_capture();
                        }
                        crate::application::diagnostics::shutdown_warning(
                            "application.exit.unconfirmed",
                            "The shutdown worker exited before confirming cleanup.",
                        );
                        self.shutdown = Some(Shutdown::Unconfirmed);
                    }
                }
            }
            if matches!(self.shutdown, Some(Shutdown::Confirmed)) {
                ui.quit();
                return true;
            }
            self.exit_dialog(ui);
            return true;
        }
        false
    }

    pub(super) fn exit_dialog(&mut self, ui: &mut Ui<'_>) {
        let (action, shutdown_message) = match &self.shutdown {
            Some(Shutdown::Restoring {
                action, notice_at, ..
            }) => {
                let now = Instant::now();
                let message = if now < *notice_at {
                    ui.request_repaint_after(*notice_at - now);
                    "exit_prompt.restoring"
                } else {
                    // Also observe a disconnected worker if it panics before waking the UI.
                    ui.request_repaint_after(EXIT_DELAY_NOTICE_AFTER);
                    "exit_prompt.still_restoring"
                };
                (Some(*action), Some(message))
            }
            Some(Shutdown::Confirmed) => return,
            Some(Shutdown::Unconfirmed) => (None, Some("exit_prompt.unconfirmed")),
            None => (None, None),
        };
        let exiting = shutdown_message.is_some();
        if std::mem::take(&mut self.request_exit) {
            self.advanced_power_plan.cancel_review(ui);
            self.exit_after_tuning_review = false;
            ui.open_dialog(EXIT_DIALOG);
        }
        if exiting && !ui.is_dialog_open(EXIT_DIALOG) {
            ui.open_dialog(EXIT_DIALOG);
        }
        let pending = action.map_or_else(
            || self.pending_changes(),
            |action| action != ExitAction::Exit,
        );
        let blocking = if self.interrupt_timing.export_writing() {
            Some("interrupt_timing.export_saving")
        } else {
            self.power_pages
                .switch_pending()
                .then_some("power_plan_control.switching")
        };
        ui.dialog(EXIT_DIALOG)
            .title(t!("exit_prompt.title"))
            .children(|ui| {
                ui.scroll().w_fill().h(88).gap(8).children(|ui| {
                    ui.text(t!(if let Some(message) = shutdown_message {
                        message
                    } else if let Some(blocking) = blocking {
                        blocking
                    } else if pending {
                        "exit_prompt.unsaved"
                    } else {
                        "exit_prompt.message"
                    }));
                });
                dialog_footer(ui, |ui| {
                    if matches!(self.shutdown, Some(Shutdown::Unconfirmed)) {
                        if ui.button(t!("tray.exit")).primary().clicked() {
                            ui.quit();
                        }
                        return;
                    }
                    if ui
                        .button(t!("common.cancel"))
                        .outline()
                        .disabled(exiting)
                        .clicked()
                    {
                        ui.close_dialog(EXIT_DIALOG);
                    }
                    if pending
                        && exit_button(
                            ui,
                            ExitAction::SaveAndExit,
                            action,
                            blocking.is_some() || !self.can_save(),
                        )
                    {
                        self.request_save(ui, true);
                    }
                    let exit = if pending {
                        ExitAction::ExitWithoutSaving
                    } else {
                        ExitAction::Exit
                    };
                    if exit_button(ui, exit, action, blocking.is_some()) {
                        self.begin_shutdown(ui, exit);
                    }
                });
            });
        if exiting && !ui.is_dialog_open(EXIT_DIALOG) {
            ui.open_dialog(EXIT_DIALOG);
            ui.request_repaint();
        }
    }

    pub(super) fn begin_shutdown(&mut self, ui: &mut Ui<'_>, action: ExitAction) {
        crate::application::diagnostics::event(
            "application.exit.requested",
            "Exit requested; restoring managed state.",
        );
        let session = self.session.clone();
        let (finished, done) = mpsc::channel();
        let wake = ui.waker();
        match self.interrupt_timing.take_capture(|handoff| {
            std::thread::Builder::new()
                .name("winderust-shutdown".into())
                .spawn(move || {
                    let capture = handoff.map(|rx| rx.recv()).transpose();
                    let restoration = session.shutdown();
                    let capture = match capture {
                        Ok(Some(capture)) => capture.finish().map_err(|error| error.to_string()),
                        Ok(None) => Ok(()),
                        Err(error) => Err(format!("Interrupt Timing handoff failed: {error}")),
                    };
                    if let Err(error) = &capture {
                        crate::application::diagnostics::shutdown_warning(
                            "interrupt_timing.capture.finish_failed",
                            error,
                        );
                    }
                    let _ = finished.send(match (restoration, capture) {
                        (Err(runtime), Err(capture)) => Err(format!("{runtime} {capture}")),
                        (runtime, capture) => runtime.and(capture),
                    });
                    wake.wake();
                })
                .map(|_| ())
        }) {
            Ok(capture_handed_off) => {
                self.shutdown = Some(Shutdown::Restoring {
                    done,
                    capture_handed_off,
                    action,
                    notice_at: Instant::now() + EXIT_DELAY_NOTICE_AFTER,
                });
                ui.request_repaint();
            }
            Err(error) => {
                crate::application::diagnostics::error("ui.shutdown_worker.start_failed", &error);
                notifications::error(ui, t!("exit_prompt.start_failed"));
            }
        }
    }
}

fn exit_button(
    ui: &mut Ui<'_>,
    action: ExitAction,
    shutdown: Option<ExitAction>,
    blocked: bool,
) -> bool {
    let loading = shutdown == Some(action);
    let (label, variant) = if loading {
        ("exit_prompt.exiting", ButtonVariant::Secondary)
    } else {
        match action {
            ExitAction::Exit => ("tray.exit", ButtonVariant::Danger),
            ExitAction::SaveAndExit => ("exit_prompt.save_and_exit", ButtonVariant::Primary),
            ExitAction::ExitWithoutSaving => ("exit_prompt.without_saving", ButtonVariant::Danger),
        }
    };
    ui.button(t!(label))
        .variant(variant)
        .loading(loading)
        .disabled(shutdown.is_some() || blocked)
        .clicked()
}

#[test]
fn session_end_after_capture_handoff_records_uncertainty_before_host_exit() {
    use super::{interrupt_timing, AdvancedEditors, App, Session, Settings, SettingsEditor};
    use crate::{
        application::{
            diagnostics, interrupt_timing::InterruptTimingCapture, shutdown::FinishRecovery,
        },
        metric_values::interrupt_timing::InterruptTimingError,
    };
    use std::sync::{Arc, OnceLock};

    // The diagnostic sink is process-wide. Isolate it from the other tests.
    const CHILD: &str = "WINDERUST_TEST_CAPTURE_EXIT";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    static LOG: OnceLock<mpsc::Sender<(&str, String)>> = OnceLock::new();
    let (log, errors) = mpsc::channel();
    LOG.set(log).unwrap();
    assert!(diagnostics::install(diagnostics::Reporter {
        error: |name, _| assert!(!name.starts_with("interrupt_timing.capture.")),
        shutdown_warning: |name, message| {
            if name.starts_with("interrupt_timing.capture.") {
                LOG.get()
                    .unwrap()
                    .send((name, message.to_string()))
                    .unwrap();
            }
        },
        event: |_, _| {},
        take_write_warning: || false,
    }));
    struct Recovery(mpsc::Sender<()>);
    impl FinishRecovery for Recovery {
        fn finish(&self) -> Result<(), String> {
            self.0.send(()).unwrap();
            Ok(())
        }
    }
    struct Exit(Workspace);
    impl App for Exit {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            if self.0.shutdown.is_none() {
                self.0.begin_shutdown(ui, ExitAction::Exit);
            }
        }
    }
    let (finished, recovery) = mpsc::channel();
    let mut saved = Settings::default();
    saved.general.enabled = false;
    let mut settings = SettingsEditor::with_memory_storage(saved);
    let host = Session::for_test(&mut settings).with_test_recovery(Arc::new(Recovery(finished)));
    let mut app = Exit(Workspace::new(
        settings,
        host.clone(),
        Vec::new(),
        AdvancedEditors::for_test(),
        interrupt_timing::unexpected_capture,
    ));
    let (start, worker) = mpsc::channel();
    let capture = InterruptTimingCapture::start(|cancel, outcome| {
        start.send((cancel, outcome)).unwrap();
        Ok(Instant::now() + Duration::from_secs(30))
    })
    .unwrap();
    app.0.interrupt_timing = interrupt_timing::Editor::with_test_capture(capture);
    let (cancel, outcome) = worker.recv().unwrap();
    let mut context = cpui::Context::new(cpui::Theme::dark());
    let mut surface = cpui::Offscreen::new(560.0, 470.0, 1.0).unwrap();
    context.frame(&mut surface, &mut app);
    const WAIT: Duration = Duration::from_secs(5);
    // The exit worker receives the capture before it calls recovery.
    recovery.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        cancel.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(matches!(app.0.shutdown, Some(Shutdown::Restoring { .. })));
    assert!(errors.try_recv().is_err());
    host.session_end_callback()();
    assert!(app.0.session.session_ending());
    drop(app); // CPUI quits without another render pass.
    host.shutdown().unwrap();
    recovery.recv_timeout(WAIT).unwrap();
    let before_flush = errors.try_recv();

    outcome
        .send(Err(InterruptTimingError::Cleanup(
            "delayed lease failure".into(),
        )))
        .unwrap();
    assert_eq!(
        errors.recv_timeout(WAIT).unwrap(),
        (
            "interrupt_timing.capture.finish_failed",
            "delayed lease failure".to_owned()
        )
    );
    assert_eq!(
        before_flush.map(|(name, _)| name),
        Ok("interrupt_timing.capture.finish_unconfirmed")
    );
}
