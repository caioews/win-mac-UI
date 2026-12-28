//! Composição na GPU (Windows.UI.Composition) e desenho em superfícies (Direct2D).
use crate::apps::{self, Img};
use crate::util::w;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use windows::core::{Interface, Result};
use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Composition::*;
use windows::UI::Composition::*;
use windows::UI::Color;

pub const FONT: &str = "Segoe UI Variable Text";

pub fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

pub fn color(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { A: (a.clamp(0.0, 1.0) * 255.0) as u8, R: r, G: g, B: b }
}

pub struct Gfx {
    pub compositor: Compositor,
    d3d: ID3D11Device,
    pub factory: ID2D1Factory1,
    device: CompositionGraphicsDevice,
    pub dwrite: IDWriteFactory,
}

/// A dock e a barra usam o mesmo dispositivo da GPU, para gastar menos memória.
pub fn shared() -> Result<Rc<Gfx>> {
    thread_local! {
        static SHARED: RefCell<Weak<Gfx>> = const { RefCell::new(Weak::new()) };
    }
    SHARED.with(|s| {
        if let Some(g) = s.borrow().upgrade() {
            return Ok(g);
        }
        let g = Rc::new(Gfx::new()?);
        *s.borrow_mut() = Rc::downgrade(&g);
        Ok(g)
    })
}

impl Gfx {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut d3d = None;
            let mut last = Ok(());
            for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                last = D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                );
                if last.is_ok() {
                    break;
                }
            }
            last?;
            let d3d = d3d.unwrap();
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = factory.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
            let compositor = Compositor::new()?;
            let device = compositor.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)?;
            let dwrite = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { compositor, d3d, factory, device, dwrite })
        }
    }

    /// Driver reiniciado ou GPU trocada: a dock precisa ser recriada.
    pub fn lost(&self) -> bool {
        unsafe { self.d3d.GetDeviceRemovedReason().is_err() }
    }

    pub fn surface(
        &self,
        width: f32,
        height: f32,
        draw: impl FnOnce(&ID2D1DeviceContext) -> Result<()>,
    ) -> Result<CompositionSurfaceBrush> {
        let s = self.device.CreateDrawingSurface(
            Size { Width: width.ceil(), Height: height.ceil() },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let interop: ICompositionDrawingSurfaceInterop = s.cast()?;
        unsafe {
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&rgba(0, 0, 0, 0.0)));
            let r = draw(&ctx);
            interop.EndDraw()?;
            r?;
        }
        let brush = self.compositor.CreateSurfaceBrushWithSurface(&s)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        Ok(brush)
    }

    pub fn dot(&self, px: f32, c: D2D1_COLOR_F) -> Result<CompositionSurfaceBrush> {
        self.surface(px, px, |ctx| unsafe {
            let b = ctx.CreateSolidColorBrush(&c, None)?;
            let r = px / 2.0;
            ctx.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: r, y: r }, radiusX: r - 0.5, radiusY: r - 0.5 },
                &b,
            );
            Ok(())
        })
    }

    /// Balão com o nome do programa. Devolve também o tamanho.
    pub fn label(&self, text: &str, scale: f32, dark: bool) -> Result<(CompositionSurfaceBrush, Vector2)> {
        unsafe {
            let fmt = self.dwrite.CreateTextFormat(
                &windows::core::HSTRING::from(FONT),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13.0 * scale,
                windows::core::w!("pt-BR"),
            )?;
            let t = w(text);
            let layout = self.dwrite.CreateTextLayout(&t[..t.len() - 1], &fmt, 600.0 * scale, 60.0 * scale)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let (px, py) = (12.0 * scale, 5.0 * scale);
            let (lw, lh) = ((m.width + px * 2.0).ceil(), (m.height + py * 2.0).ceil());
            let (bg, fg, line) = if dark {
                (rgba(44, 44, 46, 0.94), rgba(255, 255, 255, 0.95), rgba(255, 255, 255, 0.16))
            } else {
                (rgba(246, 246, 248, 0.95), rgba(0, 0, 0, 0.88), rgba(0, 0, 0, 0.12))
            };
            let brush = self.surface(lw, lh, |ctx| {
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: 0.5, top: 0.5, right: lw - 0.5, bottom: lh - 0.5 },
                    radiusX: 7.0 * scale,
                    radiusY: 7.0 * scale,
                };
                ctx.FillRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&bg, None)?);
                ctx.DrawRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&line, None)?, 1.0, None);
                // Texto em tons de cinza: ClearType não funciona sobre fundo transparente.
                ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                ctx.DrawTextLayout(
                    D2D_POINT_2F { x: px, y: py },
                    &layout,
                    &ctx.CreateSolidColorBrush(&fg, None)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                Ok(())
            })?;
            Ok((brush, Vector2 { X: lw, Y: lh }))
        }
    }

    /// Superelipse: o quadrado de cantos suaves dos ícones do macOS.
    fn squircle(&self, x: f32, y: f32, side: f32) -> Result<ID2D1PathGeometry1> {
        unsafe {
            let g = self.factory.CreatePathGeometry()?;
            let sink = g.Open()?;
            let r = side / 2.0;
            let pt = |i: usize| {
                let a = i as f32 / 128.0 * std::f32::consts::TAU;
                let f = |v: f32| v.signum() * v.abs().powf(2.0 / 5.0);
                D2D_POINT_2F { x: x + r + r * f(a.cos()), y: y + r + r * f(a.sin()) }
            };
            sink.BeginFigure(pt(0), D2D1_FIGURE_BEGIN_FILLED);
            for i in 1..128 {
                sink.AddLine(pt(i));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(g)
        }
    }

    fn gradient(&self, ctx: &ID2D1DeviceContext, px: f32, top: D2D1_COLOR_F, bottom: D2D1_COLOR_F) -> Result<ID2D1LinearGradientBrush> {
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: top },
                D2D1_GRADIENT_STOP { position: 1.0, color: bottom },
            ];
            let rt: &ID2D1RenderTarget = ctx;
            let col = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            ctx.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                    endPoint: D2D_POINT_2F { x: 0.0, y: px },
                },
                None,
                &col,
            )
        }
    }

    pub fn icon(&self, path: &str, px: f32, tile: bool) -> Result<CompositionSurfaceBrush> {
        let img = apps::icon(path);
        self.surface(px, px, |ctx| match (&img, path) {
            (Some(i), _) => self.draw_image(ctx, i, px, tile && path != apps::TRASH),
            (None, apps::LAUNCHPAD) => self.draw_launchpad(ctx, px),
            (None, apps::SETTINGS) => self.draw_settings(ctx, px),
            (None, _) => self.draw_unknown(ctx, px),
        })
    }

    /// Imagem no tamanho original.
    pub fn picture(&self, img: &Img) -> Result<CompositionSurfaceBrush> {
        self.surface(img.w as f32, img.h as f32, |ctx| unsafe {
            ctx.DrawBitmap(&bitmap(ctx, img)?, None, 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
            Ok(())
        })
    }

    /// Imagem simples dentro de um quadrado, sem moldura.
    pub fn draw_at(&self, ctx: &ID2D1DeviceContext, img: &Img, x: f32, y: f32, side: f32) -> Result<()> {
        unsafe {
            let bmp = bitmap(ctx, img)?;
            let k = side / img.w.max(img.h) as f32;
            let (w, h) = (img.w as f32 * k, img.h as f32 * k);
            let (x, y) = (x + (side - w) / 2.0, y + (side - h) / 2.0);
            let r = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            ctx.DrawBitmap(&bmp, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            Ok(())
        }
    }

    fn draw_image(&self, ctx: &ID2D1DeviceContext, img: &Img, px: f32, tile: bool) -> Result<()> {
        unsafe {
            let bmp = bitmap(ctx, img)?;
            let inset = px * 0.04;
            let side = px - inset * 2.0;
            let place = |frac: f32| {
                let k = side * frac / img.w.max(img.h) as f32;
                let (iw, ih) = (img.w as f32 * k, img.h as f32 * k);
                let (x, y) = ((px - iw) / 2.0, (px - ih) / 2.0);
                D2D_RECT_F { left: x, top: y, right: x + iw, bottom: y + ih }
            };
            let draw = |r: D2D_RECT_F| {
                ctx.DrawBitmap(&bmp, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None)
            };
            if img.custom || !tile {
                draw(place(1.0));
                return Ok(());
            }
            let shape = self.squircle(inset, inset, side)?;
            if apps::is_full(img) {
                let params = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 },
                    geometricMask: std::mem::ManuallyDrop::new(Some(shape.cast()?)),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    ..Default::default()
                };
                ctx.PushLayer(&params, None);
                draw(place(1.0));
                ctx.PopLayer();
                std::mem::ManuallyDrop::into_inner(params.geometricMask);
            } else {
                let g = self.gradient(ctx, px, rgba(255, 255, 255, 1.0), rgba(226, 228, 233, 1.0))?;
                ctx.FillGeometry(&shape, &g, None);
                draw(place(0.72));
            }
            let line = ctx.CreateSolidColorBrush(&rgba(0, 0, 0, 0.10), None)?;
            ctx.DrawGeometry(&shape, &line, (px / 128.0).max(0.7), None);
            Ok(())
        }
    }

    fn draw_launchpad(&self, ctx: &ID2D1DeviceContext, px: f32) -> Result<()> {
        unsafe {
            let inset = px * 0.04;
            let side = px - inset * 2.0;
            let g = self.gradient(ctx, px, rgba(238, 240, 245, 1.0), rgba(196, 201, 212, 1.0))?;
            ctx.FillGeometry(&self.squircle(inset, inset, side)?, &g, None);
            let colors = [
                (255, 95, 87), (255, 159, 10), (255, 204, 0),
                (52, 199, 89), (0, 199, 190), (50, 173, 230),
                (0, 122, 255), (88, 86, 214), (255, 45, 85),
            ];
            let cell = side * 0.19;
            let gap = side * 0.065;
            let start = (px - cell * 3.0 - gap * 2.0) / 2.0;
            for (i, (r, gr, b)) in colors.into_iter().enumerate() {
                let x = start + (i % 3) as f32 * (cell + gap);
                let y = start + (i / 3) as f32 * (cell + gap);
                ctx.FillGeometry(&self.squircle(x, y, cell)?, &ctx.CreateSolidColorBrush(&rgba(r, gr, b, 1.0), None)?, None);
            }
            Ok(())
        }
    }

    fn draw_settings(&self, ctx: &ID2D1DeviceContext, px: f32) -> Result<()> {
        unsafe {
            let inset = px * 0.04;
            let side = px - inset * 2.0;
            let g = self.gradient(ctx, px, rgba(142, 142, 150, 1.0), rgba(84, 84, 92, 1.0))?;
            ctx.FillGeometry(&self.squircle(inset, inset, side)?, &g, None);
            let light = ctx.CreateSolidColorBrush(&rgba(240, 240, 244, 1.0), None)?;
            // Três controles deslizantes.
            for (i, pos) in [0.32f32, 0.68, 0.45].into_iter().enumerate() {
                let y = px * (0.31 + 0.19 * i as f32);
                let (x0, x1) = (px * 0.24, px * 0.76);
                let h = px * 0.022;
                ctx.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x0, top: y - h, right: x1, bottom: y + h }, radiusX: h, radiusY: h },
                    &light,
                );
                let r = px * 0.062;
                ctx.FillEllipse(
                    &D2D1_ELLIPSE { point: D2D_POINT_2F { x: x0 + (x1 - x0) * pos, y }, radiusX: r, radiusY: r },
                    &light,
                );
            }
            Ok(())
        }
    }

    fn draw_unknown(&self, ctx: &ID2D1DeviceContext, px: f32) -> Result<()> {
        unsafe {
            let inset = px * 0.04;
            let g = self.gradient(ctx, px, rgba(190, 194, 202, 1.0), rgba(140, 145, 156, 1.0))?;
            ctx.FillGeometry(&self.squircle(inset, inset, px - inset * 2.0)?, &g, None);
            Ok(())
        }
    }
}

fn bitmap(ctx: &ID2D1DeviceContext, img: &Img) -> Result<ID2D1Bitmap1> {
    unsafe {
        ctx.CreateBitmap(
            D2D_SIZE_U { width: img.w, height: img.h },
            Some(img.px.as_ptr() as *const _),
            img.w * 4,
            &D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            },
        )
    }
}
