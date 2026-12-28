//! Painel dos programas em segundo plano, aberto pela seta da barra superior.
use crate::config;
use crate::gfx::{self, color, rgba, Gfx, FONT};
use crate::tray::{self, Click, Entry};
use crate::util::*;
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::{w as wide, Interface, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

const PANEL: PCWSTR = wide!("MacDockTray");
const COLS: usize = 5;
const CELL: f32 = 42.0;
/// O tamanho em que os programas entregam o ícone; maior ficaria borrado.
const ICON: f32 = 16.0;
const PAD: f32 = 10.0;
/// Linha com o nome do ícone sob o mouse.
const NAME: f32 = 24.0;

struct Panel {
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    hwnd: HWND,
    clip: RectangleClip,
    layers: [SpriteVisual; 3],
    /// Área do monitor, ponto da seta e altura onde a barra termina.
    mon: Monitor,
    at: (i32, i32),
    items: Vec<Entry>,
    hover: Option<usize>,
    /// O segundo clique de um clique duplo já foi entregue.
    double: bool,
    tracking: bool,
    previous: HWND,
}

thread_local! {
    static UI: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

pub fn register_class() {
    unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PANEL,
            ..Default::default()
        });
    }
}

/// `at`: centro da seta e base da barra superior.
pub fn toggle(mon: Monitor, at: (i32, i32)) {
    if UI.with(|u| u.try_borrow().map_or(true, |u| u.is_some())) {
        close(true);
    } else if let Err(e) = open(mon, at) {
        crate::error_box(&format!("Não foi possível abrir os programas em segundo plano.\n\n{e}"));
    }
}

pub fn close(give_back: bool) {
    let p = UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.take()));
    if let Some(p) = p {
        unsafe {
            if give_back && GetForegroundWindow() == p.hwnd && !p.previous.is_invalid() {
                let _ = SetForegroundWindow(p.previous);
            }
            let h = p.hwnd;
            drop(p);
            let _ = DestroyWindow(h);
        }
    }
}

/// A lista de ícones mudou.
pub fn refresh() {
    with(|p| {
        p.items = tray::icons();
        p.hover = p.hover.filter(|i| *i < p.items.len());
        let _ = p.draw();
    });
}

fn size(n: usize) -> (f32, f32) {
    let rows = n.div_ceil(COLS).max(1);
    (PAD * 2.0 + CELL * COLS as f32, PAD * 2.0 + CELL * rows as f32 + NAME)
}

fn cell(i: usize) -> (f32, f32) {
    (PAD + (i % COLS) as f32 * CELL, PAD + (i / COLS) as f32 * CELL)
}

fn hit(x: f32, y: f32, n: usize) -> Option<usize> {
    if x < PAD || y < PAD || x >= PAD + CELL * COLS as f32 {
        return None;
    }
    let i = ((y - PAD) / CELL) as usize * COLS + ((x - PAD) / CELL) as usize;
    (i < n).then_some(i)
}

fn open(mon: Monitor, at: (i32, i32)) -> Result<()> {
    unsafe {
        let gfx = gfx::shared()?;
        let previous = GetForegroundWindow();
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, PANEL, wide!("Programas em segundo plano"), WS_POPUP,
            0, 0, 10, 10, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None,
        )?;
        let build = || -> Result<Panel> {
            let on = TRUE;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
            let c = &gfx.compositor;
            let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
            let root = c.CreateContainerVisual()?;
            target.SetRoot(&root)?;
            let clip = c.CreateRectangleClip()?;
            root.SetClip(&clip)?;
            let r = Vector2 { X: 14.0 * mon.scale, Y: 14.0 * mon.scale };
            clip.SetTopLeftRadius(r)?;
            clip.SetTopRightRadius(r)?;
            clip.SetBottomLeftRadius(r)?;
            clip.SetBottomRightRadius(r)?;
            let layers = [c.CreateSpriteVisual()?, c.CreateSpriteVisual()?, c.CreateSpriteVisual()?];
            layers[0].SetBrush(&c.CreateHostBackdropBrush()?)?;
            for v in &layers {
                root.Children()?.InsertAtTop(v)?;
            }
            let mut p = Panel {
                _target: target, hwnd, clip, layers, mon, at, items: tray::icons(), hover: None, double: false, tracking: false, previous,
                gfx: gfx.clone(),
            };
            p.draw()?;
            Ok(p)
        };
        let p = match build() {
            Ok(p) => p,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        UI.with(|u| *u.borrow_mut() = Some(p));
        let _ = ShowWindow(hwnd, SW_SHOW);
        take_focus(hwnd);
        Ok(())
    }
}

impl Panel {
    /// Canto da janela na tela, com a seta no meio do painel sempre que couber.
    fn origin(&self) -> (i32, i32) {
        let s = self.mon.scale;
        let w = (size(self.items.len()).0 * s).round() as i32;
        let margin = (8.0 * s) as i32;
        let max = self.mon.rect.right - w - margin;
        ((self.at.0 - w / 2).min(max).max(self.mon.rect.left + margin), self.at.1 + margin * 3 / 4)
    }

    fn draw(&mut self) -> Result<()> {
        let s = self.mon.scale;
        let n = self.items.len();
        let (w, h) = ((size(n).0 * s).round(), (size(n).1 * s).round());
        let (x, y) = self.origin();
        unsafe { SetWindowPos(self.hwnd, None, x, y, w as i32, h as i32, SWP_NOZORDER | SWP_NOACTIVATE)? };
        self.clip.SetRight(w)?;
        self.clip.SetBottom(h)?;
        for v in &self.layers {
            v.SetSize(Vector2 { X: w, Y: h })?;
        }
        let dark = is_dark(config::get().theme);
        let c = if dark { color(30, 30, 34, 0.72) } else { color(240, 241, 245, 0.74) };
        self.layers[1].SetBrush(&self.gfx.compositor.CreateColorBrushWithColor(c)?)?;
        let fg = if dark { rgba(255, 255, 255, 0.95) } else { rgba(0, 0, 0, 0.88) };
        let text = match self.hover.and_then(|i| self.items.get(i)) {
            Some(e) => tray::name(e),
            None if n == 0 => "Nenhum programa".into(),
            None => String::new(),
        };
        let brush = self.gfx.surface(w, h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let solid = |c: D2D1_COLOR_F| ctx.CreateSolidColorBrush(&c, None);
            for (i, e) in self.items.iter().enumerate() {
                let (cx, cy) = cell(i);
                if self.hover == Some(i) {
                    let rect = D2D_RECT_F {
                        left: (cx + 3.0) * s, top: (cy + 3.0) * s, right: (cx + CELL - 3.0) * s, bottom: (cy + CELL - 3.0) * s,
                    };
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 8.0 * s, radiusY: 8.0 * s }, &solid(D2D1_COLOR_F { a: 0.14, ..fg })?);
                }
                if let Some(img) = &e.img {
                    let side = (ICON * s).round();
                    let gap = (CELL * s - side) / 2.0;
                    self.gfx.draw_at(ctx, img, (cx * s + gap).round(), (cy * s + gap).round(), side)?;
                }
            }
            if !text.is_empty() {
                let f = self.gfx.dwrite.CreateTextFormat(
                    &HSTRING::from(FONT), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0 * s,
                    wide!("pt-BR"),
                )?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                f.SetTrimming(
                    &DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() },
                    &self.gfx.dwrite.CreateEllipsisTrimmingSign(&f)?,
                )?;
                let t: Vec<u16> = text.encode_utf16().collect();
                let l = self.gfx.dwrite.CreateTextLayout(&t, &f, w - PAD * 2.0 * s, NAME * s)?;
                ctx.DrawTextLayout(D2D_POINT_2F { x: PAD * s, y: h - (NAME + PAD * 0.6) * s }, &l, &solid(fg)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            let frame = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, radiusX: 14.0 * s, radiusY: 14.0 * s,
            };
            ctx.DrawRoundedRectangle(&frame, &solid(D2D1_COLOR_F { a: 0.14, ..fg })?, 1.0, None);
            Ok(())
        })?;
        self.layers[2].SetBrush(&brush)
    }

    fn set_hover(&mut self, i: Option<usize>) {
        if i != self.hover {
            self.hover = i;
            let _ = self.draw();
        }
    }

    fn hit(&self, lp: LPARAM) -> Option<usize> {
        hit(lo(lp.0) as f32 / self.mon.scale, hi(lp.0) as f32 / self.mon.scale, self.items.len())
    }

    /// Ícone clicado e o lugar dele na tela.
    fn pick(&self, lp: LPARAM) -> Option<(Entry, RECT)> {
        let i = self.hit(lp)?;
        let (s, (x, y)) = (self.mon.scale, self.origin());
        let (cx, cy) = cell(i);
        let (left, top, side) = (x + (cx * s) as i32, y + (cy * s) as i32, (CELL * s) as i32);
        Some((self.items[i].clone(), RECT { left, top, right: left + side, bottom: top + side }))
    }
}

/// Entrega o clique fora do empréstimo: o programa pode tomar o foco e fechar o painel.
fn send(lp: LPARAM, c: Click) {
    if let Some((e, r)) = with(|p| p.pick(lp)).flatten() {
        tray::set_anchor(r);
        tray::click(&e, c, POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            with(|p| {
                if !p.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    p.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                p.set_hover(p.hit(lp));
            });
        }
        WM_MOUSELEAVE => {
            with(|p| {
                p.tracking = false;
                p.set_hover(None);
            });
        }
        WM_LBUTTONDBLCLK => {
            with(|p| p.double = true);
            send(lp, Click::Double);
        }
        WM_LBUTTONUP => {
            if with(|p| std::mem::take(&mut p.double)) == Some(false) {
                send(lp, Click::Left);
            }
        }
        WM_RBUTTONUP => send(lp, Click::Right),
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => close(true),
        WM_SETTINGCHANGE => refresh(),
        // Perdeu o foco. Fecha depois desta mensagem, pois a janela será destruída.
        WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => {
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_DISPLAYCHANGE => {
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_CLOSE => close(false),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells() {
        for i in 0..7 {
            let (x, y) = cell(i);
            assert_eq!(hit(x + CELL / 2.0, y + CELL / 2.0, 7), Some(i));
        }
        let (x, y) = cell(7);
        assert_eq!(hit(x + 5.0, y + 5.0, 7), None);
        assert_eq!(hit(2.0, 20.0, 7), None);
        assert_eq!(size(0), size(5));
        assert!(size(6).1 > size(5).1);
    }
}
