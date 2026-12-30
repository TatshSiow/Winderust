use std::{
    cell::RefCell,
    sync::Arc,
    time::{Duration, Instant},
};

use cpui::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    AppControl, Ui, Waker, Window,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::VK_APPS,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetForegroundWindow, IsIconic, IsWindowVisible, WM_DWMCOLORIZATIONCOLORCHANGED,
            WM_KEYDOWN, WM_KEYUP, WM_NCDESTROY, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_SYSKEYDOWN,
            WM_THEMECHANGED,
        },
    },
};

use crate::{
    application::{
        navigation::{feature_page_enabled, Page},
        SettingsEditor,
    },
    backend::tray,
    config::{Settings, ShortcutAction, SystemWideShortcut},
    platform::windows::window_dpi,
};

const TRAY_RETRY_MS: u32 = 5_000;

pub(super) struct Events {
    pub(super) exit: bool,
    pub(super) parked: bool,
    pub(super) menu_actions: Vec<tray::MenuAction>,
    pub(super) shortcut_actions: Vec<ShortcutAction>,
    pub(super) error: Option<String>,
}

pub(super) struct Lifecycle {
    hwnd: HWND,
    placement: Option<window_dpi::TrayPlacement>,
    view_size: (f32, f32),
    keep_view: bool,
    opening: bool,
    icon: Option<tray::TrayIcon>,
    menu_synced: bool,
    registration_attempt: Option<Instant>,
    waker: Option<Waker>,
    hide_requested: bool,
    check_restored_position: bool,
    session_end: Arc<dyn Fn() + Send + Sync>,
}

impl Lifecycle {
    pub(super) fn new(session_end: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            hwnd: std::ptr::null_mut(),
            placement: None,
            view_size: (0.0, 0.0),
            keep_view: true,
            opening: false,
            icon: None,
            menu_synced: false,
            registration_attempt: None,
            waker: None,
            hide_requested: false,
            check_restored_position: false,
            session_end: Arc::new(session_end),
        }
    }

    pub(super) fn update(&mut self, app: &mut AppControl<'_>, editor: &SettingsEditor) -> Events {
        let starting = self.waker.is_none();
        if starting {
            let waker = app.waker();
            let tray_waker = waker.clone();
            tray::set_ui_wake(Some(Arc::new(move || tray_waker.wake())));
            let session_end = Arc::clone(&self.session_end);
            let session_waker = waker.clone();
            tray::set_session_end_handler(Some(Arc::new(move || {
                session_end();
                session_waker.wake();
            })));
            self.waker = Some(waker);
        }

        let mut events = Events {
            parked: false,
            error: self.sync_icon(editor),
            menu_actions: tray::take_menu_actions(),
            shortcut_actions: tray::take_shortcut_actions(),
            exit: tray::take_exit_requested(),
        };
        let saved = editor.persisted();
        if self.registered() && !self.menu_synced {
            tray::set_menu_state(tray_menu_state(saved));
            self.menu_synced = true;
        }

        let hide = std::mem::take(&mut self.hide_requested);
        let registered = self.registered();
        let hidden = tray::is_hidden_to_tray();
        let present = app.windows().contains(&Window::MAIN);
        let failed = std::mem::take(&mut self.opening) && !present;
        if failed {
            crate::application::diagnostics::error(
                "ui.window.reopen_failed",
                "Could not reopen the main window.",
            );
            if !registered {
                tray::schedule_reopen_retry(TRAY_RETRY_MS);
            }
        }
        if present || registered {
            tray::cancel_reopen_retry();
        }
        let restore = tray::take_restore_requested()
            || (!hidden
                && !events.menu_actions.is_empty()
                && app.is_window_minimized(Window::MAIN));
        events.exit |= hide && !registered;

        if restore
            || events.exit
            || (hidden && !registered && !failed && !tray::reopen_retry_pending())
            || (starting && saved.general.start_minimized && !registered)
        {
            self.check_restored_position = true;
            if present {
                tray::set_hidden_to_tray(false);
                app.focus_window(Window::MAIN);
            } else {
                let mut options = super::workspace::window_options(editor);
                if let Some(placement) = self.placement {
                    options = if placement.maximized() {
                        options.maximized(true)
                    } else {
                        options.size(self.view_size.0, self.view_size.1)
                    };
                }
                app.open_window(Window::MAIN, options);
                // CPUI reports no result for open_window. Check once, without polling.
                self.opening = true;
                self.wake();
            }
        } else if (hide || (starting && saved.general.start_minimized)) && registered {
            events.parked = true;
            tray::set_hidden_to_tray(true);
            if hide && self.release_view() {
                app.close_window(Window::MAIN);
            } else {
                app.hide_window(Window::MAIN);
            }
        }
        events
    }

    pub(super) fn finish_frame(&mut self, ui: &Ui<'_>, retain: bool) {
        self.view_size = ui.window_size();
        self.keep_view = WINDOW_DRAFT.replace(false) || retain || !ui.input().preedit.is_empty();
    }

    #[cfg(test)]
    pub(super) fn keeps_view(&self) -> bool {
        self.keep_view
    }

    pub(super) fn view_released(&self) -> bool {
        self.placement.is_some()
    }

    fn release_view(&mut self) -> bool {
        if self.keep_view || self.hwnd.is_null() {
            return false;
        }
        match window_dpi::TrayPlacement::capture(self.hwnd) {
            Ok(placement) => self.placement = Some(placement),
            Err(error) => {
                crate::application::diagnostics::error("ui.window.capture_failed", &error);
                return false;
            }
        }
        self.hwnd = std::ptr::null_mut();
        WINDOW_SUBCLASS.with_borrow_mut(|window| *window = WindowSubclass::default());
        true
    }

    pub(super) fn attach_window(&mut self, ui: &Ui<'_>) -> Option<String> {
        let mut input_error = None;
        if self.hwnd.is_null() {
            let handle = ui.window_handle().ok()?;
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return None;
            };
            let hwnd = handle.hwnd.get() as HWND;
            self.hwnd = hwnd;
            if let Some(placement) = self.placement.take() {
                tray::set_hidden_to_tray(false);
                if let Err(error) = placement.restore(hwnd) {
                    input_error = Some(error);
                }
            }
            if !install_window_subclass(hwnd, ui.waker()) {
                input_error = Some("Failed to attach native window events.".into());
            }
            if let Err(error) = tray::set_window_icon(hwnd) {
                crate::application::diagnostics::error("ui.window.icon_failed", &error);
            }
        }

        if std::mem::take(&mut self.check_restored_position) && window_dpi::is_restored(self.hwnd) {
            if let Err(error) = window_dpi::ensure_visible(self.hwnd) {
                return Some(error);
            }
        }
        input_error
    }

    pub(super) fn request_hide(&mut self) -> bool {
        if self.hwnd.is_null() || tray::close_needs_prompt(self.hwnd) {
            return false;
        }
        self.hide_requested = true;
        self.wake();
        true
    }

    pub(super) fn tray_registration_pending(&self) -> bool {
        self.registration_attempt.is_some() && !self.registered()
    }

    pub(super) fn settings_changed(&mut self) {
        self.menu_synced = false;
        self.registration_attempt = None;
        self.wake();
    }

    fn wake(&self) {
        if let Some(waker) = &self.waker {
            waker.wake();
        }
    }

    pub(super) fn window_focused(&self) -> bool {
        // SAFETY: only reads the current foreground window.
        !self.hwnd.is_null() && unsafe { GetForegroundWindow() } == self.hwnd
    }

    pub(super) fn prepare_shortcuts(
        &mut self,
        saved: &tray::GlobalShortcuts,
        requested: &Settings,
    ) -> Result<Option<tray::PreparedShortcuts>, tray::ShortcutError> {
        let requested: tray::GlobalShortcuts = system_wide_shortcuts(requested).collect();
        if *saved == requested {
            return Ok(None);
        }
        if !requested.is_empty() {
            self.ensure_icon().map_err(|error| {
                crate::application::diagnostics::error("tray.shortcut.icon_failed", &error);
                tray::ShortcutError::Unavailable
            })?;
        }
        self.icon
            .as_ref()
            .filter(|icon| !requested.is_empty() || icon.has_live_owner())
            .map(|icon| icon.prepare_shortcuts(requested))
            .transpose()
    }

    pub(super) fn commit_shortcuts(&mut self, prepared: Option<tray::PreparedShortcuts>) {
        if let Some(prepared) = prepared {
            let Some(icon) = &mut self.icon else {
                unreachable!("The tray still owns the prepared shortcuts");
            };
            icon.commit_shortcuts(prepared);
        }
    }

    fn registered(&self) -> bool {
        self.icon
            .as_ref()
            .is_some_and(tray::TrayIcon::is_registered)
    }

    fn ensure_icon(&mut self) -> Result<(), String> {
        if !self.registered() {
            self.menu_synced = false;
        }
        match &mut self.icon {
            Some(icon) if icon.is_registered() => Ok(()),
            Some(icon) if icon.has_live_owner() => icon.register(),
            _ => tray::TrayIcon::install().map(|icon| self.icon = Some(icon)),
        }
    }

    fn sync_icon(&mut self, editor: &SettingsEditor) -> Option<String> {
        let saved = editor.persisted();
        let notifications = saved.general.enabled
            && saved.general.windows_notifications
            && (saved.resource_thresholds.notifications_required()
                || saved.instance_limits.notifications_required()
                || saved.general.keep_running_notifications
                    && saved.keep_running.notifications_required());
        if !editor.global().general.hide_to_tray
            && !saved.general.start_minimized
            && system_wide_shortcuts(saved).next().is_none()
            && !notifications
            && !tray::is_hidden_to_tray()
        {
            self.icon = None;
            self.menu_synced = false;
            self.registration_attempt = None;
            return None;
        }
        if tray::take_taskbar_created() {
            if let Some(icon) = &mut self.icon {
                icon.invalidate();
            }
            self.menu_synced = false;
            self.registration_attempt = None;
        }
        if !self.registered() {
            let now = Instant::now();
            if self.registration_attempt.is_none_or(|attempt| {
                now.duration_since(attempt) >= Duration::from_millis(TRAY_RETRY_MS.into())
            }) {
                let first = self.registration_attempt.replace(now).is_none();
                if let Err(error) = self.ensure_icon() {
                    if first {
                        return Some(error);
                    }
                }
            }
        }
        self.icon
            .as_mut()
            .filter(|_| !self.menu_synced)
            .and_then(|icon| icon.sync_shortcuts(system_wide_shortcuts(saved).collect()))
            .map(tray::ShortcutError::localized)
    }
}

pub(super) fn system_wide_shortcuts(
    settings: &Settings,
) -> impl Iterator<Item = (ShortcutAction, SystemWideShortcut)> + '_ {
    settings
        .general
        .system_wide_shortcuts()
        .filter_map(|(action, binding)| {
            if !settings.advanced.show_advanced_controls
                && action
                    .page()
                    .is_some_and(|page| page.section_landing_page() == Page::AdvancedControls)
            {
                return None;
            }
            binding.ok().map(|chord| (action, chord))
        })
}

fn tray_menu_state(saved: &Settings) -> tray::MenuState {
    tray::MenuState {
        enabled: saved.general.enabled,
        groups: Page::sections()
            .iter()
            .filter(|section| {
                section.landing_page != Page::AdvancedControls
                    || saved.advanced.show_advanced_controls
            })
            .filter_map(|section| {
                let items: Vec<_> = section
                    .pages
                    .iter()
                    .copied()
                    .filter(|page| *page != Page::AdaptiveProcessorPower)
                    .filter_map(|page| {
                        let enabled = feature_page_enabled(saved, page)?;
                        let state = if page.supports_power_source_profiles() {
                            tray::FeatureState::PerProfile {
                                plugged_in: enabled,
                                on_battery: feature_page_enabled(saved.battery_profile(), page)?,
                            }
                        } else {
                            tray::FeatureState::Shared(enabled)
                        };
                        Some(tray::FeatureToggle {
                            id: page as usize,
                            label: page.label(),
                            state,
                        })
                    })
                    .collect();
                (!items.is_empty()).then(|| (section.landing_page.label(), items))
            })
            .collect(),
    }
}

impl Drop for Lifecycle {
    fn drop(&mut self) {
        if self.waker.is_some() {
            tray::cancel_reopen_retry();
            tray::set_session_end_handler(None);
            tray::set_ui_wake(None);
            tray::set_hidden_to_tray(false);
        }
    }
}

pub(super) fn feature_page_for_id(id: usize) -> Option<Page> {
    Page::sections()
        .iter()
        .flat_map(|section| section.pages.iter().copied())
        .find(|page| *page as usize == id)
}

#[derive(Default)]
pub(super) struct WindowEvents {
    pub(super) context_menu_key: bool,
    pub(super) appearance_changed: bool,
    pub(super) repeated_key_press: bool,
}

#[derive(Default)]
struct WindowSubclass {
    hwnd: HWND,
    waker: Option<Waker>,
    events: WindowEvents,
}

thread_local! {
    static WINDOW_DRAFT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static WINDOW_SUBCLASS: RefCell<WindowSubclass> = const { RefCell::new(WindowSubclass {
        hwnd: std::ptr::null_mut(),
        waker: None,
        events: WindowEvents {
            context_menu_key: false,
            appearance_changed: false,
            repeated_key_press: false,
        },
    }) };
}

/// A draft in CPUI's per-view storage needs its existing context across a tray close.
pub(super) fn keep_window_draft() {
    WINDOW_DRAFT.set(true);
}

/// CPUI has no export for text history or the tab strip's internal scroll offset.
/// Keep this marker for exactly as long as the widget is declared, even after
/// clearing a field (Undo can still recover its text).
pub(super) fn keep_widget_state(ui: &mut Ui<'_>, widget: &cpui::Response, changed: bool) {
    let retained = ui.local_mut(
        ("tray-retain", widget.id()),
        || false,
        |retain| {
            *retain |= changed;
            *retain
        },
    );
    if retained || widget.focused() {
        keep_window_draft();
    }
}

pub(super) fn take_window_events() -> WindowEvents {
    WINDOW_SUBCLASS.with_borrow_mut(|window| std::mem::take(&mut window.events))
}

fn install_window_subclass(hwnd: HWND, waker: Waker) -> bool {
    // SAFETY: hwnd came from this thread's CPUI window and the subclass keeps no borrowed data.
    if unsafe { SetWindowSubclass(hwnd, Some(window_subclass), 0, 0) } == 0 {
        return false;
    }
    WINDOW_SUBCLASS.with_borrow_mut(|window| {
        *window = WindowSubclass {
            hwnd,
            waker: Some(waker),
            events: WindowEvents::default(),
        };
    });
    true
}

unsafe extern "system" fn window_subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if let Some(result) = tray::handle_session_message(message, wparam) {
        return result;
    }
    // Winit posts destruction. Messages from a retired HWND can arrive after reopening.
    let current = WINDOW_SUBCLASS.with_borrow(|window| window.hwnd == hwnd);
    if message == WM_NCDESTROY {
        if current {
            WINDOW_SUBCLASS.with_borrow_mut(|window| *window = WindowSubclass::default());
        }
        // SAFETY: remove this subclass from its live window before destruction.
        unsafe { RemoveWindowSubclass(hwnd, Some(window_subclass), id) };
    } else if !current {
        // SAFETY: the retired subclass still forwards its original native message.
        return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    } else if matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN) {
        // The previous key state in bit 30 distinguishes auto-repeat from a new press.
        WINDOW_SUBCLASS.with_borrow_mut(|window| {
            window.events.repeated_key_press = lparam & (1 << 30) != 0;
        });
    } else if message == WM_KEYUP && wparam == usize::from(VK_APPS) {
        // SAFETY: this only reads the foreground window.
        if unsafe { GetForegroundWindow() } == hwnd {
            let waker = WINDOW_SUBCLASS.with_borrow_mut(|window| {
                window.events.context_menu_key = true;
                window.waker.clone()
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    } else if matches!(
        message,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED
    ) {
        let waker = WINDOW_SUBCLASS.with_borrow_mut(|window| {
            let pending = std::mem::replace(&mut window.events.appearance_changed, true);
            (!pending).then(|| window.waker.clone()).flatten()
        });
        if let Some(waker) = waker.filter(|_| {
            // SAFETY: hwnd is the live window receiving the message. Both calls read its state.
            unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
        }) {
            waker.wake();
        }
    }
    // SAFETY: this forwards the original message and arguments to CPUI's window.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Open an HTTPS link in the user's registered browser.
pub(super) fn open_url(url: &str) -> Result<(), String> {
    if !valid_web_url(url) {
        return Err("Only valid HTTPS links can be opened.".to_owned());
    }
    let url: Vec<_> = url.encode_utf16().chain([0]).collect();
    // SAFETY: Both strings are NUL-terminated and remain alive for the synchronous
    // shell call. No owner, parameters, or working-directory pointers are supplied.
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::w!("open"),
            url.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    } as isize;
    if result > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not open the link (ShellExecute error {result})."
        ))
    }
}

fn valid_web_url(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|rest| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !authority.is_empty()
            && !authority.contains('@')
            && !url.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_shell_protocols_and_embedded_string_terminators() {
        assert!(valid_web_url(
            "https://github.com/TatshSiow/Winderust#readme"
        ));
        for invalid in [
            "file:///C:/Windows/notepad.exe",
            "cmd:/test",
            "https://",
            "https://example.com\0bad",
            "https://example.com /bad",
            "https://name@example.com",
        ] {
            assert!(!valid_web_url(invalid));
        }
    }

    fn hidden_window(size: i32) -> HWND {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        // SAFETY: use a built-in class to create an owned hidden window on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                windows_sys::w!("STATIC"),
                null(),
                WS_POPUP,
                0,
                0,
                size,
                size,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        hwnd
    }

    #[test]
    fn tray_close_waits_for_window_owned_edits_and_ime_composition() {
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        struct View(Lifecycle, bool, bool);
        impl cpui::App for View {
            fn ui(&mut self, ui: &mut Ui<'_>) {
                if self.1 {
                    keep_window_draft();
                }
                self.0.finish_frame(ui, self.2);
            }
        }
        let hwnd = hidden_window(400);
        let mut test = cpui_test::Harness::new(View(Lifecycle::new(|| {}), true, false));
        test.app.0.hwnd = hwnd;
        test.frame();
        assert!(!test.app.0.release_view());
        test.app.1 = false;
        test.app.2 = true;
        test.frame();
        assert!(!test.app.0.release_view());
        test.app.2 = false;
        test.compose("注音");
        assert!(!test.app.0.release_view());
        test.compose("");
        assert!(test.app.0.release_view());
        assert!(test.app.0.hwnd.is_null() && test.app.0.view_released());
        // SAFETY: CPUI normally destroys its own window. This fixture owns its HWND.
        assert_ne!(unsafe { DestroyWindow(hwnd) }, 0);
    }

    #[test]
    fn native_window_events_track_repeat_and_refresh_visible_appearance() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, SendMessageW, ShowWindow, SW_SHOWNOACTIVATE,
        };
        let retired = hidden_window(0);
        assert!(install_window_subclass(retired, Waker::new(|| {})));
        let send_retired_events = || {
            // SAFETY: these local messages go only to the still-live retired test window.
            unsafe {
                SendMessageW(retired, WM_KEYDOWN, usize::from(b'A'), (1 << 30) | 1);
                SendMessageW(retired, WM_THEMECHANGED, 0, 0);
            }
        };
        send_retired_events();
        let hwnd = hidden_window(0);
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        let installed = install_window_subclass(
            hwnd,
            Waker::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let inherited = take_window_events();
        send_retired_events();
        let late = take_window_events();
        // SAFETY: send a parameterless color notification only to the owned window.
        unsafe { SendMessageW(hwnd, WM_DWMCOLORIZATIONCOLORCHANGED, 0, 0) };
        // SAFETY: simulate delayed native destruction after the replacement has pending events.
        assert_ne!(unsafe { DestroyWindow(retired) }, 0);
        let hidden_change = take_window_events().appearance_changed;
        let hidden_wakes = wakes.load(Ordering::Relaxed);
        // SAFETY: display the owned window without activation and send two local notifications.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SendMessageW(hwnd, WM_SYSCOLORCHANGE, 0, 0);
            SendMessageW(hwnd, WM_THEMECHANGED, 0, 0);
        }
        let visible_change = take_window_events().appearance_changed;
        let consumed = !take_window_events().appearance_changed;
        for message in [WM_KEYDOWN, WM_SYSKEYDOWN] {
            // SAFETY: send keyboard message data only to the owned test window.
            unsafe { SendMessageW(hwnd, message, usize::from(b'A'), (1 << 30) | 1) };
            assert!(take_window_events().repeated_key_press);
            // SAFETY: this models a separate key press on the same test window.
            unsafe { SendMessageW(hwnd, message, usize::from(b'A'), 1) };
            assert!(!take_window_events().repeated_key_press);
        }
        // SAFETY: release the owned window on the creating thread.
        unsafe { DestroyWindow(hwnd) };

        assert!(installed);
        assert!(!inherited.repeated_key_press && !inherited.appearance_changed);
        assert!(!late.repeated_key_press && !late.appearance_changed);
        assert!(hidden_change);
        assert_eq!(hidden_wakes, 0);
        assert!(visible_change && consumed);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn tray_menu_captures_saved_profile_and_shared_values() {
        let mut saved = Settings::default();
        saved.cpu_limiter.enabled = true;
        saved.memory_trim.enabled = true;
        let battery = saved.battery_profile_mut();
        battery.cpu_limiter.enabled = false;
        battery.memory_trim.enabled = false;

        let menu = tray_menu_state(&saved);
        let state_for = |page: Page| {
            menu.groups
                .iter()
                .flat_map(|(_, items)| items)
                .find(|item| item.id == page as usize)
                .map(|item| item.state)
        };
        assert_eq!(
            state_for(Page::CpuLimiter),
            Some(tray::FeatureState::PerProfile {
                plugged_in: true,
                on_battery: false,
            })
        );
        assert_eq!(
            state_for(Page::MemoryTrim),
            Some(tray::FeatureState::Shared(true))
        );
        assert_eq!(state_for(Page::AdaptiveProcessorPower), None);
    }
}
