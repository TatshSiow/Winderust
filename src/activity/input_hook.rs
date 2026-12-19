use std::{
    cell::Cell,
    panic::{catch_unwind, AssertUnwindSafe},
    ptr::null,
    sync::{mpsc, Arc},
    thread::{self, JoinHandle},
};

use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_0, VK_9, VK_CONTROL, VK_ESCAPE, VK_LEFT, VK_LWIN, VK_MENU,
            VK_NUMPAD0, VK_NUMPAD9, VK_RIGHT, VK_RWIN, VK_T, VK_TAB,
        },
        WindowsAndMessaging::{
            CallNextHookEx, PeekMessageW, PostQuitMessage, SetWindowsHookExW, UnhookWindowsHookEx,
            HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL,
            WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
        },
    },
};

use super::input_tracker::{InputHookConfig, InputHookEvents};
use crate::{
    platform::windows::message_loop::{MessageLoop, MessageLoopStartError},
    runtime::RuntimeDiagnostics,
    win_util::last_error,
};

const KEYBOARD_EVENT: u8 = 0b01;
const MOUSE_EVENT: u8 = 0b10;
const APP_SWITCH_EVENT: u8 = 0b100;
const MOUSE_CLICK_EVENT: u8 = 0b1000;
const LLKHF_INJECTED: u32 = 0x0000_0010;
const LLKHF_INJECTED_LOWER_IL: u32 = 0x0000_0002;
const LLMHF_INJECTED: u32 = 0x0000_0001;
const LLMHF_INJECTED_LOWER_IL: u32 = 0x0000_0002;

type EventCallback = Box<dyn Fn(InputHookEvents) + Send>;

thread_local! {
    static INPUT_EVENT_CALLBACK: Cell<Option<EventCallback>> = const { Cell::new(None) };
}

pub struct InputHook {
    config: InputHookConfig,
    message_loop: Arc<MessageLoop>,
    thread: Option<JoinHandle<()>>,
    diagnostics: RuntimeDiagnostics,
}

impl InputHook {
    pub(crate) fn install(
        config: InputHookConfig,
        callback: EventCallback,
        on_stopped: impl FnOnce() + Send + 'static,
        diagnostics: RuntimeDiagnostics,
    ) -> Result<Self, MessageLoopStartError<Self>> {
        if !config.keyboard && !config.mouse {
            return Err("No input hooks are enabled.".to_owned().into());
        }

        let (sender, receiver) = mpsc::channel();
        let message_loop = Arc::new(
            MessageLoop::new()
                .map_err(|error| format!("CreateEventW for the input hook failed: {error}"))?,
        );
        let worker_loop = Arc::clone(&message_loop);
        let thread = thread::Builder::new()
            .name("winderust-input-hooks".into())
            .spawn(move || {
                hook_thread(
                    config,
                    callback,
                    sender,
                    &worker_loop,
                    InputHookExit(Some(on_stopped)),
                    diagnostics,
                );
            })
            .map_err(|error| format!("Could not start the input hook thread: {error}"))?;

        let hook = Self {
            config,
            message_loop,
            thread: Some(thread),
            diagnostics,
        };
        match hook.message_loop.wait_for_start(receiver, "The input hook") {
            Ok(()) => Ok(hook),
            Err(detail) => Err(MessageLoopStartError {
                detail,
                retiring: Some(hook),
            }),
        }
    }

    pub fn config(&self) -> InputHookConfig {
        self.config
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.message_loop.is_stopping()
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
    }

    pub(crate) fn stop(&mut self) -> std::io::Result<()> {
        self.message_loop.stop_and_join(&mut self.thread)
    }
}

struct InputHookExit<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for InputHookExit<F> {
    fn drop(&mut self) {
        if let Some(notify) = self.0.take() {
            notify();
        }
    }
}

impl Drop for InputHook {
    fn drop(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            if let Err(error) = self.message_loop.request_stop() {
                (self.diagnostics.error)(
                    "activity.input_hook.shutdown_failed",
                    format_args!("Input hook shutdown failed: {error}"),
                );
            }
        }
    }
}

fn hook_thread(
    config: InputHookConfig,
    callback: EventCallback,
    sender: mpsc::Sender<Result<(), String>>,
    message_loop: &Arc<MessageLoop>,
    on_exit: InputHookExit<impl FnOnce()>,
    diagnostics: RuntimeDiagnostics,
) {
    // SAFETY: A null module name asks Windows for the current process module.
    let module = unsafe { GetModuleHandleW(null()) };
    if module.is_null() {
        let error = last_error();
        let _ = sender.send(Err(format!(
            "GetModuleHandleW for the input hook failed with error {error}."
        )));
        return;
    }

    let callback_loop = Arc::clone(message_loop);
    INPUT_EVENT_CALLBACK.set(Some(Box::new(move |event| {
        if !callback_loop.is_stopping() {
            callback(event);
        }
    })));

    let mut msg = MSG::default();
    // SAFETY: msg is writable. PM_NOREMOVE creates the queue before a hook can receive input.
    unsafe {
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
    }

    let mut keyboard_hook = std::ptr::null_mut();
    if config.keyboard {
        // SAFETY: keyboard_proc has the required static callback ABI, module belongs to this
        // process, and a zero thread id requests the documented global low-level hook.
        keyboard_hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) };
        if keyboard_hook.is_null() {
            let error = last_error();
            INPUT_EVENT_CALLBACK.set(None);
            let _ = sender.send(Err(format!(
                "Failed to install keyboard input hook (Windows error {error})."
            )));
            return;
        }
    }

    let mut mouse_hook = std::ptr::null_mut();
    if config.mouse {
        // SAFETY: mouse_proc has the required static callback ABI, module belongs to this
        // process, and a zero thread id requests the documented global low-level hook.
        mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
        if mouse_hook.is_null() {
            let error = last_error();
            // SAFETY: keyboard_hook, when non-null, is owned by this thread and has not yet
            // been unhooked.
            unsafe {
                if !keyboard_hook.is_null() {
                    UnhookWindowsHookEx(keyboard_hook);
                }
            }
            INPUT_EVENT_CALLBACK.set(None);
            let _ = sender.send(Err(format!(
                "Failed to install mouse input hook (Windows error {error})."
            )));
            return;
        }
    }

    if !message_loop.is_stopping() && sender.send(Ok(())).is_ok() {
        if let Err(error) = message_loop.run() {
            (diagnostics.error)(
                "activity.input_hook.loop_failed",
                format_args!("Input hook message loop failed: {error}"),
            );
        }
    }

    finish_input_callback(on_exit, diagnostics);
    // SAFETY: each non-null hook belongs to this thread and is unhooked at most once.
    unsafe {
        if !keyboard_hook.is_null() {
            UnhookWindowsHookEx(keyboard_hook);
        }
        if !mouse_hook.is_null() {
            UnhookWindowsHookEx(mouse_hook);
        }
    }
}

fn finish_input_callback(on_exit: InputHookExit<impl FnOnce()>, diagnostics: RuntimeDiagnostics) {
    let callback_panicked = INPUT_EVENT_CALLBACK.take().is_none();
    drop(on_exit);
    if callback_panicked {
        (diagnostics.error)(
            "activity.input_hook.subscriber_panicked",
            format_args!("Input hook callback panicked. The hook was stopped."),
        );
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: Windows supplies a valid KBDLLHOOKSTRUCT pointer for HC_ACTION callbacks, and
        // the reference does not escape this callback.
        let kb_event = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if kb_event.flags & (LLKHF_INJECTED | LLKHF_INJECTED_LOWER_IL) != 0 {
            // SAFETY: Forwarding the unchanged callback arguments is required by the hook
            // contract; a null hook handle is accepted for low-level hooks.
            return unsafe {
                CallNextHookEx(
                    std::ptr::null_mut::<std::ffi::c_void>() as HHOOK,
                    code,
                    wparam,
                    lparam,
                )
            };
        }

        let mut event = KEYBOARD_EVENT;
        if is_app_switch_key_event(wparam, kb_event) {
            event |= APP_SWITCH_EVENT;
        }
        record_input_event(event);
    }
    // SAFETY: Forwarding the unchanged callback arguments is required by the hook contract; a
    // null hook handle is accepted for low-level hooks.
    unsafe {
        CallNextHookEx(
            std::ptr::null_mut::<std::ffi::c_void>() as HHOOK,
            code,
            wparam,
            lparam,
        )
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: Windows supplies a valid MSLLHOOKSTRUCT pointer for HC_ACTION callbacks, and
        // the reference does not escape this callback.
        let mouse_event = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if mouse_event.flags & (LLMHF_INJECTED | LLMHF_INJECTED_LOWER_IL) != 0 {
            // SAFETY: Forwarding the unchanged callback arguments is required by the hook
            // contract; a null hook handle is accepted for low-level hooks.
            return unsafe {
                CallNextHookEx(
                    std::ptr::null_mut::<std::ffi::c_void>() as HHOOK,
                    code,
                    wparam,
                    lparam,
                )
            };
        }

        let mut event = MOUSE_EVENT;
        if is_mouse_button_down(wparam) {
            event |= MOUSE_CLICK_EVENT;
        }
        record_input_event(event);
    }
    // SAFETY: Forwarding the unchanged callback arguments is required by the hook contract; a
    // null hook handle is accepted for low-level hooks.
    unsafe {
        CallNextHookEx(
            std::ptr::null_mut::<std::ffi::c_void>() as HHOOK,
            code,
            wparam,
            lparam,
        )
    }
}

fn record_input_event(event: u8) {
    let Some(callback) = INPUT_EVENT_CALLBACK.take() else {
        return;
    };
    let events = input_events_from_bits(event);
    if catch_unwind(AssertUnwindSafe(|| callback(events))).is_ok() {
        INPUT_EVENT_CALLBACK.set(Some(callback));
    } else {
        // SAFETY: Windows dispatches low-level hooks on the thread that installed them.
        // This requests exit from that thread's message loop after forwarding the event.
        unsafe { PostQuitMessage(0) };
    }
}

fn input_events_from_bits(events: u8) -> InputHookEvents {
    InputHookEvents {
        keyboard: events & KEYBOARD_EVENT != 0,
        mouse: events & MOUSE_EVENT != 0,
        app_switch: events & APP_SWITCH_EVENT != 0,
        mouse_click: events & MOUSE_CLICK_EVENT != 0,
    }
}

fn is_app_switch_key_event(wparam: WPARAM, event: &KBDLLHOOKSTRUCT) -> bool {
    if wparam != WM_KEYDOWN as WPARAM && wparam != WM_SYSKEYDOWN as WPARAM {
        return false;
    }

    is_app_switch_virtual_key(event.vkCode, virtual_key_pressed)
}

fn is_mouse_button_down(wparam: WPARAM) -> bool {
    matches!(
        wparam,
        value if value == WM_LBUTTONDOWN as WPARAM
            || value == WM_RBUTTONDOWN as WPARAM
            || value == WM_MBUTTONDOWN as WPARAM
    )
}

fn is_app_switch_virtual_key(vk_code: u32, pressed: impl Fn(u16) -> bool) -> bool {
    let Ok(key) = u16::try_from(vk_code) else {
        return false;
    };
    let windows_pressed = || pressed(VK_LWIN) || pressed(VK_RWIN);
    match key {
        VK_TAB => pressed(VK_MENU) || windows_pressed(),
        VK_ESCAPE => pressed(VK_MENU),
        VK_T | VK_0..=VK_9 | VK_NUMPAD0..=VK_NUMPAD9 => windows_pressed(),
        VK_LEFT | VK_RIGHT => windows_pressed() && pressed(VK_CONTROL),
        _ => false,
    }
}

fn virtual_key_pressed(key: u16) -> bool {
    // SAFETY: The value is a Windows virtual-key code and GetAsyncKeyState has no pointer or
    // lifetime requirements.
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(miri))]
    #[test]
    fn callback_panic_retires_the_subscriber_and_posts_quit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::UI::WindowsAndMessaging::{PM_REMOVE, WM_QUIT};

        thread::spawn(|| {
            let mut message = MSG::default();
            // SAFETY: The output is writable and this creates the private fixture queue.
            unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            INPUT_EVENT_CALLBACK.set(Some(Box::new(move |_| {
                observed.fetch_add(1, Ordering::Relaxed);
                panic!("simulated input hook callback failure");
            })));

            record_input_event(KEYBOARD_EVENT);
            record_input_event(MOUSE_EVENT);

            assert_eq!(calls.load(Ordering::Relaxed), 1);
            thread_local! {
                static REPORTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            let on_exit = InputHookExit(Some(|| {
                REPORTS.with_borrow_mut(|reports| reports.push("stopped".into()));
            }));
            finish_input_callback(on_exit, RuntimeDiagnostics {
                error: |key, message| {
                    REPORTS.with_borrow_mut(|reports| reports.push(format!("{key} {message}")));
                },
                ..RuntimeDiagnostics::SILENT
            });
            assert_eq!(REPORTS.with(std::cell::RefCell::take), [
                "stopped",
                "activity.input_hook.subscriber_panicked Input hook callback panicked. The hook was stopped."
            ]);
            // SAFETY: The output is writable and a null window selects this thread's queue.
            let quit = unsafe {
                PeekMessageW(
                    &mut message,
                    std::ptr::null_mut(),
                    WM_QUIT,
                    WM_QUIT,
                    PM_REMOVE,
                )
            };
            assert_ne!(quit, 0);
            assert_eq!(message.message, WM_QUIT);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn app_switch_checks_only_modifiers_relevant_to_each_key() {
        use std::cell::RefCell;

        type Case = (u32, &'static [u16], &'static [u16], bool);
        let cases: &[Case] = &[
            (b'A'.into(), &[], &[], false),
            (u32::MAX, &[], &[], false),
            (VK_TAB.into(), &[VK_MENU], &[VK_MENU], true),
            (
                VK_TAB.into(),
                &[VK_RWIN],
                &[VK_MENU, VK_LWIN, VK_RWIN],
                true,
            ),
            (VK_TAB.into(), &[], &[VK_MENU, VK_LWIN, VK_RWIN], false),
            (VK_ESCAPE.into(), &[VK_MENU], &[VK_MENU], true),
            (VK_ESCAPE.into(), &[VK_LWIN], &[VK_MENU], false),
            (VK_T.into(), &[VK_LWIN], &[VK_LWIN], true),
            (VK_T.into(), &[], &[VK_LWIN, VK_RWIN], false),
            (VK_0.into(), &[VK_LWIN], &[VK_LWIN], true),
            (VK_9.into(), &[VK_LWIN], &[VK_LWIN], true),
            (VK_NUMPAD0.into(), &[VK_LWIN], &[VK_LWIN], true),
            (VK_NUMPAD9.into(), &[VK_LWIN], &[VK_LWIN], true),
            (VK_NUMPAD9.into(), &[VK_CONTROL], &[VK_LWIN, VK_RWIN], false),
            (
                VK_LEFT.into(),
                &[VK_CONTROL, VK_RWIN],
                &[VK_LWIN, VK_RWIN, VK_CONTROL],
                true,
            ),
            (
                VK_RIGHT.into(),
                &[VK_CONTROL, VK_LWIN],
                &[VK_LWIN, VK_CONTROL],
                true,
            ),
            (VK_RIGHT.into(), &[VK_LWIN], &[VK_LWIN, VK_CONTROL], false),
        ];
        for &(key, down, expected_queries, expected_switch) in cases {
            let queried = RefCell::new(Vec::new());
            let app_switch = is_app_switch_virtual_key(key, |modifier| {
                queried.borrow_mut().push(modifier);
                down.contains(&modifier)
            });
            assert_eq!(app_switch, expected_switch, "key={key}, modifiers={down:?}");
            assert_eq!(queried.into_inner(), expected_queries, "key={key}");
        }
    }
}
