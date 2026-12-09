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
        WindowsAndMessaging::{GetForegroundWindow, WM_KEYUP, WM_NCDESTROY},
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

pub(super) struct Events {
    pub(super) exit: bool,
    pub(super) menu_actions: Vec<tray::MenuAction>,
    pub(super) error: Option<String>,
}

#[derive(Default)]
pub(super) struct Lifecycle {
    hwnd: HWND,
    icon: Option<tray::TrayIcon>,
    menu_synced: bool,
    registration_attempt: Option<Instant>,
    waker: Option<Waker>,
    hide_requested: bool,
    check_restored_position: bool,
}

impl Lifecycle {
    pub(super) fn update(&mut self, app: &mut AppControl<'_>, editor: &SettingsEditor) -> Events {
        let starting = self.waker.is_none();
        if starting {
            let waker = app.waker();
            let tray_waker = waker.clone();
            tray::set_ui_wake(Some(Arc::new(move || tray_waker.wake())));
            self.waker = Some(waker);
        }

        let mut events = Events {
            error: self.sync_icon(editor),
            menu_actions: tray::take_menu_actions(),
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
        let restore = tray::take_restore_requested()
            || (!hidden
                && !events.menu_actions.is_empty()
                && app.is_window_minimized(Window::MAIN));
        events.exit |= hide && !registered;

        if restore
            || events.exit
            || (hidden && !registered)
            || (starting && saved.general.start_minimized && !registered)
        {
            tray::set_hidden_to_tray(false);
            self.check_restored_position = true;
            app.focus_window(Window::MAIN);
        } else if (hide || (starting && saved.general.start_minimized)) && registered {
            tray::set_hidden_to_tray(true);
            app.hide_window(Window::MAIN);
        }
        events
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
            if !install_context_menu_key(hwnd, ui.waker()) {
                input_error = Some("Failed to attach the native Context Menu key.".into());
            }
            if let Err(error) = window_dpi::install(hwnd) {
                crate::backend::diagnostics::error("ui.window.dpi_install_failed", &error);
            }
            if let Err(error) = tray::set_window_icon(hwnd) {
                crate::backend::diagnostics::error("ui.window.icon_failed", &error);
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
        if self.waker.is_some() {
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
struct ContextMenuKey {
    waker: Option<Waker>,
    pressed: bool,
}

thread_local! {
    static CONTEXT_MENU_KEY: RefCell<ContextMenuKey> = const { RefCell::new(ContextMenuKey {
        waker: None,
        pressed: false,
    }) };
}

pub(super) fn take_context_menu_key() -> bool {
    CONTEXT_MENU_KEY.with_borrow_mut(|key| std::mem::take(&mut key.pressed))
}

fn install_context_menu_key(hwnd: HWND, waker: Waker) -> bool {
    // SAFETY: hwnd came from this thread's CPUI window and the subclass keeps no borrowed data.
    if unsafe { SetWindowSubclass(hwnd, Some(context_menu_key), 0, 0) } == 0 {
        return false;
    }
    CONTEXT_MENU_KEY.with_borrow_mut(|key| key.waker = Some(waker));
    true
}

unsafe extern "system" fn context_menu_key(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        CONTEXT_MENU_KEY.with_borrow_mut(|key| *key = ContextMenuKey::default());
        // SAFETY: remove this subclass from its live window before destruction.
        unsafe { RemoveWindowSubclass(hwnd, Some(context_menu_key), id) };
    } else if message == WM_KEYUP && wparam == usize::from(VK_APPS) {
        // SAFETY: this only reads the foreground window.
        if unsafe { GetForegroundWindow() } == hwnd {
            let waker = CONTEXT_MENU_KEY.with_borrow_mut(|key| {
                key.pressed = true;
                key.waker.clone()
            });
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
    // SAFETY: this forwards the original message and arguments to CPUI's window.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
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
}
