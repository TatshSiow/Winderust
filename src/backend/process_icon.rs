use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut, slice};

use windows_sys::Win32::{
    Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    },
    UI::{
        Shell::SHDefExtractIconW,
        WindowsAndMessaging::{DestroyIcon, DrawIconEx, DI_NORMAL, HICON},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum IconSize {
    #[default]
    Small = 32,
    Medium = 48,
    Large = 64,
}

impl IconSize {
    pub(crate) fn edge(self) -> u32 {
        self as u32
    }
}

pub(crate) struct IconPixels {
    pub(crate) edge: u32,
    pub(crate) rgba: Vec<u8>,
}

pub(crate) fn load_process_icon(path: &Path, size: IconSize) -> Option<IconPixels> {
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut icon: HICON = null_mut();

    // SAFETY: path is terminated UTF-16 and icon is a writable out-pointer. The low word
    // requests the desired source width. The small-icon output is unused.
    let extracted =
        unsafe { SHDefExtractIconW(path.as_ptr(), 0, 0, &mut icon, null_mut(), size.edge()) };
    if extracted != 0 || icon.is_null() {
        return None;
    }

    let pixels = rasterize_icon(icon, size);

    // SAFETY: icon was returned by SHDefExtractIconW and is destroyed exactly once after rendering.
    unsafe {
        DestroyIcon(icon);
    }

    pixels
}

fn rasterize_icon(icon: HICON, size: IconSize) -> Option<IconPixels> {
    let edge = size.edge() as i32;
    let byte_len = (size.edge() * size.edge() * 4) as usize;

    // SAFETY: A null source DC requests a memory DC compatible with the current screen.
    let hdc = unsafe { CreateCompatibleDC(null_mut()) };
    if hdc.is_null() {
        return None;
    }

    let mut bits: *mut c_void = null_mut();
    // SAFETY: BITMAPINFO is a plain Win32 data structure for which all-zero is a valid baseline.
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = edge;
    bmi.bmiHeader.biHeight = -edge;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    // SAFETY: hdc is live, bmi is fully initialized, bits is writable, and no file mapping is
    // supplied.
    let bitmap = unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if bitmap.is_null() || bits.is_null() {
        // SAFETY: Any non-null bitmap and hdc were created above and are released exactly once.
        unsafe {
            if !bitmap.is_null() {
                DeleteObject(bitmap as HGDIOBJ);
            }
            DeleteDC(hdc);
        }
        return None;
    }

    // SAFETY: CreateDIBSection returned at least byte_len writable bytes for this 32-bit bitmap.
    unsafe {
        std::ptr::write_bytes(bits, 0, byte_len);
    }

    // SAFETY: hdc and bitmap are live GDI objects owned by this function.
    let old_object = unsafe { SelectObject(hdc, bitmap as HGDIOBJ) };
    if old_object.is_null() {
        // SAFETY: bitmap and hdc are live, owned by this function, and released exactly once.
        unsafe {
            DeleteObject(bitmap as HGDIOBJ);
            DeleteDC(hdc);
        }
        return None;
    }
    // SAFETY: hdc has the bitmap selected, icon is live for the call, and dimensions are positive.
    let drawn = unsafe { DrawIconEx(hdc, 0, 0, icon, edge, edge, 0, null_mut(), DI_NORMAL) };
    // SAFETY: Flush this thread's GDI writes before accessing the DIB section's pixels directly.
    let flushed = unsafe { GdiFlush() };

    let pixels = if drawn != 0 && flushed != 0 {
        // SAFETY: bits references byte_len initialized bytes in the live DIB section, and
        // GdiFlush completed the drawing before this direct read.
        Some(unsafe { slice::from_raw_parts(bits.cast::<u8>(), byte_len).to_vec() })
    } else {
        None
    };

    // SAFETY: The selected object is restored before the bitmap, then bitmap and hdc are each
    // released exactly once.
    unsafe {
        SelectObject(hdc, old_object);
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(hdc);
    }

    let mut rgba = pixels?;
    bgrx_to_opaque_rgba(&mut rgba);
    Some(IconPixels {
        edge: size.edge(),
        rgba,
    })
}

fn bgrx_to_opaque_rgba(pixels: &mut [u8]) {
    // The high byte in a 32-bit BI_RGB pixel is unused.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = u8::MAX;
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_a_shared_windows_icon() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{LoadIconW, IDI_APPLICATION};

        // SAFETY: A null instance with IDI_APPLICATION loads a predefined shared icon;
        // Windows retains ownership, so this test must not destroy it.
        let icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
        assert!(!icon.is_null());
        for size in [IconSize::Small, IconSize::Medium, IconSize::Large] {
            let pixels =
                rasterize_icon(icon, size).expect("shared application icon should rasterize");
            assert_eq!(pixels.edge, size.edge());
            assert_eq!(pixels.rgba.len(), (size.edge() * size.edge() * 4) as usize);
            let (rgba, _) = pixels.rgba.as_chunks::<4>();
            assert!(rgba.iter().all(|pixel| pixel[3] == u8::MAX));
            assert!(rgba.iter().any(|pixel| pixel[..3] != [0, 0, 0]));
        }
    }

    #[test]
    fn bgrx_conversion_swaps_channels_and_ignores_reserved_bytes() {
        let mut pixels = [1, 2, 3, 0, 4, 5, 6, 128];
        bgrx_to_opaque_rgba(&mut pixels);
        assert_eq!(pixels, [3, 2, 1, 255, 6, 5, 4, 255]);
    }
}
