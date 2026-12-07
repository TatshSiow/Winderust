use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    thread::JoinHandle,
};

use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, SetEvent, INFINITE},
    UI::WindowsAndMessaging::{
        DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
        MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WM_QUIT,
    },
};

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

    pub(crate) fn stop_and_join(&self, worker: JoinHandle<()>) -> io::Result<()> {
        if !worker.is_finished() {
            self.request_stop()?;
        }
        worker
            .join()
            .map_err(|_| io::Error::other("The Windows message-loop thread panicked."))
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::{
        sync::{mpsc, Arc},
        thread,
        time::Duration,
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
}
