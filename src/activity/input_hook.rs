use std::{
    cell::RefCell,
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
            CallNextHookEx, PeekMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK,
            KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
            WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
        },
    },
};

use crate::{
    backend::diagnostics, platform::windows::message_loop::MessageLoop, win_util::last_error,
};

const KEYBOARD_EVENT: u8 = 0b01;
const MOUSE_EVENT: u8 = 0b10;
const APP_SWITCH_EVENT: u8 = 0b100;
const MOUSE_CLICK_EVENT: u8 = 0b1000;
const LLKHF_INJECTED: u32 = 0x0000_0010;
const LLKHF_INJECTED_LOWER_IL: u32 = 0x0000_0002;
const LLMHF_INJECTED: u32 = 0x0000_0001;
const LLMHF_INJECTED_LOWER_IL: u32 = 0x0000_0002;

type EventCallback = Arc<dyn Fn(InputHookEvents) + Send + Sync>;

thread_local! {
    static INPUT_EVENT_CALLBACK: RefCell<Option<EventCallback>> = RefCell::new(None);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputHookEvents {
    pub keyboard: bool,
    pub mouse: bool,
    pub app_switch: bool,
    pub mouse_click: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputHookConfig {
    pub keyboard: bool,
    pub mouse: bool,
}

pub struct InputHook {
    config: InputHookConfig,
    message_loop: Arc<MessageLoop>,
    thread: Option<JoinHandle<()>>,
}

impl InputHook {
    pub fn install(config: InputHookConfig, callback: EventCallback) -> Result<Self, String> {
        if !config.keyboard && !config.mouse {
            return Err("No input hooks are enabled.".to_owned());
        }

        let (sender, receiver) = mpsc::channel();
        let message_loop = Arc::new(
            MessageLoop::new()
                .map_err(|error| format!("CreateEventW for the input hook failed: {error}"))?,
        );
        let worker_loop = Arc::clone(&message_loop);
        let thread = thread::Builder::new()
            .name("winderust-input-hooks".into())
            .spawn(move || hook_thread(config, callback, sender, &worker_loop))
            .map_err(|error| format!("Could not start the input hook thread: {error}"))?;

        match receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                config,
                message_loop,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(err) => {
                let _ = thread.join();
                Err(format!("Input hooks did not start: {err}"))
            }
        }
    }

    pub fn config(&self) -> InputHookConfig {
        self.config
    }
}

impl Drop for InputHook {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            if let Err(error) = self.message_loop.stop_and_join(thread) {
                diagnostics::error(&format!("Input hook shutdown failed: {error}"));
            }
        }
    }
}

fn hook_thread(
    config: InputHookConfig,
    callback: EventCallback,
    sender: mpsc::Sender<Result<(), String>>,
    message_loop: &MessageLoop,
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

    INPUT_EVENT_CALLBACK.with(|slot| {
        *slot.borrow_mut() = Some(callback);
    });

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
            INPUT_EVENT_CALLBACK.with(|slot| {
                *slot.borrow_mut() = None;
            });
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
            INPUT_EVENT_CALLBACK.with(|slot| {
                *slot.borrow_mut() = None;
            });
            let _ = sender.send(Err(format!(
                "Failed to install mouse input hook (Windows error {error})."
            )));
            return;
        }
    }

    if sender.send(Ok(())).is_ok() {
        if let Err(error) = message_loop.run() {
            diagnostics::error(&format!("Input hook message loop failed: {error}"));
        }
    }

    // SAFETY: each non-null hook belongs to this thread and is unhooked at most once.
    unsafe {
        if !keyboard_hook.is_null() {
            UnhookWindowsHookEx(keyboard_hook);
        }
        if !mouse_hook.is_null() {
            UnhookWindowsHookEx(mouse_hook);
        }
    }

    INPUT_EVENT_CALLBACK.with(|slot| {
        *slot.borrow_mut() = None;
    });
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
    let events = input_events_from_bits(event);
    INPUT_EVENT_CALLBACK.with(|slot| {
        if let Some(callback) = slot.borrow().as_ref() {
            if catch_unwind(AssertUnwindSafe(|| callback(events))).is_err() {
                diagnostics::error("Input hook callback panicked.");
            }
        }
    });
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

    let alt_down = virtual_key_pressed(VK_MENU);
    let win_down = virtual_key_pressed(VK_LWIN) || virtual_key_pressed(VK_RWIN);
    let ctrl_down = virtual_key_pressed(VK_CONTROL);
    is_app_switch_virtual_key(event.vkCode, alt_down, win_down, ctrl_down)
}

fn is_mouse_button_down(wparam: WPARAM) -> bool {
    matches!(
        wparam,
        value if value == WM_LBUTTONDOWN as WPARAM
            || value == WM_RBUTTONDOWN as WPARAM
            || value == WM_MBUTTONDOWN as WPARAM
    )
}

fn is_app_switch_virtual_key(
    vk_code: u32,
    alt_down: bool,
    win_down: bool,
    ctrl_down: bool,
) -> bool {
    (vk_code == u32::from(VK_TAB) && (alt_down || win_down))
        || (vk_code == u32::from(VK_ESCAPE) && alt_down)
        || (vk_code == u32::from(VK_T) && win_down)
        || (win_down && is_taskbar_number_key(vk_code))
        || (win_down
            && ctrl_down
            && (vk_code == u32::from(VK_LEFT) || vk_code == u32::from(VK_RIGHT)))
}

fn is_taskbar_number_key(vk_code: u32) -> bool {
    (u32::from(VK_0)..=u32::from(VK_9)).contains(&vk_code)
        || (u32::from(VK_NUMPAD0)..=u32::from(VK_NUMPAD9)).contains(&vk_code)
}

fn virtual_key_pressed(key: u16) -> bool {
    // SAFETY: The value is a Windows virtual-key code and GetAsyncKeyState has no pointer or
    // lifetime requirements.
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_1, VK_NUMPAD1};

    #[test]
    fn callback_panic_does_not_escape_input_dispatch() {
        INPUT_EVENT_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Arc::new(|_| panic!("callback failed")));
        });

        record_input_event(KEYBOARD_EVENT);

        INPUT_EVENT_CALLBACK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }

    #[test]
    fn app_switch_virtual_key_matches_alt_or_win_tab() {
        assert!(is_app_switch_virtual_key(
            u32::from(VK_TAB),
            true,
            false,
            false
        ));
        assert!(is_app_switch_virtual_key(
            u32::from(VK_TAB),
            false,
            true,
            false
        ));
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_TAB),
            false,
            false,
            false
        ));
    }

    #[test]
    fn app_switch_virtual_key_matches_alt_escape() {
        assert!(is_app_switch_virtual_key(
            u32::from(VK_ESCAPE),
            true,
            false,
            false
        ));
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_ESCAPE),
            false,
            true,
            false
        ));
    }

    #[test]
    fn app_switch_virtual_key_matches_win_taskbar_navigation() {
        assert!(is_app_switch_virtual_key(
            u32::from(VK_T),
            false,
            true,
            false
        ));
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_T),
            false,
            false,
            false
        ));
    }

    #[test]
    fn app_switch_virtual_key_matches_win_ctrl_virtual_desktop_switching() {
        assert!(is_app_switch_virtual_key(
            u32::from(VK_LEFT),
            false,
            true,
            true
        ));
        assert!(is_app_switch_virtual_key(
            u32::from(VK_RIGHT),
            false,
            true,
            true
        ));
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_LEFT),
            false,
            true,
            false
        ));
    }

    #[test]
    fn app_switch_virtual_key_matches_win_number_shortcuts() {
        assert!(is_app_switch_virtual_key(
            u32::from(VK_1),
            false,
            true,
            false
        ));
        assert!(is_app_switch_virtual_key(
            u32::from(VK_0),
            false,
            true,
            false
        ));
        assert!(is_app_switch_virtual_key(
            u32::from(VK_NUMPAD1),
            false,
            true,
            false
        ));
        assert!(is_app_switch_virtual_key(
            u32::from(VK_NUMPAD0),
            false,
            true,
            false
        ));
    }

    #[test]
    fn app_switch_virtual_key_ignores_numbers_without_windows_key() {
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_1),
            true,
            false,
            false
        ));
        assert!(!is_app_switch_virtual_key(
            u32::from(VK_NUMPAD1),
            false,
            false,
            false
        ));
    }
}
