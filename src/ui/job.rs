use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

use cpui::Ui;

use crate::runtime::automation::RuntimeCommandError;

type JobResult<T> = Result<T, String>;

pub(super) fn refresh_due(ui: &mut Ui<'_>, deadline: Duration) -> bool {
    let remaining = deadline.saturating_sub(ui.elapsed());
    if !remaining.is_zero() {
        ui.request_repaint_after(remaining);
    }
    remaining.is_zero()
}

pub(super) struct Job<T>(Option<Receiver<JobResult<T>>>);

impl<T: Send + 'static> Job<T> {
    #[cfg(test)]
    pub(super) fn from_receiver(receiver: Receiver<JobResult<T>>) -> Self {
        Self(Some(receiver))
    }

    pub(super) fn pending(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn wait(
        &mut self,
        ui: &Ui<'_>,
        receiver: Receiver<Result<T, RuntimeCommandError>>,
    ) -> JobResult<()> {
        self.start(ui, move || {
            receiver
                .recv()
                .map_err(|_| RuntimeCommandError::WorkerExited.to_string())?
                .map_err(|error| error.to_string())
        })
    }

    pub(super) fn start(
        &mut self,
        ui: &Ui<'_>,
        run: impl FnOnce() -> JobResult<T> + Send + 'static,
    ) -> JobResult<()> {
        let (sender, receiver) = mpsc::channel();
        let waker = ui.waker();
        thread::Builder::new()
            .name("winderust-ui-job".into())
            .spawn(move || {
                if sender.send(run()).is_ok() {
                    waker.wake();
                }
            })
            .map_err(|error| error.to_string())?;
        self.0 = Some(receiver);
        Ok(())
    }

    pub(super) fn take(&mut self) -> Option<JobResult<T>> {
        let result = match self.0.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err(rust_i18n::t!("common.unavailable").into_owned())
            }
        };
        self.0 = None;
        Some(result)
    }
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Self(None)
    }
}
