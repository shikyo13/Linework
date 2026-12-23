//! Scintilla resizes its Direct2D target synchronously in WM_SIZE. During a
//! divider drag, commit the actual HWND geometry immediately and defer that
//! GPU resize until the editor is about to paint its new viewport.
use crate::{edge_drag, events, win::*};
use linework_editor::sci::{SCI_STYLEGETBACK, STYLE_DEFAULT};
use std::{cell::Cell, ptr::{null, null_mut}};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::*,
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub(crate) const FLUSH: u32 = WM_APP + 167;
#[derive(Default)]
struct State {
    size: Cell<Option<(usize, isize)>>,
    /// Where the text was last painted.
    painted: Cell<Option<RECT>>,
}
thread_local! { static APPLYING: Cell<H> = const { Cell::new(0) }; }
pub(crate) fn install(h: H) {
    let data = Box::into_raw(Box::<State>::default());
    unsafe {
        if SetWindowSubclass(hwnd(h), Some(proc), 1, data as usize) == 0 {
            drop(Box::from_raw(data));
        }
    }
}
/// Where the editor stands in its parent.
fn place(h: H) -> RECT {
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(hwnd(h), &mut r);
        MapWindowPoints(null_mut(), GetParent(hwnd(h)), (&mut r as *mut RECT).cast(), 2);
        r
    }
}
/// What an editor has grown over still shows what stood there, such as the
/// divider. Give it the page's color at once, as the text takes a moment to
/// paint. The part that already shows text keeps it until then.
fn clear_uncovered(h: H, painted: RECT) {
    let now = place(h);
    let (width, height) = (now.right - now.left, now.bottom - now.top);
    let ground = msg(h, SCI_STYLEGETBACK, STYLE_DEFAULT as usize, 0) as u32;
    unsafe {
        let dc = GetDC(hwnd(h));
        for (from, to) in [(0, painted.left - now.left), (painted.right - now.left, width)] {
            if from < to {
                fill(dc, rect(from, 0, to - from, height), ground);
            }
        }
        ReleaseDC(hwnd(h), dc);
    }
}
unsafe extern "system" fn proc(
    h: HWND,
    m: u32,
    w: usize,
    l: isize,
    id: usize,
    data: usize,
) -> isize {
    unsafe {
        let s = &*(data as *const State);
        match m {
            WM_SIZE if events::divider_dragging() && APPLYING.get() != h as H => {
                s.size.set(Some((w, l)));
                if let Some(painted) = s.painted.get().filter(|_| !edge_drag::stands_for(h as H)) {
                    clear_uncovered(h as H, painted);
                }
                invalidate(h as H);
                return 0;
            }
            // Its picture is what is seen, and that is drawn on its own.
            WM_PAINT if edge_drag::stands_for(h as H) => {
                ValidateRect(h, null());
                return 0;
            }
            WM_PAINT | FLUSH => {
                if let Some((flags, size)) = s.size.take() {
                    let previous = APPLYING.replace(h as H);
                    SendMessageW(h, WM_SIZE, flags, size);
                    APPLYING.set(previous);
                }
                if m == FLUSH {
                    return 0;
                }
            }
            WM_SIZE => s.size.set(None),
            WM_NCHITTEST if crate::divider::is_over(h as H, l) => return HTTRANSPARENT as isize,
            WM_NCDESTROY => {
                RemoveWindowSubclass(h, Some(proc), id);
                drop(Box::from_raw(data as *mut State));
            }
            _ => {}
        }
        let result = DefSubclassProc(h, m, w, l);
        if m == WM_PAINT {
            s.painted.set(Some(place(h as H)));
            crate::scroll_bar::follow(h as H);
        }
        result
    }
}
