//! What lies above all windows: the sidebar's line at its edge and, during a
//! drag, the pictures. Moving them changes only offsets in the compositor, so
//! their pixels cannot be copied into a sibling HWND.
use super::Place;
use crate::win::{H, hwnd};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HMODULE, HWND, POINT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            DirectComposition::*,
            Dxgi::{Common::*, IDXGIDevice, IDXGISurface},
        },
    },
    core::{IUnknown, Interface, Result},
};

/// The sidebar's edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Line {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub color: u32,
}
/// Brings pictures to the graphics card, on any thread. That takes longer than
/// a refresh at times, and an edge that moves cannot wait for it.
#[derive(Clone)]
pub(super) struct Painter(ID3D11Device);
/// A picture on the graphics card.
pub(super) struct Picture {
    texture: ID3D11Texture2D,
    width: i32,
    height: i32,
}
// Direct3D's device and what it has made belong to no thread. Only its context does.
unsafe impl Send for Painter {}
unsafe impl Send for Picture {}
impl Painter {
    /// A copy of these pixels, of which `stride` make a row.
    pub(super) fn picture(&self, pixels: *const u32, stride: i32, width: i32, height: i32) -> Result<Picture> {
        let about = D3D11_TEXTURE2D_DESC {
            Width: width as _,
            Height: height as _,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as _,
            ..Default::default()
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.cast(), SysMemPitch: (stride * 4) as _, SysMemSlicePitch: 0 };
        let mut texture = None;
        unsafe { self.0.CreateTexture2D(&about, Some(&data), Some(&mut texture))? };
        Ok(Picture { texture: texture.ok_or(E_POINTER)?, width, height })
    }
    /// One color, given as Windows' own drawing takes it.
    fn plain(&self, width: i32, height: i32, color: u32) -> Result<Picture> {
        let bgra = (color & 0xff) << 16 | color & 0xff00 | color >> 16 & 0xff;
        let pixels = vec![bgra; width as usize * height as usize];
        self.picture(pixels.as_ptr(), width, width, height)
    }
}

pub(super) struct Stage {
    pub(super) painter: Painter,
    context: ID3D11DeviceContext,
    pub(super) device: IDCompositionDevice,
    target: IDCompositionTarget,
    root: IDCompositionVisual,
    edge: IDCompositionVisual,
    line: Option<Line>,
    scene: Option<super::scene::Scene>,
    shown: bool,
}

impl Stage {
    pub(super) fn new(parent: H) -> Result<Self> {
        unsafe {
            let (mut device, mut context) = (None, None);
            // Without a graphics card, Windows composes in software. So does this.
            let mut created = Ok(());
            for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                created = D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                );
                if created.is_ok() {
                    break;
                }
            }
            created?;
            let painter = Painter(device.ok_or(E_POINTER)?);
            let dxgi: IDXGIDevice = painter.0.cast()?;
            let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = device.CreateTargetForHwnd(HWND(hwnd(parent)), true)?;
            let edge = device.CreateVisual()?;
            let root = device.CreateVisual()?;
            root.AddVisual(&edge, true, None::<&IDCompositionVisual>)?;
            Ok(Self {
                painter,
                context: context.ok_or(E_POINTER)?,
                device,
                target,
                root,
                edge,
                line: None,
                scene: None,
                shown: false,
            })
        }
    }

    pub(super) fn begin_drag(
        &mut self,
        cfg: super::Layout,
        content: super::scene::Content,
        place: Place,
    ) -> Result<()> {
        let mut scene = super::scene::Scene::new(self, cfg, content)?;
        scene.draw(place)?;
        unsafe {
            self.root.AddVisual(&scene.group, false, &self.edge)?;
            if let Some(old) = &self.scene {
                self.root.RemoveVisual(&old.group)?;
            }
            self.scene = Some(scene);
            self.attach()?;
            self.device.Commit()
        }
    }
    pub(super) fn end_drag(&mut self) -> Result<()> {
        if let Some(scene) = self.scene.take() {
            unsafe {
                self.root.RemoveVisual(&scene.group)?;
            }
            self.attach()?;
            unsafe { self.device.Commit()? };
        }
        Ok(())
    }
    /// Give parts of the scene their new pictures.
    pub(super) fn update(&self, pictures: Vec<(H, Picture)>) -> Result<()> {
        if let Some(scene) = &self.scene {
            for (pane, picture) in pictures {
                scene.update_pane(self, pane, picture)?;
            }
            unsafe { self.device.Commit()? };
        }
        Ok(())
    }

    /// Have a target while there is something to show. Returns whether that changed.
    fn attach(&mut self) -> Result<bool> {
        let wanted = self.line.is_some() || self.scene.is_some();
        if wanted == self.shown {
            return Ok(false);
        }
        unsafe {
            if wanted {
                self.target.SetRoot(&self.root)?;
            } else {
                self.target.SetRoot(None::<&IDCompositionVisual>)?;
            }
        }
        self.shown = wanted;
        Ok(true)
    }
    /// Move everything in one step.
    pub(super) fn show(&mut self, place: Place, line: Option<Line>) -> Result<()> {
        let mut changed = match &mut self.scene {
            Some(scene) => scene.draw(place)?,
            None => false,
        };
        if line != self.line {
            self.draw_line(line)?;
            changed = true;
        }
        if self.attach()? || changed {
            unsafe { self.device.Commit()? };
        }
        Ok(())
    }
    fn draw_line(&mut self, line: Option<Line>) -> Result<()> {
        let look = |line: Line| (line.width, line.height, line.color);
        unsafe {
            match line {
                None => self.edge.SetContent(None::<&IUnknown>)?,
                Some(line) => {
                    if self.line.map(look) != Some(look(line)) {
                        let picture = self.painter.plain(line.width, line.height, line.color)?;
                        self.edge.SetContent(&self.surface(&picture)?)?;
                    }
                    self.edge.SetOffsetX2(line.x as f32)?;
                    self.edge.SetOffsetY2(line.y as f32)?;
                }
            }
        }
        self.line = line;
        Ok(())
    }
    /// What the compositor can show of a picture.
    pub(super) fn surface(&self, picture: &Picture) -> Result<IDCompositionSurface> {
        unsafe {
            let surface = self.device.CreateSurface(
                picture.width as _,
                picture.height as _,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
            )?;
            let mut at = POINT::default();
            let target: IDXGISurface = surface.BeginDraw(None, &mut at)?;
            let texture = target.cast::<ID3D11Texture2D>();
            if let Ok(texture) = &texture {
                self.context.CopySubresourceRegion(texture, 0, at.x as _, at.y as _, 0, &picture.texture, 0, None);
            }
            surface.EndDraw()?;
            texture?;
            Ok(surface)
        }
    }
}
