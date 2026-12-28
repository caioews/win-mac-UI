//! Spotlight: painel de busca aberto por atalho ou pela lupa da barra superior.
use crate::config;
use crate::gfx::{self, color, rgba, Gfx, FONT};
use crate::search::{self, Engine, Hit, WM_RESULTS};
use crate::util::*;
use crate::{apps, settings};
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::{w as wide, Interface, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

/// Janela oculta, dona do atalho de teclado.
pub const CLASS: PCWSTR = wide!("MacDockSpotlight");
const PANEL: PCWSTR = wide!("MacDockSpotlightPanel");
const T_BLINK: usize = 1;

const WIDTH: f32 = 660.0;
const FIELD: f32 = 58.0;
const ROW: f32 = 42.0;
const HEADER: f32 = 28.0;
const TEXT_X: f32 = 54.0;

struct Key {
    hwnd: HWND,
    combo: u32,
}

struct Panel {
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    hwnd: HWND,
    clip: RectangleClip,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    border: ShapeVisual,
    border_geo: CompositionRoundedRectangleGeometry,
    content: SpriteVisual,
    caret: SpriteVisual,
    s: f32,
    dark: bool,
    /// Texto em UTF-16, a mesma unidade do teclado e do DirectWrite.
    text: Vec<u16>,
    pos: usize,
    all: bool,
    scroll: f32,
    engine: Engine,
    generation: u64,
    received: u64,
    apps: Vec<Hit>,
    files: Vec<Hit>,
    files_done: bool,
    sel: usize,
    /// Enter apertado antes de a resposta chegar.
    enter: Option<bool>,
    mouse: POINT,
    previous: HWND,
    blink: bool,
}

thread_local! {
    static KEY: RefCell<Option<Key>> = const { RefCell::new(None) };
    static UI: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

pub fn register_classes() {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (name, proc) in [(CLASS, key_proc as unsafe extern "system" fn(_, _, _, _) -> _), (PANEL, panel_proc)] {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: inst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: name,
                ..Default::default()
            });
        }
    }
}

/// Registra, troca ou libera o atalho conforme a configuração.
pub fn apply() {
    let cfg = config::get();
    if !cfg.spotlight_enabled {
        return destroy();
    }
    if KEY.with(|k| k.borrow().as_ref().is_some_and(|k| k.combo == cfg.spotlight_key)) {
        return;
    }
    let first = KEY.with(|k| k.borrow().is_none());
    destroy();
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, HINSTANCE::from(inst), None,
        ) else {
            return;
        };
        let (m, name) = if cfg.spotlight_key == 1 { (MOD_CONTROL, "Ctrl+Espaço") } else { (MOD_ALT, "Alt+Espaço") };
        let own = cfg.spotlight_key == 2;
        if own {
            crate::keys::bind_spotlight(Some(hwnd));
        }
        let ok = own || RegisterHotKey(hwnd, 1, m | MOD_NOREPEAT, VK_SPACE.0 as u32).is_ok();
        KEY.with(|k| *k.borrow_mut() = Some(Key { hwnd, combo: cfg.spotlight_key }));
        if first {
            search::warm_up();
        }
        if !ok {
            crate::error_box(&format!(
                "O atalho {name} já está em uso por outro programa.\n\nEscolha outro em Ajustes > Spotlight, ou use a lupa da barra superior."
            ));
        }
    }
}

pub fn destroy() {
    close(false);
    if let Some(k) = KEY.with(|k| k.borrow_mut().take()) {
        unsafe {
            crate::keys::bind_spotlight(None);
            let _ = UnregisterHotKey(k.hwnd, 1);
            let _ = DestroyWindow(k.hwnd);
        }
    }
}

pub fn toggle() {
    if UI.with(|u| u.try_borrow().map_or(true, |u| u.is_some())) {
        close(true);
    } else if let Err(e) = open() {
        crate::error_box(&format!("Não foi possível abrir a busca.\n\n{e}"));
    }
}

fn close(give_back: bool) {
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

fn open() -> Result<()> {
    unsafe {
        let gfx = gfx::shared()?;
        let at = MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY).0 as isize;
        let mons = monitors();
        let Some(m) = mons.iter().find(|m| m.handle == at).or(mons.first()).copied() else { return Ok(()) };
        let cfg = config::get();
        let dark = is_dark(cfg.theme);
        let s = m.scale;
        let width = (WIDTH * s) as i32;
        let previous = GetForegroundWindow();
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            PANEL, wide!("Busca"), WS_POPUP,
            (m.rect.left + m.rect.right - width) / 2, m.rect.top + (m.rect.bottom - m.rect.top) * 22 / 100, width, (FIELD * s) as i32,
            None, None, HINSTANCE::from(GetModuleHandleW(None)?), None,
        )?;
        let on = TRUE;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let c = &gfx.compositor;
        let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let clip = c.CreateRectangleClip()?;
        root.SetClip(&clip)?;
        let r = Vector2 { X: 16.0 * s, Y: 16.0 * s };
        clip.SetTopLeftRadius(r)?;
        clip.SetTopRightRadius(r)?;
        clip.SetBottomLeftRadius(r)?;
        clip.SetBottomRightRadius(r)?;
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetBrush(&c.CreateColorBrushWithColor(if dark { color(30, 30, 34, 0.78) } else { color(246, 247, 250, 0.80) })?)?;
        let content = c.CreateSpriteVisual()?;
        let caret = c.CreateSpriteVisual()?;
        caret.SetBrush(&c.CreateColorBrushWithColor(color(0, 122, 255, 1.0))?)?;
        let border = c.CreateShapeVisual()?;
        let border_geo = c.CreateRoundedRectangleGeometry()?;
        border_geo.SetCornerRadius(r)?;
        let shape = c.CreateSpriteShapeWithGeometry(&border_geo)?;
        shape.SetStrokeBrush(&c.CreateColorBrushWithColor(if dark { color(255, 255, 255, 0.24) } else { color(0, 0, 0, 0.16) })?)?;
        shape.SetStrokeThickness(1.0)?;
        border.Shapes()?.Append(&shape)?;
        for v in [backdrop.cast::<Visual>()?, tint.cast()?, content.cast()?, caret.cast()?, border.cast()?] {
            root.Children()?.InsertAtTop(&v)?;
        }
        let mut p = Panel {
            _target: target, hwnd, clip, backdrop, tint, border, border_geo, content, caret, gfx, s, dark,
            text: vec![], pos: 0, all: false, scroll: 0.0, engine: Engine::start(hwnd, cfg.spotlight_files),
            generation: 0, received: 0, apps: vec![], files: vec![], files_done: true, sel: 0, enter: None,
            mouse: cursor(), previous, blink: true,
        };
        p.draw()?;
        UI.with(|u| *u.borrow_mut() = Some(p));
        let _ = ShowWindow(hwnd, SW_SHOW);
        take_focus(hwnd);
        SetTimer(hwnd, T_BLINK, GetCaretBlinkTime().clamp(200, 2000), None);
        Ok(())
    }
}

// ------------------------------------------------------------------ painel

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Header(&'static str),
    Item(usize),
    Nothing,
}

impl Panel {
    fn query(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    fn hit(&self, i: usize) -> Option<&Hit> {
        self.apps.get(i).or_else(|| self.files.get(i.checked_sub(self.apps.len())?))
    }

    fn total(&self) -> usize {
        self.apps.len() + self.files.len()
    }

    /// Linhas abaixo do campo, com posição e altura (sem escala).
    fn lines(&self) -> Vec<(Line, f32, f32)> {
        let mut v = vec![];
        let mut y = FIELD + 4.0;
        let mut put = |l: Line, h: f32| {
            v.push((l, y, h));
            y += h;
        };
        if !self.apps.is_empty() {
            put(Line::Header("Programas"), HEADER);
            (0..self.apps.len()).for_each(|i| put(Line::Item(i), ROW));
        }
        if !self.files.is_empty() {
            put(Line::Header("Arquivos"), HEADER);
            (0..self.files.len()).for_each(|i| put(Line::Item(self.apps.len() + i), ROW));
        }
        if v.is_empty() && self.files_done && self.received == self.generation && !self.query().trim().is_empty() {
            v.push((Line::Nothing, FIELD + 4.0, ROW));
        }
        v
    }

    fn draw(&mut self) -> Result<()> {
        let s = self.s;
        let lines = self.lines();
        let w = (WIDTH * s).floor();
        let h = lines.last().map_or(FIELD, |l| l.1 + l.2 + 8.0);
        let h = (h * s).ceil();
        let dark = self.dark;
        let fg = if dark { rgba(255, 255, 255, 0.95) } else { rgba(0, 0, 0, 0.88) };
        let dim = D2D1_COLOR_F { a: 0.5, ..fg };
        let format = |size: f32, bold: bool| unsafe {
            let f = self.gfx.dwrite.CreateTextFormat(
                &HSTRING::from(FONT), None,
                if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, wide!("pt-BR"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTrimming(
                &DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() },
                &self.gfx.dwrite.CreateEllipsisTrimmingSign(&f)?,
            )?;
            Ok::<_, windows::core::Error>(f)
        };
        let layout = |t: &[u16], f: &IDWriteTextFormat, max: f32, height: f32| unsafe {
            let l = self.gfx.dwrite.CreateTextLayout(t, f, max.max(1.0), height)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            Ok::<_, windows::core::Error>((l, m.widthIncludingTrailingWhitespace))
        };
        let utf16 = |t: &str| t.encode_utf16().collect::<Vec<u16>>();

        // Campo de texto, rolando quando o cursor passa da borda.
        let big = format(21.0, false)?;
        let (typed, typed_w) = layout(&self.text, &big, 20000.0, FIELD * s)?;
        let caret_x = unsafe {
            let (mut x, mut y) = (0.0, 0.0);
            let mut m = DWRITE_HIT_TEST_METRICS::default();
            typed.HitTestTextPosition(self.pos as u32, false, &mut x, &mut y, &mut m)?;
            x
        };
        let room = (WIDTH - TEXT_X - 22.0) * s;
        self.scroll = self.scroll.clamp((caret_x - room).max(0.0), caret_x.max(0.0)).min((typed_w - room).max(0.0)).max((caret_x - room).max(0.0));
        let scroll = self.scroll;
        let (name_f, head_f, small_f) = (format(14.0, false)?, format(11.5, true)?, format(12.0, false)?);

        let brush = self.gfx.surface(w, h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let ink = ctx.CreateSolidColorBrush(&fg, None)?;
            let soft = ctx.CreateSolidColorBrush(&dim, None)?;
            let white = ctx.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
            let white_soft = ctx.CreateSolidColorBrush(&rgba(255, 255, 255, 0.8), None)?;
            let accent = ctx.CreateSolidColorBrush(&rgba(0, 122, 255, 1.0), None)?;
            let text = |l: &IDWriteTextLayout, x: f32, y: f32, b: &ID2D1SolidColorBrush| {
                ctx.DrawTextLayout(D2D_POINT_2F { x, y }, l, b, D2D1_DRAW_TEXT_OPTIONS_NONE)
            };
            // Lupa
            let (cx, cy, r) = (27.0 * s, FIELD * s / 2.0 - 1.5 * s, 7.0 * s);
            ctx.DrawEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r }, &soft, 2.0 * s, None);
            ctx.DrawLine(D2D_POINT_2F { x: cx + r * 0.74, y: cy + r * 0.74 }, D2D_POINT_2F { x: cx + r * 1.7, y: cy + r * 1.7 }, &soft, 2.2 * s, None);

            let field = D2D_RECT_F { left: TEXT_X * s, top: 0.0, right: TEXT_X * s + room + 2.0, bottom: FIELD * s };
            if self.text.is_empty() {
                text(&layout(&utf16("Buscar programas e arquivos"), &big, room, FIELD * s)?.0, field.left, 0.0, &soft);
            } else {
                ctx.PushAxisAlignedClip(&field, D2D1_ANTIALIAS_MODE_ALIASED);
                if self.all {
                    let mark = ctx.CreateSolidColorBrush(&rgba(0, 122, 255, 0.35), None)?;
                    ctx.FillRectangle(&D2D_RECT_F { left: field.left - scroll, top: 15.0 * s, right: field.left - scroll + typed_w, bottom: (FIELD - 15.0) * s }, &mark);
                }
                text(&typed, field.left - scroll, 0.0, &ink);
                ctx.PopAxisAlignedClip();
            }
            if !lines.is_empty() {
                let line = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: 0.12, ..fg }, None)?;
                ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: FIELD * s, right: w, bottom: FIELD * s + 1.0 }, &line);
            }
            for (l, y, lh) in &lines {
                let (y, lh) = (y * s, lh * s);
                match l {
                    Line::Header(t) => text(&layout(&utf16(t), &head_f, w, lh)?.0, 20.0 * s, y, &soft),
                    Line::Nothing => text(&layout(&utf16("Nenhum resultado"), &name_f, w, lh)?.0, 20.0 * s, y, &soft),
                    Line::Item(i) => {
                        let Some(hit) = self.hit(*i) else { continue };
                        let on = *i == self.sel;
                        if on {
                            let r = D2D_RECT_F { left: 8.0 * s, top: y + 1.0 * s, right: w - 8.0 * s, bottom: y + lh - 1.0 * s };
                            ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0 * s, radiusY: 8.0 * s }, &accent);
                        }
                        let side = 28.0 * s;
                        if let Some(img) = &hit.icon {
                            self.gfx.draw_at(ctx, img, 18.0 * s, y + (lh - side) / 2.0, side)?;
                        }
                        let x = 56.0 * s;
                        let end = w - 20.0 * s;
                        let detail = if hit.detail.is_empty() { None } else { Some(layout(&utf16(&hit.detail), &small_f, 230.0 * s, lh)?) };
                        let dw = detail.as_ref().map_or(0.0, |d| d.1.min(230.0 * s) + 14.0 * s);
                        text(&layout(&utf16(&hit.name), &name_f, end - x - dw, lh)?.0, x, y, if on { &white } else { &ink });
                        if let Some((d, tw)) = &detail {
                            text(d, end - tw.min(230.0 * s), y, if on { &white_soft } else { &soft });
                        }
                    }
                }
            }
            Ok(())
        })?;

        let size = Vector2 { X: w, Y: h };
        self.content.SetBrush(&brush)?;
        for v in [&self.content, &self.backdrop, &self.tint] {
            v.SetSize(size)?;
        }
        self.clip.SetRight(w)?;
        self.clip.SetBottom(h)?;
        self.border.SetSize(size)?;
        self.border_geo.SetOffset(Vector2 { X: 0.5, Y: 0.5 })?;
        self.border_geo.SetSize(Vector2 { X: w - 1.0, Y: h - 1.0 })?;
        self.caret.SetSize(Vector2 { X: (1.6 * s).round().max(1.0), Y: (26.0 * s).round() })?;
        self.caret.SetOffset(Vector3 { X: (TEXT_X * s + caret_x - scroll).round(), Y: ((FIELD - 26.0) / 2.0 * s).round(), Z: 0.0 })?;
        self.blink = true;
        self.caret.SetOpacity(1.0)?;
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, 0, 0, w as i32, h as i32, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW);
        }
        Ok(())
    }

    fn redraw(&mut self) {
        let _ = self.draw();
    }

    fn changed(&mut self) {
        self.all = false;
        self.sel = 0;
        self.enter = None;
        self.generation += 1;
        self.files_done = false;
        if self.query().trim().is_empty() {
            self.apps.clear();
            self.files.clear();
            self.files_done = true;
        } else {
            self.engine.ask(self.generation, self.query());
        }
        self.redraw();
    }

    fn insert(&mut self, t: &[u16]) {
        if self.all {
            self.text.clear();
            self.pos = 0;
        }
        let t: Vec<u16> = t.iter().copied().filter(|c| *c >= 32 && *c != 127).take(200usize.saturating_sub(self.text.len())).collect();
        let n = t.len();
        self.text.splice(self.pos..self.pos, t);
        self.pos += n;
        self.changed();
    }

    /// Um caractere à esquerda ou à direita, sem partir emojis ao meio.
    fn step(&self, right: bool, word: bool) -> usize {
        let low = |i: usize| self.text.get(i).is_some_and(|c| (0xdc00..0xe000).contains(c));
        let one = |mut i: usize| {
            if right {
                i = (i + 1).min(self.text.len());
                if low(i) { i + 1 } else { i }
            } else {
                i = i.saturating_sub(1);
                if low(i) { i.saturating_sub(1) } else { i }
            }
        };
        let mut i = one(self.pos);
        if word {
            let space = |i: usize| self.text.get(i) == Some(&32);
            while i > 0 && i < self.text.len() && !(space(i - 1) && !space(i)) {
                i = one(i);
            }
        }
        i
    }

    fn erase(&mut self, to: usize) {
        if self.all {
            self.text.clear();
            self.pos = 0;
        } else {
            let (a, b) = (self.pos.min(to), self.pos.max(to));
            if a == b {
                return;
            }
            self.text.drain(a..b);
            self.pos = a;
        }
        self.changed();
    }

    fn receive(&mut self) -> Option<(Hit, bool)> {
        let r = search::take()?;
        if r.generation != self.generation {
            return None; // resposta de um texto antigo
        }
        self.received = r.generation;
        let keep = self.hit(self.sel).map(|h| h.path.clone()).filter(|_| self.sel > 0);
        self.apps = r.apps;
        if let Some(f) = r.files {
            self.files = f;
            self.files_done = true;
        }
        // A seleção acompanha o item quando a lista cresce.
        self.sel = keep.and_then(|k| (0..self.total()).find(|i| self.hit(*i).is_some_and(|h| h.path == k))).unwrap_or(0);
        self.redraw();
        if !self.apps.is_empty() || self.files_done {
            let folder = self.enter.take()?;
            return Some((self.hit(self.sel)?.clone(), folder));
        }
        None
    }

    fn row_at(&self, y: i32) -> Option<usize> {
        let y = y as f32 / self.s;
        self.lines().into_iter().find_map(|(l, top, h)| match l {
            Line::Item(i) if y >= top && y < top + h => Some(i),
            _ => None,
        })
    }
}

/// Abre o resultado, ou a pasta onde ele está.
fn run(hit: Hit, folder: bool) {
    if folder && !hit.detail.is_empty() {
        let args = w(&format!("/select,\"{}\"", hit.path));
        unsafe { ShellExecuteW(None, None, wide!("explorer.exe"), PCWSTR(args.as_ptr()), None, SW_SHOWNORMAL) };
    } else {
        apps::launch(&hit.path, "");
    }
    close(false);
}

fn clipboard() -> Vec<u16> {
    const CF_UNICODETEXT: u32 = 13;
    let mut out = vec![];
    unsafe {
        if OpenClipboard(None).is_ok() {
            if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if !p.is_null() {
                    let s = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
                    out = s.iter().copied().take_while(|c| *c != 0).take(400).map(|c| if c < 32 { 32 } else { c }).collect();
                    let _ = GlobalUnlock(g);
                }
            }
            let _ = CloseClipboard();
        }
    }
    out
}

unsafe extern "system" fn key_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => toggle(),
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn panel_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CHAR => {
            // Caracteres de controle (Enter, Esc, Ctrl+letra) são tratados em WM_KEYDOWN.
            if wp.0 >= 32 && wp.0 != 127 {
                with(|p| p.insert(&[wp.0 as u16]));
            }
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => {
                    // Primeiro Esc limpa o texto; o segundo fecha.
                    let empty = with(|p| p.text.is_empty()).unwrap_or(true);
                    if empty {
                        close(true);
                    } else {
                        with(|p| {
                            p.text.clear();
                            p.pos = 0;
                            p.changed();
                        });
                    }
                }
                VK_RETURN => {
                    let go = with(|p| {
                        let ready = p.received == p.generation && (p.files_done || !p.apps.is_empty());
                        if !ready {
                            p.enter = Some(ctrl);
                            return None;
                        }
                        p.hit(p.sel).cloned()
                    })
                    .flatten();
                    if let Some(hit) = go {
                        run(hit, ctrl);
                    }
                }
                k @ (VK_DOWN | VK_UP | VK_TAB) => {
                    let up = k == VK_UP || (k == VK_TAB && GetKeyState(VK_SHIFT.0 as i32) < 0);
                    with(|p| {
                        let n = p.total();
                        if n > 0 {
                            p.sel = if up { (p.sel + n - 1) % n } else { (p.sel + 1) % n };
                            p.redraw();
                        }
                    });
                }
                k @ (VK_LEFT | VK_RIGHT) => {
                    with(|p| {
                        p.pos = p.step(k == VK_RIGHT, ctrl);
                        p.all = false;
                        p.redraw();
                    });
                }
                k @ (VK_HOME | VK_END) => {
                    with(|p| {
                        p.pos = if k == VK_HOME { 0 } else { p.text.len() };
                        p.all = false;
                        p.redraw();
                    });
                }
                VK_BACK => {
                    with(|p| p.erase(p.step(false, ctrl)));
                }
                VK_DELETE => {
                    with(|p| p.erase(p.step(true, ctrl)));
                }
                VIRTUAL_KEY(0x41) if ctrl => {
                    with(|p| {
                        p.all = !p.text.is_empty();
                        p.pos = p.text.len();
                        p.redraw();
                    });
                }
                VIRTUAL_KEY(0x56) if ctrl => {
                    let t = clipboard();
                    with(|p| p.insert(&t));
                }
                _ => {}
            }
        }
        // Soltar o Alt do atalho não deve abrir o menu da janela.
        WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_KEYMENU as usize => {}
        WM_SYSCHAR => {}
        WM_RESULTS => {
            if let Some((hit, folder)) = with(|p| p.receive()).flatten() {
                run(hit, folder);
            }
        }
        WM_TIMER => {
            with(|p| {
                p.blink = !p.blink;
                let _ = p.caret.SetOpacity(p.blink as u8 as f32);
            });
        }
        WM_MOUSEMOVE => {
            let now = cursor();
            with(|p| {
                // O painel pode abrir ou crescer sob o mouse parado; isso não é escolha.
                if now != p.mouse {
                    p.mouse = now;
                    if let Some(i) = p.row_at(hi(lp.0)).filter(|i| *i != p.sel) {
                        p.sel = i;
                        p.redraw();
                    }
                }
            });
        }
        WM_LBUTTONUP => {
            let hit = with(|p| p.row_at(hi(lp.0)).and_then(|i| p.hit(i).cloned())).flatten();
            if let Some(hit) = hit {
                run(hit, GetKeyState(VK_CONTROL.0 as i32) < 0);
            }
        }
        WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => {
            // Clicou fora. Fecha depois desta mensagem, pois a janela será destruída.
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_CLOSE => close(false),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}
