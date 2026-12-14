//! Keep windows restored from the tray on a connected monitor.
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTONULL,
    },
    UI::WindowsAndMessaging::{
        GetWindowRect, IsIconic, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    },
};

pub(crate) fn is_restored(hwnd: HWND) -> bool {
    // SAFETY: the UI supplies its live window; these queries retain no handles or pointers.
    !hwnd.is_null() && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 }
}

pub(crate) fn ensure_visible(hwnd: HWND) -> Result<(), String> {
    let mut rect = RECT::default();
    // SAFETY: the UI supplies its newly created window on its owner/DPI-aware thread;
    // rect is writable and no pointers are retained.
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err(format!(
            "Failed to read the restored window position: {}.",
            crate::win_util::last_error()
        ));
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
        return Err(format!(
            "Failed to read the monitor work area: {}.",
            crate::win_util::last_error()
        ));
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
        return Err(format!(
            "Failed to move the restored window onto a connected monitor: {}.",
            crate::win_util::last_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
    };

    #[test]
    fn offscreen_windows_recover_without_resizing_or_moving_visible_windows() {
        let class = crate::win_util::wide_null("STATIC");
        // SAFETY: create an owned hidden window on this thread using a built-in class.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                800,
                600,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null());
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
        // SAFETY: release our hidden window before checking the recorded results.
        unsafe { DestroyWindow(hwnd) };
        assert!(checks
            .iter()
            .all(|&(recovered, sized, stable)| recovered && sized && stable));
        assert!(ensure_visible(std::ptr::null_mut()).is_err());
    }
}
