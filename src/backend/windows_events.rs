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
            CreateWindowExW, DefWindowProcW, DestroyWindow, GetAncestor, PostQuitMessage,
            RegisterClassW, DEVICE_NOTIFY_WINDOW_HANDLE, EVENT_OBJECT_CREATE,
            EVENT_SYSTEM_FOREGROUND, GA_ROOT, OBJID_WINDOW, PBT_APMRESUMEAUTOMATIC,
            PBT_APMRESUMECRITICAL, PBT_APMRESUMESTANDBY, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
            PBT_POWERSETTINGCHANGE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_CLOSE,
            WM_DWMCOLORIZATIONCOLORCHANGED, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
            WM_THEMECHANGED, WM_TIMECHANGE, WM_WTSSESSION_CHANGE, WNDCLASSW,
        },
    },
};

use crate::{
    platform::windows::message_loop::{MessageLoop, MessageLoopStartError},
    runtime::RuntimeDiagnostics,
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
    static EVENT_CALLBACK: RefCell<Option<(EventCallback, RuntimeDiagnostics)>> = const { RefCell::new(None) };
}

fn set_event_callback(callback: EventCallback, diagnostics: RuntimeDiagnostics) {
    EVENT_CALLBACK.with_borrow_mut(|slot| *slot = Some((callback, diagnostics)));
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
    diagnostics: RuntimeDiagnostics,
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
        diagnostics: RuntimeDiagnostics,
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
                event_thread(
                    sender,
                    callback,
                    mode,
                    &worker_loop,
                    notification,
                    diagnostics,
                );
            })
            .map_err(|error| {
                format!("Could not start the Windows event watcher thread: {error}")
            })?;

        let watcher = Self {
            mode,
            message_loop,
            thread: Some(thread),
            diagnostics,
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
                (self.diagnostics.error)(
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
    diagnostics: RuntimeDiagnostics,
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
    set_event_callback(callback, diagnostics);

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
        (diagnostics.native_error)(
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
                (diagnostics.error)(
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
            // SAFETY: The event supplies a borrowed HWND. A window may vanish before delivery.
            let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
            if root.is_null() || root == hwnd {
                notify_event(WindowsAutomationEvent::WindowCreated);
            }
        }
        _ => {}
    }
}

fn notify_event(event: WindowsAutomationEvent) {
    let Some(callback) =
        EVENT_CALLBACK.with_borrow(|slot| slot.as_ref().map(|(callback, _)| Arc::clone(callback)))
    else {
        return;
    };
    if catch_unwind(AssertUnwindSafe(|| callback(event))).is_ok() {
        return;
    }
    if let Some((_, diagnostics)) = EVENT_CALLBACK.with(RefCell::take) {
        // SAFETY: Both the hidden window and the out-of-context hooks dispatch on the
        // watcher thread. The quit message targets only this thread's message loop.
        unsafe { PostQuitMessage(0) };
        (diagnostics.error)(
            "windows.watcher.subscriber_panicked",
            format_args!(
                "Windows event callback panicked while handling {event:?}. Stopping the watcher."
            ),
        );
    }
}

#[cfg(test)]
mod tests;
