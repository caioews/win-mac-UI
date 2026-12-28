//! Animação gênio: a janela minimizada escorre até o ícone dela na dock e volta de lá ao ser aberta.
//!
//! A janela de verdade não é tocada. O DWM entrega a imagem dela, que é copiada uma vez e dividida
//! em faixas; a cada quadro só a posição das faixas muda.
use crate::apps::{self, Img};
use crate::config;
use crate::gfx;
use crate::util::*;
use crate::{buttons, dock, settings, taskbar};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows::core::{w as wide, Interface, Result, PCWSTR};
use windows::Foundation::Numerics::{Matrix4x4, Vector2};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

/// Janela oculta que existe enquanto a animação está ligada.
pub const CLASS: PCWSTR = wide!("MacDockGenie");
/// Mostra a imagem da janela parada enquanto ela é copiada.
const STAGE: PCWSTR = wide!("MacDockGenieStage");
const VIEW: PCWSTR = wide!("MacDockGenieView");

const DOWN: f32 = 0.46;
const UP: f32 = 0.38;
/// Altura de cada faixa, em pixels da janela.
const STRIP: u32 = 4;
/// Imagens guardadas, em meia resolução, para o caminho de volta.
const KEEP: usize = 6;

// ------------------------------------------------------------------ forma

#[derive(Clone, Copy, PartialEq, Debug)]
struct Shape {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Onde fica a linha `v` (0 = topo, 1 = base) da janela no instante `t`: altura, esquerda e largura.
/// `to` é o centro, a altura e a largura do destino.
fn line(from: Shape, to: (f32, f32, f32), t: f32, v: f32) -> (f32, f32, f32) {
    let mix = |a: f32, b: f32, k: f32| a + (b - a) * k;
    // Primeiro a base estica até a dock; depois o resto desce pelo funil.
    let reach = smooth(t / 0.45);
    let fall = smooth((t - 0.2) / 0.8);
    let y = mix(mix(from.top, to.1, fall), mix(from.bottom, to.1, reach), v);
    let depth = (y - from.top) / (to.1 - from.top).max(1.0);
    let k = smooth(depth) * reach;
    let left = mix(from.left, to.0 - to.2 / 2.0, k);
    let right = mix(from.right, to.0 + to.2 / 2.0, k);
    (y, left, right - left)
}

// ------------------------------------------------------------------ estado

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Down,
    Up,
    /// A janela já foi pedida de volta; a imagem fica até ela aparecer.
    Hold,
}

struct Run {
    hwnd: HWND,
    view: HWND,
    stage: Option<(HWND, Vec<isize>)>,
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    strips: Vec<SpriteVisual>,
    size: (f32, f32),
    /// Altura de cada faixa, em pixels da imagem.
    strip: u32,
    from: Shape,
    to: (f32, f32, f32),
    origin: (f32, f32),
    phase: Phase,
    start: Instant,
    frames: u32,
    was_iconic: bool,
}

struct Saved {
    hwnd: HWND,
    rect: RECT,
    img: Img,
}

struct Manager {
    hwnd: HWND,
    hooks: [HWINEVENTHOOK; 2],
    /// Acompanha só o movimento da janela em uso.
    follow: Option<(HWND, HWINEVENTHOOK)>,
    /// Último lugar conhecido: depois de minimizar, o Windows não diz mais onde ela estava.
    rects: HashMap<isize, RECT>,
    pending: Vec<HWND>,
    saved: Vec<Saved>,
    run: Option<Run>,
}

thread_local! {
    static MAN: RefCell<Option<Manager>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Manager) -> R) -> Option<R> {
    MAN.with(|m| m.try_borrow_mut().ok().and_then(|mut m| m.as_mut().map(f)))
}

pub fn register_classes() {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (class, f, back) in [
            (CLASS, proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, HBRUSH::default()),
            (STAGE, pass_proc, HBRUSH(GetStockObject(BLACK_BRUSH).0)),
            (VIEW, pass_proc, HBRUSH::default()),
        ] {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(f),
                hInstance: inst,
                hbrBackground: back,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
        }
    }
}

pub fn apply() {
    if !config::get().genie_enabled {
        return destroy();
    }
    if MAN.with(|m| m.borrow().is_some()) {
        return;
    }
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, inst, None)
        else {
            return;
        };
        let hook = |e: u32| SetWinEventHook(e, e, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let hooks = [hook(EVENT_SYSTEM_MINIMIZESTART), hook(EVENT_SYSTEM_FOREGROUND)];
        MAN.with(|m| {
            *m.borrow_mut() =
                Some(Manager { hwnd, hooks, follow: None, rects: HashMap::new(), pending: vec![], saved: vec![], run: None })
        });
        // O vigia devolve a animação do Windows se este processo for encerrado à força.
        taskbar::spawn_watchdog();
        ON.store(true, SeqCst);
        set_windows_animation(false);
        with(|m| m.watch(GetForegroundWindow()));
    }
}

pub fn destroy() {
    finish();
    restore_windows();
    if let Some(m) = MAN.with(|m| m.borrow_mut().take()) {
        unsafe {
            for h in m.hooks.into_iter().chain(m.follow.map(|f| f.1)) {
                let _ = UnhookWinEvent(h);
            }
            let _ = DestroyWindow(m.hwnd);
        }
    }
}

// ------------------------------------------------------------------ animação do Windows

static ON: AtomicBool = AtomicBool::new(false);

/// Vale só até o próximo logon: a escolha gravada no Windows não muda.
fn set_windows_animation(on: bool) {
    let mut a = ANIMATIONINFO { cbSize: size_of::<ANIMATIONINFO>() as u32, iMinAnimate: on as i32 };
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETANIMATION, a.cbSize, Some(&mut a as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

/// Só age se este processo tiver desligado a animação.
pub fn restore_windows() {
    if ON.swap(false, SeqCst) {
        reload();
    }
}

/// Volta ao que está escolhido no Windows.
pub fn reload() {
    let key = w("Control Panel\\Desktop\\WindowMetrics");
    let name = w("MinAnimate");
    let mut buf = [0u16; 8];
    let mut n = size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut n),
        )
    };
    set_windows_animation(r.is_err() || from_w(&buf).trim() != "0");
}

// ------------------------------------------------------------------ entrada

/// Chame antes de minimizar pelo programa: a imagem já fica no lugar e a troca não pisca.
pub fn before_minimize(h: HWND) {
    unsafe {
        if ON.load(SeqCst) && !IsIconic(h).as_bool() {
            if let Some(r) = frame_rect(h) {
                start_down(h, r);
            }
        }
    }
}

/// Traz de volta uma janela minimizada. `false` = sem animação; quem chamou abre a janela.
pub fn bring_back(h: HWND) -> bool {
    if !ON.load(SeqCst) {
        return false;
    }
    if with(|m| m.run.as_ref().is_some_and(|r| r.hwnd == h && r.phase != Phase::Down)) == Some(true) {
        return true;
    }
    finish();
    let Some(s) = with(|m| m.saved.iter().position(|s| s.hwnd == h).map(|i| m.saved.remove(i))).flatten() else {
        return false;
    };
    let ok = build(h, s.rect, &s.img, Phase::Up, None);
    ok.map(|r| with(|m| m.run = Some(r))).is_ok()
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != OBJID_WINDOW.0 || child != 0 || h.is_invalid() {
        return;
    }
    with(|m| match event {
        EVENT_SYSTEM_MINIMIZESTART => m.pending.push(h),
        EVENT_SYSTEM_FOREGROUND => m.watch(h),
        _ => m.remember(h),
    });
}

impl Manager {
    fn remember(&mut self, h: HWND) {
        unsafe {
            if self.follow.is_some_and(|f| f.0 == h) && !IsIconic(h).as_bool() {
                if let Some(r) = frame_rect(h) {
                    self.rects.insert(h.0 as isize, r);
                }
            }
        }
    }

    fn watch(&mut self, h: HWND) {
        unsafe {
            if self.follow.is_some_and(|f| f.0 == h) {
                return self.remember(h);
            }
            if let Some((_, old)) = self.follow.take() {
                let _ = UnhookWinEvent(old);
            }
            self.rects.retain(|h, _| IsWindow(HWND(*h as *mut _)).as_bool());
            self.saved.retain(|s| IsWindow(s.hwnd).as_bool());
            let mut pid = 0;
            let tid = GetWindowThreadProcessId(h, Some(&mut pid));
            if tid == 0 || !apps::is_app_window(h) {
                return;
            }
            let e = EVENT_OBJECT_LOCATIONCHANGE;
            self.follow = Some((h, SetWinEventHook(e, e, None, Some(on_event), pid, tid, WINEVENT_OUTOFCONTEXT)));
            self.remember(h);
        }
    }
}

fn frame_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).ok()? };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Lugar que a janela ocupava, para quando não foi visto antes de ela sumir.
fn placement(h: HWND, (w, hh): (i32, i32)) -> Option<RECT> {
    unsafe {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(h, &mut p).ok()?;
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m);
        let (x, y) = if p.flags.contains(WPF_RESTORETOMAXIMIZED) {
            ((m.rcWork.left + m.rcWork.right - w) / 2, m.rcWork.top)
        } else {
            // Estas medidas partem da área livre do monitor e incluem a borda invisível.
            let r = p.rcNormalPosition;
            ((r.left + r.right - w) / 2 + m.rcWork.left - m.rcMonitor.left, r.top + m.rcWork.top - m.rcMonitor.top)
        };
        Some(RECT { left: x, top: y, right: x + w, bottom: y + hh })
    }
}

// ------------------------------------------------------------------ preparo

fn put(thumb: isize, r: RECT) {
    let p = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: r,
        fVisible: TRUE,
        fSourceClientAreaOnly: FALSE,
        ..Default::default()
    };
    unsafe {
        let _ = DwmUpdateThumbnailProperties(thumb, &p);
    }
}

fn shift(r: RECT, x: i32, y: i32) -> RECT {
    RECT { left: r.left - x, top: r.top - y, right: r.right - x, bottom: r.bottom - y }
}

/// Abaixo da dock e acima do resto.
unsafe fn show_below_dock(h: HWND) {
    let after = FindWindowW(dock::VIEW_CLASS, None).ok().filter(|d| !d.is_invalid() && IsWindowVisible(*d).as_bool());
    let _ = SetWindowPos(h, after.unwrap_or(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
}

unsafe fn drop_stage((h, thumbs): (HWND, Vec<isize>)) {
    for t in thumbs {
        let _ = DwmUnregisterThumbnail(t);
    }
    let _ = DestroyWindow(h);
}

fn start_down(h: HWND, rect: RECT) {
    unsafe {
        if !apps::is_app_window(h) && class_name(h) != from_w(settings::CLASS.as_wide()) {
            return;
        }
        // Só a parte dentro da tela pode ser copiada.
        let (sx, sy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let screen = RECT { left: sx, top: sy, right: sx + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: sy + GetSystemMetrics(SM_CYVIRTUALSCREEN) };
        let mut r = RECT::default();
        if !IntersectRect(&mut r, &rect, &screen).as_bool() || r.right - r.left < 40 || r.bottom - r.top < 40 {
            return;
        }
        finish();
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let Ok(stage) = CreateWindowExW(
            ex, STAGE, PCWSTR::null(), WS_POPUP, r.left, r.top, r.right - r.left, r.bottom - r.top, None, None, inst, None,
        ) else {
            return;
        };
        let on = TRUE;
        let _ = DwmSetWindowAttribute(stage, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as *const _, 4);
        let mut thumbs = vec![];
        if let Ok(t) = DwmRegisterThumbnail(stage, h) {
            put(t, shift(rect, r.left, r.top));
            thumbs.push(t);
        }
        // Os botões vermelho, amarelo e verde são uma janela à parte.
        if let Some(o) = buttons::overlay_of(h).filter(|o| IsWindowVisible(*o).as_bool()) {
            let mut b = RECT::default();
            if let (Ok(t), Ok(())) = (DwmRegisterThumbnail(stage, o), GetWindowRect(o, &mut b)) {
                put(t, shift(b, r.left, r.top));
                thumbs.push(t);
            }
        }
        if thumbs.is_empty() {
            let _ = DestroyWindow(stage);
            return;
        }
        let full = frame_is_full(h, &rect);
        if !full {
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(stage, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        }
        show_below_dock(stage);
        let _ = UpdateWindow(stage);
        // Dois quadros: o primeiro pode já estar em andamento.
        let _ = DwmFlush();
        let _ = DwmFlush();
        let radius = if full { 0.0 } else { 8.0 * windows::Win32::UI::HiDpi::GetDpiForWindow(stage) as f32 / 96.0 };
        let Some(img) = copy(r, radius) else { return drop_stage((stage, thumbs)) };
        match build(h, r, &img, Phase::Down, Some((stage, thumbs))) {
            Ok(run) => {
                with(|m| {
                    m.saved.retain(|s| s.hwnd != h);
                    if m.saved.len() >= KEEP {
                        m.saved.remove(0);
                    }
                    m.saved.push(Saved { hwnd: h, rect: r, img: half(&img) });
                    m.run = Some(run);
                });
            }
            Err(_) => {
                if gfx::shared().is_ok_and(|g| g.lost()) {
                    crate::request_rebuild();
                }
            }
        }
    }
}

/// Maximizada: cantos retos.
fn frame_is_full(h: HWND, r: &RECT) -> bool {
    unsafe {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST), &mut m);
        IsZoomed(h).as_bool() || (r.right - r.left >= m.rcWork.right - m.rcWork.left && r.bottom - r.top >= m.rcWork.bottom - m.rcWork.top)
    }
}

/// Copia um pedaço da tela, com os cantos transparentes.
fn copy(r: RECT, radius: f32) -> Option<Img> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let mut ok = false;
        if let Ok(b) = bmp {
            let old = SelectObject(dc, b);
            ok = BitBlt(dc, 0, 0, w, h, screen, r.left, r.top, SRCCOPY).is_ok();
            let _ = GdiFlush();
            if ok {
                std::ptr::copy_nonoverlapping(bits as *const u8, px.as_mut_ptr(), px.len());
            }
            SelectObject(dc, old);
            let _ = DeleteObject(b);
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        if !ok {
            return None;
        }
    }
    for p in px.chunks_exact_mut(4) {
        p[3] = 255;
    }
    let n = radius.ceil() as i32;
    for y in 0..n.min(h) {
        for x in 0..n.min(w) {
            let d = ((radius - x as f32 - 0.5).powi(2) + (radius - y as f32 - 0.5).powi(2)).sqrt();
            let a = (radius - d + 0.5).clamp(0.0, 1.0);
            for (cx, cy) in [(x, y), (w - 1 - x, y), (x, h - 1 - y), (w - 1 - x, h - 1 - y)] {
                let i = ((cy * w + cx) * 4) as usize;
                px[i..i + 4].iter_mut().for_each(|c| *c = (*c as f32 * a) as u8);
            }
        }
    }
    Some(Img { w: w as u32, h: h as u32, px, custom: false })
}

/// Metade da largura e da altura: um quarto da memória.
fn half(i: &Img) -> Img {
    let (w, h) = (i.w / 2, i.h / 2);
    let row = i.w as usize * 4;
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let (a, b) = (&i.px[y * 2 * row..][..row], &i.px[(y * 2 + 1) * row..][..row]);
        for x in 0..w as usize {
            for c in 0..4 {
                let k = x * 8 + c;
                px.push(((a[k] as u32 + a[k + 4] as u32 + b[k] as u32 + b[k + 4] as u32) / 4) as u8);
            }
        }
    }
    Img { w, h, px, custom: false }
}

/// Monta as faixas já na posição inicial. Em caso de erro, desfaz o palco.
fn build(hwnd: HWND, r: RECT, img: &Img, phase: Phase, stage: Option<(HWND, Vec<isize>)>) -> Result<Run> {
    unsafe {
        let mut view = HWND::default();
        let mut make = || -> Result<_> {
            let gfx: Rc<gfx::Gfx> = gfx::shared()?;
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(mon, &mut m);
            let mut area = RECT::default();
            let _ = UnionRect(&mut area, &r, &m.rcMonitor);
            let to = dock::target(hwnd, mon.0 as isize).unwrap_or((
                (m.rcMonitor.left + m.rcMonitor.right) as f32 / 2.0,
                m.rcMonitor.bottom as f32,
                (m.rcMonitor.right - m.rcMonitor.left) as f32 * 0.03,
            ));
            view = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                VIEW, PCWSTR::null(), WS_POPUP, area.left, area.top, area.right - area.left, area.bottom - area.top, None, None,
                HINSTANCE::from(GetModuleHandleW(None)?), None,
            )?;
            let on = TRUE;
            let _ = DwmSetWindowAttribute(view, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as *const _, 4);
            let c = &gfx.compositor;
            let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(view, true)?;
            let root = c.CreateContainerVisual()?;
            target.SetRoot(&root)?;
            let surface = gfx.picture(img)?.Surface()?;
            let children = root.Children()?;
            let mut strips = vec![];
            // Na volta a imagem tem metade do tamanho.
            let strip = if phase == Phase::Up { STRIP / 2 } else { STRIP };
            for i in 0..img.h.div_ceil(strip) {
                let y = i * strip;
                let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
                brush.SetStretch(CompositionStretch::None)?;
                brush.SetHorizontalAlignmentRatio(0.0)?;
                brush.SetVerticalAlignmentRatio(0.0)?;
                brush.SetOffset(Vector2 { X: 0.0, Y: -(y as f32) })?;
                let v = c.CreateSpriteVisual()?;
                v.SetBorderMode(CompositionBorderMode::Soft)?;
                v.SetBrush(&brush)?;
                children.InsertAtTop(&v)?;
                strips.push(v);
            }
            let run = Run {
                hwnd, view, stage: None, _target: target, root, strips, size: (img.w as f32, img.h as f32), strip,
                from: Shape { left: r.left as f32, top: r.top as f32, right: r.right as f32, bottom: r.bottom as f32 },
                to, origin: (area.left as f32, area.top as f32), phase, start: Instant::now(), frames: 0, was_iconic: false,
            };
            run.draw(if phase == Phase::Up { 1.0 } else { 0.0 })?;
            show_below_dock(view);
            Ok(run)
        };
        match make() {
            Ok(mut run) => {
                run.stage = stage;
                Ok(run)
            }
            Err(e) => {
                if !view.is_invalid() {
                    let _ = DestroyWindow(view);
                }
                if let Some(s) = stage {
                    drop_stage(s);
                }
                Err(e)
            }
        }
    }
}

// ------------------------------------------------------------------ quadros

impl Run {
    fn draw(&self, t: f32) -> Result<()> {
        let (w, h) = self.size;
        let step = self.strip as f32;
        for (i, v) in self.strips.iter().enumerate() {
            let a = i as f32 * step;
            let b = (a + step).min(h);
            let (y0, l0, w0) = line(self.from, self.to, t, a / h);
            let (y1, l1, w1) = line(self.from, self.to, t, b / h);
            // Cada faixa vira um paralelogramo, que emenda com a de baixo.
            let sx = (w0 + w1) / 2.0 / w;
            let lean = ((l1 + w1 / 2.0) - (l0 + w0 / 2.0)) / (b - a);
            // Uma sobra de pixel e meio, coberta pela faixa seguinte, esconde as emendas.
            let sy = (y1 - y0) / (b - a);
            v.SetSize(Vector2 { X: w, Y: (b - a + (1.5 / sy.max(0.02)).ceil()).min(h - a) })?;
            v.SetTransformMatrix(Matrix4x4 {
                M11: sx,
                M21: lean,
                M22: sy,
                M33: 1.0,
                M41: l0 + w0 / 2.0 - w * sx / 2.0 - self.origin.0,
                M42: y0 - self.origin.1,
                M44: 1.0,
                ..Default::default()
            })?;
        }
        self.root.SetOpacity(((1.0 - t) / 0.12).clamp(0.0, 1.0))
    }

    /// `None` = terminou.
    fn step(&mut self) -> Option<()> {
        unsafe {
            self.frames += 1;
            // O palco só sai quando a primeira imagem das faixas já está na tela.
            if self.frames == 3 {
                if let Some(s) = self.stage.take() {
                    drop_stage(s);
                }
            }
            if self.frames <= 3 {
                self.start = Instant::now();
                return Some(());
            }
            let iconic = IsIconic(self.hwnd).as_bool();
            let e = self.start.elapsed();
            match self.phase {
                Phase::Down => {
                    // Foi aberta de novo por outro caminho.
                    if self.was_iconic && !iconic {
                        return None;
                    }
                    self.was_iconic |= iconic;
                    let t = e.as_secs_f32() / DOWN;
                    let _ = self.draw(t.min(1.0));
                    (t < 1.0).then_some(())
                }
                Phase::Up => {
                    let _ = self.draw(1.0 - (e.as_secs_f32() / UP).min(1.0));
                    // Dois quadros a mais, para a imagem encaixar antes de a janela aparecer.
                    if e.as_secs_f32() > UP + 0.035 || !iconic {
                        self.phase = Phase::Hold;
                        self.start = Instant::now();
                        apps::activate_now(self.hwnd);
                    }
                    Some(())
                }
                Phase::Hold => {
                    // Espera a janela e os botões coloridos dela.
                    let ready = !iconic && e.as_millis() > 60 && self.frames % 4 == 0 && buttons::show_now(self.hwnd);
                    let done = ready || e > Duration::from_millis(if iconic { 600 } else { 260 });
                    (!done).then_some(())
                }
            }
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        unsafe {
            if let Some(s) = self.stage.take() {
                drop_stage(s);
            }
            let _ = DestroyWindow(self.view);
        }
    }
}

/// Encerra a animação em curso. Uma janela que estava voltando aparece na hora.
pub fn finish() {
    if let Some(r) = with(|m| m.run.take()).flatten() {
        if r.phase == Phase::Up {
            apps::activate_now(r.hwnd);
        }
    }
}

/// Um passo da animação, chamado pelo laço principal. `true` = ainda há movimento.
pub fn frame() -> bool {
    let list = with(|m| std::mem::take(&mut m.pending)).unwrap_or_default();
    // Várias de uma vez (Win+M, Win+D): somem juntas, como no Windows.
    if let [h] = list[..] {
        let busy = with(|m| m.run.as_ref().is_some_and(|r| r.hwnd == h && r.phase == Phase::Down)) == Some(true);
        if !busy {
            hidden_down(h);
        }
    }
    let Some(run) = with(|m| m.run.take()).flatten() else { return false };
    let mut run = run;
    // Fora do empréstimo: abrir a janela dispara avisos para cá.
    if run.step().is_none() {
        return false;
    }
    with(|m| m.run = Some(run));
    true
}

/// A janela foi minimizada por outro programa ou pelo teclado, e já sumiu.
fn hidden_down(h: HWND) {
    unsafe {
        if !IsIconic(h).as_bool() {
            return;
        }
        let Some(size) = source_size(h) else { return };
        let known = with(|m| m.rects.get(&(h.0 as isize)).copied()).flatten();
        let near = |r: &RECT| (r.right - r.left - size.0).abs() <= 4 && (r.bottom - r.top - size.1).abs() <= 4;
        if let Some(r) = known.filter(near).or_else(|| placement(h, size)) {
            start_down(h, r);
        }
    }
}

/// Tamanho da imagem que o DWM guarda da janela.
fn source_size(h: HWND) -> Option<(i32, i32)> {
    unsafe {
        let own = with(|m| m.hwnd)?;
        let t = DwmRegisterThumbnail(own, h).ok()?;
        let s = DwmQueryThumbnailSourceSize(t);
        let _ = DwmUnregisterThumbnail(t);
        s.ok().map(|s| (s.cx, s.cy))
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn pass_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(h, msg, wp, lp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: Shape = Shape { left: 100.0, top: 50.0, right: 900.0, bottom: 650.0 };
    const TO: (f32, f32, f32) = (1200.0, 1000.0, 40.0);

    #[test]
    fn starts_as_the_window_and_ends_at_the_icon() {
        assert_eq!(line(FROM, TO, 0.0, 0.0), (50.0, 100.0, 800.0));
        assert_eq!(line(FROM, TO, 0.0, 1.0), (650.0, 100.0, 800.0));
        for v in [0.0, 0.5, 1.0] {
            let (y, l, w) = line(FROM, TO, 1.0, v);
            assert!((y - 1000.0).abs() < 0.01 && (l - 1180.0).abs() < 0.01 && (w - 40.0).abs() < 0.01);
        }
    }

    #[test]
    fn lines_never_cross() {
        // Também com a dock por cima da janela.
        for to in [TO, (300.0, 600.0, 40.0)] {
            for t in 0..=50 {
                let mut last = f32::MIN;
                for v in 0..=40 {
                    let (y, _, w) = line(FROM, to, t as f32 / 50.0, v as f32 / 40.0);
                    assert!(y >= last - 0.01 && w >= 39.0 && w <= 801.0, "t={t} v={v} y={y} w={w}");
                    last = y;
                }
            }
        }
    }

    #[test]
    fn half_size() {
        let i = Img { w: 4, h: 2, px: (0..32).collect(), custom: false };
        let h = half(&i);
        assert_eq!((h.w, h.h, h.px.len()), (2, 1, 8));
        assert_eq!(h.px[0], (0 + 4 + 16 + 20) / 4);
    }
}
