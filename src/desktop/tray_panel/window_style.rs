#![allow(unsafe_code)]

use std::{ffi::c_void, io};

type Hwnd = *mut c_void;
type Subclass = unsafe extern "system" fn(Hwnd, u32, usize, isize, usize, usize) -> isize;

const WM_STYLECHANGING: u32 = 0x007c;
const WM_NCDESTROY: u32 = 0x0082;
const GWL_EXSTYLE: i32 = -20;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
const TRAY_SUBCLASS: usize = 1;

#[repr(C)]
struct StyleChange {
    old_style: u32,
    new_style: u32,
}

#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(hwnd: Hwnd, handler: Subclass, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(hwnd: Hwnd, handler: Subclass, id: usize) -> i32;
    fn DefSubclassProc(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
}

pub(super) fn guard_taskbar_style(hwnd: isize) -> io::Result<()> {
    // The caller uses the live GPUI popup on its creating thread, while hidden.
    // No subclass state is allocated or transferred to Windows.
    if unsafe { SetWindowSubclass(hwnd as Hwnd, tray_subclass, TRAY_SUBCLASS, 0) } == 0 {
        return Err(io::Error::other(
            "could not preserve tray popup window style",
        ));
    }
    Ok(())
}

fn tray_extended_style(style: u32) -> u32 {
    (style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
}

unsafe extern "system" fn tray_subclass(
    hwnd: Hwnd,
    msg: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    _data: usize,
) -> isize {
    if msg == WM_NCDESTROY {
        // SAFETY: this is the live subclass callback for exactly this HWND and id.
        unsafe { RemoveWindowSubclass(hwnd, tray_subclass, id) };
    }
    // SAFETY: forward the original message to the remaining window procedures.
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if msg == WM_STYLECHANGING && wparam as i32 == GWL_EXSTYLE && lparam != 0 {
        // SAFETY: Win32 supplies a writable STYLESTRUCT for this message.
        // Apply after forwarding so other handlers cannot undo the policy.
        let change = unsafe { &mut *(lparam as *mut StyleChange) };
        change.new_style = tray_extended_style(change.new_style);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_cannot_regain_an_app_button_when_backend_rewrites_styles() {
        let other_window_styles = 0x0020_0018; // no-redirection, topmost and accept-files
        assert_eq!(
            tray_extended_style(WS_EX_APPWINDOW | other_window_styles),
            WS_EX_TOOLWINDOW | other_window_styles,
        );
        assert_eq!(
            tray_extended_style(WS_EX_TOOLWINDOW | other_window_styles),
            WS_EX_TOOLWINDOW | other_window_styles,
        );
    }
    #[test]
    fn native_style_changes_cannot_restore_taskbar_membership() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn CreateWindowExW(
                ex_style: u32,
                class: *const u16,
                name: *const u16,
                style: u32,
                x: i32,
                y: i32,
                width: i32,
                height: i32,
                owner: Hwnd,
                menu: Hwnd,
                instance: Hwnd,
                data: Hwnd,
            ) -> Hwnd;
            fn DestroyWindow(hwnd: Hwnd) -> i32;
            fn SetWindowLongW(hwnd: Hwnd, index: i32, value: i32) -> i32;
            fn GetWindowLongW(hwnd: Hwnd, index: i32) -> i32;
        }

        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let null = std::ptr::null_mut();
        // SAFETY: STATIC is a built-in class. The test HWND stays hidden and
        // is created, changed and destroyed on the same thread.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                std::ptr::null(),
                0x8000_0000,
                0,
                0,
                16,
                16,
                null,
                null,
                null,
                null,
            );
            assert!(!hwnd.is_null());
            SetWindowLongW(hwnd, GWL_EXSTYLE, WS_EX_APPWINDOW as i32);
            let unguarded = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let installed = guard_taskbar_style(hwnd as isize);
            let mut snapshots = [0; 2];
            for (i, new_style) in [WS_EX_APPWINDOW, WS_EX_APPWINDOW | 0x0000_0010]
                .into_iter()
                .enumerate()
            {
                SetWindowLongW(hwnd, GWL_EXSTYLE, new_style as i32);
                snapshots[i] = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            }
            DestroyWindow(hwnd);
            installed.unwrap();
            assert_ne!(unguarded & WS_EX_APPWINDOW, 0);
            for style in snapshots {
                assert_eq!(
                    style & (WS_EX_TOOLWINDOW | WS_EX_APPWINDOW),
                    WS_EX_TOOLWINDOW
                );
            }
            assert_ne!(snapshots[1] & 0x0000_0010, 0);
        }
    }
}
