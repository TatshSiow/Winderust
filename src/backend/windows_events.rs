use std::{
    cell::RefCell,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Power::{
            RegisterPowerSettingNotification, RegisterSuspendResumeNotification,
            UnregisterPowerSettingNotification, UnregisterSuspendResumeNotification, HPOWERNOTIFY,
        },
        RemoteDesktop::{
            WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
            NOTIFY_FOR_THIS_SESSION,
        },
        SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_POWERSCHEME_PERSONALITY},
    },
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, PostQuitMessage, RegisterClassW,
            DEVICE_NOTIFY_WINDOW_HANDLE, EVENT_OBJECT_CREATE, EVENT_SYSTEM_FOREGROUND,
            OBJID_WINDOW, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMECRITICAL, PBT_APMRESUMESTANDBY,
            PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, WINEVENT_OUTOFCONTEXT,
            WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_POWERBROADCAST,
            WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMECHANGE,
            WM_WTSSESSION_CHANGE, WNDCLASSW,
        },
    },
};

use super::diagnostics;
use crate::{
    platform::windows::message_loop::{MessageLoop, MessageLoopStartError},
    win_util::{last_error, wide_null},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsAutomationEvent {
    ForegroundChanged,
    WindowCreated,
    PowerChanged,
    SuspendResume,
    SessionChanged,
    SessionNotificationsRestored,
    ClockChanged,
    AppearanceChanged,
}

type EventCallback = Arc<dyn Fn(WindowsAutomationEvent) + Send + Sync>;

thread_local! {
    static EVENT_CALLBACK: RefCell<Option<EventCallback>> = RefCell::new(None);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsEventWatcherMode {
    Full,
    SuspendResumeAndSession,
    SuspendResumeWithOptionalSession,
    SuspendResumeOnly,
    AppearanceOnly,
}

impl WindowsEventWatcherMode {
    fn accepts(self, event: WindowsAutomationEvent) -> bool {
        use WindowsAutomationEvent::{AppearanceChanged, SessionChanged, SuspendResume};

        if event == WindowsAutomationEvent::SessionNotificationsRestored {
            return self == Self::SuspendResumeWithOptionalSession;
        }
        match self {
            Self::Full => true,
            Self::SuspendResumeAndSession | Self::SuspendResumeWithOptionalSession => {
                matches!(event, SessionChanged | SuspendResume)
            }
            Self::SuspendResumeOnly => event == SuspendResume,
            Self::AppearanceOnly => event == AppearanceChanged,
        }
    }
}

pub struct WindowsEventWatcher {
    mode: WindowsEventWatcherMode,
    message_loop: Arc<MessageLoop>,
    thread: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
}

struct WatcherStopped {
    stopped: Arc<AtomicBool>,
    callback: Arc<dyn Fn() + Send + Sync>,
}

impl Drop for WatcherStopped {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        (self.callback)();
    }
}

#[derive(Default)]
struct PowerNotifications {
    settings: Vec<HPOWERNOTIFY>,
    suspend_resume: HPOWERNOTIFY,
    settings_complete: bool,
}

impl WindowsEventWatcher {
    pub(crate) fn start(
        mode: WindowsEventWatcherMode,
        callback: EventCallback,
        on_stopped: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, MessageLoopStartError<Self>> {
        let (sender, receiver) = mpsc::channel();
        let message_loop = Arc::new(MessageLoop::new().map_err(|error| {
            format!("CreateEventW for the Windows event watcher failed: {error}")
        })?);
        let worker_loop = Arc::clone(&message_loop);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let thread = thread::Builder::new()
            .name("winderust-windows-events".into())
            .spawn(move || {
                let notification = WatcherStopped {
                    stopped: worker_stopped,
                    callback: on_stopped,
                };
                event_thread(sender, callback, mode, &worker_loop, notification);
            })
            .map_err(|error| {
                format!("Could not start the Windows event watcher thread: {error}")
            })?;

        let watcher = Self {
            mode,
            message_loop,
            thread: Some(thread),
            stopped,
        };
        match watcher
            .message_loop
            .wait_for_start(receiver, "The Windows event watcher")
        {
            Ok(()) => Ok(watcher),
            Err(detail) => Err(MessageLoopStartError {
                detail,
                retiring: Some(watcher),
            }),
        }
    }

    pub fn mode(&self) -> WindowsEventWatcherMode {
        self.mode
    }

    pub fn is_running(&self) -> bool {
        !self.message_loop.is_stopping()
            && !self.stopped.load(Ordering::Acquire)
            && !self.has_finished()
    }

    pub(crate) fn has_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(crate) fn stop(&mut self) -> std::io::Result<()> {
        self.message_loop.stop_and_join(&mut self.thread)
    }
}

impl Drop for WindowsEventWatcher {
    fn drop(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            if let Err(error) = self.message_loop.request_stop() {
                diagnostics::error(
                    "windows.watcher.shutdown_failed",
                    format_args!("Windows event watcher shutdown failed: {error}"),
                );
            }
        }
    }
}

fn event_thread(
    sender: mpsc::Sender<Result<(), String>>,
    callback: EventCallback,
    mode: WindowsEventWatcherMode,
    message_loop: &Arc<MessageLoop>,
    notification: WatcherStopped,
) {
    let full = mode == WindowsEventWatcherMode::Full;
    let window = match create_event_window() {
        Ok(window) => window,
        Err(error) => {
            let _ = sender.send(Err(error));
            return;
        }
    };

    let callback_loop = Arc::clone(message_loop);
    let callback = Arc::new(move |event| {
        if !callback_loop.is_stopping() && mode.accepts(event) {
            callback(event);
        }
    });
    EVENT_CALLBACK.with(|slot| {
        *slot.borrow_mut() = Some(callback);
    });

    let (foreground_hook, window_hook) = if full {
        (
            register_window_hook(EVENT_SYSTEM_FOREGROUND),
            register_window_hook(EVENT_OBJECT_CREATE),
        )
    } else {
        (null_mut(), null_mut())
    };

    let power_notifications = if mode.accepts(WindowsAutomationEvent::SuspendResume) {
        register_power_notifications(window, full)
    } else {
        PowerNotifications::default()
    };
    let mut session_notifications_registered = mode.accepts(WindowsAutomationEvent::SessionChanged)
        && register_session_notifications(window);
    if mode == WindowsEventWatcherMode::SuspendResumeWithOptionalSession
        && !session_notifications_registered
        && power_notifications.suspend_resume != 0
    {
        diagnostics::native_error(
            "windows.watcher.session_unavailable",
            "Resource Thresholds could only register for suspend and resume notifications.",
            last_error(),
        );
    }

    if EVENT_CALLBACK.with_borrow(Option::is_none) {
        let _ = sender.send(Err(
            "The Windows event callback panicked during startup.".to_owned()
        ));
    } else if event_sources_ready(
        mode,
        foreground_hook,
        window_hook,
        &power_notifications,
        session_notifications_registered,
    ) {
        if !message_loop.is_stopping() && sender.send(Ok(())).is_ok() {
            if let Err(error) = run_event_loop(
                mode,
                &mut session_notifications_registered,
                |timeout| message_loop.run_for(timeout),
                || {
                    !message_loop.is_stopping()
                        && EVENT_CALLBACK.with_borrow(Option::is_some)
                        && register_session_notifications(window)
                },
            ) {
                diagnostics::error(
                    "windows.watcher.loop_failed",
                    format_args!("Windows event watcher message loop failed: {error}"),
                );
            }
        }
    } else {
        let _ = sender.send(Err(
            "Failed to register every required Windows automation event source.".to_owned(),
        ));
    }

    EVENT_CALLBACK.with_borrow_mut(|slot| *slot = None);
    drop(notification);
    cleanup_event_sources(
        window,
        foreground_hook,
        window_hook,
        power_notifications,
        session_notifications_registered,
    );
}

fn run_event_loop(
    mode: WindowsEventWatcherMode,
    session_registered: &mut bool,
    mut pump: impl FnMut(Option<Duration>) -> std::io::Result<bool>,
    mut register_session: impl FnMut() -> bool,
) -> std::io::Result<()> {
    if mode == WindowsEventWatcherMode::SuspendResumeWithOptionalSession && !*session_registered {
        // Remote Desktop Services can still be starting. Bound retries on permanent failures.
        for seconds in [1, 5, 15, 30, 60] {
            if !pump(Some(Duration::from_secs(seconds)))? {
                return Ok(());
            }
            if register_session() {
                *session_registered = true;
                // Changes missed before registration invalidate unfinished observations.
                notify_event(WindowsAutomationEvent::SessionNotificationsRestored);
                break;
            }
        }
    }
    pump(None).map(|_| ())
}

fn event_sources_ready(
    mode: WindowsEventWatcherMode,
    foreground_hook: HWINEVENTHOOK,
    window_hook: HWINEVENTHOOK,
    power_notifications: &PowerNotifications,
    session_notifications_registered: bool,
) -> bool {
    (!mode.accepts(WindowsAutomationEvent::SuspendResume)
        || power_notifications.suspend_resume != 0)
        && (!mode.accepts(WindowsAutomationEvent::SessionChanged)
            || mode == WindowsEventWatcherMode::SuspendResumeWithOptionalSession
            || session_notifications_registered)
        && (mode != WindowsEventWatcherMode::Full
            || (!foreground_hook.is_null()
                && !window_hook.is_null()
                && power_notifications.settings_complete))
}

fn cleanup_event_sources(
    window: HWND,
    foreground_hook: HWINEVENTHOOK,
    window_hook: HWINEVENTHOOK,
    power_notifications: PowerNotifications,
    session_notifications_registered: bool,
) {
    // SAFETY: every non-null handle was returned by its matching registration call on this
    // owning thread and is released at most once here.
    unsafe {
        if session_notifications_registered {
            WTSUnRegisterSessionNotification(window);
        }
        for notification in power_notifications.settings {
            UnregisterPowerSettingNotification(notification);
        }
        if power_notifications.suspend_resume != 0 {
            UnregisterSuspendResumeNotification(power_notifications.suspend_resume);
        }
        if !foreground_hook.is_null() {
            UnhookWinEvent(foreground_hook);
        }
        if !window_hook.is_null() {
            UnhookWinEvent(window_hook);
        }
        DestroyWindow(window);
    }
}

fn create_event_window() -> Result<HWND, String> {
    let class_name = wide_null("WinderustAutomationEvents");
    // SAFETY: A null module name asks Windows for the current process module.
    let module = unsafe { GetModuleHandleW(null()) };
    if module.is_null() {
        return Err(format!(
            "GetModuleHandleW for the Windows event watcher failed with error {}.",
            last_error()
        ));
    }
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(event_window_proc),
        hInstance: module,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };

    // SAFETY: all class fields, including the NUL-terminated name and callback, remain valid.
    if unsafe { RegisterClassW(&window_class) } == 0 {
        let code = last_error();
        // A second watcher can use the same application-local class and window procedure.
        if code != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "RegisterClassW for the Windows event watcher failed with error {code}."
            ));
        }
    }

    // SAFETY: both names remain live, the module owns the class, and all optional handles and
    // creation data are null.
    let window = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            module,
            null(),
        )
    };
    if window.is_null() {
        Err(format!(
            "CreateWindowExW for the Windows event watcher failed with error {}.",
            last_error()
        ))
    } else {
        Ok(window)
    }
}

fn register_window_hook(event: u32) -> HWINEVENTHOOK {
    // Focusing Winderust can end another app's By Focus match.
    let flags = if event == EVENT_SYSTEM_FOREGROUND {
        WINEVENT_OUTOFCONTEXT
    } else {
        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS
    };
    // SAFETY: win_event_proc has the required static ABI and the out-of-context hook
    // retains no borrowed Rust data.
    unsafe {
        SetWinEventHook(
            event,
            event,
            std::ptr::null_mut(),
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    }
}

fn register_session_notifications(window: HWND) -> bool {
    // SAFETY: window is the live hidden event window owned by this thread.
    unsafe { WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) != 0 }
}

fn register_power_notifications(window: HWND, include_power_settings: bool) -> PowerNotifications {
    let power_settings: &[_] = if include_power_settings {
        &[GUID_ACDC_POWER_SOURCE, GUID_POWERSCHEME_PERSONALITY]
    } else {
        &[]
    };
    let mut settings = Vec::new();

    for setting in power_settings {
        // SAFETY: window is live and setting points to a static GUID for the duration of the call.
        let notification = unsafe {
            RegisterPowerSettingNotification(window as _, setting, DEVICE_NOTIFY_WINDOW_HANDLE)
        };
        if notification != 0 {
            settings.push(notification);
        }
    }

    // SAFETY: window is live and the registration stores only the HWND value.
    let suspend_resume =
        unsafe { RegisterSuspendResumeNotification(window as _, DEVICE_NOTIFY_WINDOW_HANDLE) };
    let settings_complete = settings.len() == power_settings.len();
    PowerNotifications {
        settings,
        suspend_resume,
        settings_complete,
    }
}

unsafe extern "system" fn event_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Only the watcher may destroy its window, after unregistering all event sources.
        WM_CLOSE => 0,
        WM_POWERBROADCAST => {
            match wparam as u32 {
                PBT_POWERSETTINGCHANGE => notify_event(WindowsAutomationEvent::PowerChanged),
                PBT_APMRESUMEAUTOMATIC
                | PBT_APMRESUMECRITICAL
                | PBT_APMRESUMESTANDBY
                | PBT_APMRESUMESUSPEND
                | PBT_APMSUSPEND => notify_event(WindowsAutomationEvent::SuspendResume),
                _ => {}
            }
            1
        }
        WM_WTSSESSION_CHANGE => {
            notify_event(WindowsAutomationEvent::SessionChanged);
            0
        }
        WM_TIMECHANGE => {
            notify_event(WindowsAutomationEvent::ClockChanged);
            0
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            // System settings include time-zone changes; recheck without interpreting lparam.
            if message == WM_SETTINGCHANGE {
                notify_event(WindowsAutomationEvent::ClockChanged);
            }
            notify_event(WindowsAutomationEvent::AppearanceChanged);
            0
        }
        // SAFETY: Forwarding unhandled messages with their unchanged callback arguments is the
        // required window-procedure contract.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object_id: i32,
    child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    match event {
        EVENT_SYSTEM_FOREGROUND => notify_event(WindowsAutomationEvent::ForegroundChanged),
        EVENT_OBJECT_CREATE if !hwnd.is_null() && object_id == OBJID_WINDOW && child_id == 0 => {
            notify_event(WindowsAutomationEvent::WindowCreated);
        }
        _ => {}
    }
}

fn notify_event(event: WindowsAutomationEvent) {
    let callback = EVENT_CALLBACK.with(|slot| slot.borrow().clone());
    if let Some(callback) = callback {
        if catch_unwind(AssertUnwindSafe(|| callback(event))).is_err()
            && EVENT_CALLBACK.with(RefCell::take).is_some()
        {
            // SAFETY: Both the hidden window and the out-of-context hooks dispatch on the
            // watcher thread. The quit message targets only this thread's message loop.
            unsafe { PostQuitMessage(0) };
            diagnostics::error(
                "windows.watcher.subscriber_panicked",
                format_args!(
                "Windows event callback panicked while handling {event:?}. Stopping the watcher."
            ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_session_retry_invalidates_observations_once_then_waits_indefinitely() {
        let (events, received) = mpsc::channel();
        EVENT_CALLBACK.with_borrow_mut(|slot| {
            *slot = Some(Arc::new(move |event| events.send(event).unwrap()));
        });
        let mut registered = false;
        let mut waits = Vec::new();
        let mut attempts = 0;
        run_event_loop(
            WindowsEventWatcherMode::SuspendResumeWithOptionalSession,
            &mut registered,
            |delay| {
                waits.push(delay.map(|duration| duration.as_secs()));
                Ok(delay.is_some())
            },
            || {
                attempts += 1;
                attempts == 2
            },
        )
        .unwrap();
        EVENT_CALLBACK.with(RefCell::take);
        assert!(registered);
        assert_eq!(attempts, 2);
        assert_eq!(waits, [Some(1), Some(5), None]);
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [WindowsAutomationEvent::SessionNotificationsRestored]
        );
    }

    #[test]
    fn optional_session_retry_is_bounded_and_stops_on_quit_or_wait_failure() {
        for (quit, fail, expected) in [(false, false, 5), (true, false, 0), (false, true, 0)] {
            let mut registered = false;
            let mut attempts = 0;
            let mut waits = 0;
            let result = run_event_loop(
                WindowsEventWatcherMode::SuspendResumeWithOptionalSession,
                &mut registered,
                |delay| {
                    waits += 1;
                    if fail {
                        return Err(std::io::Error::other("message wait failed"));
                    }
                    Ok(!quit && delay.is_some())
                },
                || {
                    attempts += 1;
                    false
                },
            );
            assert_eq!(result.is_err(), fail);
            assert!(!registered);
            assert_eq!(attempts, expected);
            assert_eq!(waits, expected + 1);
        }
    }

    #[test]
    fn active_and_unrequested_session_sources_never_arm_retries() {
        use WindowsEventWatcherMode::*;
        for mode in [
            Full,
            SuspendResumeAndSession,
            SuspendResumeWithOptionalSession,
            SuspendResumeOnly,
            AppearanceOnly,
        ] {
            let mut registered = mode.accepts(WindowsAutomationEvent::SessionChanged);
            run_event_loop(
                mode,
                &mut registered,
                |timeout| {
                    assert_eq!(timeout, None);
                    Ok(false)
                },
                || panic!("unexpected WTS registration for {mode:?}"),
            )
            .unwrap();
        }
    }

    #[test]
    fn watcher_exit_marks_stopped_before_notifying_once_on_return_or_unwind() {
        use std::sync::atomic::AtomicUsize;

        for unwind in [false, true] {
            let stopped = Arc::new(AtomicBool::new(false));
            let observed_stopped = Arc::new(AtomicBool::new(false));
            let notifications = Arc::new(AtomicUsize::new(0));
            let callback_stopped = Arc::clone(&stopped);
            let callback_observed = Arc::clone(&observed_stopped);
            let callback_notifications = Arc::clone(&notifications);
            let notification = WatcherStopped {
                stopped: Arc::clone(&stopped),
                callback: Arc::new(move || {
                    callback_observed
                        .store(callback_stopped.load(Ordering::Acquire), Ordering::Release);
                    callback_notifications.fetch_add(1, Ordering::Relaxed);
                }),
            };
            let worker = thread::spawn(move || {
                let _notification = notification;
                if unwind {
                    panic!("simulated watcher failure");
                }
            });
            assert_eq!(worker.join().is_err(), unwind);
            assert!(stopped.load(Ordering::Acquire));
            assert!(observed_stopped.load(Ordering::Acquire));
            assert_eq!(notifications.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn power_setting_and_suspend_resume_messages_remain_distinct() {
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let received = Arc::clone(&events);
        EVENT_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Arc::new(move |event| {
                received.lock().unwrap().push(event);
            }));
        });
        for broadcast in [
            PBT_POWERSETTINGCHANGE,
            PBT_APMSUSPEND,
            PBT_APMRESUMEAUTOMATIC,
            PBT_APMRESUMECRITICAL,
            PBT_APMRESUMESTANDBY,
            PBT_APMRESUMESUSPEND,
        ] {
            assert_eq!(
                // SAFETY: These broadcasts are classified by wparam without reading lparam.
                unsafe {
                    event_window_proc(
                        std::ptr::null_mut(),
                        WM_POWERBROADCAST,
                        broadcast as WPARAM,
                        0,
                    )
                },
                1
            );
        }
        EVENT_CALLBACK.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                WindowsAutomationEvent::PowerChanged,
                WindowsAutomationEvent::SuspendResume,
                WindowsAutomationEvent::SuspendResume,
                WindowsAutomationEvent::SuspendResume,
                WindowsAutomationEvent::SuspendResume,
                WindowsAutomationEvent::SuspendResume,
            ]
        );
    }

    #[test]
    fn appearance_messages_refresh_the_shared_theme() {
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let received = Arc::clone(&events);
        EVENT_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Arc::new(move |event| {
                received.lock().unwrap().push(event);
            }));
        });
        for message in [
            WM_SETTINGCHANGE,
            WM_SYSCOLORCHANGE,
            WM_THEMECHANGED,
            WM_DWMCOLORIZATIONCOLORCHANGED,
            WM_TIMECHANGE,
        ] {
            assert_eq!(
                // SAFETY: These appearance messages use no window handle or pointer arguments.
                unsafe { event_window_proc(std::ptr::null_mut(), message, 0, 0) },
                0
            );
        }
        EVENT_CALLBACK.with(|slot| *slot.borrow_mut() = None);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                WindowsAutomationEvent::ClockChanged,
                WindowsAutomationEvent::AppearanceChanged,
                WindowsAutomationEvent::AppearanceChanged,
                WindowsAutomationEvent::AppearanceChanged,
                WindowsAutomationEvent::AppearanceChanged,
                WindowsAutomationEvent::ClockChanged,
            ]
        );
    }

    #[test]
    fn watcher_requires_every_mandatory_event_source() {
        let handle = std::ptr::dangling_mut();
        let complete_power = PowerNotifications {
            settings: Vec::new(),
            suspend_resume: 1,
            settings_complete: true,
        };

        assert!(event_sources_ready(
            WindowsEventWatcherMode::Full,
            handle,
            handle,
            &complete_power,
            true,
        ));
        assert!(!event_sources_ready(
            WindowsEventWatcherMode::Full,
            handle,
            handle,
            &complete_power,
            false,
        ));
        let incomplete_power = PowerNotifications {
            settings_complete: false,
            ..complete_power
        };
        assert!(!event_sources_ready(
            WindowsEventWatcherMode::Full,
            handle,
            handle,
            &incomplete_power,
            true,
        ));

        let no_hook = std::ptr::null_mut();
        assert!(event_sources_ready(
            WindowsEventWatcherMode::SuspendResumeAndSession,
            no_hook,
            no_hook,
            &incomplete_power,
            true,
        ));
        assert!(!event_sources_ready(
            WindowsEventWatcherMode::SuspendResumeAndSession,
            no_hook,
            no_hook,
            &incomplete_power,
            false,
        ));
        for registered in [true, false] {
            assert!(event_sources_ready(
                WindowsEventWatcherMode::SuspendResumeWithOptionalSession,
                no_hook,
                no_hook,
                &incomplete_power,
                registered,
            ));
        }
        assert!(event_sources_ready(
            WindowsEventWatcherMode::SuspendResumeOnly,
            no_hook,
            no_hook,
            &incomplete_power,
            false,
        ));
        let no_suspend_resume = PowerNotifications {
            suspend_resume: 0,
            ..incomplete_power
        };
        for mode in [
            WindowsEventWatcherMode::SuspendResumeAndSession,
            WindowsEventWatcherMode::SuspendResumeWithOptionalSession,
            WindowsEventWatcherMode::SuspendResumeOnly,
        ] {
            assert!(!event_sources_ready(
                mode,
                no_hook,
                no_hook,
                &no_suspend_resume,
                true,
            ));
        }
        assert!(event_sources_ready(
            WindowsEventWatcherMode::AppearanceOnly,
            no_hook,
            no_hook,
            &PowerNotifications::default(),
            false,
        ));
    }

    #[cfg(not(miri))]
    #[test]
    #[ignore = "requires Windows current-session notifications"]
    fn optional_session_attaches_to_the_existing_native_window_after_startup() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SendMessageW};

        let message_loop = MessageLoop::new().unwrap();
        let window = create_event_window().unwrap();
        let mode = WindowsEventWatcherMode::SuspendResumeWithOptionalSession;
        let (events, received) = mpsc::channel();
        EVENT_CALLBACK.with_borrow_mut(|slot| {
            *slot = Some(Arc::new(move |event| {
                if mode.accepts(event) {
                    events.send(event).unwrap();
                }
            }));
        });
        // SAFETY: Request closure of only the fixture window before its delayed registration.
        unsafe { SendMessageW(window, WM_CLOSE, 0, 0) };
        // SAFETY: This simulated suspend carries no pointers and targets only the fixture window.
        let posted =
            unsafe { PostMessageW(window, WM_POWERBROADCAST, PBT_APMSUSPEND as WPARAM, 0) };
        let mut registered = false;
        let result = run_event_loop(
            mode,
            &mut registered,
            |timeout| {
                if timeout.is_none() {
                    message_loop.request_stop()?;
                }
                message_loop.run_for(timeout.map(|_| Duration::from_millis(10)))
            },
            || register_session_notifications(window),
        );
        EVENT_CALLBACK.with(RefCell::take);
        cleanup_event_sources(
            window,
            null_mut(),
            null_mut(),
            PowerNotifications::default(),
            registered,
        );
        result.unwrap();
        assert_ne!(posted, 0);
        assert!(registered);
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [
                WindowsAutomationEvent::SuspendResume,
                WindowsAutomationEvent::SessionNotificationsRestored
            ]
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn appearance_only_dispatches_native_theme_messages() {
        let events = native_watcher_events(WindowsEventWatcherMode::AppearanceOnly);
        assert!(!events.is_empty());
        assert!(events
            .iter()
            .all(|event| *event == WindowsAutomationEvent::AppearanceChanged));
    }

    #[cfg(not(miri))]
    #[test]
    #[ignore = "requires Windows suspend/resume and current-session notifications"]
    fn lightweight_watchers_dispatch_native_suspend_and_session_messages() {
        use WindowsAutomationEvent::{SessionChanged, SuspendResume};
        use WindowsEventWatcherMode::{
            SuspendResumeAndSession, SuspendResumeOnly, SuspendResumeWithOptionalSession,
        };

        for mode in [
            SuspendResumeAndSession,
            SuspendResumeWithOptionalSession,
            SuspendResumeOnly,
        ] {
            let events = native_watcher_events(mode);
            assert!(events.contains(&SuspendResume));
            assert_eq!(events.contains(&SessionChanged), mode != SuspendResumeOnly);
            assert!(events
                .iter()
                .all(|event| matches!(event, SessionChanged | SuspendResume)));
        }
    }

    #[cfg(not(miri))]
    fn native_watcher_events(mode: WindowsEventWatcherMode) -> Vec<WindowsAutomationEvent> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::{
            core::BOOL,
            Win32::{
                System::Threading::GetThreadId,
                UI::WindowsAndMessaging::{EnumThreadWindows, SendMessageW},
            },
        };

        unsafe extern "system" fn find_window(hwnd: HWND, slot: LPARAM) -> BOOL {
            // SAFETY: The synchronous enumeration passes a unique pointer to its result slot.
            unsafe { *(slot as *mut HWND) = hwnd };
            0
        }

        let (events, received) = mpsc::channel();
        let mut watcher = WindowsEventWatcher::start(
            mode,
            Arc::new(move |event| events.send(event).unwrap()),
            Arc::new(|| {}),
        )
        .unwrap();
        let thread = watcher.thread.as_ref().unwrap();
        // SAFETY: The watcher owns this live thread handle until it is dropped.
        let thread_id = unsafe { GetThreadId(thread.as_raw_handle()) };
        assert_ne!(thread_id, 0);
        let mut window: HWND = null_mut();
        // SAFETY: The result slot is live through the synchronous enumeration of the watcher.
        unsafe {
            EnumThreadWindows(
                thread_id,
                Some(find_window),
                &mut window as *mut HWND as LPARAM,
            )
        };
        assert!(!window.is_null());
        // SAFETY: These messages go only to the fixture's own live window and carry no pointers.
        unsafe {
            SendMessageW(window, WM_TIMECHANGE, 0, 0);
            SendMessageW(window, WM_WTSSESSION_CHANGE, 0, 0);
            SendMessageW(window, WM_POWERBROADCAST, PBT_APMSUSPEND as WPARAM, 0);
            SendMessageW(window, WM_DWMCOLORIZATIONCOLORCHANGED, 0, 0);
        }
        watcher.stop().unwrap();
        assert!(!watcher.is_running());
        assert!(watcher.has_finished());
        received.try_iter().collect()
    }

    #[cfg(not(miri))]
    #[test]
    fn callback_panic_retires_the_subscriber_and_exits_the_native_message_loop() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;

        let message_loop = Arc::new(MessageLoop::new().unwrap());
        let worker_loop = Arc::clone(&message_loop);
        let (sender, completed) = mpsc::channel();
        let worker = thread::spawn(move || {
            let delivered = Arc::new(AtomicUsize::new(0));
            let received = Arc::clone(&delivered);
            EVENT_CALLBACK.with_borrow_mut(|slot| {
                *slot = Some(Arc::new(move |_| {
                    received.fetch_add(1, Ordering::Relaxed);
                    panic!("simulated Windows event callback failure");
                }));
            });
            let window = create_event_window().unwrap();
            // SAFETY: Invoke the procedure on its own window and thread. This handler does not
            // read WM_SETTINGCHANGE parameters, and no system-wide message is sent.
            let handled = unsafe { event_window_proc(window, WM_SETTINGCHANGE, 0, 0) };
            assert_eq!(handled, 0);
            let result = worker_loop.run();
            let retired = EVENT_CALLBACK.with_borrow(Option::is_none);
            // SAFETY: The fixture owns this live window on the current thread.
            unsafe { DestroyWindow(window) };
            sender
                .send((result, retired, delivered.load(Ordering::Relaxed)))
                .unwrap();
        });
        let completion = completed.recv_timeout(Duration::from_secs(5));
        if completion.is_err() {
            message_loop.request_stop().unwrap();
        }
        worker.join().unwrap();
        let (result, retired, delivered) = completion.unwrap();
        result.unwrap();
        assert!(retired);
        assert_eq!(delivered, 1, "WM_SETTINGCHANGE dispatches two events");
    }
}
