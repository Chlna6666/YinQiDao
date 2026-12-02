#![cfg_attr(windows, allow(unsafe_code))]

#[cfg(windows)]
use std::ffi::c_void;

#[cfg(windows)]
fn native_hwnd(window: &gpui::Window) -> Option<*mut c_void> {
    use raw_window_handle::RawWindowHandle;

    // `gpui::Window` also has an inherent `window_handle()` returning GPUI's logical handle.
    // Call raw-window-handle explicitly so this always resolves to the native Win32 HWND.
    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return None;
    };
    Some(handle.hwnd.get() as *mut c_void)
}

#[cfg(windows)]
pub(crate) fn window_hwnd(window: &gpui::Window) -> Option<isize> {
    native_hwnd(window).map(|hwnd| hwnd as isize)
}

#[cfg(windows)]
fn remove_overlay_non_client_chrome(hwnd: *mut c_void) {
    const DWMWA_NCRENDERING_POLICY: u32 = 2;
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;

    const DWMNCRP_DISABLED: u32 = 1;
    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWA_COLOR_NONE: u32 = 0xffff_fffe;

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            attribute: u32,
            value: *const c_void,
            value_size: u32,
        ) -> i32;
    }

    fn apply(hwnd: *mut c_void, attribute: u32, value: &u32) {
        // SAFETY: `hwnd` is obtained from a live GPUI Win32 window. DWM copies the fixed-size u32
        // attribute value during this call and does not retain the pointer.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attribute,
                (value as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    // A desktop lyric surface is fully client-drawn and alpha-composited. Native non-client
    // rendering only adds a border/rounded frame/drop shadow around otherwise transparent pixels.
    apply(hwnd, DWMWA_NCRENDERING_POLICY, &DWMNCRP_DISABLED);
    apply(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_DONOTROUND);
    apply(hwnd, DWMWA_BORDER_COLOR, &DWMWA_COLOR_NONE);
}

#[cfg(windows)]
fn apply_desktop_lyrics_widget_style(hwnd: *mut c_void) {
    const GWL_STYLE: i32 = -16;
    const GWL_EXSTYLE: i32 = -20;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_CAPTION: u32 = 0x00c0_0000;
    const WS_THICKFRAME: u32 = 0x0004_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_MAXIMIZEBOX: u32 = 0x0001_0000;

    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
        fn SetWindowLongW(hwnd: *mut c_void, index: i32, value: i32) -> i32;
    }

    // Desktop lyrics are a widget surface, not an application document window. Removing caption,
    // sizing frame and maximize/minimize affordances prevents Windows Snap Layouts / edge tiling
    // from classifying the surface as a normal resizable window. TOOLWINDOW also keeps it out of
    // taskbar/Alt-Tab, while NOACTIVATE lets toolbar clicks work without stealing foreground focus.
    //
    // SAFETY: hwnd belongs to a live GPUI window; these calls copy scalar style values synchronously.
    unsafe {
        let current_style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let desired_style = (current_style | WS_POPUP)
            & !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX);
        if desired_style != current_style {
            let _ = SetWindowLongW(hwnd, GWL_STYLE, desired_style as i32);
        }

        let current_ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let desired_ex = (current_ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
        if desired_ex != current_ex {
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, desired_ex as i32);
        }
    }
}

#[cfg(windows)]
fn apply_topmost(hwnd: *mut c_void, enabled: bool) -> bool {
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SWP_NOOWNERZORDER: u32 = 0x0200;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    let insert_after = if enabled {
        (-1_isize) as *mut c_void // HWND_TOPMOST
    } else {
        (-2_isize) as *mut c_void // HWND_NOTOPMOST
    };
    let flags = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOOWNERZORDER;

    // SAFETY: `hwnd` comes from the live GPUI window. SetWindowPos does not retain either handle;
    // NOMOVE/NOSIZE/NOACTIVATE keep this operation limited to z-order and frame recomputation.
    unsafe { SetWindowPos(hwnd, insert_after, 0, 0, 0, 0, flags) != 0 }
}

#[cfg(windows)]
pub(crate) fn configure_desktop_lyrics_window(window: &gpui::Window, always_on_top: bool) -> bool {
    let Some(hwnd) = native_hwnd(window) else {
        return false;
    };

    apply_desktop_lyrics_widget_style(hwnd);
    remove_overlay_non_client_chrome(hwnd);
    apply_topmost(hwnd, always_on_top)
}

#[cfg(not(windows))]
pub(crate) fn configure_desktop_lyrics_window(window: &gpui::Window, always_on_top: bool) -> bool {
    set_always_on_top(window, always_on_top)
}

/// True when the native popup is hidden or iconic even if GPUI still believes
/// it is visible. "Show Desktop" hides NOACTIVATE tool windows this way.
#[cfg(windows)]
pub(crate) fn desktop_lyrics_native_hidden(window: &gpui::Window) -> bool {
    let Some(hwnd) = native_hwnd(window) else {
        return false;
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
    }

    // SAFETY: hwnd belongs to a live GPUI window; both calls only read state.
    unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 }
}

#[cfg(not(windows))]
pub(crate) fn desktop_lyrics_native_hidden(_window: &gpui::Window) -> bool {
    false
}

/// Native window origin in GPUI logical screen coordinates.
///
/// GPUI's cached `Window::bounds()` does not refresh its origin for a pure
/// native move (only content-size changes reach the bounds observer), so the
/// HWND rect is the source of truth for position memory.
#[cfg(windows)]
pub(crate) fn desktop_lyrics_window_origin(window: &gpui::Window) -> Option<(f32, f32)> {
    let hwnd = native_hwnd(window)?;

    #[repr(C)]
    struct WindowsRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetWindowRect(hwnd: *mut c_void, rect: *mut WindowsRect) -> i32;
    }

    let mut rect = WindowsRect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: hwnd belongs to a live GPUI window and `rect` is a valid RECT.
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let scale = window.scale_factor();
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    Some((rect.left as f32 / scale, rect.top as f32 / scale))
}

#[cfg(not(windows))]
pub(crate) fn desktop_lyrics_window_origin(window: &gpui::Window) -> Option<(f32, f32)> {
    let origin = window.bounds().origin;
    Some((f32::from(origin.x), f32::from(origin.y)))
}

#[cfg(windows)]
pub(crate) fn set_always_on_top(window: &gpui::Window, enabled: bool) -> bool {
    let Some(hwnd) = native_hwnd(window) else {
        return false;
    };
    // Reassert widget semantics together with z-order. Some shell transitions can recompute the
    // visible frame after a topmost change; keeping TOOLWINDOW/NOACTIVATE here prevents taskbar
    // regrouping without recreating the HWND.
    apply_desktop_lyrics_widget_style(hwnd);
    remove_overlay_non_client_chrome(hwnd);
    apply_topmost(hwnd, enabled)
}

#[cfg(not(windows))]
pub(crate) fn set_always_on_top(_window: &gpui::Window, _enabled: bool) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn set_desktop_lyrics_bounds(
    window: &gpui::Window,
    bounds: gpui::Bounds<gpui::Pixels>,
) -> bool {
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_NOOWNERZORDER: u32 = 0x0200;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    let Some(hwnd) = native_hwnd(window) else {
        return false;
    };
    let scale = window.scale_factor();
    let x = (f32::from(bounds.origin.x) * scale).round() as i32;
    let y = (f32::from(bounds.origin.y) * scale).round() as i32;
    let width = (f32::from(bounds.size.width) * scale).round().max(1.0) as i32;
    let height = (f32::from(bounds.size.height) * scale).round().max(1.0) as i32;
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;

    // SAFETY: the HWND is live and SetWindowPos consumes only scalar geometry synchronously.
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, width, height, flags) != 0 }
}

#[cfg(not(windows))]
pub(crate) fn set_desktop_lyrics_bounds(
    _window: &gpui::Window,
    _bounds: gpui::Bounds<gpui::Pixels>,
) -> bool {
    false
}
