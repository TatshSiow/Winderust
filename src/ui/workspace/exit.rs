//! Exit confirmation and asynchronous shutdown feedback for the workspace.

use super::Workspace;
use crate::application::shutdown::shutdown_runtime_and_recovery;
use crate::ui::{notifications, widgets::dialog_footer};
use cpui::{ButtonVariant, Ui};
use rust_i18n::t;
use std::{
    sync::{mpsc, Arc},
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
        action: ExitAction,
        notice_at: Instant,
    },
    Confirmed,
    Unconfirmed,
}

impl Workspace {
    pub(super) fn render_shutdown(&mut self, ui: &mut Ui<'_>) -> bool {
        if let Some(shutdown) = &self.shutdown {
            if let Shutdown::Restoring { done, .. } = shutdown {
                match done.try_recv() {
                    Ok(Ok(())) => {
                        // CPUI can render again before honoring the quit request.
                        self.shutdown = Some(Shutdown::Confirmed);
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Ok(Err(error)) => {
                        crate::application::diagnostics::error(
                            "application.exit.unconfirmed",
                            error,
                        );
                        self.shutdown = Some(Shutdown::Unconfirmed);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        crate::application::diagnostics::error(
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
        let runtime = Arc::clone(&self.runtime);
        let recovery = self.recovery_client.clone();
        let capture = self.interrupt_timing.take_capture();
        let (finished, done) = mpsc::channel();
        let wake = ui.waker();
        match std::thread::Builder::new()
            .name("winderust-shutdown".into())
            .spawn(move || {
                let restoration = shutdown_runtime_and_recovery(&runtime, recovery.as_deref());
                let capture = capture.map_or(Ok(()), |capture| {
                    capture.finish().map_err(|error| error.to_string())
                });
                if let Err(error) = &capture {
                    crate::application::diagnostics::error(
                        "interrupt_timing.capture.finish_failed",
                        error,
                    );
                }
                let _ = finished.send(restoration.and(capture));
                wake.wake();
            }) {
            Ok(_) => {
                self.shutdown = Some(Shutdown::Restoring {
                    done,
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
