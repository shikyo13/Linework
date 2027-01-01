//! The pictures of a drag: the texts and what stands beside them, and the
//! sidebar and the tabs while the sidebar's edge moves. They change in one
//! step with the edge. The windows below go on wrapping and scrolling, and
//! each new state is printed into its picture. Storage is bounded by the window.
use super::{Edge, Layout, Place, visual::{Painter, Picture, Stage}};
use crate::{frame, frame::sidebar_art::Art, win::*};
use std::ptr::null_mut;
use windows::{
    Win32::{
        Foundation::E_FAIL,
        Graphics::{Direct2D::Common::D2D_RECT_F, DirectComposition::*},
    },
    core::{Error, Result},
};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

const EDITORS: [i32; 2] = [700, 701];
const MAP: i32 = 750;
/// The windows that get a picture: texts, headings, the document map, the
/// divider, and the scroll bars that may stand on it. From the back to the front.
const PANES: [i32; 8] = [700, 701, 622, 623, MAP, crate::divider::ID, 710, 711];

pub(super) struct Content {
    art: Option<Art>,
    panes: Vec<Pane>,
    /// The color of a text's page, for the room its picture does not fill yet.
    ground: Option<u32>,
}
/// What an edge of a pane moves with.
#[derive(Clone, Copy)]
enum Follows {
    Sidebar,
    Split,
    Preview,
}
struct Pane {
    id: H,
    bounds: [i32; 4],
    /// The left and the right edge.
    follows: [Follows; 2],
    picture: Picture,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    doc: isize,
    first: isize,
    horiz: isize,
    caret: isize,
    anchor: isize,
    zoom: isize,
    wrap: isize,
}
impl View {
    fn read(h: H) -> Self {
        use linework_editor::sci::*;
        Self {
            doc: msg(h, SCI_GETDOCPOINTER, 0, 0),
            first: msg(h, SCI_GETFIRSTVISIBLELINE, 0, 0),
            horiz: msg(h, SCI_GETXOFFSET, 0, 0),
            caret: msg(h, SCI_GETCURRENTPOS, 0, 0),
            anchor: msg(h, SCI_GETANCHOR, 0, 0),
            zoom: msg(h, SCI_GETZOOM, 0, 0),
            wrap: msg(h, SCI_GETWRAPMODE, 0, 0),
        }
    }
}
/// A window that has a picture, as it was when that was printed.
struct Source {
    id: H,
    /// How a text draws itself outside a drag.
    technology: Option<usize>,
    view: Option<View>,
    size: (i32, i32),
    dirty: bool,
    /// Where it is printed, as large as it can become in this drag.
    canvas: Canvas,
    /// The last print of what is not a text.
    shown: Vec<u32>,
}
impl Source {
    fn print(&self) {
        unsafe {
            SendMessageW(hwnd(self.id), WM_PRINTCLIENT, self.canvas.dc as usize, PRF_CLIENT as _);
            GdiFlush();
        }
    }
    fn picture(&self, painter: &Painter) -> Result<Picture> {
        painter.picture(self.canvas.pixels, self.canvas.width, self.size.0, self.size.1)
    }
    /// Whether the print looks different from the last one.
    fn is_new(&mut self) -> bool {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let all = unsafe { std::slice::from_raw_parts(self.canvas.pixels, self.canvas.width as usize * height) };
        let now: Vec<u32> = all.chunks_exact(self.canvas.width as usize).flat_map(|row| &row[..width]).copied().collect();
        now != std::mem::replace(&mut self.shown, now.clone())
    }
}
thread_local! {static SOURCES:std::cell::RefCell<Vec<Source>>=const{std::cell::RefCell::new(Vec::new())};}

/// Print the texts and what stands beside them. The sidebar and the tabs are
/// needed only where the sidebar's own edge moves.
pub(super) fn capture(host: H, edge: Edge, side: i32, painter: &Painter) -> Content {
    use linework_editor::sci::*;
    restore_sources();
    let mut panes = Vec::new();
    let mut ground = None;
    let room = client(host).0;
    unsafe {
        let second = GetDlgItem(hwnd(host), 701);
        let mut start = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        MapWindowPoints(second, hwnd(host), &mut start, 1);
        let side_by_side = !second.is_null() && IsWindowVisible(second) != 0 && start.x > side + 2;
        for id in PANES {
            let h = GetDlgItem(hwnd(host), id);
            if h.is_null() || IsWindowVisible(h) == 0 {
                continue;
            }
            let mut r = std::mem::zeroed();
            GetClientRect(h, &mut r);
            MapWindowPoints(
                h,
                hwnd(host),
                (&mut r as *mut windows_sys::Win32::Foundation::RECT).cast(),
                2,
            );
            let (width, height) = (r.right - r.left, r.bottom - r.top);
            let mut technology = None;
            if EDITORS.contains(&id) {
                let used = msg(h as H, SCI_GETTECHNOLOGY, 0, 0) as usize;
                // A HWND render target draws to the window even when WM_PRINTCLIENT
                // supplies a DC. DirectWrite's DC target paints the same editor here.
                if used != SC_TECHNOLOGY_DEFAULT as usize && used != SC_TECHNOLOGY_DIRECTWRITEDC as usize {
                    msg(h as H, SCI_SETTECHNOLOGY, SC_TECHNOLOGY_DIRECTWRITEDC as usize, 0);
                }
                technology = Some(used);
                ground.get_or_insert(msg(h as H, SCI_STYLEGETBACK, STYLE_DEFAULT as usize, 0) as u32);
            }
            if width <= 0 || height <= 0 {
                continue;
            }
            // Only a text and its heading change their width.
            let widest = if matches!(id, 700 | 701 | 622 | 623) { room.max(width) } else { width };
            let Ok(canvas) = Canvas::new(widest, height) else { continue };
            let mut source = Source {
                id: h as H,
                view: technology.map(|_| View::read(h as H)),
                technology,
                size: (width, height),
                dirty: false,
                canvas,
                shown: Vec::new(),
            };
            source.print();
            if technology.is_none() {
                source.is_new();
            }
            let picture = source.picture(painter);
            SOURCES.with_borrow_mut(|v| v.push(source));
            let Ok(picture) = picture else { continue };
            // The second text's windows have the odd ids. A scroll bar goes with what is right of it.
            let right = if side_by_side && matches!(id, 700 | 622 | 710) { Follows::Split } else { Follows::Preview };
            let left = match id {
                710 | 711 | MAP | crate::divider::ID => right,
                701 | 623 if side_by_side => Follows::Split,
                _ => Follows::Sidebar,
            };
            panes.push(Pane {
                id: h as H,
                bounds: [r.left, r.top, r.right, r.bottom],
                follows: [left, right],
                picture,
            });
        }
    }
    Content {
        art: (edge == Edge::Sidebar).then(|| Art::read(host, side)),
        panes,
        ground,
    }
}
/// The windows that had a picture until now.
pub(super) fn restore_sources() -> Vec<H> {
    use linework_editor::sci::*;
    let sources = SOURCES.take();
    for s in &sources {
        if let Some(technology) = s.technology
            && unsafe { IsWindow(hwnd(s.id)) } != 0
            && msg(s.id, SCI_GETTECHNOLOGY, 0, 0) as usize != technology
        {
            msg(s.id, SCI_SETTECHNOLOGY, technology, 0);
        }
    }
    sources.into_iter().map(|s| s.id).collect()
}
pub(super) fn has(h: H) -> bool {
    SOURCES.with_borrow(|v| v.iter().any(|s| s.id == h))
}
pub(super) fn document_changed(h: H) {
    SOURCES.with_borrow_mut(|v| {
        if let Some(s) = v.iter_mut().find(|s| s.id == h) {
            s.dirty = true;
        }
    });
}
/// New pictures of what looks different from its last one.
pub(super) fn changed(painter: &Painter) -> Vec<(H, Picture)> {
    let ids: Vec<H> = SOURCES.with_borrow(|v| v.iter().map(|s| s.id).collect());
    // The texts come first. What stands beside them shows their place.
    ids.into_iter().filter_map(|h| updated(h, painter).map(|picture| (h, picture))).collect()
}
fn updated(h: H, painter: &Painter) -> Option<Picture> {
    // Taken out for now: a text that prints itself tells of styles it makes on the way.
    let mut source = SOURCES.with_borrow_mut(|v| v.iter().position(|s| s.id == h).map(|i| v.remove(i)))?;
    let new = renew(&mut source);
    let picture = if new { source.picture(painter).ok() } else { None };
    if source.technology.is_some() && new {
        crate::scroll_bar::follow(h);
    }
    SOURCES.with_borrow_mut(|v| v.push(source));
    picture
}
/// Print a window again if it can look different. Returns whether it does.
fn renew(s: &mut Source) -> bool {
    let editor = s.technology.is_some();
    if editor {
        msg(s.id, crate::editor_resize::FLUSH, 0, 0);
    }
    let size = client(s.id);
    let view = editor.then(|| View::read(s.id));
    // A text that is only narrower than its picture is cut off, unless its lines wrap.
    let fits = size.1 == s.size.1 && (size.0 == s.size.0 || view.is_some_and(|v| v.wrap == 0) && size.0 < s.size.0);
    if editor && !s.dirty && s.view == view && fits {
        return false;
    }
    if size.0 <= 0 || size.0 > s.canvas.width || size.1 != s.size.1 {
        return false;
    }
    (s.dirty, s.size, s.view) = (false, size, view);
    s.print();
    editor || s.is_new()
}

struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pixels: *const u32,
    width: i32,
}
impl Canvas {
    fn new(w: i32, h: i32) -> Result<Self> {
        unsafe {
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return Err(Error::from(E_FAIL));
            }
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() {
                DeleteDC(dc);
                return Err(Error::from(E_FAIL));
            }
            let old = SelectObject(dc, bmp);
            if old.is_null() || old as isize == -1 {
                DeleteObject(bmp);
                DeleteDC(dc);
                return Err(Error::from(E_FAIL));
            }
            Ok(Self {
                dc,
                bmp,
                old,
                pixels: bits.cast(),
                width: w,
            })
        }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

fn clip(visual: &IDCompositionVisual, l: i32, t: i32, r: i32, b: i32) -> Result<()> {
    unsafe {
        visual.SetClip2(&D2D_RECT_F {
            left: l as _,
            top: t as _,
            right: r.max(l) as _,
            bottom: b.max(t) as _,
        })
    }
}

// Side caps contain right-aligned controls. The filename and its highlight
// share one retained image, clipped in the same transaction as the live panes.
struct Cap {
    visual: IDCompositionVisual,
    left: i32,
}
struct Shell {
    left: IDCompositionVisual,
    top: IDCompositionVisual,
    caps: Vec<Cap>,
    max_side: i32,
    min_side: i32,
    top_right: i32,
    top_end: i32,
}
struct Ground {
    visual: IDCompositionVisual,
    height: i32,
}
pub(super) struct Scene {
    pub(super) group: IDCompositionVisual,
    ground: Option<Ground>,
    shell: Option<Shell>,
    panes: Vec<(H, IDCompositionVisual, [i32; 4], [Follows; 2])>,
    cfg: Layout,
    last: Option<Place>,
}
impl Shell {
    /// `below` is where the tabs end and the texts' part of the window begins.
    fn new(stage: &Stage, group: &IDCompositionVisual, cfg: Layout, mut art: Art, below: i32) -> Result<Self> {
        let canvas = Canvas::new(cfg.width, cfg.height)?;
        let max_side = cfg.from_pointer(cfg.width).clamp(1, cfg.width);
        let min_side = cfg.from_pointer(0).clamp(1, max_side);
        let head = cfg.px(frame::HEAD);
        let bottom = (cfg.height - cfg.px(frame::FOOT)).max(head);
        let top_end = below.min(bottom);
        let top_right = (cfg.width - cfg.px(art.tab_reserve())).max(min_side);
        let mut picture = |side, width, height| {
            art.paint(canvas.dc, cfg.width, cfg.height, cfg.dpi, side);
            unsafe { GdiFlush() };
            stage.painter.picture(canvas.pixels, canvas.width, width, height)
        };
        let side_art = picture(max_side, max_side, cfg.height)?;
        let tab_art = picture(min_side, cfg.width, top_end)?;
        let left = add(stage, group, &side_art)?;
        let mut caps = Vec::new();
        for (y, end, width) in art.caps(bottom * 96 / cfg.dpi) {
            let visual = add(stage, group, &side_art)?;
            let left = max_side - cfg.px(width);
            clip(&visual, left, cfg.px(y), max_side, cfg.px(end))?;
            caps.push(Cap { visual, left });
        }
        let top = add(stage, group, &tab_art)?;
        let fixed = add(stage, group, &tab_art)?;
        clip(&fixed, top_right, head, cfg.width, top_end)?;
        Ok(Self { left, top, caps, max_side, min_side, top_right, top_end })
    }
    fn draw(&self, c: Layout, side: i32) -> Result<()> {
        let head = c.px(frame::HEAD);
        clip(&self.left, c.px(frame::RAIL), head, side, c.height - c.px(frame::FOOT))?;
        for cap in &self.caps {
            debug_assert!(cap.left <= self.max_side);
            unsafe {
                cap.visual.SetOffsetX2((side - self.max_side) as f32)?;
            }
        }
        let tab_shift = side - self.min_side;
        unsafe {
            self.top.SetOffsetX2(tab_shift as f32)?;
        }
        clip(&self.top, self.min_side, head, self.top_right - tab_shift, self.top_end)
    }
}
/// Put a picture in front of those the group has.
fn add(stage: &Stage, group: &IDCompositionVisual, picture: &Picture) -> Result<IDCompositionVisual> {
    unsafe {
        let visual = stage.device.CreateVisual()?;
        visual.SetContent(&stage.surface(picture)?)?;
        // Below nothing is the front. Above nothing would be the back.
        group.AddVisual(&visual, false, None::<&IDCompositionVisual>)?;
        Ok(visual)
    }
}
impl Scene {
    pub(super) fn new(stage: &Stage, cfg: Layout, data: Content) -> Result<Self> {
        unsafe {
            let group = stage.device.CreateVisual()?;
            let texts_top = cfg.texts_top();
            let bottom = cfg.height - cfg.px(frame::FOOT);
            let height = bottom - texts_top;
            let ground = match data.ground {
                Some(color) if height > 0 => {
                    // As in the window, a stripe above the texts has the shell's own color.
                    let gap = data.panes.iter().map(|p| p.bounds[1]).filter(|y| *y > texts_top).min();
                    let gap = gap.map_or(0, |y| (y - texts_top).min(height)) as usize;
                    let picture = Canvas::new(cfg.width, height)?;
                    fill(picture.dc, rect(0, 0, cfg.width, height), color);
                    fill(picture.dc, rect(0, 0, cfg.width, gap as i32), colors(cfg.light).bg);
                    GdiFlush();
                    let visual = add(stage, &group, &stage.painter.picture(picture.pixels, cfg.width, cfg.width, height)?)?;
                    visual.SetOffsetY2(texts_top as f32)?;
                    Some(Ground { visual, height })
                }
                _ => None,
            };
            let shell = match data.art {
                Some(art) => {
                    // The stripe above the texts belongs to the ground, where there is one.
                    let below = if ground.is_some() { texts_top } else { cfg.px(art.top_end) };
                    Some(Shell::new(stage, &group, cfg, art, below)?)
                }
                None => None,
            };
            let mut panes = Vec::new();
            for Pane { id, bounds, follows, picture } in data.panes {
                let visual = add(stage, &group, &picture)?;
                visual.SetOffsetY2(bounds[1] as f32)?;
                panes.push((id, visual, bounds, follows));
            }
            Ok(Self { group, ground, shell, panes, cfg, last: None })
        }
    }
    pub(super) fn update_pane(&self, stage: &Stage, h: H, picture: Picture) -> Result<()> {
        if let Some((_, visual, ..)) = self.panes.iter().find(|p| p.0 == h) {
            unsafe {
                visual.SetContent(&stage.surface(&picture)?)?;
            }
        }
        Ok(())
    }
    /// Bring everything to its place. Returns whether that moved anything.
    pub(super) fn draw(&mut self, place: Place) -> Result<bool> {
        if self.last == Some(place) {
            return Ok(false);
        }
        let c = self.cfg;
        if let Some(shell) = &self.shell {
            shell.draw(c, place.side)?;
        }
        if let Some(ground) = &self.ground {
            clip(&ground.visual, place.side, 0, place.divider.unwrap_or(c.width), ground.height)?;
        }
        let delta = place.side - c.side;
        let right_delta = match (place.divider, c.place().divider) {
            (Some(now), Some(then)) => now - then,
            _ => 0,
        };
        let shift = |edge: Follows| match edge {
            Follows::Sidebar => delta,
            Follows::Split => (delta + right_delta) / 2,
            Follows::Preview => right_delta,
        };
        for (_, visual, [l, t, r, b], follows) in &self.panes {
            let x = l + shift(follows[0]);
            let right = r + shift(follows[1]);
            unsafe {
                visual.SetOffsetX2(x as f32)?;
            }
            clip(visual, 0, 0, right - x, b - t)?;
        }
        self.last = Some(place);
        Ok(true)
    }
}
