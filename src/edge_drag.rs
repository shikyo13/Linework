//! Dragging an edge between two parts of the window: the sidebar's right edge,
//! or the divider before the preview. The grip that has the mouse then runs on
//! a thread of its own. The main thread may need several refreshes to wrap and
//! draw a text; the grip still puts the edge where the pointer is, and posts
//! the newest place to the main window, which lays everything out behind it.
//!
//! What the edge moves are pictures of the texts, above all windows. The
//! preview's page lies directly below them, so an edge that moves uncovers it
//! at once.
use crate::{events, frame, preview::{self, Beside}, win::*};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmFlush, Gdi::*},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST},
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

mod scene;
mod visual;

const READY: u32 = WM_APP + 171;
const MOVE: u32 = WM_APP + 172;
const END: u32 = WM_APP + 173;
const ACK: u32 = WM_APP + 174;
const LOST: u32 = WM_APP + 175;
const SYNC: u32 = WM_APP + 176;
const BEGIN: u32 = WM_APP + 177;
const RESTORE: u32 = WM_APP + 178;
const PANE: u32 = WM_APP + 179;
const ART: u32 = WM_APP + 180;
/// The main window gives a press on the divider to the grip: how far the strip
/// begins to the right of the pointer. Until the grip has the mouse, the main
/// window passes on what still comes to it.
const TAKE: u32 = WM_APP + 182;
const CARRY: u32 = WM_APP + 183;
const DROP: u32 = WM_APP + 184;
/// The pictures are on the screen, from this x on. The preview's page may come up below them.
const COVERED: u32 = WM_APP + 185;
/// `MK_LBUTTON` in a mouse message.
const LEFT_BUTTON: usize = 1;
/// How long the grip waits for the main thread before it goes on without pictures, in milliseconds.
const PATIENCE: u32 = 250;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Sidebar,
    Divider,
}
impl Edge {
    fn event(self, x: i32, done: bool) -> events::Event {
        match self {
            Self::Sidebar => events::Event::SideWidth(x, done),
            Self::Divider => events::Event::PreviewWidth(x, done),
        }
    }
}
/// As it travels in a message.
impl From<usize> for Edge {
    fn from(value: usize) -> Self {
        if value == Self::Divider as usize { Self::Divider } else { Self::Sidebar }
    }
}
/// Where the edges are: the sidebar's right one, and the divider's left one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    side: i32,
    divider: Option<i32>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    /// Whether the sidebar is.
    visible: bool,
    side: i32,
    width: i32,
    height: i32,
    dpi: i32,
    light: bool,
    /// Whether the bar about zero bytes is there.
    zeros: bool,
    preview: Option<Beside>,
}
impl Layout {
    fn px(self, logical: i32) -> i32 {
        (logical * self.dpi + 48) / 96
    }
    fn from_pointer(self, x: i32) -> i32 {
        let max = (self.width * 96 / self.dpi - 220).clamp(150, 900);
        (x * 96 / self.dpi).clamp(150, max) * self.dpi / 96
    }
    fn place(self) -> Place {
        Place { side: self.side, divider: self.preview.map(|p| p.divider) }
    }
    /// Where the texts' part of the window begins, below the tabs and the bar about zero bytes.
    /// Whole pixels as the windows are laid out in, which cut off what the frame's rounds.
    fn texts_top(self) -> i32 {
        let bar = if self.zeros { frame::ZERO_BAR } else { 0 };
        (frame::HEAD + frame::TABS) * self.dpi / 96 + bar * self.dpi / 96
    }
    /// The places once `edge` is at `x`. The preview may give way to the sidebar.
    fn with(self, edge: Edge, x: i32) -> Place {
        let side = if edge == Edge::Sidebar { self.from_pointer(x) } else { self.side };
        let divider = self.preview.map(|p| {
            let preferred = if edge == Edge::Divider {
                preview::width_from(self.dpi, self.width, x)
            } else {
                p.preferred
            };
            self.width - preview::width_beside(self.dpi, self.width - side, preferred)
        });
        Place { side, divider }
    }
    /// What a drag cannot change. When this does, the drag is over.
    fn fixed(self) -> (bool, i32, i32, i32, bool, Option<i32>) {
        (self.visible, self.width, self.height, self.dpi, self.light, self.preview.map(|p| p.page))
    }
}

struct Shared {
    host: AtomicIsize,
    grip: AtomicIsize,
    layout: Mutex<Option<Layout>>,
    dragging: AtomicBool,
    /// Pictures stand in for the texts.
    pictured: AtomicBool,
    pending_move: AtomicBool,
    pending_art: AtomicBool,
    latest_x: AtomicI32,
    content: Mutex<Option<scene::Content>>,
    /// New pictures of texts and what stands beside them, and what makes them.
    images: Mutex<Vec<(H, visual::Picture)>>,
    painter: Mutex<Option<visual::Painter>>,
}
impl Shared {
    fn painter(&self) -> Option<visual::Painter> {
        self.painter.lock().unwrap().clone()
    }
    fn notify(&self, id: u32, w: usize, l: isize) -> bool {
        let host = self.host.load(Ordering::Acquire);
        host != 0 && unsafe { PostMessageW(hwnd(host), id, w, l) != 0 }
    }
}
thread_local! {
    static LINK: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
    static OWNS_EDGE: Cell<bool> = const { Cell::new(false) };
}
pub(crate) fn owns_edge() -> bool {
    OWNS_EDGE.get()
}
pub(crate) fn captured() -> bool {
    LINK.with_borrow(|link| {
        link.as_ref()
            .is_some_and(|s| s.dragging.load(Ordering::Acquire))
    })
}
/// Whether pictures stand in for the texts, so that what their windows show is not seen.
pub(crate) fn pictured() -> bool {
    LINK.with_borrow(|link| {
        link.as_ref()
            .is_some_and(|s| s.pictured.load(Ordering::Acquire))
    })
}
/// Whether a picture stands in for this window.
pub(crate) fn stands_for(h: H) -> bool {
    pictured() && scene::has(h)
}
fn tell_grip(id: u32, w: usize, l: isize) -> bool {
    LINK.with_borrow(|link| {
        let grip = link.as_ref().map_or(0, |s| s.grip.load(Ordering::Acquire));
        grip != 0 && unsafe { PostMessageW(hwnd(grip), id, w, l) != 0 }
    })
}
/// Give a press on the divider to the grip: `offset` is how far the strip
/// begins to the right of the pointer. False if there is no grip.
pub(crate) fn take_divider(offset: i32) -> bool {
    tell_grip(TAKE, 0, offset as isize)
}
/// The pointer moved before the grip had the mouse.
pub(crate) fn carry(x: i32) {
    tell_grip(CARRY, 0, x as isize);
}
/// The button came up before the grip had the mouse.
pub(crate) fn drop_at(x: i32) {
    tell_grip(DROP, 0, x as isize);
}
pub(crate) fn start(host: H) {
    let shared = Arc::new(Shared {
        host: AtomicIsize::new(host),
        grip: AtomicIsize::new(0),
        layout: Mutex::new(None),
        dragging: AtomicBool::new(false),
        pictured: AtomicBool::new(false),
        pending_move: AtomicBool::new(false),
        pending_art: AtomicBool::new(false),
        latest_x: AtomicI32::new(0),
        content: Mutex::new(None),
        images: Mutex::new(Vec::new()),
        painter: Mutex::new(None),
    });
    let worker = Arc::clone(&shared);
    if std::thread::Builder::new()
        .name("Edge input".into())
        .spawn(move || run(host, worker))
        .is_ok()
    {
        LINK.replace(Some(shared));
    }
}
pub(crate) fn layout(host: H, visible: bool, side: i32, light: bool, zeros: bool, preview: Option<Beside>) {
    LINK.with_borrow(|link| {
        let Some(shared) = link else {
            return;
        };
        let (width, height) = client(host);
        let cfg = Layout {
            visible,
            side,
            width,
            height,
            dpi: dpi(host),
            light,
            zeros,
            preview,
        };
        let mut previous = shared.layout.lock().unwrap();
        if *previous == Some(cfg) {
            return;
        }
        *previous = Some(cfg);
        drop(previous);
        let grip = shared.grip.load(Ordering::Acquire);
        if grip != 0 {
            unsafe {
                PostMessageW(hwnd(grip), SYNC, 0, 0);
            }
        }
    });
}
pub(crate) fn host_message(host: H, id: u32, w: usize, l: isize) -> bool {
    if !matches!(id, READY | MOVE | END | ACK | LOST | BEGIN | COVERED | RESTORE) {
        return false;
    }
    LINK.with_borrow(|link| {
        let Some(shared) = link else {
            return;
        };
        match id {
            READY | LOST => {
                if id == LOST {
                    scene::restore_sources();
                    preview::raise(host, None);
                }
                OWNS_EDGE.set(id == READY);
                frame::rendering::reset();
                invalidate(host);
            }
            BEGIN => {
                shared.images.lock().unwrap().clear();
                if let Some(painter) = shared.painter() {
                    let content = scene::capture(host, Edge::from(w), l as i32, &painter);
                    *shared.content.lock().unwrap() = Some(content);
                }
            }
            COVERED => preview::raise(host, Some(l as i32)),
            RESTORE => {
                if !shared.dragging.load(Ordering::Acquire) {
                    scene::restore_sources();
                }
            }
            MOVE => {
                shared.pending_move.store(false, Ordering::Release);
                events::push(Edge::from(w).event(shared.latest_x.load(Ordering::Acquire), false));
            }
            END => {
                events::push(Edge::from(w & 1).event(l as i32, true));
                for ctrl in [700, 701] {
                    unsafe {
                        let ed = GetDlgItem(hwnd(host), ctrl);
                        if !ed.is_null() {
                            SendMessageW(ed, crate::editor_resize::FLUSH, 0, 0);
                        }
                    }
                }
                // App::dispatch_pending applies the final geometry before ACK.
                unsafe {
                    PostMessageW(hwnd(host), ACK, w >> 1, 0);
                }
            }
            ACK => {
                if !shared.dragging.load(Ordering::Acquire) {
                    // Below the pictures nothing was painted.
                    for h in scene::restore_sources() {
                        invalidate(h);
                    }
                    preview::raise(host, None);
                }
                unsafe {
                    RedrawWindow(
                        hwnd(host),
                        null(),
                        null_mut(),
                        RDW_UPDATENOW | RDW_ALLCHILDREN | RDW_NOERASE,
                    );
                }
                let grip = shared.grip.load(Ordering::Acquire);
                if grip != 0 {
                    unsafe {
                        PostMessageW(hwnd(grip), ACK, w, 0);
                    }
                }
            }
            _ => {}
        }
    });
    true
}
pub(crate) fn shutdown() {
    OWNS_EDGE.set(false);
    if let Some(shared) = LINK.take() {
        scene::restore_sources();
        shared.host.store(0, Ordering::Release);
        let grip = shared.grip.load(Ordering::Acquire);
        if grip != 0 {
            unsafe {
                PostMessageW(hwnd(grip), WM_CLOSE, 0, 0);
            }
        }
    }
}
pub(crate) fn editor_changed(h: H) {
    scene::document_changed(h);
}
pub(crate) fn artwork_changed() {
    LINK.with_borrow(|link| {
        if let Some(s) = link {
            if s.dragging.load(Ordering::Acquire) && !s.pending_art.swap(true, Ordering::AcqRel) {
                let grip = s.grip.load(Ordering::Acquire);
                if grip == 0 || unsafe { PostMessageW(hwnd(grip), ART, 0, 0) } == 0 {
                    s.pending_art.store(false, Ordering::Release);
                }
            }
        }
    });
}
/// Bring the pictures up to date with their windows.
pub(crate) fn update_pictures() {
    if !pictured() {
        return;
    }
    let Some(painter) = LINK.with_borrow(|link| link.as_ref().and_then(|s| s.painter())) else {
        return;
    };
    let changed = scene::changed(&painter);
    if changed.is_empty() {
        return;
    }
    let post = LINK.with_borrow(|link| {
        let Some(shared) = link else { return false };
        let mut pending = shared.images.lock().unwrap();
        let post = pending.is_empty();
        pending.retain(|(old, _)| changed.iter().all(|(new, _)| new != old));
        pending.extend(changed);
        post
    });
    if post {
        tell_grip(PANE, 0, 0);
    }
}

struct Grip {
    shared: Arc<Shared>,
    stage: RefCell<visual::Stage>,
    /// The edge that is dragged, and how far it is to the right of the pointer.
    edge: Cell<Edge>,
    offset: Cell<i32>,
    config: Cell<Option<Layout>>,
    ready: Cell<bool>,
    epoch: Cell<usize>,
    awaiting: Cell<bool>,
    // While captured, the input HWND stays put. Every queued client coordinate
    // therefore has the same origin, including when the pointer reverses.
    origin: Cell<i32>,
    last_raw: Cell<i32>,
}
impl Grip {
    fn prepare_scene(&self) {
        if !self.shared.dragging.load(Ordering::Acquire) {
            return;
        }
        let Some(cfg) = self.config.get() else {
            return;
        };
        let edge = self.edge.get();
        if !self.ask_host(BEGIN, edge as usize, cfg.side) {
            return;
        }
        let Some(content) = self.shared.content.lock().unwrap().take() else {
            return;
        };
        let place = cfg.with(edge, self.last_raw.get());
        if self.stage.borrow_mut().begin_drag(cfg, content, place).is_err() {
            return;
        }
        self.shared.pictured.store(true, Ordering::Release);
        if cfg.preview.is_some() {
            // Not before the pictures are seen: the page would cover the texts.
            unsafe { DwmFlush() };
            // The sidebar is among them while its own edge moves.
            let from = if edge == Edge::Sidebar { cfg.px(frame::RAIL) } else { cfg.side };
            self.ask_host(COVERED, 0, from);
        }
    }
    /// Have the main thread do something now. False if it is too busy.
    fn ask_host(&self, id: u32, w: usize, l: i32) -> bool {
        let host = self.shared.host.load(Ordering::Acquire);
        let mut result = 0;
        host != 0
            && unsafe {
                SendMessageTimeoutW(hwnd(host), id, w, l as _, SMTO_ABORTIFHUNG, PATIENCE, &mut result)
            } != 0
    }
    /// Show the edges at `place`, and tell the page how much of it they cover.
    fn show(&self, place: Place, cfg: Layout) -> bool {
        let top = cfg.px(frame::HEAD);
        let thickness = cfg.px(1).max(1);
        let line = cfg.visible.then(|| visual::Line {
            x: place.side - thickness,
            y: top,
            width: thickness,
            height: (cfg.height - cfg.px(frame::FOOT) - top).max(1),
            color: colors(cfg.light).line,
        });
        if let (Some(divider), Some(beside)) = (place.divider, cfg.preview) {
            preview::cover_live(divider + beside.strip - beside.page);
        }
        self.stage.borrow_mut().show(place, line).is_ok()
    }
    fn sync(&self, h: HWND) -> bool {
        let Some(cfg) = *self.shared.layout.lock().unwrap() else {
            return true;
        };
        let old = self.config.replace(Some(cfg));
        let too_low = cfg.height <= cfg.px(frame::HEAD + frame::FOOT);
        if self.shared.dragging.load(Ordering::Acquire)
            && (too_low || old.is_some_and(|old| old.fixed() != cfg.fixed()))
        {
            unsafe {
                ReleaseCapture();
            }
        }
        if self.shared.dragging.load(Ordering::Acquire) || self.awaiting.get() {
            return self.show(cfg.with(self.edge.get(), self.last_raw.get()), cfg);
        }
        if !cfg.visible || too_low {
            unsafe {
                ShowWindow(h, SW_HIDE);
            }
            return self.stage.borrow_mut().show(cfg.place(), None).is_ok();
        }
        let pad = cfg.px(5).max(1);
        let x = cfg.side - pad;
        self.origin.set(x);
        unsafe {
            SetWindowPos(
                h,
                HWND_TOP,
                x,
                cfg.px(frame::HEAD),
                2 * pad + 1,
                (cfg.height - cfg.px(frame::HEAD + frame::FOOT)).max(1),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        if !self.show(cfg.place(), cfg) {
            return false;
        }
        if !self.ready.replace(true) {
            self.shared.notify(READY, 0, 0);
        }
        true
    }
    fn movement(&self, raw: i32) -> bool {
        let Some(cfg) = self.config.get() else {
            return false;
        };
        self.last_raw.set(raw);
        self.shared.latest_x.store(raw, Ordering::Release);
        if !self.shared.pending_move.swap(true, Ordering::AcqRel)
            && !self.shared.notify(MOVE, self.edge.get() as usize, 0)
        {
            self.shared.pending_move.store(false, Ordering::Release);
        }
        self.show(cfg.with(self.edge.get(), raw), cfg)
    }
    /// Take the mouse. `offset` is how far the edge is to the right of the pointer.
    fn begin(&self, h: HWND, edge: Edge, offset: i32) {
        let Some(cfg) = self.config.get() else { return };
        let start = match edge {
            Edge::Sidebar => Some(cfg.side),
            Edge::Divider => cfg.preview.map(|p| p.divider),
        };
        let Some(start) = start else { return };
        self.epoch.set(self.epoch.get().wrapping_add(1));
        self.awaiting.set(false);
        self.edge.set(edge);
        self.offset.set(offset);
        self.last_raw.set(start);
        unsafe {
            if !cfg.visible {
                // Without the sidebar the grip is hidden, and a hidden window cannot hold the mouse.
                self.origin.set(0);
                SetWindowPos(h, HWND_TOP, 0, cfg.px(frame::HEAD), 1, 1, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
            SetCapture(h);
            self.shared.dragging.store(GetCapture() == h, Ordering::Release);
        }
        self.prepare_scene();
    }
    /// The button came up with the edge at `x`.
    fn end(&self, x: i32) {
        if let Some(cfg) = self.config.get() {
            self.show(cfg.with(self.edge.get(), x), cfg);
        }
        self.finish(x);
        unsafe {
            ReleaseCapture();
        }
    }
    fn finish(&self, x: i32) {
        if self.shared.dragging.swap(false, Ordering::AcqRel) {
            self.last_raw.set(x);
            self.awaiting.set(true);
            self.shared.latest_x.store(x, Ordering::Release);
            self.shared.notify(END, self.epoch.get() << 1 | self.edge.get() as usize, x as _);
        }
    }
}

fn run(host: H, shared: Arc<Shared>) {
    unsafe {
        // It does next to nothing, but at every refresh, also while other programs keep the computer busy.
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let co = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as _);
        if co < 0 {
            return;
        }
        let run = || {
            let Ok(stage) = visual::Stage::new(host) else {
                return;
            };
            if shared.host.load(Ordering::Acquire) == 0
                || register("LineworkSidebarGrip", Some(proc)).is_err()
            {
                return;
            }
            *shared.painter.lock().unwrap() = Some(stage.painter.clone());
            let grip = Grip {
                shared: Arc::clone(&shared),
                stage: RefCell::new(stage),
                edge: Cell::new(Edge::Sidebar),
                offset: Cell::new(0),
                config: Cell::new(None),
                ready: Cell::new(false),
                epoch: Cell::new(0),
                awaiting: Cell::new(false),
                origin: Cell::new(0),
                last_raw: Cell::new(0),
            };
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                wide("LineworkSidebarGrip").as_ptr(),
                wide("Resize sidebar").as_ptr(),
                WS_CHILD,
                0,
                0,
                0,
                0,
                hwnd(host),
                765usize as _,
                module() as _,
                (&grip as *const Grip).cast(),
            );
            if h.is_null() {
                return;
            }
            // One alpha step supplies a hit area without a second visible rule.
            if SetLayeredWindowAttributes(h, 0, 1, LWA_ALPHA) == 0 {
                DestroyWindow(h);
                return;
            }
            shared.grip.store(h as H, Ordering::Release);
            if shared.host.load(Ordering::Acquire) == 0 || !grip.sync(h) {
                DestroyWindow(h);
            }
            let mut m: MSG = std::mem::zeroed();
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            if IsWindow(h) != 0 {
                DestroyWindow(h);
            }
            shared.grip.store(0, Ordering::Release);
            if grip.ready.get() {
                shared.notify(LOST, 0, 0);
            }
        };
        run();
        CoUninitialize();
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    unsafe {
        if m == WM_NCCREATE {
            SetWindowLongPtrW(
                h,
                GWLP_USERDATA,
                (*(l as *const CREATESTRUCTW)).lpCreateParams as isize,
            );
        }
        let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *const Grip;
        let Some(grip) = ptr.as_ref() else {
            return DefWindowProcW(h, m, w, l);
        };
        let dragging = grip.shared.dragging.load(Ordering::Acquire);
        let pointer = || grip.origin.get() + l as i16 as i32;
        match m {
            ART => {
                grip.shared.pending_art.store(false, Ordering::Release);
                grip.prepare_scene();
            }
            PANE => {
                let pending = std::mem::take(&mut *grip.shared.images.lock().unwrap());
                if grip.stage.borrow().update(pending).is_err() {
                    DestroyWindow(h);
                }
            }
            SYNC => {
                if !grip.sync(h) {
                    DestroyWindow(h);
                }
            }
            ACK => {
                if grip.epoch.get() & (usize::MAX >> 1) == w {
                    if grip.shared.pictured.load(Ordering::Acquire) {
                        // The page is drawn in another process, and leaves the room
                        // of the texts a little later than its window. Until then
                        // the pictures stay.
                        DwmFlush();
                        DwmFlush();
                    }
                    let _ = grip.stage.borrow_mut().end_drag();
                    grip.shared.pictured.store(false, Ordering::Release);
                    grip.shared.notify(RESTORE, 0, 0);
                    grip.awaiting.set(false);
                    if !grip.sync(h) {
                        DestroyWindow(h);
                    }
                }
            }
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(null_mut(), IDC_SIZEWE));
                return 1;
            }
            WM_LBUTTONDOWN => {
                let side = grip.config.get().map_or(0, |c| c.side);
                grip.begin(h, Edge::Sidebar, side - pointer());
            }
            TAKE => grip.begin(h, Edge::Divider, l as i32),
            // The button came up where nobody was told.
            WM_MOUSEMOVE if dragging && w & LEFT_BUTTON == 0 => grip.end(grip.last_raw.get()),
            WM_MOUSEMOVE | CARRY if dragging => {
                // `CARRY` comes with the main window's own coordinates.
                let at = if m == CARRY { l as i32 } else { pointer() };
                if !grip.movement(at + grip.offset.get()) {
                    DestroyWindow(h);
                }
            }
            WM_LBUTTONUP | DROP if dragging => {
                let at = if m == DROP { l as i32 } else { pointer() };
                grip.end(at + grip.offset.get());
            }
            WM_CAPTURECHANGED => grip.finish(grip.last_raw.get()),
            WM_CANCELMODE => {
                if GetCapture() == h {
                    ReleaseCapture();
                }
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let dc = BeginPaint(h, &mut ps);
                FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH) as _);
                EndPaint(h, &ps);
            }
            WM_ERASEBKGND => return 1,
            WM_NCDESTROY => {
                grip.finish(grip.last_raw.get());
                SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                PostQuitMessage(0);
                return DefWindowProcW(h, m, w, l);
            }
            _ => return DefWindowProcW(h, m, w, l),
        }
        0
    }
}
