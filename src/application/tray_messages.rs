//! Each tray window has a private stop event. Window callbacks and the caller
//! must signal the same event even while a native popup runs a nested loop.
use std::{cell::OnceCell, io, sync::Arc};

use super::diagnostics;
use crate::platform::windows::message_loop::MessageLoop;

pub(crate) struct TrayStop(Arc<MessageLoop>);
pub(crate) struct TrayOwner(Arc<MessageLoop>);

thread_local! {
    static OWNER: OnceCell<TrayStop> = const { OnceCell::new() };
}

pub(crate) fn new() -> Result<(TrayStop, TrayOwner), String> {
    let pump = Arc::new(
        MessageLoop::new()
            .map_err(|error| format!("Failed to create the tray window stop event: {error}"))?,
    );
    Ok((TrayStop(Arc::clone(&pump)), TrayOwner(pump)))
}

impl TrayStop {
    pub(crate) fn request(&self) {
        if let Err(error) = self.0.request_stop() {
            diagnostics::error(
                "tray.stop.signal_failed",
                format_args!("Could not signal the tray window stop event: {error}"),
            );
        }
    }
}

impl TrayOwner {
    /// Bind before window creation can dispatch messages. Keep the binding
    /// through shortcut cleanup and window destruction on this thread.
    pub(crate) fn bind(self) -> Result<(), String> {
        OWNER.with(|slot| {
            slot.set(TrayStop(self.0))
                .map_err(|_| "This thread already owns a tray window.".to_owned())
        })
    }
}

pub(crate) fn run() -> io::Result<()> {
    OWNER.with(|slot| {
        let owner = slot
            .get()
            .ok_or_else(|| io::Error::other("No tray window is bound to this thread."))?;
        owner.0.run()
    })
}

pub(crate) fn request_close() {
    // A callback during thread-local teardown no longer has a live pump to wake.
    let _ = OWNER.try_with(|slot| {
        if let Some(owner) = slot.get() {
            owner.request();
        }
    });
}

pub(crate) fn is_stopping() -> bool {
    OWNER
        .try_with(|slot| slot.get().is_some_and(|owner| owner.0.is_stopping()))
        .unwrap_or(true)
}

#[test]
fn tray_close_uses_the_bound_stop_event_without_replacing_an_owner() {
    let (stop, owner) = new().unwrap();
    let (other_stop, other_owner) = new().unwrap();
    std::thread::spawn(move || {
        owner.bind().unwrap();
        assert!(other_owner.bind().is_err());
        assert!(!is_stopping());
        request_close();
        assert!(is_stopping());
        run().unwrap();
    })
    .join()
    .unwrap();
    assert!(stop.0.is_stopping());
    assert!(!other_stop.0.is_stopping());
}
