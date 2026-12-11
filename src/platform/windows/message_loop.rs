use std::{
    fmt, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    thread::JoinHandle,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
        MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
    },
};

const SOURCE_WAIT_MS: u32 = 1_000;

pub(crate) struct MessageLoopStartError<S> {
    pub(crate) detail: String,
    /// Keep this source until it stops before registering a replacement.
    pub(crate) retiring: Option<S>,
}

impl<S> From<String> for MessageLoopStartError<S> {
    fn from(detail: String) -> Self {
        Self {
            detail,
            retiring: None,
        }
    }
}

impl<S> fmt::Debug for MessageLoopStartError<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageLoopStartError")
            .field("detail", &self.detail)
            .field("retiring", &self.retiring.is_some())
            .finish()
    }
}

/// A private stop event shared by a worker's Windows message loop and its owner.
pub(crate) struct MessageLoop {
    stop: OwnedHandle,
    stopping: AtomicBool,
}

impl MessageLoop {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: null attributes and name request an unnamed, non-inheritable event.
        let stop = unsafe { CreateEventW(null(), 1, 0, null()) };
        if stop.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW returned a live owned handle that must be closed once.
        let stop = unsafe { OwnedHandle::from_raw_handle(stop) };
        Ok(Self {
            stop,
            stopping: AtomicBool::new(false),
        })
    }

    pub(crate) fn wait_for_start(
        &self,
        ready: Receiver<Result<(), String>>,
        name: &str,
    ) -> Result<(), String> {
        self.wait_for_start_with_timeout(
            ready,
            name,
            Duration::from_millis(u64::from(SOURCE_WAIT_MS)),
        )
    }

    fn wait_for_start_with_timeout(
        &self,
        ready: Receiver<Result<(), String>>,
        name: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let detail = match ready.recv_timeout(timeout) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(detail)) => detail,
            Err(error) => format!("{name} did not start: {error}"),
        };
        match self.request_stop() {
            Ok(()) => Err(detail),
            Err(error) => Err(format!(
                "{detail}. Could not signal {name} to stop: {error}"
            )),
        }
    }

    pub(crate) fn run(&self) -> io::Result<()> {
        let stop = self.stop.as_raw_handle();
        let mut message = MSG::default();
        while !self.is_stopping() {
            // SAFETY: message is writable. A null window selects this thread's message queue.
            if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                if message.message == WM_QUIT {
                    break;
                }
                // SAFETY: PeekMessageW initialized the message for dispatch on this thread.
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                continue;
            }

            // SAFETY: stop is the sole element of the handle array and self keeps it live.
            match unsafe {
                MsgWaitForMultipleObjectsEx(1, &stop, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            } {
                WAIT_OBJECT_0 => break,
                status if status == WAIT_OBJECT_0 + 1 => {}
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                status => {
                    return Err(io::Error::other(format!(
                        "Unexpected Windows message wait status {status}."
                    )))
                }
            }
        }
        Ok(())
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn request_stop(&self) -> io::Result<()> {
        self.stopping.store(true, Ordering::Release);
        // SAFETY: self owns a live event with EVENT_MODIFY_STATE access.
        if unsafe { SetEvent(self.stop.as_raw_handle()) } == 0 {
            // The worker retains the event and sees the stop request on its next wake.
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn stop_and_join(&self, worker: &mut Option<JoinHandle<()>>) -> io::Result<()> {
        self.stop_and_join_with_timeout(worker, SOURCE_WAIT_MS)
    }

    fn stop_and_join_with_timeout(
        &self,
        worker: &mut Option<JoinHandle<()>>,
        timeout_ms: u32,
    ) -> io::Result<()> {
        let Some(thread) = worker.as_ref() else {
            return Ok(());
        };
        if !thread.is_finished() {
            self.request_stop()?;
        }
        // SAFETY: the JoinHandle owns the thread handle throughout this finite wait.
        match unsafe { WaitForSingleObject(thread.as_raw_handle(), timeout_ms) } {
            WAIT_OBJECT_0 => worker.take().map_or(Ok(()), |thread| {
                thread
                    .join()
                    .map_err(|_| io::Error::other("The Windows message-loop thread panicked."))
            }),
            WAIT_TIMEOUT => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The Windows message-loop thread is still stopping.",
            )),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            status => Err(io::Error::other(format!(
                "Unexpected Windows thread wait status {status}."
            ))),
        }
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::{
        sync::{mpsc, Arc},
        thread,
    };

    #[test]
    fn stop_event_wakes_an_idle_message_loop() {
        let message_loop = Arc::new(MessageLoop::new().unwrap());
        let worker_loop = Arc::clone(&message_loop);
        let (ready_sender, ready) = mpsc::channel();
        let (done_sender, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            ready_sender.send(()).unwrap();
            done_sender.send(worker_loop.run()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            done.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        // SAFETY: the fixture owns this event. Leave the flag clear to test the native wait.
        let signaled = unsafe { SetEvent(message_loop.stop.as_raw_handle()) };
        assert_ne!(signaled, 0);
        done.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn stalled_start_cancels_late_readiness_and_retains_the_thread_until_it_exits() {
        let message_loop = Arc::new(MessageLoop::new().unwrap());
        let worker_loop = Arc::clone(&message_loop);
        let (ready_sender, ready) = mpsc::channel();
        let (resume, stalled) = mpsc::channel();
        let (checked, outcome) = mpsc::channel();
        let mut worker = Some(thread::spawn(move || {
            stalled.recv().unwrap();
            checked
                .send((
                    worker_loop.is_stopping(),
                    ready_sender.send(Ok(())).is_err(),
                ))
                .unwrap();
        }));

        assert!(message_loop
            .wait_for_start_with_timeout(ready, "Test watcher", Duration::ZERO)
            .is_err());
        assert_eq!(
            message_loop
                .stop_and_join_with_timeout(&mut worker, 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(worker.is_some());

        resume.send(()).unwrap();
        assert_eq!(
            outcome.recv_timeout(Duration::from_secs(5)).unwrap(),
            (true, true)
        );
        message_loop.stop_and_join(&mut worker).unwrap();
        assert!(worker.is_none());
    }
}
