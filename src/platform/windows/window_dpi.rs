//! Preserve native window placement during a trip to the tray.
use windows_sys::Win32::{
    Foundation::{GetLastError, HWND, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTONULL,
    },
    UI::WindowsAndMessaging::{
        GetWindowPlacement, GetWindowRect, IsIconic, IsZoomed, SetWindowPlacement, SetWindowPos,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWMAXIMIZED, SW_SHOWNORMAL,
        WINDOWPLACEMENT,
    },
};

/// Session-local placement. The old HWND can be destroyed as soon as capture succeeds.
#[derive(Clone, Copy)]
pub(crate) struct TrayPlacement(WINDOWPLACEMENT);

impl TrayPlacement {
    pub(crate) fn capture(hwnd: HWND) -> Result<Self, String> {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: The UI supplies its live HWND. The output is sized and writable.
        if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
            return Err(failure("read the window placement"));
        }
        Self::from_native(placement)
    }

    fn from_native(placement: WINDOWPLACEMENT) -> Result<Self, String> {
        let rect = placement.rcNormalPosition;
        if (placement.showCmd != SW_SHOWNORMAL as u32
            && placement.showCmd != SW_SHOWMAXIMIZED as u32)
            || rect.right <= rect.left
            || rect.bottom <= rect.top
        {
            return Err("No restorable window placement is available.".into());
        }
        Ok(Self(placement))
    }

    pub(crate) fn maximized(&self) -> bool {
        self.0.showCmd == SW_SHOWMAXIMIZED as u32
    }

    /// Seed Restore Down before CPUI shows its new normal or maximized view. Windows
    /// adjusts offscreen workspace coordinates and CPUI handles monitor DPI changes.
    pub(crate) fn restore(&self, hwnd: HWND) -> Result<(), String> {
        let hidden = WINDOWPLACEMENT {
            showCmd: SW_HIDE as u32,
            ..self.0
        };
        // SAFETY: The replacement window belongs to this UI thread. The captured
        // structure retains its native length and is borrowed only during this call.
        if unsafe { SetWindowPlacement(hwnd, &hidden) } == 0 {
            return Err(failure("restore the window placement"));
        }
        Ok(())
    }
}

fn failure(action: &str) -> String {
    // SAFETY: Read the error on this thread immediately after the failed window operation.
    let code = unsafe { GetLastError() };
    format!("Failed to {action}: {code}.")
}

pub(crate) fn is_restored(hwnd: HWND) -> bool {
    // SAFETY: the UI supplies its live window; these queries retain no handles or pointers.
    !hwnd.is_null() && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 }
}

pub(crate) fn ensure_visible(hwnd: HWND) -> Result<(), String> {
    let mut rect = RECT::default();
    // SAFETY: the UI supplies its newly created window on its owner/DPI-aware thread;
    // rect is writable and no pointers are retained.
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err(failure("read the restored window position"));
    }
    // SAFETY: rect contains screen coordinates from GetWindowRect and remains live for the call.
    if !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null() {
        return Ok(());
    }
    // SAFETY: rect is initialized; the returned monitor handle is borrowed, not owned.
    let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return Err("No connected monitor is available for the restored window.".into());
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: monitor came from MonitorFromRect and info has the required size and writable storage.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Err(failure("read the monitor work area"));
    }
    // SAFETY: hwnd is owned by this UI thread. Move only, preserving size, stacking, and activation.
    if unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            info.rcWork.left,
            info.rcWork.top,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } == 0
    {
        return Err(failure("move the restored window onto a connected monitor"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindowVisible, SW_SHOWMINIMIZED, WS_OVERLAPPEDWINDOW,
    };

    struct HiddenWindow(HWND);

    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            // SAFETY: Release our test window on its creating thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    fn hidden_window(offset: i32) -> HiddenWindow {
        // SAFETY: create an owned hidden window on this thread using a built-in class.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::w!("STATIC"),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                offset,
                offset,
                800,
                600,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
        HiddenWindow(hwnd)
    }

    #[test]
    fn restore_seeds_the_replacement_without_showing_it() {
        let saved = {
            let original = hidden_window(100);
            TrayPlacement::capture(original.0).unwrap()
        };
        assert!(!saved.maximized());
        let replacement = hidden_window(20);
        saved.restore(replacement.0).unwrap();
        // SAFETY: Our hidden replacement remains live on this thread.
        assert_eq!(unsafe { IsWindowVisible(replacement.0) }, 0);
        let restored = TrayPlacement::capture(replacement.0).unwrap();
        let bounds = |p: TrayPlacement| {
            let r = p.0.rcNormalPosition;
            (r.left, r.top, r.right, r.bottom)
        };
        assert_eq!(bounds(restored), bounds(saved));
        assert!(saved.restore(std::ptr::null_mut()).is_err());
        assert!(TrayPlacement::capture(std::ptr::null_mut()).is_err());
    }

    #[test]
    fn maximized_capture_keeps_restore_down_bounds_and_declines_unusable_placement() {
        let mut native = WINDOWPLACEMENT {
            showCmd: SW_SHOWMAXIMIZED as u32,
            rcNormalPosition: RECT {
                left: -1000,
                top: 80,
                right: -200,
                bottom: 680,
            },
            ..Default::default()
        };
        let saved = TrayPlacement::from_native(native).unwrap();
        assert!(saved.maximized());
        assert_eq!(saved.0.rcNormalPosition.left, -1000);
        native.showCmd = SW_SHOWMINIMIZED as u32;
        assert!(TrayPlacement::from_native(native).is_err());
        native.showCmd = SW_SHOWNORMAL as u32;
        native.rcNormalPosition.right = native.rcNormalPosition.left;
        assert!(TrayPlacement::from_native(native).is_err());
    }

    #[test]
    fn offscreen_windows_recover_without_resizing_or_moving_visible_windows() {
        let window = hidden_window(100);
        let hwnd = window.0;
        let mut checks = Vec::new();
        for coordinate in [-100_000, 100_000] {
            let mut before = RECT::default();
            // SAFETY: move our owned hidden window far outside any ordinary desktop, then query it.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    coordinate,
                    coordinate,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                GetWindowRect(hwnd, &mut before);
            }
            let recovered = ensure_visible(hwnd);
            let mut after = RECT::default();
            // SAFETY: hwnd remains live and after is writable for the call.
            let read = unsafe { GetWindowRect(hwnd, &mut after) } != 0;
            // SAFETY: after is initialized and borrowed only for this synchronous query.
            let visible = !unsafe { MonitorFromRect(&after, MONITOR_DEFAULTTONULL) }.is_null();
            let unchanged = ensure_visible(hwnd);
            let mut again = RECT::default();
            // SAFETY: hwnd remains live and again is writable for the call.
            let reread = unsafe { GetWindowRect(hwnd, &mut again) } != 0;
            checks.push((
                recovered.is_ok() && unchanged.is_ok() && read && reread && visible,
                after.right - after.left == before.right - before.left
                    && after.bottom - after.top == before.bottom - before.top,
                (after.left, after.top, after.right, after.bottom)
                    == (again.left, again.top, again.right, again.bottom),
            ));
        }
        assert!(checks
            .iter()
            .all(|&(recovered, sized, stable)| recovered && sized && stable));
        assert!(ensure_visible(std::ptr::null_mut()).is_err());
    }
}
