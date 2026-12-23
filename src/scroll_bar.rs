//! The editors' scroll bars: slim, rounded and in the theme's colors. Each is
//! still a standard scroll bar control, so other programs find one there, but
//! Linework draws it and follows the mouse. Windows can only draw its own wide bar.
use crate::{surface::Surface, win::*};
use linework_editor::sci::*;
use std::cell::Cell;
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::*,
    UI::{Controls::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

/// The room a bar takes where there is no divider for it.
pub(crate) const WIDTH: i32 = 14;
const THUMB: i32 = 5;
/// The thumb under the mouse. In the preview's divider this is what takes it; around it is the handle.
const THUMB_HOT: i32 = 9;
/// At both ends of the track, and right of the thumb outside a divider.
const GAP: i32 = 2;
const SHORTEST: i32 = 28;
/// The bars' control ids follow the editors' at this distance.
const FROM_EDITOR: i32 = 10;
const REPEAT: usize = 1;
/// `MK_SHIFT` in a mouse message.
const SHIFT: usize = 4;

/// Where the editor is: `at` of at most `last`, with `page` in view, or 0 if that is not known.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Range {
    pub at: i32,
    pub last: i32,
    pub page: i32,
}
/// What a bar stands on.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Ground {
    /// The text's own page, at its right edge.
    #[default]
    Page,
    /// The divider between two texts.
    Divider,
    /// The divider before the preview, which is also the handle for the preview's width.
    Handle,
}
#[derive(Default)]
struct State {
    ground: Cell<Ground>,
    /// The bar moves through a paged file. Linework sets its place and answers its messages.
    paged: Cell<bool>,
    range: Cell<Range>,
    hot: Cell<bool>,
    /// The thumb is held: how far down it was taken, and where its top is now.
    held: Cell<Option<(i32, i32)>>,
    /// The track is held above (-1) or below (1) the thumb, and how far down the pointer is.
    paging: Cell<Option<(i32, i32)>>,
}

pub(crate) fn install(bar: H) {
    let data = Box::into_raw(Box::<State>::default());
    unsafe {
        if SetWindowSubclass(hwnd(bar), Some(proc), 1, data as usize) == 0 {
            drop(Box::from_raw(data));
        }
    }
}
fn state(bar: H) -> Option<&'static State> {
    let mut data = 0;
    unsafe {
        (bar != 0 && GetWindowSubclass(hwnd(bar), Some(proc), 1, &mut data) != 0)
            .then(|| &*(data as *const State))
    }
}
fn neighbor(h: H, distance: i32) -> H {
    unsafe { GetDlgItem(GetParent(hwnd(h)), GetDlgCtrlID(hwnd(h)) + distance) as H }
}

pub(crate) fn stand_on(bar: H, ground: Ground) {
    if state(bar).is_some_and(|s| s.ground.replace(ground) != ground) {
        invalidate(bar);
    }
}
/// A paged file shows its place in the whole file, any other the lines in view.
pub(crate) fn set_paged(bar: H, paged: bool) {
    if let Some(s) = state(bar) {
        s.paged.set(paged);
        follow(neighbor(bar, -FROM_EDITOR));
    }
}
/// Bring the bar beside `editor` to the lines that are in view now.
pub(crate) fn follow(editor: H) {
    let bar = neighbor(editor, FROM_EDITOR);
    if state(bar).is_none_or(|s| s.paged.get()) {
        return;
    }
    let ask = |m, w| msg(editor, m, w, 0).clamp(0, i32::MAX as isize) as i32;
    let at = ask(SCI_GETFIRSTVISIBLELINE, 0);
    let page = ask(SCI_LINESONSCREEN, 0);
    let rows = ask(SCI_VISIBLEFROMDOCLINE, ask(SCI_GETLINECOUNT, 0) as usize);
    set(bar, Range { at, last: (rows - page).max(at), page });
}
pub(crate) fn set(bar: H, range: Range) {
    let Some(s) = state(bar) else { return };
    if s.range.replace(range) == range {
        return;
    }
    // The control keeps the numbers for programs that ask it for them.
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: range.last.saturating_add((range.page - 1).max(0)),
        nPage: range.page as u32,
        nPos: range.at,
        nTrackPos: 0,
    };
    msg(bar, SBM_SETSCROLLINFO, 0, &info as *const SCROLLINFO as isize);
    invalidate(bar);
}

/// The thumb's top and height, unless everything is in view.
fn thumb(h: H, s: &State) -> Option<(i32, i32)> {
    let r = s.range.get();
    let gap = size(h, GAP);
    let track = client(h).1 - 2 * gap;
    let shortest = size(h, SHORTEST);
    if r.last <= 0 || track <= shortest {
        return None;
    }
    let share = track as i64 * r.page as i64 / (r.last as i64 + r.page as i64);
    let height = (share as i32).max(shortest);
    let top = s.held.get().map_or_else(
        || ((track - height) as i64 * r.at.clamp(0, r.last) as i64 / r.last as i64) as i32,
        |(_, top)| top.clamp(0, track - height),
    );
    Some((gap + top, height))
}
/// The left edge of a thumb of this width: in the middle of a divider, or near the right edge of the page.
fn left(h: H, s: &State, width: i32) -> i32 {
    let room = client(h).0 - width;
    if s.ground.get() == Ground::Page { room - size(h, GAP) } else { room / 2 }
}
/// Whether the point is on the thumb as it is under the mouse.
fn on_thumb(h: H, s: &State, at: POINT) -> bool {
    let width = size(h, THUMB_HOT);
    let left = left(h, s, width);
    thumb(h, s).is_some_and(|(top, height)| {
        (left..left + width).contains(&at.x) && (top..top + height).contains(&at.y)
    })
}
fn paint(h: H, s: &State, dc: HDC) {
    let (w, ht) = client(h);
    let colors = colors(LIGHT.get());
    let ground = if s.ground.get() == Ground::Page {
        msg(neighbor(h, -FROM_EDITOR), SCI_STYLEGETBACK, STYLE_DEFAULT as usize, 0) as u32
    } else {
        colors.panel
    };
    fill(dc, rect(0, 0, w, ht), ground);
    if let Some((top, height)) = thumb(h, s) {
        let hot = s.hot.get() || s.held.get().is_some();
        let (width, color) = if hot { (THUMB_HOT, colors.bar_hot) } else { (THUMB, colors.bar) };
        let width = size(h, width);
        // In real pixels. A shape is drawn half a pixel inside its bounds on every side.
        Surface::new(dc, 96).round(left(h, s, width) - 1, top - 1, width + 1, height + 1, width / 2, color, None);
    }
}

fn scroll_to(h: H, s: &State, at: i32) {
    if s.paged.get() {
        tell(h, SB_THUMBTRACK, at);
    } else {
        msg(neighbor(h, -FROM_EDITOR), SCI_SETFIRSTVISIBLELINE, at.max(0) as usize, 0);
    }
}
/// Another program moved the bar and tells its owner, as Windows' own bars do.
/// False for a paged file, whose place Linework works out itself.
pub(crate) fn asked(bar: H, what: i32, at: i32) -> bool {
    let Some(s) = state(bar).filter(|s| !s.paged.get()) else { return false };
    let r = s.range.get();
    let to = match what {
        SB_THUMBTRACK | SB_THUMBPOSITION => {
            // The message has room for 16 bits. Programs put the whole number into the control first.
            let whole = msg(bar, SBM_GETPOS, 0, 0) as i32;
            if whole & 0xffff == at { whole } else { at }
        }
        SB_LINEUP => r.at - 1,
        SB_LINEDOWN => r.at + 1,
        SB_PAGEUP => page_from(r, -1),
        SB_PAGEDOWN => page_from(r, 1),
        SB_TOP => 0,
        SB_BOTTOM => r.last,
        _ => return true,
    };
    scroll_to(bar, s, to.clamp(0, r.last));
    follow(neighbor(bar, -FROM_EDITOR));
    true
}
fn tell(h: H, what: i32, at: i32) {
    let parent = unsafe { GetParent(hwnd(h)) } as H;
    msg(parent, WM_VSCROLL, what as usize | (at.clamp(0, 0xffff) as usize) << 16, h);
}
/// One page up (-1) or down (1).
fn page_from(r: Range, way: i32) -> i32 {
    r.at.saturating_add(way * (r.page - 1).max(1)).clamp(0, r.last)
}
/// Move by a page while the pointer is still beyond the thumb.
fn page(h: H, s: &State) {
    let (Some((way, y)), Some((top, height))) = (s.paging.get(), thumb(h, s)) else { return };
    if !(way < 0 && y < top || way > 0 && y >= top + height) {
        return;
    }
    if s.paged.get() {
        tell(h, if way < 0 { SB_PAGEUP } else { SB_PAGEDOWN }, 0);
    } else {
        scroll_to(h, s, page_from(s.range.get(), way));
        follow(neighbor(h, -FROM_EDITOR));
    }
}
fn drag(h: H, s: &State, y: i32) {
    let (Some((taken, held)), Some((_, height))) = (s.held.get(), thumb(h, s)) else { return };
    let gap = size(h, GAP);
    let way = client(h).1 - 2 * gap - height;
    let wanted = y - taken - gap;
    if wanted == held {
        // One pixel stands for many lines of a long text. Only a move may choose among them.
        return;
    }
    let top = wanted.clamp(0, way.max(0));
    s.held.set(Some((taken, top)));
    let last = s.range.get().last as i64;
    scroll_to(h, s, ((top as i64 * last + way as i64 / 2) / way.max(1) as i64) as i32);
    invalidate(h);
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: usize, l: isize, id: usize, data: usize) -> isize {
    unsafe {
        let s = &*(data as *const State);
        let bar = h as H;
        let y = (l >> 16) as i16 as i32;
        match m {
            WM_PAINT => {
                let mut ps = std::mem::zeroed();
                let dc = BeginPaint(h, &mut ps);
                let (w, ht) = client(bar);
                buffered(dc, rect(0, 0, w, ht), |dc| paint(bar, s, dc));
                EndPaint(h, &ps);
                return 0;
            }
            WM_PRINTCLIENT => {
                paint(bar, s, w as HDC);
                return 0;
            }
            WM_ERASEBKGND => return 1,
            // Around the thumb the mouse goes to the main window, which changes the preview's width.
            WM_NCHITTEST if s.ground.get() == Ground::Handle => {
                let mut at = POINT { x: l as i16 as i32, y };
                ScreenToClient(h, &mut at);
                return if on_thumb(bar, s, at) { HTCLIENT as isize } else { HTTRANSPARENT as isize };
            }
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
                return 1;
            }
            WM_SIZE => {
                invalidate(bar);
                return 0;
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let Some((top, height)) = thumb(bar, s) else { return 0 };
                SetCapture(h);
                if (top..top + height).contains(&y) {
                    s.held.set(Some((y - top, top - size(bar, GAP))));
                    invalidate(bar);
                } else if w & SHIFT != 0 {
                    s.held.set(Some((height / 2, top - size(bar, GAP))));
                    drag(bar, s, y);
                } else {
                    s.paging.set(Some((if y < top { -1 } else { 1 }, y)));
                    page(bar, s);
                    SetTimer(h, REPEAT, 300, None);
                }
                return 0;
            }
            WM_TIMER if w == REPEAT => {
                page(bar, s);
                SetTimer(h, REPEAT, 50, None);
                return 0;
            }
            WM_MOUSEMOVE => {
                if !s.hot.replace(true) {
                    let mut leave = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut leave);
                    invalidate(bar);
                }
                if s.held.get().is_some() {
                    drag(bar, s, y);
                } else if let Some((way, _)) = s.paging.get() {
                    s.paging.set(Some((way, y)));
                }
                return 0;
            }
            WM_MOUSELEAVE => {
                s.hot.set(false);
                invalidate(bar);
                return 0;
            }
            WM_LBUTTONUP => {
                ReleaseCapture();
                return 0;
            }
            WM_CAPTURECHANGED => {
                KillTimer(h, REPEAT);
                s.held.set(None);
                s.paging.set(None);
                invalidate(bar);
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => return msg(neighbor(bar, -FROM_EDITOR), m, w, l),
            // The control's own menu would move only the bar.
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK => return 0,
            WM_NCDESTROY => {
                RemoveWindowSubclass(h, Some(proc), id);
                drop(Box::from_raw(data as *mut State));
            }
            _ => {}
        }
        DefSubclassProc(h, m, w, l)
    }
}
