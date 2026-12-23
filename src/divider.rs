//! The strip between the text and the preview. It is the handle for the
//! preview's width, and the text's scroll bar stands on it.
use crate::{frame, win::*};
use windows_sys::Win32::{Foundation::*, Graphics::{Dwm::DwmFlush, Gdi::*}, UI::WindowsAndMessaging::*};

pub(crate) const ID: i32 = 761;
/// With a scroll bar in the middle of the strip, its handle reaches this far to the left. Texts leave it free.
pub(crate) const HANDLE_REACH: i32 = 4;

pub(crate) fn create(parent: H) -> Option<H> {
    register("LineworkDivider", Some(proc)).ok()?;
    let h = child(parent, ID, "LineworkDivider", "", WS_CLIPSIBLINGS);
    (h != 0).then_some(h)
}
/// Whether a mouse message's screen position over a child of the main window is on the handle.
pub(crate) fn is_over(child: H, l: isize) -> bool {
    let mut at = POINT { x: l as i16 as i32, y: (l >> 16) as i16 as i32 };
    let host = unsafe { GetParent(hwnd(child)) };
    unsafe { ScreenToClient(host, &mut at) };
    offset(host as H, at.x, at.y).is_some()
}
/// How far the strip begins to the right of a point on its handle.
pub(crate) fn offset(host: H, x: i32, y: i32) -> Option<i32> {
    unsafe {
        let strip = GetDlgItem(hwnd(host), ID);
        if strip.is_null() || IsWindowVisible(strip) == 0 {
            return None;
        }
        let mut r: RECT = std::mem::zeroed();
        if GetWindowRect(strip, &mut r) == 0 {
            return None;
        }
        MapWindowPoints(std::ptr::null_mut(), hwnd(host), (&mut r as *mut RECT).cast(), 2);
        (x >= r.left - size(host, HANDLE_REACH) && x < r.right && y >= r.top && y < r.bottom)
            .then_some(r.left - x)
    }
}
/// Paint what one step of a drag has moved. Windows paints only when no input is
/// waiting, and a moving mouse always has some: old pixels would stay until it rests.
pub(crate) fn paint_step(host: H) {
    frame::rendering::present_pending(host);
    unsafe {
        // From the back: the preview and the divider are done at once, a text takes a moment.
        let mut part = GetWindow(GetWindow(hwnd(host), GW_CHILD), GW_HWNDLAST);
        while !part.is_null() {
            // Only our own windows. The browser paints its page by itself.
            RedrawWindow(part, std::ptr::null(), std::ptr::null_mut(), RDW_UPDATENOW | RDW_NOCHILDREN);
            part = GetWindow(part, GW_HWNDPREV);
        }
    }
}
/// Wait until the screen shows what was painted so far. Each step of a drag waits once.
pub(crate) fn wait_for_picture() {
    unsafe {
        DwmFlush();
    }
}
unsafe extern "system" fn proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    unsafe {
        match m {
            WM_PAINT => {
                let mut ps = std::mem::zeroed();
                let dc = BeginPaint(h, &mut ps);
                fill(dc, ps.rcPaint, colors(LIGHT.get()).panel);
                EndPaint(h, &ps);
                0
            }
            WM_PRINTCLIENT => {
                let (width, height) = client(h as H);
                fill(w as HDC, rect(0, 0, width, height), colors(LIGHT.get()).panel);
                0
            }
            WM_ERASEBKGND => 1,
            // The main window changes the width.
            WM_NCHITTEST => HTTRANSPARENT as isize,
            _ => DefWindowProcW(h, m, w, l),
        }
    }
}
