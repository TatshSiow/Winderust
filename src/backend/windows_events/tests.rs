use super::*;

#[cfg(not(miri))]
impl WindowsEventWatcher {
    // Exercise the real stop event and bounded join without registering native sources.
    pub(crate) fn for_shutdown_test(on_stop: impl FnOnce() + Send + 'static) -> Self {
        let message_loop = Arc::new(MessageLoop::new().unwrap());
        let worker_loop = Arc::clone(&message_loop);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let thread = thread::spawn(move || {
            worker_loop.run().unwrap();
            worker_stopped.store(true, Ordering::Release);
            on_stop();
        });
        Self {
            mode: WindowsEventWatcherMode::SuspendResumeAndSession,
            message_loop,
            thread: Some(thread),
            diagnostics: RuntimeDiagnostics::SILENT,
            stopped,
        }
    }
}

#[cfg(not(miri))]
#[test]
fn child_controls_do_not_trigger_process_discovery() {
    use windows_sys::Win32::UI::WindowsAndMessaging::WS_CHILD;

    let parent = create_event_window().unwrap();
    let class = wide_null("STATIC");
    // SAFETY: The system class name and the fixture's hidden parent are live.
    let child = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            WS_CHILD,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    let (events, received) = mpsc::channel();
    set_event_callback(
        Arc::new(move |event| events.send(event).unwrap()),
        RuntimeDiagnostics::SILENT,
    );
    for hwnd in [parent, child] {
        win_event_proc(null_mut(), EVENT_OBJECT_CREATE, hwnd, OBJID_WINDOW, 0, 0, 0);
    }
    win_event_proc(null_mut(), EVENT_SYSTEM_FOREGROUND, child, 0, 0, 0, 0);
    EVENT_CALLBACK.with(RefCell::take);
    // SAFETY: This thread owns the parent and its child.
    unsafe { DestroyWindow(parent) };
    assert!(!child.is_null());
    assert_eq!(
        received.try_iter().collect::<Vec<_>>(),
        [
            WindowsAutomationEvent::WindowCreated,
            WindowsAutomationEvent::ForegroundChanged
        ]
    );
}

#[test]
fn optional_session_retry_invalidates_observations_once_then_waits_indefinitely() {
    let (events, received) = mpsc::channel();
    set_event_callback(
        Arc::new(move |event| events.send(event).unwrap()),
        RuntimeDiagnostics::SILENT,
    );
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
    set_event_callback(
        Arc::new(move |event| received.lock().unwrap().push(event)),
        RuntimeDiagnostics::SILENT,
    );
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
    set_event_callback(
        Arc::new(move |event| received.lock().unwrap().push(event)),
        RuntimeDiagnostics::SILENT,
    );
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
    set_event_callback(
        Arc::new(move |event| {
            if mode.accepts(event) {
                events.send(event).unwrap();
            }
        }),
        RuntimeDiagnostics::SILENT,
    );
    // SAFETY: Request closure of only the fixture window before its delayed registration.
    unsafe { SendMessageW(window, WM_CLOSE, 0, 0) };
    // SAFETY: This simulated suspend carries no pointers and targets only the fixture window.
    let posted = unsafe { PostMessageW(window, WM_POWERBROADCAST, PBT_APMSUSPEND as WPARAM, 0) };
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
        RuntimeDiagnostics::SILENT,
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
        let window = create_event_window().unwrap();
        thread_local! {
            static REPORTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        }
        set_event_callback(
            Arc::new(move |_| {
                received.fetch_add(1, Ordering::Relaxed);
                panic!("simulated Windows event callback failure");
            }),
            RuntimeDiagnostics {
                error: |key, message| {
                    REPORTS.with_borrow_mut(|reports| reports.push(format!("{key} {message}")));
                },
                ..RuntimeDiagnostics::SILENT
            },
        );
        // SAFETY: Invoke the procedure on its own window and thread. This handler does not
        // read WM_SETTINGCHANGE parameters, and no system-wide message is sent.
        let handled = unsafe { event_window_proc(window, WM_SETTINGCHANGE, 0, 0) };
        assert_eq!(handled, 0);
        let result = worker_loop.run();
        let retired = EVENT_CALLBACK.with_borrow(Option::is_none);
        let reports = REPORTS.with(RefCell::take);
        // SAFETY: The fixture owns this live window on the current thread.
        unsafe { DestroyWindow(window) };
        sender
            .send((result, retired, delivered.load(Ordering::Relaxed), reports))
            .unwrap();
    });
    let completion = completed.recv_timeout(Duration::from_secs(5));
    if completion.is_err() {
        message_loop.request_stop().unwrap();
    }
    worker.join().unwrap();
    let (result, retired, delivered, reports) = completion.unwrap();
    assert_eq!(
        reports,
        ["windows.watcher.subscriber_panicked Windows event callback panicked while handling ClockChanged. Stopping the watcher."]
    );
    result.unwrap();
    assert!(retired);
    assert_eq!(delivered, 1, "WM_SETTINGCHANGE dispatches two events");
}
