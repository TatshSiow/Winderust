use std::{
    io,
    os::windows::io::AsRawHandle,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::null,
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use rust_i18n::t;
use windows_sys::Win32::{
    Foundation::{
        GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, S_OK,
        WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
    },
    System::{LibraryLoader::GetModuleHandleW, Threading::WaitForSingleObject},
    UI::{
        Shell::{
            Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE,
            NIF_SHOWTIP, NIF_TIP, NIIF_ERROR, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETFOCUS, NIM_SETVERSION, NINF_KEY, NIN_BALLOONUSERCLICK, NIN_SELECT,
            NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, NOTIFYICON_VERSION_4,
        },
        WindowsAndMessaging::{
            AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW,
            DefWindowProcW, DestroyMenu, DestroyWindow, EndMenu, GetCursorPos, GetForegroundWindow,
            IsIconic, KillTimer, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW,
            RegisterWindowMessageW, SendMessageW, SendNotifyMessageW, SetForegroundWindow,
            SetTimer, TrackPopupMenuEx, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE,
            LR_SHARED, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW,
            PBT_APMPOWERSTATUSCHANGE, TPMPARAMS, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_VERTICAL,
            WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONDBLCLK,
            WM_LBUTTONUP, WM_NULL, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_SETICON, WNDCLASSW,
        },
    },
};

use crate::application::feature_status::power_plan::PowerProfileStatus;
use crate::{
    application::{
        diagnostics,
        tray_messages::{self, is_stopping as tray_is_stopping, TrayOwner, TrayStop},
    },
    config::{PowerSourceProfile, ShortcutAction},
};

mod system_wide_shortcuts;
use system_wide_shortcuts::RegistrationMode;
pub(crate) use system_wide_shortcuts::{GlobalShortcuts, PreparedShortcuts, ShortcutError};

const TRAY_UID: u32 = 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const WM_TRAYICON: u32 = WM_APP + 1;
const WM_STOP_TRAY: u32 = WM_APP + 2;
const TRAY_SHUTDOWN_TIMEOUT_MS: u32 = 1_000;
const MENU_SHOW: usize = 1001;
const MENU_EXIT: usize = 1002;
const MENU_MASTER: usize = 1003;
const MENU_FEATURE_BASE: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    MasterSwitch(bool),
    Feature {
        id: usize,
        scope: FeatureScope,
        enabled: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureScope {
    Shared,
    Profile(PowerSourceProfile),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureState {
    Shared(bool),
    PerProfile { plugged_in: bool, on_battery: bool },
}

impl FeatureState {
    fn selected(self, profile: Option<PowerSourceProfile>) -> Option<(FeatureScope, bool)> {
        match self {
            Self::Shared(enabled) => Some((FeatureScope::Shared, enabled)),
            Self::PerProfile {
                plugged_in,
                on_battery,
            } => {
                let profile = profile?;
                let enabled = match profile {
                    PowerSourceProfile::PluggedIn => plugged_in,
                    PowerSourceProfile::OnBattery => on_battery,
                };
                Some((FeatureScope::Profile(profile), enabled))
            }
        }
    }
}

#[derive(Clone)]
pub struct FeatureToggle {
    pub id: usize,
    pub label: String,
    pub state: FeatureState,
}

#[derive(Clone, Default)]
pub struct MenuState {
    pub enabled: bool,
    pub groups: Vec<(String, Vec<FeatureToggle>)>,
}

static UI_WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static SESSION_END: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

pub(crate) fn set_ui_wake(wake: Option<Arc<dyn Fn() + Send + Sync>>) {
    *UI_WAKE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = wake;
}

pub(crate) fn set_session_end_handler(handler: Option<Arc<dyn Fn() + Send + Sync>>) {
    *SESSION_END
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
}

pub(crate) fn handle_session_message(message: u32, wparam: WPARAM) -> Option<LRESULT> {
    match message {
        // Windows is asking whether logoff or shutdown may proceed. Wait for confirmation.
        WM_QUERYENDSESSION => Some(1),
        WM_ENDSESSION => {
            if wparam != 0 {
                let handler = SESSION_END
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if handler
                    .is_some_and(|handler| catch_unwind(AssertUnwindSafe(|| handler())).is_err())
                {
                    diagnostics::error(
                        "session_end.handler_panicked",
                        "Windows session-end callback panicked.",
                    );
                }
            }
            Some(0)
        }
        _ => None,
    }
}

thread_local! {
    static REOPEN_TIMER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// The CPUI message loop survives even when both the main HWND and tray icon are gone.
pub(crate) fn reopen_retry_pending() -> bool {
    REOPEN_TIMER.get() != 0
}

pub(crate) fn schedule_reopen_retry(delay_ms: u32) {
    if !reopen_retry_pending() {
        // SAFETY: this thread owns the message queue. The callback retains no borrowed data.
        let id = unsafe { SetTimer(std::ptr::null_mut(), 0, delay_ms, Some(reopen_timer)) };
        if id == 0 {
            diagnostics::error("tray.retry.failed", "Could not schedule window recovery.");
        }
        REOPEN_TIMER.set(id);
    }
}

pub(crate) fn cancel_reopen_retry() {
    let id = REOPEN_TIMER.take();
    if id != 0 {
        // SAFETY: this is the ID returned by SetTimer on the same thread without an HWND.
        unsafe { KillTimer(std::ptr::null_mut(), id) };
    }
}

unsafe extern "system" fn reopen_timer(_: HWND, _: u32, id: usize, _: u32) {
    // KillTimer doesn't remove an already queued WM_TIMER.
    if id != 0 && REOPEN_TIMER.get() == id {
        cancel_reopen_retry();
        wake_ui();
    }
}

fn wake_ui() {
    let wake = UI_WAKE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(wake) = wake {
        if catch_unwind(AssertUnwindSafe(|| wake())).is_err() {
            diagnostics::error(
                "tray.wake.subscriber_panicked",
                "Tray UI wake callback panicked.",
            );
        }
    }
}

static MENU_STATE: Mutex<Option<MenuState>> = Mutex::new(None);
static MENU_ACTIONS: Mutex<Vec<MenuAction>> = Mutex::new(Vec::new());
static SHORTCUT_ACTIONS: Mutex<Vec<ShortcutAction>> = Mutex::new(Vec::new());

pub fn set_menu_state(state: MenuState) {
    *MENU_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
}

pub fn take_menu_actions() -> Vec<MenuAction> {
    std::mem::take(
        &mut *MENU_ACTIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

pub(crate) fn take_shortcut_actions() -> Vec<ShortcutAction> {
    std::mem::take(
        &mut *SHORTCUT_ACTIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn menu_action(
    command: usize,
    state: &MenuState,
    profile: Option<PowerSourceProfile>,
) -> Option<MenuAction> {
    if command == MENU_MASTER {
        return Some(MenuAction::MasterSwitch(!state.enabled));
    }
    let id = command.checked_sub(MENU_FEATURE_BASE)?;
    let item = state
        .groups
        .iter()
        .flat_map(|(_, items)| items)
        .find(|item| item.id == id)?;
    let (scope, enabled) = item.state.selected(profile)?;
    Some(MenuAction::Feature {
        id,
        scope,
        enabled: !enabled,
    })
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static NOTIFICATION_WINDOW: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug)]
pub(crate) enum NotificationError {
    TrayUnavailable,
    Rejected,
}

impl NotificationError {
    pub(crate) fn localized(self) -> String {
        t!(match self {
            Self::TrayUnavailable => "tray.notification_icon_unavailable",
            Self::Rejected => "tray.notification_rejected",
        })
        .into_owned()
    }
}

pub(crate) fn show_notification(
    title: &str,
    body: &str,
    critical: bool,
) -> Result<(), NotificationError> {
    let hwnd = NOTIFICATION_WINDOW.load(Ordering::Acquire);
    if hwnd == 0 {
        return Err(NotificationError::TrayUnavailable);
    }
    let mut data = notify_data(hwnd as HWND);
    data.uFlags = NIF_INFO | NIF_SHOWTIP;
    data.dwInfoFlags = if critical { NIIF_ERROR } else { NIIF_WARNING };
    write_wide_fixed(&mut data.szInfoTitle, title);
    write_wide_fixed(&mut data.szInfo, body);
    // SAFETY: data is initialized and identifies the registered tray icon. Shell validates
    // the window if teardown raced with this call; no borrowed pointers escape.
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
        Err(NotificationError::Rejected)
    } else {
        Ok(())
    }
}
static TASKBAR_RECREATED: AtomicBool = AtomicBool::new(false);

pub fn take_taskbar_created() -> bool {
    take_requested(&TASKBAR_RECREATED)
}

static HIDDEN_TO_TRAY: AtomicBool = AtomicBool::new(false);
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static RESTORE_REQUESTED: AtomicBool = AtomicBool::new(false);
static VISIBILITY_CALLBACK: Mutex<Option<VisibilityCallback>> = Mutex::new(None);

type VisibilityCallback = Arc<dyn Fn(bool) + Send + Sync>;

#[cfg(test)]
pub(crate) fn visibility_listener() -> Option<VisibilityCallback> {
    VISIBILITY_CALLBACK.lock().unwrap().clone()
}

pub(crate) fn watch_visibility(callback: &VisibilityCallback) -> fn(&VisibilityCallback) {
    let mut slot = VISIBILITY_CALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some(Arc::clone(callback));
    unwatch_visibility
}

fn unwatch_visibility(callback: &VisibilityCallback) {
    let mut slot = VISIBILITY_CALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|registered| Arc::ptr_eq(registered, callback))
    {
        *slot = None;
    }
}

pub struct TrayIcon {
    window: TrayWindow,
    registered: bool,
    shortcut_attempt: Option<(GlobalShortcuts, Option<ShortcutError>)>,
}

impl TrayIcon {
    pub fn install() -> Result<Self, String> {
        let name = windows_sys::w!("TaskbarCreated");
        // SAFETY: name is null-terminated and valid throughout registration.
        let message = unsafe { RegisterWindowMessageW(name) };
        if message == 0 {
            return Err("Failed to register the taskbar recreation message.".into());
        }
        TASKBAR_CREATED.store(message, Ordering::Relaxed);
        let mut icon = Self {
            window: start_tray_window()?,
            registered: false,
            shortcut_attempt: None,
        };
        icon.register()?;
        Ok(icon)
    }

    pub fn is_registered(&self) -> bool {
        self.registered && self.has_live_owner()
    }

    pub(crate) fn has_live_owner(&self) -> bool {
        self.window
            .worker
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
    }

    pub fn invalidate(&mut self) {
        NOTIFICATION_WINDOW.store(0, Ordering::Release);
        self.registered = false;
        if matches!(
            self.shortcut_attempt,
            Some((_, Some(ShortcutError::Unavailable)))
        ) {
            self.shortcut_attempt = None;
        }
    }

    pub(crate) fn prepare_shortcuts(
        &self,
        requested: GlobalShortcuts,
    ) -> Result<PreparedShortcuts, ShortcutError> {
        let previous = self
            .shortcut_attempt
            .as_ref()
            .filter(|(_, warning)| warning.is_some())
            .map(|(previous, _)| previous.clone())
            .unwrap_or_default();
        self.stage_shortcuts(requested, RegistrationMode::Atomic { previous })
    }

    fn stage_shortcuts(
        &self,
        requested: GlobalShortcuts,
        mode: RegistrationMode,
    ) -> Result<PreparedShortcuts, ShortcutError> {
        system_wide_shortcuts::prepare(
            self.window.hwnd,
            &self.window.shortcut_requests,
            requested,
            mode,
        )
    }

    pub(crate) fn commit_shortcuts(&mut self, mut prepared: PreparedShortcuts) {
        self.shortcut_attempt = Some((std::mem::take(&mut prepared.requested), prepared.warning));
        prepared.commit();
    }

    pub(crate) fn sync_shortcuts(&mut self, requested: GlobalShortcuts) -> Option<ShortcutError> {
        if self
            .shortcut_attempt
            .as_ref()
            .map_or(requested.is_empty(), |(previous, _)| *previous == requested)
        {
            return None;
        }
        match self.stage_shortcuts(requested.clone(), RegistrationMode::BestEffort) {
            Ok(prepared) => {
                let warning = prepared.warning;
                self.commit_shortcuts(prepared);
                warning
            }
            Err(error) => {
                self.shortcut_attempt = Some((requested, Some(error)));
                Some(error)
            }
        }
    }

    pub fn register(&mut self) -> Result<(), String> {
        NOTIFICATION_WINDOW.store(0, Ordering::Release);
        self.registered = false;
        if !self.has_live_owner() {
            self.window = start_tray_window()?;
            self.shortcut_attempt = None;
        }
        let hwnd = self.window.hwnd;
        let message = TASKBAR_CREATED.load(Ordering::Relaxed);
        // SAFETY: hwnd is the live tray host; only the payload-free shell notification is allowed.
        if unsafe { ChangeWindowMessageFilterEx(hwnd, message, MSGFLT_ALLOW, std::ptr::null_mut()) }
            == 0
        {
            return Err("Failed to allow taskbar recreation notifications.".into());
        }
        let mut data = notify_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAYICON;
        data.hIcon = load_app_icon();
        write_wide_fixed(&mut data.szTip, "Winderust");
        // SAFETY: data identifies the live window and uses a shared icon handle.
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            return Err("Failed to add Winderust to the system tray.".into());
        }
        let mut data = notify_data(hwnd);
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: data identifies the icon just added and initializes the version union field.
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } == 0 {
            // SAFETY: data identifies the just-added icon, whose registration is incomplete.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            return Err(t!("tray.keyboard_access_unavailable").into_owned());
        }
        self.registered = true;
        NOTIFICATION_WINDOW.store(hwnd as isize, Ordering::Release);
        Ok(())
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let hwnd = self.window.hwnd;
        // A replacement host may have registered before the previous icon is dropped.
        let _ = NOTIFICATION_WINDOW.compare_exchange(
            hwnd as isize,
            0,
            Ordering::Release,
            Ordering::Relaxed,
        );
        if self.has_live_owner() {
            let data = notify_data(hwnd);
            // SAFETY: data identifies the tray icon installed for this live window and deletion
            // does not transfer ownership.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
        }
    }
}

pub fn take_exit_requested() -> bool {
    take_requested(&EXIT_REQUESTED)
}

pub fn take_restore_requested() -> bool {
    take_requested(&RESTORE_REQUESTED)
}

fn take_requested(requested: &AtomicBool) -> bool {
    requested.swap(false, Ordering::Relaxed)
}

pub fn is_hidden_to_tray() -> bool {
    HIDDEN_TO_TRAY.load(Ordering::Relaxed)
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    }
}

fn write_wide_fixed<const N: usize>(target: &mut [u16; N], value: &str) {
    target.fill(0);
    let mut used = 0;
    for character in value.chars() {
        let mut units = [0; 2];
        let encoded = character.encode_utf16(&mut units);
        if used + encoded.len() >= N {
            break;
        }
        target[used..used + encoded.len()].copy_from_slice(encoded);
        used += encoded.len();
    }
}

pub(crate) fn set_window_icon(hwnd: HWND) -> Result<(), String> {
    if hwnd.is_null() {
        return Err("Cannot set Winderust icon without a window handle.".into());
    }
    let icon = load_app_icon();
    if icon.is_null() {
        return Err(format!(
            "Failed to load Winderust window icon with error code {}.",
            // SAFETY: GetLastError has no preconditions and follows the failed icon load.
            unsafe { GetLastError() }
        ));
    }
    // SAFETY: hwnd is the live application window; icon is a shared embedded resource that
    // remains valid for the process lifetime and must not be destroyed by the caller.
    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
    }
    Ok(())
}

fn load_app_icon() -> HICON {
    // SAFETY: The current module handle and integer resource id identify the embedded icon;
    // LR_SHARED keeps ownership with Windows.
    unsafe {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            1usize as windows_sys::core::PCWSTR,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        ) as HICON
    }
}

struct TrayWindow {
    hwnd: HWND,
    worker: Option<JoinHandle<()>>,
    shortcut_requests: mpsc::SyncSender<system_wide_shortcuts::Prepare>,
    stop_signal: TrayStop,
}

impl TrayWindow {
    fn stop(&mut self) -> io::Result<()> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        let cancel_error = if worker.is_finished() {
            None
        } else {
            self.stop_signal.request();
            // SAFETY: the HWND identifies the worker's own hidden window and the message carries
            // no pointers. Calls to the separate owner thread return without waiting for dispatch.
            (unsafe { SendNotifyMessageW(self.hwnd, WM_STOP_TRAY, 0, 0) } == 0)
                .then(io::Error::last_os_error)
        };
        // SAFETY: worker owns the thread handle until this bounded wait completes.
        match unsafe { WaitForSingleObject(worker.as_raw_handle(), TRAY_SHUTDOWN_TIMEOUT_MS) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                if let Some(error) = cancel_error {
                    diagnostics::error(
                        "tray.menu.cancel_failed",
                        format_args!("Could not cancel the tray menu: {error}"),
                    );
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The tray window thread did not exit.",
                ));
            }
            WAIT_FAILED => return Err(io::Error::last_os_error()),
            status => {
                return Err(io::Error::other(format!(
                    "Unexpected tray wait status {status}."
                )))
            }
        }
        worker
            .join()
            .map_err(|_| io::Error::other("The tray window thread panicked."))
    }
}

impl Drop for TrayWindow {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            diagnostics::error(
                "tray.owner.shutdown_failed",
                format_args!("Tray window shutdown failed: {error}"),
            );
        }
    }
}

fn start_tray_window() -> Result<TrayWindow, String> {
    let (stop_signal, owner) = tray_messages::new()?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let (requests, inbox) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("tray-window".into())
        .spawn(move || tray_window_thread(sender, inbox, owner))
        .map_err(|error| format!("Failed to start the tray window thread: {error}"))?;
    match receiver
        .recv()
        .map_err(|error| format!("Tray window did not start: {error}"))
        .and_then(std::convert::identity)
    {
        Ok(hwnd) => Ok(TrayWindow {
            hwnd: hwnd as HWND,
            worker: Some(worker),
            shortcut_requests: requests,
            stop_signal,
        }),
        Err(error) => {
            if worker.join().is_err() {
                diagnostics::error(
                    "tray.owner.start_panicked",
                    "Tray window thread panicked during startup.",
                );
            }
            Err(error)
        }
    }
}

fn tray_window_thread(
    sender: mpsc::SyncSender<Result<usize, String>>,
    shortcut_requests: mpsc::Receiver<system_wide_shortcuts::Prepare>,
    owner: TrayOwner,
) {
    let hwnd = match owner.bind().and_then(|()| create_tray_window()) {
        Ok(hwnd) => hwnd,
        Err(error) => {
            if sender.send(Err(error)).is_err() {
                diagnostics::error(
                    "tray.owner.start_receiver_closed",
                    "Tray window startup receiver disconnected.",
                );
            }
            return;
        }
    };
    system_wide_shortcuts::start(shortcut_requests);
    if sender.send(Ok(hwnd as usize)).is_ok() {
        if let Err(error) = tray_messages::run() {
            diagnostics::error(
                "tray.owner.loop_failed",
                format_args!("Tray window message loop failed: {error}"),
            );
            request_restore();
        }
    }
    system_wide_shortcuts::stop();
    // SAFETY: this thread owns the hidden tray window and will not use it after destruction.
    unsafe { DestroyWindow(hwnd) };
}

fn create_tray_window() -> Result<HWND, String> {
    let class_name = windows_sys::w!("WinderustTray");
    // SAFETY: a null name requests the current process module without transferring ownership.
    let module = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: module,
        lpszClassName: class_name,
        ..Default::default()
    };
    // SAFETY: class owns valid pointers for registration and the callback has a static lifetime.
    if unsafe { RegisterClassW(&class) } == 0 {
        // SAFETY: GetLastError immediately follows failed class registration.
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!(
                "Failed to register the tray window class: {error}."
            ));
        }
    }
    // A hidden top-level window receives taskbar and session messages while the workspace is hidden.
    // SAFETY: names are terminated, the registered callback is static, and optional inputs are null.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name,
            class_name,
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        // SAFETY: GetLastError immediately follows failed window creation.
        let error = unsafe { GetLastError() };
        Err(format!("Failed to create the tray window: {error}."))
    } else {
        Ok(hwnd)
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(result) = handle_session_message(message, wparam) {
        return result;
    }
    if message == WM_CLOSE || (message == WM_STOP_TRAY && tray_is_stopping()) {
        if message == WM_CLOSE {
            tray_messages::request_close();
        }
        // The message loop releases shortcuts before destroying the native window.
        // SAFETY: this callback runs on the tray owner thread; both calls retain no pointers.
        unsafe {
            EndMenu();
            PostQuitMessage(0);
        }
        return 0;
    }
    if tray_is_stopping() {
        // SAFETY: the owner forwards native lifecycle messages with their original arguments.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == system_wide_shortcuts::WM_UPDATE_SHORTCUTS {
        system_wide_shortcuts::update(hwnd);
        return 0;
    }
    if message == WM_HOTKEY {
        if let Some(action) = system_wide_shortcuts::action_for_message(wparam, lparam) {
            SHORTCUT_ACTIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(action);
            if action == ShortcutAction::ShowWinderust {
                request_restore();
            } else {
                wake_ui();
            }
            return 0;
        }
    } else {
        system_wide_shortcuts::reconcile_pending();
    }
    if message != 0 && message == TASKBAR_CREATED.load(Ordering::Relaxed) {
        TASKBAR_RECREATED.store(true, Ordering::Relaxed);
        wake_ui();
    }
    if message == WM_POWERBROADCAST && wparam == PBT_APMPOWERSTATUSCHANGE as usize {
        wake_ui();
    }
    if message == WM_TRAYICON {
        match tray_callback(lparam) {
            Some(TrayCallback::Restore) => {
                request_restore();
                return 0;
            }
            Some(TrayCallback::OpenMenu) => {
                show_tray_menu(hwnd);
                return 0;
            }
            None => {}
        }
    }

    // SAFETY: unhandled messages are forwarded with the unchanged window callback arguments.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[derive(Debug, PartialEq, Eq)]
enum TrayCallback {
    Restore,
    OpenMenu,
}

fn tray_callback(lparam: LPARAM) -> Option<TrayCallback> {
    let payload = lparam as u32;
    if payload >> 16 != TRAY_UID {
        return None;
    }
    match payload & 0xffff {
        NIN_KEYSELECT | NIN_SELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_BALLOONUSERCLICK => {
            Some(TrayCallback::Restore)
        }
        WM_CONTEXTMENU => Some(TrayCallback::OpenMenu),
        _ => None,
    }
}

pub(crate) fn request_restore() {
    RESTORE_REQUESTED.store(true, Ordering::Relaxed);
    wake_ui();
}

pub(crate) fn close_needs_prompt(hwnd: HWND) -> bool {
    // SAFETY: hwnd is the current live GUI window; these calls only query its state.
    let (minimized, foreground) = unsafe { (IsIconic(hwnd) != 0, GetForegroundWindow() == hwnd) };
    close_needs_prompt_state(minimized, foreground)
}

fn close_needs_prompt_state(minimized: bool, foreground: bool) -> bool {
    minimized || !foreground
}

fn append_menu(
    menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
    id: usize,
    label: &str,
    flags: u32,
) -> bool {
    let label: Vec<_> = label.encode_utf16().chain([0]).collect();
    // SAFETY: callers supply a live menu; the null-terminated label is valid for the call.
    unsafe { AppendMenuW(menu, flags, id, label.as_ptr()) != 0 }
}

fn show_tray_menu(hwnd: HWND) {
    let state = MENU_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default();
    let profile = PowerProfileStatus::current_source();
    let command = track_tray_menu(hwnd, &state, profile);
    if tray_is_stopping() {
        return;
    }
    match command {
        MENU_SHOW => request_restore(),
        // The app restores its window and owns confirmation and shutdown.
        MENU_EXIT => {
            EXIT_REQUESTED.store(true, Ordering::Relaxed);
            wake_ui();
        }
        command => {
            let data = notify_data(hwnd);
            // SAFETY: data identifies this tray host's icon; the shell validates registration.
            unsafe { Shell_NotifyIconW(NIM_SETFOCUS, &data) };
            if let Some(action) = menu_action(command, &state, profile) {
                MENU_ACTIONS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(action);
                wake_ui();
            }
        }
    }
}

fn track_tray_menu(hwnd: HWND, state: &MenuState, profile: Option<PowerSourceProfile>) -> usize {
    let Some((point, exclusion)) = tray_menu_placement(hwnd) else {
        return 0;
    };
    crate::platform::windows::menu_theme::apply(hwnd);
    // SAFETY: CreatePopupMenu has no pointer inputs and returns either a menu handle or null.
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return 0;
    }
    let built = append_menu(menu, MENU_SHOW, &t!("tray.show_winderust"), MF_STRING)
        && append_menu(menu, 0, "", MF_SEPARATOR)
        && append_menu(
            menu,
            MENU_MASTER,
            &t!("settings.master_switch"),
            if state.enabled { MF_CHECKED } else { MF_STRING },
        )
        && append_menu(menu, 0, "", MF_SEPARATOR)
        && append_menu(
            menu,
            0,
            &match profile {
                Some(PowerSourceProfile::PluggedIn) => t!("power_source.plugged_in"),
                Some(PowerSourceProfile::OnBattery) => t!("power_source.on_battery"),
                None => t!("power_source.unavailable"),
            },
            MF_GRAYED,
        )
        && state.groups.iter().all(|(label, items)| {
            let mut items = items
                .iter()
                .filter_map(|item| {
                    let (_, enabled) = item.state.selected(profile)?;
                    Some((item, enabled))
                })
                .peekable();
            if items.peek().is_none() {
                return true;
            }
            // SAFETY: CreatePopupMenu takes no pointers and returns an owned handle or null.
            let submenu = unsafe { CreatePopupMenu() };
            if submenu.is_null() {
                return false;
            }
            let built = items.all(|(item, enabled)| {
                append_menu(
                    submenu,
                    MENU_FEATURE_BASE + item.id,
                    &item.label,
                    if enabled { MF_CHECKED } else { MF_STRING },
                )
            }) && append_menu(menu, submenu as usize, label, MF_POPUP);
            if !built {
                // SAFETY: this submenu was not attached; ownership remains with this call.
                unsafe { DestroyMenu(submenu) };
            }
            built
        })
        && append_menu(menu, 0, "", MF_SEPARATOR)
        && append_menu(menu, MENU_EXIT, &t!("tray.exit"), MF_STRING);
    if !built || tray_is_stopping() {
        // SAFETY: this call owns the menu and any successfully attached submenus.
        unsafe { DestroyMenu(menu) };
        return 0;
    }

    // SAFETY: the hidden HWND remains live while its owner dispatches this callback.
    unsafe { SetForegroundWindow(hwnd) };
    // Foreground activation can dispatch a pending stop before nested tracking begins.
    let command = if tray_is_stopping() {
        0
    } else {
        // SAFETY: hwnd and menu are live, and the exclusion rectangle outlives tracking.
        unsafe {
            TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_VERTICAL,
                point.x,
                point.y,
                hwnd,
                exclusion.as_ref().map_or(null(), std::ptr::from_ref),
            )
        }
    };
    // SAFETY: this call owns menu, tracking has ended, and WM_NULL carries no pointers.
    unsafe {
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
    command as usize
}

fn tray_menu_placement(hwnd: HWND) -> Option<(POINT, Option<TPMPARAMS>)> {
    let icon = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    let mut rect = RECT::default();
    // WM_CONTEXTMENU does not have documented anchor coordinates in its callback payload.
    // SAFETY: icon identifies the tray host's registered icon and rect is writable.
    if unsafe { Shell_NotifyIconGetRect(&icon, &mut rect) } == S_OK {
        let (point, exclusion) = icon_menu_placement(rect);
        return Some((point, Some(exclusion)));
    }
    let mut point = POINT::default();
    // SAFETY: point is writable. This fallback is used if the shell cannot locate the icon.
    let found_cursor = unsafe { GetCursorPos(&mut point) } != 0;
    found_cursor.then_some((point, None))
}

fn icon_menu_placement(rect: RECT) -> (POINT, TPMPARAMS) {
    (
        POINT {
            x: rect.left,
            y: rect.top,
        },
        TPMPARAMS {
            cbSize: size_of::<TPMPARAMS>() as u32,
            rcExclude: rect,
        },
    )
}

/// Publishes a visibility change from the workspace thread.
pub(crate) fn set_hidden_to_tray(hidden: bool) {
    if HIDDEN_TO_TRAY.swap(hidden, Ordering::Relaxed) == hidden {
        return;
    }
    wake_ui();
    let callback = VISIBILITY_CALLBACK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(callback) = callback {
        if catch_unwind(AssertUnwindSafe(|| callback(hidden))).is_err() {
            diagnostics::error(
                "tray.visibility.subscriber_panicked",
                "Tray visibility callback panicked.",
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retiring_a_visibility_listener_preserves_its_replacement() {
        let before: VisibilityCallback = Arc::new(|_| {});
        let after: VisibilityCallback = Arc::new(|_| {});
        let retire = watch_visibility(&before);
        let remove = watch_visibility(&after);
        retire(&before);
        assert!(VISIBILITY_CALLBACK
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &after)));
        remove(&after);
        assert!(VISIBILITY_CALLBACK.lock().unwrap().is_none());
    }

    fn tray_callback_payload(icon: u32, event: u32) -> LPARAM {
        ((icon << 16) | event) as LPARAM
    }

    #[test]
    fn tray_callbacks_use_the_version_four_icon_id_and_event() {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP;

        for event in [
            NIN_KEYSELECT,
            NIN_SELECT,
            WM_LBUTTONUP,
            WM_LBUTTONDBLCLK,
            NIN_BALLOONUSERCLICK,
        ] {
            assert_eq!(
                tray_callback(tray_callback_payload(TRAY_UID, event)),
                Some(TrayCallback::Restore)
            );
        }
        assert_eq!(
            tray_callback(tray_callback_payload(TRAY_UID, WM_CONTEXTMENU)),
            Some(TrayCallback::OpenMenu)
        );
        assert_eq!(
            tray_callback(tray_callback_payload(TRAY_UID, WM_RBUTTONUP)),
            None
        );
        assert_eq!(
            tray_callback(tray_callback_payload(TRAY_UID + 1, WM_CONTEXTMENU)),
            None
        );
        assert_eq!(tray_callback(WM_CONTEXTMENU as LPARAM), None);
    }

    #[test]
    fn tray_menu_anchor_and_exclusion_preserve_negative_screen_coordinates() {
        let rect = RECT {
            left: -1800,
            top: -54,
            right: -1780,
            bottom: -34,
        };
        let (point, exclusion) = icon_menu_placement(rect);
        assert_eq!((point.x, point.y), (-1800, -54));
        let excluded = exclusion.rcExclude;
        assert_eq!(
            (excluded.left, excluded.top, excluded.right, excluded.bottom),
            (-1800, -54, -1780, -34)
        );
    }

    #[test]
    #[ignore = "Exercises the restore mailbox on a private tray window without installing a shell icon"]
    fn tray_keyboard_activation_requests_restore_on_native_owner() {
        use std::sync::atomic::AtomicUsize;

        let mut window = start_tray_window().expect("start independent tray host");
        let hwnd = window.hwnd;
        take_restore_requested();
        let previous_visibility = HIDDEN_TO_TRAY.swap(true, Ordering::Relaxed);
        let wakes = Arc::new(AtomicUsize::new(0));
        let callback_wakes = Arc::clone(&wakes);
        set_ui_wake(Some(Arc::new(move || {
            callback_wakes.fetch_add(1, Ordering::Relaxed);
        })));
        let activate = |icon| {
            // SAFETY: hwnd is this test's live hidden window, and the callback is pointer-free.
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_TRAYICON,
                    WPARAM::MAX,
                    tray_callback_payload(icon, NIN_KEYSELECT),
                )
            };
            take_restore_requested()
        };
        let wrong_icon = activate(TRAY_UID + 1);
        let correct_icon = activate(TRAY_UID);
        let duplicate_restore = take_restore_requested();
        set_ui_wake(None);
        let visibility_stayed_hidden = HIDDEN_TO_TRAY.swap(previous_visibility, Ordering::Relaxed);
        window.stop().expect("stop private tray owner");
        assert!(!wrong_icon && correct_icon && !duplicate_restore);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(visibility_stayed_hidden);
    }

    #[test]
    fn windowless_retry_coalesces_and_ignores_cancelled_delivery() {
        schedule_reopen_retry(5_000);
        let id = REOPEN_TIMER.get();
        assert!(reopen_retry_pending());
        schedule_reopen_retry(5_000);
        assert_eq!(REOPEN_TIMER.get(), id);
        // SAFETY: simulate the active thread timer on its owning thread without a window.
        unsafe { reopen_timer(std::ptr::null_mut(), 0, id, 0) };
        assert!(!reopen_retry_pending());

        schedule_reopen_retry(5_000);
        let cancelled = REOPEN_TIMER.get();
        assert_ne!(cancelled, 0);
        cancel_reopen_retry();
        // SAFETY: simulate an already queued message after cancellation on this thread.
        unsafe { reopen_timer(std::ptr::null_mut(), 0, cancelled, 0) };
        assert!(!reopen_retry_pending());
    }

    #[test]
    fn window_caption_and_switcher_use_the_embedded_app_icon() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WM_GETICON, WS_OVERLAPPEDWINDOW,
        };
        // SAFETY: STATIC is a built-in window class; this test creates a hidden window on
        // its own thread, with a valid terminated class name and no retained input pointers.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(null()),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        let result = set_window_icon(hwnd);
        // SAFETY: hwnd is the live hidden test window; these messages return its assigned
        // shared icon handles without transferring ownership.
        let (small, big) = unsafe {
            (
                SendMessageW(hwnd, WM_GETICON, ICON_SMALL as WPARAM, 0),
                SendMessageW(hwnd, WM_GETICON, ICON_BIG as WPARAM, 0),
            )
        };
        // SAFETY: this thread owns hwnd and no further operation will use the window.
        unsafe {
            DestroyWindow(hwnd);
        }
        result.unwrap();
        assert_ne!(small, 0);
        assert_eq!(small, load_app_icon() as LPARAM);
        assert_eq!(big, small);
    }

    #[test]
    fn tray_host_lives_independently_of_the_gui_window() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetParent, IsWindow, IsWindowVisible};

        let mut window = start_tray_window().expect("start independent tray host");
        let host = window.hwnd;
        // SAFETY: STATIC is a built-in class; this test owns the hidden GUI stand-in window.
        let gui = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                null(),
                0,
                0,
                0,
                100,
                100,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(null()),
                std::ptr::null(),
            )
        };
        // SAFETY: the GUI is owned by this thread; the tray host remains owned by its own thread.
        let (gui_destroyed, host_exists, host_hidden, host_top_level) = unsafe {
            (
                DestroyWindow(gui) != 0,
                IsWindow(host) != 0,
                IsWindowVisible(host) == 0,
                GetParent(host).is_null(),
            )
        };
        window.stop().expect("stop private tray owner");
        // SAFETY: IsWindow accepts an old handle and only queries whether it remains valid.
        let host_destroyed = unsafe { IsWindow(host) == 0 };
        assert!(!gui.is_null());
        assert!(gui_destroyed && host_exists && host_hidden && host_top_level);
        assert!(host_destroyed);
    }

    #[test]
    fn hidden_tray_host_requests_cleanup_only_for_confirmed_session_end() {
        use std::sync::atomic::AtomicUsize;
        use windows_sys::Win32::UI::WindowsAndMessaging::ENDSESSION_LOGOFF;

        let mut window = start_tray_window().expect("start independent tray host");
        let calls = Arc::new(AtomicUsize::new(0));
        let callback_calls = Arc::clone(&calls);
        set_session_end_handler(Some(Arc::new(move || {
            callback_calls.fetch_add(1, Ordering::Relaxed);
        })));
        let send = |message, wparam| {
            // SAFETY: this sends synthetic notifications to only the private test window.
            unsafe { SendMessageW(window.hwnd, message, wparam, ENDSESSION_LOGOFF as LPARAM) }
        };
        let query = send(WM_QUERYENDSESSION, 0);
        let cancelled = send(WM_ENDSESSION, 0);
        let calls_before_confirmation = calls.load(Ordering::Relaxed);
        let confirmed = send(WM_ENDSESSION, 1);
        set_session_end_handler(None);
        window.stop().expect("stop private tray owner");

        assert_eq!((query, cancelled, confirmed), (1, 0, 0));
        assert_eq!(calls_before_confirmation, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[ignore = "Uses four system-wide function-key shortcuts on the current Windows desktop"]
    fn system_wide_shortcut_owner_delivers_and_releases_registrations() {
        use crate::config::{KeyboardShortcut, SystemWideShortcut};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_SHIFT, VK_F21, VK_F22, VK_F23, VK_F24,
        };
        use ShortcutAction::{MemoryTrim, ShowWinderust};

        fn bindings(actions: &[(ShortcutAction, &str)]) -> GlobalShortcuts {
            actions
                .iter()
                .map(|&(action, key)| {
                    let shortcut = SystemWideShortcut::try_from(&KeyboardShortcut {
                        key: key.into(),
                        enabled: true,
                        ctrl: true,
                        alt: true,
                        shift: true,
                    })
                    .unwrap();
                    (action, shortcut)
                })
                .collect()
        }

        struct Host(TrayIcon);
        impl Host {
            fn start() -> Self {
                Self(TrayIcon {
                    window: start_tray_window().unwrap(),
                    registered: false,
                    shortcut_attempt: None,
                })
            }

            fn prepare(
                &self,
                actions: &[(ShortcutAction, &str)],
            ) -> Result<PreparedShortcuts, ShortcutError> {
                self.0.prepare_shortcuts(bindings(actions))
            }

            fn commit(&mut self, actions: &[(ShortcutAction, &str)]) {
                let prepared = self.prepare(actions).unwrap();
                self.0.commit_shortcuts(prepared);
            }

            fn dispatch(&self, id: usize, key: u16) -> (bool, Vec<ShortcutAction>) {
                let _ = take_restore_requested();
                let _ = take_shortcut_actions();
                let combination = (u32::from(key) << 16) | MOD_ALT | MOD_CONTROL | MOD_SHIFT;
                // SAFETY: hwnd is this live test's tray window; WM_HOTKEY carries only numbers.
                unsafe { SendMessageW(self.0.window.hwnd, WM_HOTKEY, id, combination as LPARAM) };
                (take_restore_requested(), take_shortcut_actions())
            }

            fn close(mut self) {
                let worker = self.0.window.worker.as_ref().unwrap();
                // SAFETY: the owned test window is live and WM_CLOSE carries no pointers.
                let posted = unsafe { PostMessageW(self.0.window.hwnd, WM_CLOSE, 0, 0) };
                assert_ne!(posted, 0);
                // SAFETY: the owned JoinHandle keeps the native thread handle open while waiting.
                let wait = unsafe { WaitForSingleObject(worker.as_raw_handle(), 5_000) };
                assert_eq!(wait, WAIT_OBJECT_0, "WM_CLOSE did not stop the tray owner");
                self.0.window.stop().unwrap();
            }
        }

        let mut app = Host::start();
        let mut blocker = Host::start();
        let none = (false, vec![]);
        let show = (true, vec![ShowWinderust]);
        let trim = (false, vec![MemoryTrim]);
        let conflict = Some(ShortcutError::Conflict(ShowWinderust));
        blocker.commit(&[(ShowWinderust, "f24")]);
        app.commit(&[(ShowWinderust, "f23"), (MemoryTrim, "f22")]);
        assert_eq!(app.dispatch(1, VK_F23), show);
        assert_eq!(app.dispatch(2, VK_F22), trim);
        assert_eq!(app.dispatch(1, VK_F22), none);

        // Failure after reserving a candidate releases it and keeps both active actions.
        assert_eq!(
            app.prepare(&[(ShowWinderust, "f21"), (MemoryTrim, "f24")])
                .err(),
            Some(ShortcutError::Conflict(MemoryTrim))
        );
        drop(
            blocker
                .prepare(&[(ShowWinderust, "f24"), (MemoryTrim, "f21")])
                .unwrap(),
        );
        assert_eq!(app.dispatch(1, VK_F23), show);
        assert_eq!(app.dispatch(2, VK_F22), trim);

        // Moving the same live chords between actions neither duplicates nor releases them.
        let swapped = app
            .prepare(&[(ShowWinderust, "f22"), (MemoryTrim, "f23")])
            .unwrap();
        assert_eq!(app.dispatch(1, VK_F23), show);
        assert_eq!(app.dispatch(2, VK_F22), trim);
        app.0.commit_shortcuts(swapped);
        assert_eq!(app.dispatch(1, VK_F23), trim);
        assert_eq!(app.dispatch(2, VK_F22), show);

        let staged = app
            .prepare(&[(ShowWinderust, "f21"), (MemoryTrim, "f23")])
            .unwrap();
        assert_eq!(app.dispatch(5, VK_F21), none);
        drop(staged);
        assert_eq!(app.dispatch(2, VK_F22), show);

        let startup = bindings(&[(ShowWinderust, "f24"), (MemoryTrim, "f21")]);
        assert_eq!(app.0.sync_shortcuts(startup.clone()), conflict);
        assert_eq!(app.0.sync_shortcuts(startup), None);
        assert_eq!(app.dispatch(2, VK_F22), none);
        assert_eq!(app.dispatch(7, VK_F21), trim);
        assert_eq!(blocker.dispatch(1, VK_F24), show);

        // A saved conflict does not block an unrelated new shortcut.
        app.commit(&[(ShowWinderust, "f24"), (MemoryTrim, "f22")]);
        assert_eq!(app.dispatch(7, VK_F21), none);
        assert_eq!(app.dispatch(9, VK_F22), trim);
        app.commit(&[]);
        assert_eq!(app.dispatch(9, VK_F22), none);
        drop(
            blocker
                .prepare(&[(ShowWinderust, "f24"), (MemoryTrim, "f22")])
                .unwrap(),
        );

        app.commit(&[(MemoryTrim, "f21")]);
        app.close();
        blocker.commit(&[(ShowWinderust, "f24"), (MemoryTrim, "f21")]);
    }

    #[test]
    fn background_and_minimized_closes_prompt_instead_of_hiding() {
        assert!(close_needs_prompt_state(false, false));
        assert!(close_needs_prompt_state(true, false));
        assert!(close_needs_prompt_state(true, true));
        assert!(!close_needs_prompt_state(false, true));
    }

    #[test]
    fn menu_toggles_target_the_displayed_profile_and_state() {
        let state = MenuState {
            enabled: true,
            groups: vec![(
                "Features".into(),
                vec![
                    FeatureToggle {
                        id: 7,
                        label: "CPU Limiter".into(),
                        state: FeatureState::PerProfile {
                            plugged_in: true,
                            on_battery: false,
                        },
                    },
                    FeatureToggle {
                        id: 8,
                        label: "Memory Trim".into(),
                        state: FeatureState::Shared(false),
                    },
                ],
            )],
        };
        for (profile, enabled) in [
            (PowerSourceProfile::PluggedIn, false),
            (PowerSourceProfile::OnBattery, true),
        ] {
            assert_eq!(
                menu_action(MENU_FEATURE_BASE + 7, &state, Some(profile)),
                Some(MenuAction::Feature {
                    id: 7,
                    scope: FeatureScope::Profile(profile),
                    enabled,
                })
            );
        }
        assert_eq!(menu_action(MENU_FEATURE_BASE + 7, &state, None), None);
        assert_eq!(
            menu_action(MENU_FEATURE_BASE + 8, &state, None),
            Some(MenuAction::Feature {
                id: 8,
                scope: FeatureScope::Shared,
                enabled: true,
            })
        );
        assert_eq!(
            menu_action(MENU_MASTER, &state, None),
            Some(MenuAction::MasterSwitch(false))
        );
        assert_eq!(menu_action(0, &state, None), None);
        assert_eq!(menu_action(MENU_FEATURE_BASE + 9, &state, None), None);
    }

    #[test]
    fn tray_requests_are_consumed_once() {
        let requested = AtomicBool::new(true);

        assert!(take_requested(&requested));
        assert!(!take_requested(&requested));
    }

    #[test]
    fn notification_text_is_terminated_without_splitting_surrogates() {
        let mut text = [1; 5];
        write_wide_fixed(&mut text, "ab😀c");
        assert_eq!(String::from_utf16(&text[..4]).unwrap(), "ab😀");
        assert_eq!(text[4], 0);
        write_wide_fixed(&mut text, "a");
        assert_eq!(text, [97, 0, 0, 0, 0]);
        let mut tiny = [1; 2];
        write_wide_fixed(&mut tiny, "😀");
        assert_eq!(tiny, [0, 0]);
    }
}
