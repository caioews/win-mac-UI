//! Botões vermelho, amarelo e verde sobre os botões originais de cada janela.
//!
//! Nada é injetado nos programas: uma janelinha acompanha cada janela, logo acima dela, e cobre os
//! botões originais. Se o mac-dock fechar, os originais estão lá, intactos.
use crate::config::{self, Config};
use crate::util::*;
use crate::{apps, settings};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::core::{w as wide, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Janela oculta que recebe os temporizadores e os comandos externos.
pub const CLASS: PCWSTR = wide!("MacDockButtons");
const OVERLAY: PCWSTR = wide!("MacDockButtonsOverlay");

const T_SYNC: usize = 1;
const T_SETTLE: usize = 2;
const T_TICK: usize = 3;

/// Espera as animações de abrir, maximizar e restaurar do Windows antes de aparecer.
const ANIMATION: Duration = Duration::from_millis(220);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Btn {
    Minimize,
    Maximize,
    Close,
}

/// Área dos botões originais, medida a partir do canto superior direito da janela.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area {
    pub right: i32,
    pub top: i32,
    pub w: i32,
    pub h: i32,
    pub min_max: bool,
}

/// O que muda a posição dos botões dentro da janela.
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    zoomed: bool,
    dpi: u32,
    style: u32,
}

#[derive(Clone, PartialEq)]
struct Look {
    w: i32,
    h: i32,
    scale: f32,
    column: Vec<u32>,
    active: bool,
    hover: bool,
    pressed: Option<Btn>,
    min: Option<bool>,
    max: Option<bool>,
    round: bool,
}

struct Overlay {
    hwnd: HWND,
    shape: Option<Shape>,
    area: Option<Area>,
    tries: u8,
    ready: Instant,
    visible: bool,
    hover: bool,
    pressed: Option<Btn>,
    tracking: bool,
    column: Vec<u32>,
    look: Option<Look>,
}

struct Manager {
    hwnd: HWND,
    cfg: Config,
    hooks: Vec<HWINEVENTHOOK>,
    /// Aviso de movimento por processo. Um aviso global dispararia a cada passo do cursor.
    movement: HashMap<u32, HWINEVENTHOOK>,
    windows: HashMap<isize, Overlay>,
    /// Nome do executável por (janela, processo).
    exes: HashMap<(isize, u32), String>,
}

thread_local! {
    static MANAGER: RefCell<Option<Manager>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Manager) -> R) -> Option<R> {
    MANAGER.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.as_mut().map(f)))
}

pub fn register_classes() {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (name, proc) in [(CLASS, manager_proc as unsafe extern "system" fn(_, _, _, _) -> _), (OVERLAY, overlay_proc)] {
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

pub fn apply() {
    let cfg = config::get();
    if !cfg.buttons_enabled {
        return destroy();
    }
    if MANAGER.with(|m| m.borrow().is_some()) {
        with(|m| {
            if m.cfg != cfg {
                m.cfg = cfg;
                m.sync(false);
            }
        });
        return;
    }
    match Manager::new(cfg) {
        Ok(m) => {
            MANAGER.with(|c| *c.borrow_mut() = Some(m));
            with(|m| m.sync(false));
        }
        Err(e) => crate::error_box(&format!("Não foi possível criar os botões das janelas.\n\n{e}")),
    }
}

pub fn destroy() {
    let old = MANAGER.with(|m| m.borrow_mut().take());
    drop(old);
}

/// Liga ou desliga os botões em um programa.
pub fn toggle_exception(exe: &str) {
    config::update(|c| {
        if let Some(i) = c.buttons_except.iter().position(|e| e.eq_ignore_ascii_case(exe)) {
            c.buttons_except.remove(i);
        } else {
            c.buttons_except.push(exe.to_lowercase());
        }
    });
    config::save();
    crate::apply();
}

/// Janelinha dos botões coloridos desta janela, se estiver visível.
pub fn overlay_of(h: HWND) -> Option<HWND> {
    with(|m| m.windows.get(&(h.0 as isize)).filter(|o| o.visible).map(|o| o.hwnd)).flatten()
}

/// Põe os botões já, sem esperar a conferência. `false` = ainda não apareceram.
pub fn show_now(h: HWND) -> bool {
    with(|m| {
        if !m.wanted(h) {
            return true;
        }
        if !m.windows.contains_key(&(h.0 as isize)) {
            m.create(h);
        }
        // A espera é para a animação do Windows, que aqui não acontece.
        if let Some(o) = m.windows.get_mut(&(h.0 as isize)) {
            o.ready = Instant::now();
        }
        m.update(h, true);
        m.windows.get(&(h.0 as isize)).is_none_or(|o| o.visible)
    })
    .unwrap_or(true)
}

pub fn is_exception(cfg: &Config, exe: &str) -> bool {
    cfg.buttons_except.iter().any(|e| e.eq_ignore_ascii_case(exe))
}

// ------------------------------------------------------------------ medição

fn frame_of(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).ok()? };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

fn window_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r).ok()? };
    Some(r)
}

/// Pergunta à janela o que há em cada ponto do canto superior direito.
pub fn detect(h: HWND, dpi: u32, zoomed: bool) -> Option<Area> {
    let s = dpi as f32 / 96.0;
    let wr = window_rect(h)?;
    let fr = frame_of(h)?;
    // Maximizada, a janela passa alguns pixels da tela; essa sobra não é visível.
    let top = if zoomed {
        let mut p = POINT::default();
        unsafe {
            let _ = ClientToScreen(h, &mut p);
            let m = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(m, &mut mi);
            fr.top.max(mi.rcWork.top)
        }
    } else {
        fr.top
    };
    let right = fr.right;
    // Barra de título desenhada pelo Windows: ele mesmo informa a área dos botões. (As respostas ao
    // WM_NCHITTEST, usadas abaixo, seguem medidas antigas nesse caso.)
    let mut client = POINT::default();
    unsafe {
        let _ = ClientToScreen(h, &mut client);
    }
    if client.y - top >= (20.0 * s) as i32 {
        let mut b = RECT::default();
        unsafe { DwmGetWindowAttribute(h, DWMWA_CAPTION_BUTTON_BOUNDS, &mut b as *mut _ as *mut _, size_of::<RECT>() as u32).ok()? };
        let edge = if zoomed { 0 } else { 1 };
        let (x0, x1) = (wr.left + b.left, (wr.left + b.right).min(right - edge));
        let (y0, y1) = ((wr.top + b.top).max(top + edge), (wr.top + b.bottom).min(client.y));
        let ok = x1 - x0 >= (18.0 * s) as i32 && y1 - y0 >= (14.0 * s) as i32;
        let min_max = style_of(h) & (WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0 != 0;
        return ok.then_some(Area { right: wr.right - x1, top: y0 - wr.top, w: x1 - x0, h: y1 - y0, min_max });
    }
    let ask = |x: i32, y: i32| -> Option<u32> {
        let mut r = 0usize;
        let l = LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as i32 as isize);
        let ok = unsafe { SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), l, SMTO_ABORTIFHUNG, 60, Some(&mut r)) };
        (ok.0 != 0).then_some(r as u32)
    };
    let is_button = |c: u32| matches!(c, HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTHELP);
    let y = top + (12.0 * s) as i32;
    let step = (2.0 * s).max(1.0) as i32;

    let mut x = right - 1;
    let mut first = None;
    let mut last = 0;
    let mut min_max = false;
    let mut close = None;
    while x > right - (240.0 * s) as i32 {
        let c = ask(x, y)?;
        if is_button(c) {
            first.get_or_insert(x);
            last = x - step + 1;
            min_max |= c == HTMINBUTTON || c == HTMAXBUTTON;
            if c == HTCLOSE {
                close = Some(x);
            }
        } else if first.is_some() || x < right - (30.0 * s) as i32 {
            break;
        }
        x -= step;
    }
    let (first, close) = (first?, close?);
    // Altura, medida no botão de fechar.
    let (mut y0, mut y1) = (y, y);
    let cx = (close + first) / 2;
    while y0 > top && is_button(ask(cx, y0 - 1)?) {
        y0 -= 1;
    }
    while y1 < top + (64.0 * s) as i32 && is_button(ask(cx, y1 + 1)?) {
        y1 += 1;
    }
    // Até 4 px de borda servem para redimensionar, mas fazem parte do desenho do botão.
    if y0 - top <= (5.0 * s) as i32 {
        y0 = top + if zoomed { 0 } else { 1 };
    }
    let edge = if zoomed { right.min(wr.right) } else { right - 1 };
    let r = if right - first <= (6.0 * s) as i32 { edge } else { first + 1 };
    let (w, hh) = (r - last, y1 + 1 - y0);
    // Medidas fora do comum indicam resposta sem sentido; melhor não cobrir nada.
    let ok = w as f32 >= 18.0 * s && w as f32 <= 240.0 * s && hh as f32 >= 14.0 * s && hh as f32 <= 62.0 * s;
    ok.then_some(Area { right: wr.right - r, top: y0 - wr.top, w, h: hh, min_max })
}

/// Copia a coluna de pixels ao lado dos botões: é a cor da barra de título naquele momento.
fn sample(target: HWND, x: i32, y: i32, h: i32) -> Option<Vec<u32>> {
    unsafe {
        let mid = WindowFromPoint(POINT { x, y: y + h / 2 });
        if GetAncestor(mid, GA_ROOT) != target {
            return None; // coberta por outra janela ou fora da tela
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(screen);
        let mut px = std::ptr::null_mut();
        let bi = bitmap_info(1, h);
        let mut out = None;
        if let Ok(b) = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut px, None, 0) {
            let old = SelectObject(dc, b);
            if BitBlt(dc, 0, 0, 1, h, screen, x, y, SRCCOPY).is_ok() {
                let _ = GdiFlush();
                out = Some(std::slice::from_raw_parts(px as *const u32, h as usize).iter().map(|c| c | 0xff00_0000).collect());
            }
            SelectObject(dc, old);
            let _ = DeleteObject(b);
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        out.map(even_out)
    }
}

fn luma(c: u32) -> i32 {
    (((c >> 16 & 255) * 3 + (c >> 8 & 255) * 6 + (c & 255)) / 10) as i32
}

/// Se a coluna pegou um pedaço de texto ou ícone, troca essas linhas pela cor da barra.
fn even_out(mut col: Vec<u32>) -> Vec<u32> {
    let mut sorted = col.clone();
    sorted.sort_by_key(|c| luma(*c));
    let mid = sorted[sorted.len() / 2];
    let odd = |c: u32| (luma(c) - luma(mid)).abs() > 14;
    // Com muitas linhas diferentes é um degradê de verdade, e não um desenho.
    if col.iter().filter(|c| odd(**c)).count() < col.len() / 2 {
        // As linhas das pontas podem ser a borda da janela, que deve continuar.
        let n = col.len();
        for c in col.iter_mut().take(n.saturating_sub(2)).skip(2) {
            if odd(*c) {
                *c = mid;
            }
        }
    }
    col
}

fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    bi
}

// ------------------------------------------------------------------ desenho

/// Centros, da esquerda para a direita: a mesma ordem dos originais, com o fechar no canto.
fn centers(w: i32, h: i32, s: f32, min_max: bool) -> Vec<(Btn, f32, f32)> {
    let y = h as f32 / 2.0;
    let gap = 21.0 * s;
    let x = w as f32 - (16.0 * s).min(w as f32 / 2.0);
    if min_max {
        vec![(Btn::Minimize, x - gap * 2.0, y), (Btn::Maximize, x - gap, y), (Btn::Close, x, y)]
    } else {
        vec![(Btn::Close, x, y)]
    }
}

/// O alvo do clique vai além do círculo; o do fechar chega ao canto da janela.
fn hit(x: i32, w: i32, h: i32, s: f32, min_max: bool) -> Option<Btn> {
    centers(w, h, s, min_max).into_iter().rev().find(|c| x as f32 >= c.1 - 10.5 * s).map(|c| c.0)
}

fn blend(dst: u32, rgb: u32, a: f32) -> u32 {
    let a = a.clamp(0.0, 1.0);
    let ch = |k: u32| {
        let (d, s) = ((dst >> k & 255) as f32, (rgb >> k & 255) as f32);
        ((d + (s - d) * a).round() as u32) << k
    };
    0xff00_0000 | ch(16) | ch(8) | ch(0)
}

fn segment(px: f32, py: f32, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) -> f32 {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let t = (((px - x0) * dx + (py - y0) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    ((px - x0 - dx * t).powi(2) + (py - y0 - dy * t).powi(2)).sqrt()
}

fn paint(l: &Look, min_max: bool) -> Vec<u32> {
    let (w, h, s) = (l.w, l.h, l.scale);
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        px.extend(std::iter::repeat(l.column[y as usize]).take(w as usize));
    }
    let light = luma(l.column[h as usize / 2]) > 140;
    let gray = if light { 0xcfcfd2 } else { 0x5a5a5e };
    let r = 6.3 * s;
    for (b, cx, cy) in centers(w, h, s, min_max) {
        let enabled = match b {
            Btn::Close => true,
            Btn::Minimize => l.min == Some(true),
            Btn::Maximize => l.max == Some(true),
        };
        let mut fill = match b {
            Btn::Close => 0xff5f57,
            Btn::Minimize => 0xfebc2e,
            Btn::Maximize => 0x28c840,
        };
        if !enabled || !(l.active || l.hover) {
            fill = gray;
        } else if l.pressed == Some(b) {
            fill = blend(fill, 0, 0.22) & 0xffffff;
        }
        let ring = blend(fill, 0, 0.16) & 0xffffff;
        let k = 2.6 * s;
        let glyph: Vec<((f32, f32), (f32, f32))> = match b {
            Btn::Close => vec![((cx - k, cy - k), (cx + k, cy + k)), ((cx + k, cy - k), (cx - k, cy + k))],
            Btn::Minimize => vec![((cx - k * 1.25, cy), (cx + k * 1.25, cy))],
            Btn::Maximize => vec![((cx - k * 1.25, cy), (cx + k * 1.25, cy)), ((cx, cy - k * 1.25), (cx, cy + k * 1.25))],
        };
        for y in ((cy - r - 2.0) as i32).max(0)..((cy + r + 3.0) as i32).min(h) {
            for x in ((cx - r - 2.0) as i32).max(0)..((cx + r + 3.0) as i32).min(w) {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let p = &mut px[(y * w + x) as usize];
                *p = blend(*p, ring, r - d + 0.5);
                *p = blend(*p, fill, r - 0.8 * s - d + 0.5);
                if l.hover && enabled {
                    let g = glyph.iter().map(|g| segment(fx, fy, g.0, g.1)).fold(f32::MAX, f32::min);
                    *p = blend(*p, 0, (0.6 * s - g + 0.5).clamp(0.0, 1.0) * 0.62);
                }
            }
        }
    }
    if l.round {
        // Acompanha o canto arredondado do Windows 11 (8 px).
        let rad = 8.0 * s - 1.0;
        for y in 0..(rad as i32 + 1).min(h) {
            for x in (w - rad as i32 - 1).max(0)..w {
                let (dx, dy) = (x as f32 + 0.5 - (w as f32 - rad), rad - (y as f32 + 0.5));
                if dx > 0.0 && dy > 0.0 {
                    let a = (rad - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
                    let p = &mut px[(y * w + x) as usize];
                    // Alfa pré-multiplicado.
                    let m = |k: u32| (((*p >> k & 255) as f32 * a) as u32) << k;
                    *p = ((255.0 * a) as u32) << 24 | m(16) | m(8) | m(0);
                }
            }
        }
    }
    px
}

fn present(h: HWND, w: i32, hh: i32, px: &[u32]) {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        if let Ok(b) = CreateDIBSection(dc, &bitmap_info(w, hh), DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
            let old = SelectObject(dc, b);
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(
                h, None, None, Some(&SIZE { cx: w, cy: hh }), dc, Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(b);
        }
        let _ = DeleteDC(dc);
    }
}

// ------------------------------------------------------------------ gerência

fn style_of(h: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 }
}

/// Janela comum, com barra de título e botão de fechar.
fn has_caption(h: HWND) -> bool {
    unsafe {
        let st = style_of(h);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        st & WS_CAPTION.0 == WS_CAPTION.0 && st & WS_SYSMENU.0 != 0 && st & WS_CHILD.0 == 0 && ex & WS_EX_TOOLWINDOW.0 == 0
    }
}

fn is_shown(h: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        cloaked == 0 && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool()
    }
}

impl Manager {
    fn new(cfg: Config) -> Result<Self> {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None,
                HINSTANCE::from(GetModuleHandleW(None)?), None,
            )?;
            let mut hooks = vec![];
            for (a, b) in [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ] {
                hooks.push(SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
            }
            slow_timer(hwnd, T_TICK);
            Ok(Self { hwnd, cfg, hooks, movement: HashMap::new(), windows: HashMap::new(), exes: HashMap::new() })
        }
    }

    fn wanted(&mut self, h: HWND) -> bool {
        if !has_caption(h) || !is_shown(h) {
            return false;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == std::process::id() {
            return false;
        }
        let exe = self.exes.entry((h.0 as isize, pid)).or_insert_with(|| apps::exe_of(h).unwrap_or_default());
        !is_exception(&self.cfg, exe)
    }

    /// Confere todas as janelas: cria, remove, reposiciona e redesenha o que mudou. Na conferência
    /// periódica (`idle`), só a janela ativa tem a cor relida: copiar a tela é a parte cara.
    fn sync(&mut self, idle: bool) {
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            (*(l.0 as *mut Vec<HWND>)).push(h);
            TRUE
        }
        let mut all: Vec<HWND> = vec![];
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
        }
        let alive: Vec<HWND> = all.into_iter().filter(|h| self.wanted(*h)).collect();
        let gone: Vec<isize> = self.windows.keys().copied().filter(|k| !alive.iter().any(|h| h.0 as isize == *k)).collect();
        for k in gone {
            self.remove(HWND(k as *mut _));
        }
        self.exes.retain(|k, _| unsafe { IsWindow(HWND(k.0 as *mut _)).as_bool() });
        self.watch_movement(&alive);
        let front = unsafe { GetForegroundWindow() };
        for h in alive {
            if !self.windows.contains_key(&(h.0 as isize)) {
                self.create(h);
            }
            let full = !idle || h == front || self.windows.get(&(h.0 as isize)).is_some_and(|o| o.area.is_none());
            self.update(h, full);
        }
    }

    fn watch_movement(&mut self, windows: &[HWND]) {
        unsafe {
            let mut pids: Vec<u32> = vec![];
            for h in windows {
                let mut pid = 0;
                GetWindowThreadProcessId(*h, Some(&mut pid));
                if pid != 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
            self.movement.retain(|pid, hook| {
                let keep = pids.contains(pid);
                if !keep {
                    let _ = UnhookWinEvent(*hook);
                }
                keep
            });
            for pid in pids {
                self.movement.entry(pid).or_insert_with(|| {
                    SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), pid, 0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                });
            }
        }
    }

    fn create(&mut self, target: HWND) {
        unsafe {
            // Programas em modo administrador recusam nossos comandos: ficam com os botões originais.
            if PostMessageW(target, WM_NULL, WPARAM(0), LPARAM(0)).is_err() {
                return;
            }
            let Ok(inst) = GetModuleHandleW(None) else { return };
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, OVERLAY, PCWSTR::null(), WS_POPUP, 0, 0, 1, 1, None, None,
                HINSTANCE::from(inst), None,
            ) else {
                return;
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, target.0 as isize);
            self.windows.insert(target.0 as isize, Overlay {
                hwnd, shape: None, area: None, tries: 0, ready: Instant::now() + ANIMATION, visible: false,
                hover: false, pressed: None, tracking: false, column: vec![], look: None,
            });
            SetTimer(self.hwnd, T_SETTLE, ANIMATION.as_millis() as u32 + 30, None);
        }
    }

    fn remove(&mut self, target: HWND) {
        if let Some(o) = self.windows.remove(&(target.0 as isize)) {
            unsafe {
                let _ = DestroyWindow(o.hwnd);
            }
        }
    }

    /// `full` relê a cor da barra de título; ao arrastar, só a posição importa.
    fn update(&mut self, h: HWND, full: bool) {
        let gray = self.cfg.buttons_gray;
        let timer = self.hwnd;
        let Some(o) = self.windows.get_mut(&(h.0 as isize)) else { return };
        let hide = |o: &mut Overlay| {
            if o.visible {
                unsafe {
                    let _ = ShowWindow(o.hwnd, SW_HIDE);
                }
                o.visible = false;
            }
        };
        unsafe {
            let shape = Shape { zoomed: IsZoomed(h).as_bool(), dpi: GetDpiForWindow(h).max(96), style: style_of(h) & (WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX).0 };
            if o.shape != Some(shape) {
                if o.shape.is_some_and(|s| s.zoomed != shape.zoomed) {
                    o.ready = Instant::now() + ANIMATION;
                    SetTimer(timer, T_SETTLE, ANIMATION.as_millis() as u32 + 30, None);
                }
                o.shape = Some(shape);
                o.area = None;
                o.tries = 0;
            }
            if Instant::now() < o.ready || !is_shown(h) {
                return hide(o);
            }
            if o.area.is_none() && full && o.tries < 6 {
                o.tries += 1;
                o.area = detect(h, shape.dpi, shape.zoomed);
                o.column.clear();
            }
            let (Some(a), Some(wr)) = (o.area, window_rect(h)) else { return hide(o) };
            let (x, y) = (wr.right - a.right - a.w, wr.top + a.top);
            // Logo acima da janela dona, abaixo de tudo que já estava sobre ela.
            let above = GetWindow(h, GW_HWNDPREV).unwrap_or_default();
            let mut flags = SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOSENDCHANGING;
            let after = if above == o.hwnd {
                flags |= SWP_NOZORDER;
                HWND::default()
            } else {
                let top = |w: HWND| GetWindowLongPtrW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
                if !top(h) && (above.is_invalid() || top(above)) { HWND_TOP } else if above.is_invalid() { HWND_TOPMOST } else { above }
            };
            let same = above == o.hwnd && window_rect(o.hwnd) == Some(RECT { left: x, top: y, right: x + a.w, bottom: y + a.h });
            if !same {
                let _ = SetWindowPos(o.hwnd, after, x, y, a.w, a.h, flags);
            }
            if above != o.hwnd && GetWindow(h, GW_HWNDPREV).unwrap_or_default() != o.hwnd {
                // O Windows não deixa um programa em segundo plano subir ao topo. Alternativa: pôr os
                // botões logo abaixo da janela e então a janela logo abaixo deles.
                let f = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
                let _ = SetWindowPos(o.hwnd, h, 0, 0, 0, 0, f | SWP_NOREDRAW);
                let _ = SetWindowPos(h, o.hwnd, 0, 0, 0, 0, f | SWP_ASYNCWINDOWPOS);
            }

            if full || o.column.len() != a.h as usize {
                let s = shape.dpi as f32 / 96.0;
                if let Some(c) = sample(h, x - (3.0 * s) as i32, y, a.h) {
                    o.column = c;
                } else if o.column.len() != a.h as usize {
                    o.column = vec![if windows_is_dark() { 0xff202020 } else { 0xfff3f3f3 }; a.h as usize];
                }
            }
            let front = GetForegroundWindow();
            let look = Look {
                w: a.w, h: a.h, scale: shape.dpi as f32 / 96.0, column: o.column.clone(),
                active: !gray || front == h || GetAncestor(front, GA_ROOTOWNER) == h,
                hover: o.hover, pressed: o.pressed.filter(|_| o.hover),
                min: a.min_max.then_some(shape.style & WS_MINIMIZEBOX.0 != 0),
                max: a.min_max.then_some(shape.style & WS_MAXIMIZEBOX.0 != 0),
                round: !shape.zoomed && a.right <= wr.right - frame_of(h).map_or(wr.right, |f| f.right) + 2,
            };
            if o.look.as_ref() != Some(&look) {
                present(o.hwnd, look.w, look.h, &paint(&look, a.min_max));
                o.look = Some(look);
            }
            if !o.visible {
                let _ = ShowWindow(o.hwnd, SW_SHOWNOACTIVATE);
                o.visible = true;
            }
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        unsafe {
            for h in self.hooks.drain(..).chain(self.movement.drain().map(|m| m.1)) {
                let _ = UnhookWinEvent(h);
            }
            for (_, o) in self.windows.drain() {
                let _ = DestroyWindow(o.hwnd);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    // O cursor e os controles internos também geram eventos; só interessam as janelas.
    if obj != 0 || child != 0 || h.is_invalid() {
        return;
    }
    with(|m| {
        let known = m.windows.contains_key(&(h.0 as isize));
        match event {
            EVENT_OBJECT_LOCATIONCHANGE => {
                if known {
                    m.update(h, false);
                }
                return;
            }
            EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED | EVENT_SYSTEM_MINIMIZESTART => {
                if known {
                    m.remove(h);
                }
                return;
            }
            EVENT_SYSTEM_FOREGROUND => {
                // Ao ser ativada, a janela sobe e cobre os botões: corrige já, sem esperar a conferência.
                if known {
                    m.update(h, false);
                }
            }
            _ if !known && GetAncestor(h, GA_PARENT) != GetDesktopWindow() => return,
            _ => {}
        }
        SetTimer(m.hwnd, T_SYNC, 60, None);
        // Segunda passada, depois que a barra de título termina de mudar de cor.
        SetTimer(m.hwnd, T_SETTLE, ANIMATION.as_millis() as u32 + 120, None);
    });
}

unsafe extern "system" fn manager_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            if wp.0 != T_TICK {
                let _ = KillTimer(h, wp.0);
            }
            with(|m| m.sync(wp.0 == T_TICK));
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            SetTimer(h, T_SETTLE, 400, None);
        }
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn overlay_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let target = HWND(GetWindowLongPtrW(h, GWLP_USERDATA) as *mut _);
    let key = target.0 as isize;
    let x = lo(lp.0);
    // Botão sob o mouse, já descontando os desativados.
    let at = |o: &Overlay| {
        let (a, s) = (o.area?, o.shape?);
        let b = hit(x, a.w, a.h, s.dpi as f32 / 96.0, a.min_max)?;
        let need = match b {
            Btn::Close => 0,
            Btn::Minimize => WS_MINIMIZEBOX.0,
            Btn::Maximize => WS_MAXIMIZEBOX.0,
        };
        (s.style & need == need).then_some(b)
    };
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            with(|m| {
                let Some(o) = m.windows.get_mut(&key) else { return };
                if !o.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    o.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                let on = at(o).is_some();
                if on != o.hover {
                    o.hover = on;
                    m.update(target, false);
                }
            });
        }
        WM_MOUSELEAVE => {
            with(|m| {
                if let Some(o) = m.windows.get_mut(&key) {
                    o.tracking = false;
                    o.hover = false;
                    o.pressed = None;
                }
                m.update(target, false);
            });
        }
        WM_LBUTTONDOWN => {
            let grab = with(|m| {
                let o = m.windows.get_mut(&key)?;
                o.pressed = at(o);
                let drag = o.pressed.is_none() && x < o.area.map_or(0, |a| a.w / 2);
                m.update(target, false);
                Some(drag)
            })
            .flatten();
            if grab == Some(true) {
                // A sobra à esquerda dos botões continua servindo para arrastar a janela.
                let p = cursor();
                let _ = SetForegroundWindow(target);
                let _ = PostMessageW(target, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(((p.y as u16 as u32) << 16 | p.x as u16 as u32) as i32 as isize));
            }
        }
        WM_LBUTTONUP => {
            let b = with(|m| {
                let o = m.windows.get_mut(&key)?;
                let was = o.pressed.take();
                let b = at(o).filter(|b| Some(*b) == was);
                m.update(target, false);
                b
            })
            .flatten();
            if let Some(b) = b {
                let cmd = match b {
                    Btn::Close => SC_CLOSE,
                    Btn::Minimize => SC_MINIMIZE,
                    Btn::Maximize if IsZoomed(target).as_bool() => SC_RESTORE,
                    Btn::Maximize => SC_MAXIMIZE,
                };
                if b == Btn::Minimize {
                    crate::genie::before_minimize(target);
                } else {
                    let _ = SetForegroundWindow(target);
                }
                let _ = PostMessageW(target, WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
            }
        }
        WM_RBUTTONUP => {
            // Menu da janela (mover, tamanho...), como na barra de título original.
            let p = cursor();
            let _ = SetForegroundWindow(target);
            let _ = PostMessageW(target, 0x0313, WPARAM(0), LPARAM(((p.y as u16 as u32) << 16 | p.x as u16 as u32) as i32 as isize));
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones() {
        // 144x32 sem escala: fechar em 128, maximizar em 107, minimizar em 86.
        assert_eq!(hit(143, 144, 32, 1.0, true), Some(Btn::Close));
        assert_eq!(hit(128, 144, 32, 1.0, true), Some(Btn::Close));
        assert_eq!(hit(107, 144, 32, 1.0, true), Some(Btn::Maximize));
        assert_eq!(hit(86, 144, 32, 1.0, true), Some(Btn::Minimize));
        assert_eq!(hit(40, 144, 32, 1.0, true), None);
        assert_eq!(hit(20, 46, 32, 1.0, false), Some(Btn::Close));
    }

    #[test]
    fn column_with_text_becomes_flat() {
        let mut c = vec![0xff202020u32; 30];
        assert_eq!(even_out(c.clone()), c);
        for i in 10..16 {
            c[i] = 0xffffffff;
        }
        assert_eq!(even_out(c), vec![0xff202020u32; 30]);
    }
}
