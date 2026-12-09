use std::{
    cell::RefCell,
    sync::Arc,
    time::{Duration, Instant},
};

use cpui::{Rect, Ui, Waker};
use windows_sys::{
    core::BOOL,
    Win32::{
        Foundation::{GetLastError, SetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromRect, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONULL,
        },
        System::{SystemServices::MK_LBUTTON, Threading::GetCurrentThreadId},
        UI::{
            Controls::WM_MOUSELEAVE,
            Input::KeyboardAndMouse::{
                TrackMouseEvent, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TRACKMOUSEEVENT_FLAGS,
                VK_APPS,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                EnumThreadWindows, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
                GetWindowRect, GetWindowTextW, IsIconic, IsWindowVisible, IsZoomed, PostMessageW,
                SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
                ShowWindow, WindowFromPoint, GWL_EXSTYLE, GWL_STYLE, HTCLIENT, HTMAXBUTTON, HTTOP,
                LWA_ALPHA, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, STYLESTRUCT, SWP_FRAMECHANGED,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE,
                SW_SHOWNA, WINDOWPOS, WM_APP, WM_CLOSE, WM_DPICHANGED, WM_KEYUP, WM_LBUTTONDOWN,
                WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY,
                WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
                WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_SIZE, WM_STYLECHANGING, WM_SYSCOMMAND,
                WM_WINDOWPOSCHANGING, WM_XBUTTONUP, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_LAYERED,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, XBUTTON1, XBUTTON2,
            },
        },
    },
};

use crate::{
    application::{
        navigation::{feature_page_enabled, Page},
        SettingsEditor,
    },
    backend::tray,
    config::{Settings, ShowWinderustShortcut},
    platform::windows::window_dpi,
};

#[derive(Default)]
pub(super) struct Events {
    pub(super) exit: bool,
    pub(super) awaiting_tray_start: bool,
    pub(super) menu_actions: Vec<tray::MenuAction>,
    pub(super) error: Option<String>,
    pub(super) history: Option<bool>,
    pub(super) process_menu: bool,
}

pub(super) struct Lifecycle {
    hwnd: HWND,
    icon: Option<tray::TrayIcon>,
    menu_synced: bool,
    registration_attempt: Option<Instant>,
    startup_complete: bool,
    window_style: Option<isize>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self {
            hwnd: std::ptr::null_mut(),
            icon: None,
            menu_synced: false,
            registration_attempt: None,
            startup_complete: false,
            window_style: None,
        }
    }
}

impl Lifecycle {
    pub(super) fn frame(&mut self, ui: &Ui<'_>, title: &str, editor: &SettingsEditor) -> Events {
        let mut events = Events::default();
        let saved = editor.persisted();
        if self.hwnd.is_null() {
            self.hwnd = find_window(title);
            if !self.hwnd.is_null() {
                if let Err(error) = Self::install_wake(ui, self.hwnd)
                    .and_then(|()| install_custom_title_bar(self.hwnd))
                {
                    events.error = Some(error);
                }
                if let Err(error) = window_dpi::install(self.hwnd) {
                    crate::backend::diagnostics::error("ui.window.dpi_install_failed", &error);
                }
                if let Err(error) = tray::set_window_icon(self.hwnd) {
                    crate::backend::diagnostics::error("ui.window.icon_failed", &error);
                }
            }
        }

        let icon_error = self.sync_icon(editor);
        events.error = events.error.or(icon_error);
        if self.icon.is_some() && !self.menu_synced {
            tray::set_menu_state(tray_menu_state(saved));
            self.menu_synced = true;
        }

        let restore = !self.hwnd.is_null() && tray::take_restore_requested();
        events.exit = tray::take_exit_requested();
        if !self.hwnd.is_null() {
            if restore || events.exit || (tray::is_hidden_to_tray() && !self.registered()) {
                self.startup_complete = true;
                if let Err(error) = self.show() {
                    events.error = Some(error);
                }
            } else if !self.startup_complete {
                // SAFETY: the window belongs to this CPUI thread; this only reads its visibility.
                let visible = unsafe { IsWindowVisible(self.hwnd) } != 0;
                if !saved.general.start_minimized || !self.registered() {
                    self.startup_complete = true;
                } else if visible {
                    self.startup_complete = true;
                    if let Err(error) = self.hide_window() {
                        events.error = Some(error);
                    }
                } else {
                    // CPUI can evaluate App::ui multiple times before showing its initial frame.
                    events.awaiting_tray_start = true;
                    ui.waker().wake();
                }
            }
        }
        events.menu_actions = tray::take_menu_actions();
        WINDOW_INPUT.with_borrow_mut(|input| {
            events.history = input.history.take();
            events.process_menu = std::mem::take(&mut input.process_menu);
        });
        events
    }

    pub(super) fn hide(&mut self) -> bool {
        if self.hwnd.is_null() || !self.registered() || tray::close_needs_prompt(self.hwnd) {
            return false;
        }
        match self.hide_window() {
            Ok(()) => true,
            Err(error) => {
                crate::backend::diagnostics::error("tray.icon.initialize_failed", &error);
                false
            }
        }
    }

    pub(super) fn custom_title_bar(&self) -> bool {
        !self.hwnd.is_null() && WINDOW_INPUT.with_borrow(|input| input.custom_title_bar)
    }

    pub(super) fn tray_registration_pending(&self) -> bool {
        self.registration_attempt.is_some() && !self.registered()
    }

    pub(super) fn is_maximized(&self) -> bool {
        window_dpi::is_maximized(self.hwnd)
    }

    pub(super) fn set_maximize_button(&self, rect: Rect, scale: f32) {
        if self.hwnd.is_null() {
            return;
        }
        WINDOW_INPUT.with_borrow_mut(|input| {
            input.maximize_button = (rect.w > 0.0 && rect.h > 0.0).then(|| {
                Rect::new(
                    rect.x * scale,
                    rect.y * scale,
                    rect.w * scale,
                    rect.h * scale,
                )
            });
        });
    }

    pub(super) fn minimize(&self) -> Result<(), String> {
        self.post_window_command(WM_SYSCOMMAND, SC_MINIMIZE as WPARAM)
    }

    pub(super) fn toggle_maximize(&self) -> Result<(), String> {
        let command = if self.is_maximized() {
            SC_RESTORE
        } else {
            SC_MAXIMIZE
        };
        self.post_window_command(WM_SYSCOMMAND, command as WPARAM)
    }

    pub(super) fn request_close(&self) -> Result<(), String> {
        self.post_window_command(WM_CLOSE, 0)
    }

    fn post_window_command(&self, message: u32, wparam: WPARAM) -> Result<(), String> {
        if self.hwnd.is_null() {
            return Err("The CPUI window is unavailable.".into());
        }
        // SAFETY: the destination is this CPUI thread's window, and both messages carry no pointers.
        if unsafe { PostMessageW(self.hwnd, message, wparam, 0) } == 0 {
            return Err(format!(
                "Failed to send the CPUI window command: {}.",
                crate::win_util::last_error()
            ));
        }
        Ok(())
    }

    pub(super) fn settings_changed(&mut self) {
        self.menu_synced = false;
        self.registration_attempt = None;
    }

    pub(super) fn prepare_shortcut(
        &mut self,
        saved: Option<ShowWinderustShortcut>,
        requested: Option<ShowWinderustShortcut>,
    ) -> Result<Option<tray::PreparedShortcut>, tray::ShortcutError> {
        if saved == requested {
            return Ok(None);
        }
        if requested.is_some() {
            self.ensure_icon().map_err(|error| {
                crate::backend::diagnostics::error("tray.shortcut.icon_failed", &error);
                tray::ShortcutError::Unavailable
            })?;
        }
        self.icon
            .as_ref()
            .filter(|icon| requested.is_some() || icon.has_live_owner())
            .map(|icon| icon.prepare_show_shortcut(requested))
            .transpose()
    }

    pub(super) fn commit_shortcut(&mut self, prepared: Option<tray::PreparedShortcut>) {
        if let Some(prepared) = prepared {
            let Some(icon) = &mut self.icon else {
                unreachable!("The tray still owns the prepared Show Winderust shortcut");
            };
            icon.commit_show_shortcut(prepared);
        }
    }

    fn registered(&self) -> bool {
        self.icon
            .as_ref()
            .is_some_and(tray::TrayIcon::is_registered)
    }

    fn install_wake(ui: &Ui<'_>, hwnd: HWND) -> Result<(), String> {
        let waker = ui.waker();
        // SAFETY: hwnd was acquired from the current CPUI window thread. The callback
        // stores no pointers to Rust state and is removed on WM_NCDESTROY.
        let installed = unsafe { SetWindowSubclass(hwnd, Some(window_proc), 0, 0) } != 0;
        if installed {
            WINDOW_INPUT.with_borrow_mut(|input| input.waker = Some(waker.clone()));
        }
        let handle = hwnd as isize;
        tray::set_ui_wake(Some(Arc::new(move || {
            if installed && tray::window_action_pending() {
                // SAFETY: the app's window procedure consumes this message with no borrowed
                // data. An already destroyed window rejects the post.
                unsafe { PostMessageW(handle as HWND, WM_WAKE_TRAY, 0, 0) };
            }
            waker.wake();
        })));
        if installed {
            Ok(())
        } else {
            Err("Failed to attach CPUI's tray wake to the native window.".into())
        }
    }

    fn hide_window(&mut self) -> Result<(), String> {
        if self.window_style.is_some() {
            return Ok(());
        }
        // SAFETY: the window belongs to this CPUI thread; this only reads its styles.
        let style = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) };
        if style & WS_EX_LAYERED as isize != 0 {
            return Err("Cannot hide an already-layered CPUI window to the tray.".into());
        }
        // CPUI stops drawing for SW_HIDE; the transparent tool window can still receive tray wakes.
        let hidden_style = (style & !(WS_EX_APPWINDOW as isize))
            | (WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) as isize;
        // SAFETY: the window belongs to this CPUI thread. Hiding it during the style change
        // lets the shell update the taskbar entry before it is shown transparently.
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.window_style = Some(style);
        if let Err(error) = set_window_style(self.hwnd, GWL_EXSTYLE, hidden_style).and_then(|_| {
            // SAFETY: the window now has WS_EX_LAYERED and opacity needs no external pointers.
            if unsafe { SetLayeredWindowAttributes(self.hwnd, 0, 0, LWA_ALPHA) } == 0 {
                Err(format!(
                    "Failed to hide the CPUI window: {}.",
                    crate::win_util::last_error()
                ))
            } else {
                Ok(())
            }
        }) {
            self.show()?;
            return Err(error);
        }
        // SAFETY: this shows the owned transparent window in its current placement without activating it.
        unsafe { ShowWindow(self.hwnd, SW_SHOWNA) };
        tray::set_hidden_to_tray(true);
        Ok(())
    }

    fn show(&mut self) -> Result<(), String> {
        if let Some(style) = self.window_style.take() {
            // SAFETY: the window belongs to this CPUI thread. It stays hidden while
            // restoring the original extended styles.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            if let Err(error) = set_window_style(self.hwnd, GWL_EXSTYLE, style) {
                // SAFETY: if the style change failed, an opaque layered window still gives
                // the user a way to interact with the app and cleanly exit.
                unsafe { SetLayeredWindowAttributes(self.hwnd, 0, u8::MAX, LWA_ALPHA) };
                self.window_style = Some(style);
                tray::show_window(self.hwnd);
                return Err(error);
            }
        }
        tray::show_window(self.hwnd);
        if window_dpi::is_restored(self.hwnd) {
            window_dpi::ensure_visible(self.hwnd)?;
        }
        Ok(())
    }

    fn ensure_icon(&mut self) -> Result<(), String> {
        match &mut self.icon {
            Some(icon) if icon.is_registered() => Ok(()),
            Some(icon) if icon.has_live_owner() => icon.register(),
            _ => tray::TrayIcon::install().map(|icon| self.icon = Some(icon)),
        }
    }

    fn sync_icon(&mut self, editor: &SettingsEditor) -> Option<String> {
        let saved = editor.persisted();
        let shortcut = saved.general.show_winderust_shortcut;
        let notifications = saved.general.enabled
            && saved.general.windows_notifications
            && (saved.resource_thresholds.notifications_required()
                || saved.instance_limits.notifications_required()
                || saved.general.keep_running_notifications
                    && saved.keep_running.notifications_required());
        if !editor.global().general.hide_to_tray
            && !saved.general.start_minimized
            && shortcut.is_none()
            && !notifications
            && !tray::is_hidden_to_tray()
        {
            self.icon = None;
            self.registration_attempt = None;
            return None;
        }
        if tray::take_taskbar_created() {
            if let Some(icon) = &mut self.icon {
                icon.invalidate();
            }
            self.registration_attempt = None;
        }
        if !self.registered() {
            let now = Instant::now();
            if self
                .registration_attempt
                .is_none_or(|attempt| now.duration_since(attempt) >= Duration::from_secs(5))
            {
                let first = self.registration_attempt.replace(now).is_none();
                if let Err(error) = self.ensure_icon() {
                    if first {
                        return Some(error);
                    }
                }
            }
        }
        self.icon
            .as_mut()?
            .sync_show_shortcut(shortcut)
            .map(tray::ShortcutError::localized)
    }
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
        if !self.hwnd.is_null() {
            WINDOW_INPUT.with_borrow_mut(|input| *input = WindowInput::default());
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

const WM_WAKE_TRAY: u32 = WM_APP + 0x31;

#[derive(Default)]
struct WindowInput {
    waker: Option<Waker>,
    history: Option<bool>,
    process_menu: bool,
    custom_title_bar: bool,
    top_resize_height: i32,
    maximize_button: Option<Rect>,
    maximize_hover: bool,
}

thread_local! {
    static WINDOW_INPUT: RefCell<WindowInput> = const { RefCell::new(WindowInput {
        waker: None,
        history: None,
        process_menu: false,
        custom_title_bar: false,
        top_resize_height: 0,
        maximize_button: None,
        maximize_hover: false,
    }) };
}

#[derive(Debug, PartialEq, Eq)]
enum WindowShortcut {
    History(bool),
    ProcessMenu,
}

fn window_shortcut(message: u32, wparam: WPARAM) -> Option<WindowShortcut> {
    match message {
        WM_XBUTTONUP => match (wparam >> 16) as u16 {
            XBUTTON1 => Some(WindowShortcut::History(false)),
            XBUTTON2 => Some(WindowShortcut::History(true)),
            _ => None,
        },
        WM_KEYUP if wparam == usize::from(VK_APPS) => Some(WindowShortcut::ProcessMenu),
        _ => None,
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match message {
        WM_NCACTIVATE if WINDOW_INPUT.with_borrow(|input| input.custom_title_bar) => {
            // SAFETY: this only queries the live window's minimize state.
            let minimized = unsafe { IsIconic(hwnd) } != 0;
            let lparam = if minimized { lparam } else { -1 };
            // SAFETY: preserve activation through Winit. WM_NCACTIVATE accepts -1 to skip frame painting.
            return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        }
        WM_WINDOWPOSCHANGING
            if lparam != 0 && WINDOW_INPUT.with_borrow(|input| input.custom_title_bar) =>
        {
            // SAFETY: forward the live message so the native window can apply its constraints.
            let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            // SAFETY: this reads the live window's native size state.
            if unsafe { IsZoomed(hwnd) } != 0 {
                // SAFETY: this message allows changing the proposed WINDOWPOS before returning.
                fit_maximized_frame(hwnd, unsafe { &mut *(lparam as *mut WINDOWPOS) });
            }
            return result;
        }
        WM_NCCALCSIZE
            if lparam != 0 && WINDOW_INPUT.with_borrow(|input| input.custom_title_bar) =>
        {
            let client = lparam as *mut RECT;
            // SAFETY: this reads the live window's native size state.
            let maximized = unsafe { IsZoomed(hwnd) } != 0;
            // SAFETY: these checks read the live window's native size state.
            if !maximized && unsafe { IsIconic(hwnd) } == 0 {
                // SAFETY: WM_NCCALCSIZE provides a writable RECT or NCCALCSIZE_PARAMS,
                // which starts with the proposed window RECT.
                let top = unsafe { (*client).top };
                // SAFETY: forward the live message to let Windows calculate all four insets.
                unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
                // SAFETY: the same RECT remains writable until this message returns.
                let height = unsafe {
                    let native_top = (*client).top;
                    (*client).top = top;
                    native_top.saturating_sub(top).max(0)
                };
                WINDOW_INPUT.with_borrow_mut(|input| input.top_resize_height = height);
                return 0;
            }
            WINDOW_INPUT.with_borrow_mut(|input| input.top_resize_height = 0);
            if maximized {
                // SAFETY: the message starts with the proposed window rectangle.
                let proposed = unsafe { client.read() };
                if let Some(work_area) = monitor_work_area(&proposed) {
                    // SAFETY: the first RECT is writable for the duration of WM_NCCALCSIZE.
                    unsafe { client.write(work_area) };
                    return 0;
                }
            }
        }
        WM_NCHITTEST => {
            // SAFETY: preserve the original hit test for borders and other non-client areas.
            let native = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
            return caption_hit_test(hwnd, native, lparam);
        }
        WM_SIZE | WM_DPICHANGED => {
            WINDOW_INPUT.with_borrow_mut(|input| input.maximize_button = None);
        }
        WM_NCMOUSEMOVE
            if wparam == HTMAXBUTTON as WPARAM
                && WINDOW_INPUT.with_borrow(|input| input.maximize_button.is_some()) =>
        {
            track_maximize_hover(hwnd);
            forward_maximize_pointer(hwnd, lparam, None);
        }
        WM_NCMOUSEMOVE | WM_NCMOUSELEAVE => leave_maximize_hover(hwnd),
        WM_MOUSELEAVE if WINDOW_INPUT.with_borrow(|input| input.maximize_hover) => return 0,
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK | WM_NCLBUTTONUP
            if wparam == HTMAXBUTTON as WPARAM
                && WINDOW_INPUT.with_borrow(|input| input.maximize_button.is_some()) =>
        {
            // The stock CPUI button owns the click and its pointer capture.
            forward_maximize_pointer(hwnd, lparam, Some(message != WM_NCLBUTTONUP));
            return 0;
        }
        _ => {}
    }
    if message == WM_STYLECHANGING
        && wparam as i32 == GWL_STYLE
        && lparam != 0
        && WINDOW_INPUT.with_borrow(|input| input.custom_title_bar)
    {
        // Winit rebuilds regular styles for operations such as maximize and restore.
        // SAFETY: Windows provides a writable STYLESTRUCT for the duration of this message.
        let style = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
        style.styleNew = without_caption(style.styleNew);
        return 0;
    }
    if message == WM_WAKE_TRAY {
        // SAFETY: this is the owning window callback. Restore a natively minimized window
        // so CPUI can render and finish handling the pending tray command.
        if tray::window_action_pending() && unsafe { IsIconic(hwnd) } != 0 {
            // SAFETY: this CPUI window is live on its owning thread.
            unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
        return 0;
    }
    if message == WM_NCDESTROY {
        WINDOW_INPUT.with_borrow_mut(|input| *input = WindowInput::default());
        // SAFETY: remove this procedure from the same live window and owner thread.
        unsafe { RemoveWindowSubclass(hwnd, Some(window_proc), id) };
    }
    if let Some(shortcut) = window_shortcut(message, wparam) {
        // SAFETY: this query reads the foreground window without borrowing or writing memory.
        if unsafe { GetForegroundWindow() } == hwnd {
            let waker = WINDOW_INPUT.with_borrow_mut(|input| {
                match shortcut {
                    WindowShortcut::History(forward) => input.history = Some(forward),
                    WindowShortcut::ProcessMenu => input.process_menu = true,
                }
                input.waker.clone()
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
    // SAFETY: preserve native key handling and mouse capture by forwarding original arguments.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn fit_maximized_frame(hwnd: HWND, position: &mut WINDOWPOS) {
    let geometry_flags = position.flags & (SWP_NOMOVE | SWP_NOSIZE);
    if geometry_flags == (SWP_NOMOVE | SWP_NOSIZE) && position.flags & SWP_FRAMECHANGED == 0 {
        return;
    }

    let mut current = RECT::default();
    // SAFETY: hwnd belongs to the subclass and current is writable during the query.
    if geometry_flags != 0 && unsafe { GetWindowRect(hwnd, &mut current) } == 0 {
        return;
    }
    let (left, top) = if position.flags & SWP_NOMOVE == 0 {
        (position.x, position.y)
    } else {
        (current.left, current.top)
    };
    let (width, height) = if position.flags & SWP_NOSIZE == 0 {
        (position.cx, position.cy)
    } else {
        (current.right - current.left, current.bottom - current.top)
    };
    let proposed = RECT {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    };
    let Some(work_area) = monitor_work_area(&proposed) else {
        return;
    };
    if (left, top) != (work_area.left, work_area.top) {
        position.x = work_area.left;
        position.y = work_area.top;
        position.flags &= !SWP_NOMOVE;
    }
    let work_width = work_area.right - work_area.left;
    let work_height = work_area.bottom - work_area.top;
    if (width, height) != (work_width, work_height) {
        position.cx = work_width;
        position.cy = work_height;
        position.flags &= !SWP_NOSIZE;
    }
}

fn monitor_work_area(proposed: &RECT) -> Option<RECT> {
    // SAFETY: a proposed screen rectangle selects the destination monitor during a move.
    let monitor = unsafe { MonitorFromRect(proposed, MONITOR_DEFAULTTONULL) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the monitor handle came from Windows and info is sized and writable.
    (!monitor.is_null() && unsafe { GetMonitorInfoW(monitor, &mut info) } != 0)
        .then_some(info.rcWork)
}

fn caption_hit_test(hwnd: HWND, native: LRESULT, lparam: LPARAM) -> LRESULT {
    if native != HTCLIENT as LRESULT {
        return native;
    }
    let (top_resize_height, maximize_button) =
        WINDOW_INPUT.with_borrow(|input| (input.top_resize_height, input.maximize_button));
    if top_resize_height == 0 && maximize_button.is_none() {
        return native;
    }
    let Some(point) = client_point(hwnd, lparam) else {
        return native;
    };
    if (0..top_resize_height).contains(&point.y) {
        HTTOP as LRESULT
    } else if maximize_button.is_some_and(|rect| rect.contains(point.x as f32, point.y as f32)) {
        HTMAXBUTTON as LRESULT
    } else {
        native
    }
}

fn client_point(hwnd: HWND, lparam: LPARAM) -> Option<POINT> {
    let mut point = POINT {
        x: i32::from(lparam as i16),
        y: i32::from((lparam >> 16) as i16),
    };
    // SAFETY: the subclass supplies its live window and point is writable for this call.
    (unsafe { ScreenToClient(hwnd, &mut point) } != 0).then_some(point)
}

fn track_maximize_hover(hwnd: HWND) {
    if WINDOW_INPUT.with_borrow(|input| input.maximize_hover) {
        return;
    }
    let tracking = track_mouse_leave(hwnd, TME_NONCLIENT);
    WINDOW_INPUT.with_borrow_mut(|input| input.maximize_hover = tracking);
}

fn track_mouse_leave(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) -> bool {
    let mut tracking = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | flags,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: the current subclass owns hwnd, and tracking is read synchronously by Win32.
    (unsafe { TrackMouseEvent(&mut tracking) }) != 0
}

fn leave_maximize_hover(hwnd: HWND) {
    if !WINDOW_INPUT.with_borrow_mut(|input| std::mem::take(&mut input.maximize_hover)) {
        return;
    }
    let mut screen = POINT::default();
    // SAFETY: GetCursorPos writes only to screen, and WindowFromPoint reads it by value.
    let stays_in_window =
        unsafe { GetCursorPos(&mut screen) != 0 && WindowFromPoint(screen) == hwnd };
    if stays_in_window {
        // A posted non-client leave can arrive after a newer client move.
        forward_maximize_pointer(hwnd, pack_mouse_point(screen), None);
        track_mouse_leave(hwnd, 0);
    } else {
        // SAFETY: this synchronous message clears Winit's hover on the same window.
        unsafe { SendMessageW(hwnd, WM_MOUSELEAVE, 0, 0) };
    }
}

fn forward_maximize_pointer(hwnd: HWND, lparam: LPARAM, pressed: Option<bool>) {
    let Some(point) = client_point(hwnd, lparam) else {
        return;
    };
    let position = pack_mouse_point(point);
    let keys = if pressed == Some(true) {
        MK_LBUTTON as WPARAM
    } else {
        0
    };
    // SAFETY: these client messages go to the same window and contain only scalar coordinates.
    unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, keys, position) };
    if let Some(pressed) = pressed {
        let message = if pressed {
            WM_LBUTTONDOWN
        } else {
            WM_LBUTTONUP
        };
        // SAFETY: Winit handles the matching button event and its capture for this window.
        unsafe { SendMessageW(hwnd, message, keys, position) };
    }
}

fn pack_mouse_point(point: POINT) -> LPARAM {
    (u32::from(point.x as u16) | (u32::from(point.y as u16) << 16)) as LPARAM
}

fn without_caption(style: u32) -> u32 {
    style & !WS_CAPTION
}

fn install_custom_title_bar(hwnd: HWND) -> Result<(), String> {
    // SAFETY: this only reads the regular style of a window on the current CPUI thread.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    if style == 0 {
        return Err(format!(
            "Failed to read the CPUI window style: {}.",
            crate::win_util::last_error()
        ));
    }
    let previous = set_window_style(hwnd, GWL_STYLE, without_caption(style as u32) as isize)?;
    WINDOW_INPUT.with_borrow_mut(|input| input.custom_title_bar = true);
    if let Err(error) = refresh_window_frame(hwnd) {
        WINDOW_INPUT.with_borrow_mut(|input| {
            input.custom_title_bar = false;
            input.top_resize_height = 0;
        });
        return Err(
            match set_window_style(hwnd, GWL_STYLE, previous)
                .and_then(|_| refresh_window_frame(hwnd))
            {
                Ok(()) => error,
                Err(rollback) => format!("{error} Caption restoration also failed: {rollback}"),
            },
        );
    }
    Ok(())
}

fn refresh_window_frame(hwnd: HWND) -> Result<(), String> {
    // SAFETY: this recalculates the current CPUI window's frame without moving, resizing, or activating it.
    if unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        )
    } == 0
    {
        return Err(format!(
            "Failed to update the CPUI window frame: {}.",
            crate::win_util::last_error()
        ));
    }
    Ok(())
}

fn set_window_style(hwnd: HWND, index: i32, style: isize) -> Result<isize, String> {
    // SAFETY: the UI thread owns the window. Clear the last error because zero can also
    // be a successful previous style value.
    let previous = unsafe {
        SetLastError(0);
        SetWindowLongPtrW(hwnd, index, style)
    };
    // SAFETY: GetLastError reads this UI thread's last-error value after SetWindowLongPtrW.
    if previous == 0 && unsafe { GetLastError() } != 0 {
        Err(format!(
            "Failed to update the CPUI window styles: {}.",
            crate::win_util::last_error()
        ))
    } else {
        Ok(previous)
    }
}

fn find_window(title: &str) -> HWND {
    struct Search {
        title: Vec<u16>,
        buffer: Vec<u16>,
        window: HWND,
    }

    unsafe extern "system" fn find(hwnd: HWND, data: LPARAM) -> BOOL {
        // SAFETY: the synchronous enumeration passes a unique pointer to its live stack search.
        let search = unsafe { &mut *(data as *mut Search) };
        // SAFETY: the callback supplies a live window and the buffer has exactly the given length.
        let length =
            unsafe { GetWindowTextW(hwnd, search.buffer.as_mut_ptr(), search.buffer.len() as i32) };
        if length as usize == search.title.len() && search.buffer[..length as usize] == search.title
        {
            search.window = hwnd;
            return 0;
        }
        1
    }

    let title: Vec<_> = title.encode_utf16().collect();
    if title.is_empty() {
        return std::ptr::null_mut();
    }
    let mut search = Search {
        buffer: vec![0; title.len() + 2],
        window: std::ptr::null_mut(),
        title,
    };
    // SAFETY: the stack search outlives this synchronous call and only this UI thread's nonchild
    // windows are enumerated. The title check identifies CPUI's main window on that thread.
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(find),
            &mut search as *mut Search as LPARAM,
        )
    };
    search.window
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn custom_frame_preserves_native_geometry_and_activation() {
        use std::cell::Cell;
        use windows_sys::Win32::{
            Graphics::Gdi::{ClientToScreen, MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY},
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, RegisterClassW,
                WNDCLASSW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_SYSMENU,
                WS_THICKFRAME,
            },
        };

        thread_local! {
            static ACTIVATION: Cell<Option<(WPARAM, LPARAM)>> = const { Cell::new(None) };
        }

        unsafe extern "system" fn record_activation(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_NCACTIVATE {
                ACTIVATION.set(Some((wparam, lparam)));
            }
            // SAFETY: the fixture's original procedure receives the live Windows message unchanged.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }

        struct HiddenWindow(HWND);

        impl HiddenWindow {
            fn style(&self) -> u32 {
                // SAFETY: this only reads the style of the test thread's live window.
                unsafe { GetWindowLongPtrW(self.0, GWL_STYLE) as u32 }
            }
        }

        impl Drop for HiddenWindow {
            fn drop(&mut self) {
                // SAFETY: this test thread owns the window and releases it exactly once.
                unsafe { DestroyWindow(self.0) };
            }
        }

        let name = crate::win_util::wide_null("WinderustTitleBarTest");
        // SAFETY: a null module name returns the current test executable's module handle.
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            lpfnWndProc: Some(record_activation),
            ..Default::default()
        };
        // SAFETY: the class and name live through registration. Windows releases the class at exit.
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        // SAFETY: the class belongs to the current process and the fixture owns its hidden window.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                80,
                80,
                320,
                240,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "hidden window creation failed");
        let window = HiddenWindow(hwnd);
        // SAFETY: the window belongs to this thread and the subclass stores no borrowed data.
        let installed = unsafe { SetWindowSubclass(hwnd, Some(window_proc), 0, 0) };
        assert_ne!(installed, 0);

        let native_style = WS_MAXIMIZEBOX | WS_MINIMIZEBOX | WS_SYSMENU | WS_THICKFRAME;
        let decorated_style = native_style | WS_CAPTION;
        let original = window.style();
        assert_eq!(original & decorated_style, decorated_style);
        let check_activation = |expected_lparam| {
            for active in [0, 1] {
                // SAFETY: activation is sent to the fixture with no other window handle.
                let result = unsafe { SendMessageW(hwnd, WM_NCACTIVATE, active, 0) };
                assert_eq!(ACTIVATION.take(), Some((active, expected_lparam)));
                if active == 0 {
                    assert_ne!(result, 0, "the window permits deactivation");
                }
            }
        };
        check_activation(0);

        install_custom_title_bar(hwnd).expect("install custom title bar");
        window_dpi::install(hwnd).expect("install mixed-DPI handling alongside the title bar");
        assert_eq!(window.style() & decorated_style, native_style);
        check_activation(-1);

        set_window_style(hwnd, GWL_STYLE, original as isize).expect("reapply regular styles");
        assert_eq!(window.style() & decorated_style, native_style);

        let mut outer = RECT::default();
        let mut origin = POINT::default();
        // SAFETY: the fixture owns hwnd, and both output structures are writable.
        unsafe {
            assert_ne!(GetWindowRect(hwnd, &mut outer), 0);
            assert_ne!(ClientToScreen(hwnd, &mut origin), 0);
        }
        assert_eq!(
            origin.y, outer.top,
            "the client fills the top of the restored window"
        );
        let hit_test = |x, y| {
            let mut point = POINT { x, y };
            // SAFETY: the fixture owns hwnd and supplies a writable point.
            assert_ne!(unsafe { ClientToScreen(hwnd, &mut point) }, 0);
            // SAFETY: the message supplies screen coordinates to the fixture's subclass.
            unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, pack_mouse_point(point)) }
        };
        let resize_height = WINDOW_INPUT.with_borrow(|input| input.top_resize_height);
        assert!(resize_height > 0);
        WINDOW_INPUT.with_borrow_mut(|input| {
            input.maximize_button = Some(Rect::new(150.0, 0.0, 50.0, resize_height as f32 + 40.0));
        });
        assert_eq!(
            hit_test(175, resize_height - 1),
            HTTOP as LRESULT,
            "the top edge can still resize the window above Maximize"
        );
        assert_eq!(hit_test(175, resize_height), HTMAXBUTTON as LRESULT);
        assert_eq!(hit_test(200, resize_height), HTCLIENT as LRESULT);
        // SAFETY: sends WM_SIZE to the fixture's own subclass to expire its saved dimensions.
        unsafe { SendMessageW(hwnd, WM_SIZE, 0, 0) };
        assert_eq!(hit_test(175, resize_height), HTCLIENT as LRESULT);

        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: these synchronous calls query the primary monitor into sized, writable storage.
        unsafe {
            let display = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            assert_ne!(GetMonitorInfoW(display, &mut monitor), 0);
        }
        let mut frame = RECT::default();
        let mut resized_frame = RECT::default();
        let mut client = RECT::default();
        let mut client_origin = POINT::default();
        // SAFETY: the test owns this non-activating window and the output buffers.
        unsafe {
            SendMessageW(hwnd, WM_SYSCOMMAND, SC_MAXIMIZE as WPARAM, 0);
            assert_ne!(IsZoomed(hwnd), 0);
            check_activation(-1);
            assert_ne!(GetWindowRect(hwnd, &mut frame), 0);
            assert_ne!(GetClientRect(hwnd, &mut client), 0);
            assert_ne!(ClientToScreen(hwnd, &mut client_origin), 0);
            assert_ne!(
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    frame.right - frame.left,
                    frame.bottom - frame.top + 48,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                ),
                0
            );
            assert_ne!(GetWindowRect(hwnd, &mut resized_frame), 0);
            SendMessageW(hwnd, WM_SYSCOMMAND, SC_RESTORE as WPARAM, 0);
            assert_eq!(IsZoomed(hwnd), 0);
        }
        let edges = |rect: RECT| [rect.left, rect.top, rect.right, rect.bottom];
        assert_eq!(edges(frame), edges(monitor.rcWork), "maximized outer frame");
        assert_eq!(edges(resized_frame), edges(frame), "maximized resize");
        assert_eq!(
            [
                client_origin.x,
                client_origin.y,
                client_origin.x + client.right,
                client_origin.y + client.bottom,
            ],
            edges(monitor.rcWork),
            "maximized content fills only the monitor work area"
        );

        // SAFETY: the test owns hwnd and frame is writable.
        assert_ne!(unsafe { GetWindowRect(hwnd, &mut frame) }, 0);
        assert_eq!(edges(frame), edges(outer), "restored outer frame");
        assert_eq!(hit_test(175, 0), HTTOP as LRESULT);

        // SAFETY: minimize the fixture and query its resulting size state.
        unsafe {
            SendMessageW(hwnd, WM_SYSCOMMAND, SC_MINIMIZE as WPARAM, 0);
            assert_ne!(IsIconic(hwnd), 0);
        }
        check_activation(0);
    }

    #[test]
    #[ignore = "Changes tray visibility and displays a private window on the Windows desktop"]
    fn native_tray_restore_preserves_window_placement() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWMAXIMIZED, WS_OVERLAPPEDWINDOW,
        };

        struct Fixture(HWND);

        impl Drop for Fixture {
            fn drop(&mut self) {
                // SAFETY: the fixture owns this window on the current thread.
                unsafe { DestroyWindow(self.0) };
            }
        }

        let class = crate::win_util::wide_null("STATIC");
        // SAFETY: this creates a private window using a built-in class and no retained pointers.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                class.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                120,
                100,
                480,
                360,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let _fixture = Fixture(hwnd);
        let mut lifecycle = Lifecycle::default();
        // SAFETY: the test owns hwnd on this thread and the callback retains no borrowed data.
        let installed = unsafe { SetWindowSubclass(hwnd, Some(window_proc), 0, 0) };
        assert_ne!(installed, 0);
        install_custom_title_bar(hwnd).unwrap();
        lifecycle.hwnd = hwnd;

        let placement = || {
            let mut rect = RECT::default();
            // SAFETY: the test owns hwnd and rect provides writable storage.
            assert_ne!(unsafe { GetWindowRect(hwnd, &mut rect) }, 0);
            (
                window_dpi::is_maximized(hwnd),
                [rect.left, rect.top, rect.right, rect.bottom],
            )
        };
        for (state, maximized) in [(SW_SHOWNA, false), (SW_SHOWMAXIMIZED, true)] {
            // SAFETY: these commands apply only to the fixture's own window.
            unsafe { ShowWindow(hwnd, state) };
            let original = placement();
            assert_eq!(original.0, maximized);
            lifecycle.hide_window().unwrap();
            assert!(tray::is_hidden_to_tray());
            assert_eq!(
                placement(),
                original,
                "window placement changed while hidden"
            );
            lifecycle.show().unwrap();
            assert!(!tray::is_hidden_to_tray());
            assert_eq!(placement(), original, "restored window placement changed");
        }
    }

    #[test]
    fn decodes_shortcuts_that_the_cpui_event_layer_drops() {
        assert_eq!(
            window_shortcut(WM_XBUTTONUP, (usize::from(XBUTTON1) << 16) | 0x8),
            Some(WindowShortcut::History(false)),
        );
        assert_eq!(
            window_shortcut(WM_XBUTTONUP, usize::from(XBUTTON2) << 16),
            Some(WindowShortcut::History(true)),
        );
        assert_eq!(
            window_shortcut(WM_KEYUP, usize::from(VK_APPS)),
            Some(WindowShortcut::ProcessMenu),
        );
        assert_eq!(window_shortcut(WM_XBUTTONUP, 3 << 16), None);
        assert_eq!(window_shortcut(WM_KEYUP, 'A' as usize), None);
    }
}
