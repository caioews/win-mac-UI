//! Mission Control: todas as janelas lado a lado, cada uma no seu monitor.
//!
//! As imagens são as miniaturas ao vivo do próprio Windows (DWM); nenhuma janela é movida de verdade.
//! Cada monitor recebe duas janelas: o palco (papel de parede + miniaturas) e, sobre ele, uma
//! transparente com as legendas e o destaque, que também recebe o mouse e o teclado.
use crate::apps::{self, AppWindow, Img, Scanner};
use crate::config;
use crate::gfx::{self, color, rgba, Gfx, FONT};
use crate::util::*;
use crate::{bar, buttons, dock, settings};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w as wide, Interface, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

/// Janela oculta, dona do atalho de teclado.
pub const CLASS: PCWSTR = wide!("MacDockMission");
const STAGE: PCWSTR = wide!("MacDockMissionStage");
const VIEW: PCWSTR = wide!("MacDockMissionView");
/// Usado por quem precisa saber se a tela cheia em frente é a nossa.
pub const VIEW_NAME: &str = "MacDockMissionView";
const WM_ICONS: u32 = WM_APP + 40;
const T_CHECK: usize = 1;

const OPENING: Duration = Duration::from_millis(280);
const CLOSING: Duration = Duration::from_millis(210);
/// Espaço da legenda abaixo de cada janela.
const CAPTION: f32 = 34.0;
const GAP: f32 = 28.0;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rf {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rf {
    fn of(r: &RECT) -> Self {
        Rf { x: r.left as f32, y: r.top as f32, w: (r.right - r.left) as f32, h: (r.bottom - r.top) as f32 }
    }
    fn mix(self, o: Rf, t: f32) -> Rf {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Rf { x: m(self.x, o.x), y: m(self.y, o.y), w: m(self.w, o.w), h: m(self.h, o.h) }
    }
    fn center(self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

// ------------------------------------------------------------------ organização

/// Distribui as janelas em fileiras dentro de `area`, no maior tamanho que couber, sem ampliar
/// nenhuma e mantendo cada uma perto de onde estava.
pub fn arrange(area: Rf, windows: &[Rf], gap: f32, caption: f32) -> Vec<Rf> {
    let n = windows.len();
    if n == 0 {
        return vec![];
    }
    // As muito pequenas crescem em relação às outras, para continuarem legíveis.
    let big = windows.iter().map(|w| w.w.max(w.h)).fold(1.0, f32::max);
    let boost: Vec<f32> = windows.iter().map(|w| (0.4 * big / w.w.max(w.h).max(1.0)).max(1.0)).collect();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|a, b| windows[*a].center().1.total_cmp(&windows[*b].center().1));

    let mut best: Option<(f32, Vec<Vec<usize>>)> = None;
    for rows in 1..=n {
        let mut groups: Vec<Vec<usize>> = vec![];
        for r in 0..rows {
            let mut g = order[r * n / rows..(r + 1) * n / rows].to_vec();
            g.sort_by(|a, b| windows[*a].center().0.total_cmp(&windows[*b].center().0));
            groups.push(g);
        }
        let mut k = 1.0f32;
        for g in &groups {
            let sum: f32 = g.iter().map(|i| windows[*i].w * boost[*i]).sum();
            k = k.min((area.w - gap * (g.len() - 1) as f32) / sum.max(1.0));
        }
        let tall: f32 = groups.iter().map(|g| g.iter().map(|i| windows[*i].h * boost[*i]).fold(0.0, f32::max)).sum();
        k = k.min((area.h - gap * (rows - 1) as f32 - caption * rows as f32) / tall.max(1.0));
        if k > 0.0 && best.as_ref().map_or(true, |b| k > b.0 + 0.001) {
            best = Some((k, groups));
        }
    }
    // Só falta espaço com dezenas de janelas; aí aceita ficarem minúsculas.
    let (k, groups) = best.unwrap_or((0.02, vec![order]));
    let size = |i: usize| {
        let s = (k * boost[i]).min(1.0);
        (windows[i].w * s, windows[i].h * s)
    };
    let heights: Vec<f32> = groups.iter().map(|g| g.iter().map(|i| size(*i).1).fold(0.0, f32::max)).collect();
    let used: f32 = heights.iter().sum::<f32>() + groups.len() as f32 * caption + gap * (groups.len() - 1) as f32;
    let mut y = area.y + (area.h - used) / 2.0;
    let mut out = vec![Rf::default(); n];
    for (g, h) in groups.iter().zip(&heights) {
        let w: f32 = g.iter().map(|i| size(*i).0).sum::<f32>() + gap * (g.len() - 1) as f32;
        let mut x = area.x + (area.w - w) / 2.0;
        for i in g {
            let (iw, ih) = size(*i);
            out[*i] = Rf { x, y: y + (h - ih) / 2.0, w: iw, h: ih };
            x += iw + gap;
        }
        y += h + caption + gap;
    }
    out
}

/// Próxima janela na direção da seta.
fn neighbor(rects: &[Rf], from: usize, dx: f32, dy: f32) -> usize {
    let (x, y) = rects[from].center();
    let mut best = (f32::MAX, from);
    for (i, r) in rects.iter().enumerate() {
        let (cx, cy) = r.center();
        let ahead = (cx - x) * dx + (cy - y) * dy;
        let side = ((cx - x) * dy).abs() + ((cy - y) * dx).abs();
        if i != from && ahead > 1.0 && ahead + side * 2.0 < best.0 {
            best = (ahead + side * 2.0, i);
        }
    }
    best.1
}

// ------------------------------------------------------------------ papel de parede

struct Paper {
    w: i32,
    h: i32,
    px: Vec<u8>,
}

type PaperKey = (PathBuf, Option<std::time::SystemTime>, i32, i32);

/// Lê o papel de parede do monitor em meia resolução (fica atrás e escurecido; não se nota).
/// Fica guardado (cerca de 2 MB por monitor), pois decodificar atrasaria cada abertura.
fn wallpaper(m: &Monitor) -> Option<Rc<Paper>> {
    thread_local! {
        static CACHE: RefCell<HashMap<isize, (PaperKey, Rc<Paper>)>> = RefCell::new(HashMap::new());
    }
    unsafe {
        let d: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
        let mut file = None;
        for i in 0..d.GetMonitorDevicePathCount().ok()? {
            let Ok(id) = d.GetMonitorDevicePathAt(i) else { continue };
            if d.GetMonitorRECT(PCWSTR(id.0)).is_ok_and(|r| r == m.rect) {
                if let Ok(p) = d.GetWallpaper(PCWSTR(id.0)) {
                    file = p.to_string().ok().filter(|s| !s.is_empty()).map(PathBuf::from);
                    CoTaskMemFree(Some(p.0 as *const _));
                }
            }
            CoTaskMemFree(Some(id.0 as *const _));
        }
        let file = file?;
        let when = std::fs::metadata(&file).and_then(|f| f.modified()).ok();
        let key: PaperKey = (file, when, m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
        if let Some(p) = CACHE.with(|c| c.borrow().get(&m.handle).filter(|e| e.0 == key).map(|e| e.1.clone())) {
            return Some(p);
        }
        let name = w(&key.0.to_string_lossy());
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = f.CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut iw, mut ih) = (0u32, 0u32);
        frame.GetSize(&mut iw, &mut ih).ok()?;
        let (tw, th) = (((m.rect.right - m.rect.left) / 2) as u32, ((m.rect.bottom - m.rect.top) / 2) as u32);
        if iw == 0 || ih == 0 || tw == 0 || th == 0 {
            return None;
        }
        // Preenche a tela e corta a sobra, como o ajuste "Preencher" do Windows.
        let k = (tw as f32 / iw as f32).max(th as f32 / ih as f32);
        let (sw, sh) = (((iw as f32 * k).round() as u32).max(tw), ((ih as f32 * k).round() as u32).max(th));
        let scaler = f.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeFant).ok()?;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut px = vec![0u8; (tw * th * 4) as usize];
        let cut = WICRect { X: ((sw - tw) / 2) as i32, Y: ((sh - th) / 2) as i32, Width: tw as i32, Height: th as i32 };
        conv.CopyPixels(&cut, tw * 4, &mut px).ok()?;
        for b in px.iter_mut() {
            *b = (*b as u32 * 150 / 255) as u8;
        }
        let paper = Rc::new(Paper { w: tw as i32, h: th as i32, px });
        CACHE.with(|c| c.borrow_mut().insert(m.handle, (key, paper.clone())));
        Some(paper)
    }
}

// ------------------------------------------------------------------ estado

struct Stage {
    mon: Monitor,
    stage: HWND,
    view: HWND,
    _paper: Option<Rc<Paper>>,
    _target: DesktopWindowTarget,
    /// Legendas e cartões; aparecem quando a animação termina.
    layer: ContainerVisual,
    ring: ShapeVisual,
    ring_geo: CompositionRoundedRectangleGeometry,
}

struct Item {
    hwnd: HWND,
    path: String,
    title: String,
    stage: usize,
    minimized: bool,
    thumb: isize,
    /// Miniatura dos botões coloridos, que são uma janela à parte.
    lights: Option<(isize, Rf)>,
    from: Rf,
    to: Rf,
    now: Rf,
    visuals: Vec<SpriteVisual>,
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening,
    Open,
    Closing,
}

struct Mission {
    gfx: Rc<Gfx>,
    stages: Vec<Stage>,
    items: Vec<Item>,
    phase: Phase,
    start: Instant,
    sel: Option<usize>,
    previous: HWND,
    mouse: POINT,
    empty: Option<SpriteVisual>,
}

struct Key {
    hwnd: HWND,
    combo: u32,
}

thread_local! {
    static KEY: RefCell<Option<Key>> = const { RefCell::new(None) };
    static UI: RefCell<Option<Mission>> = const { RefCell::new(None) };
    static SCAN: RefCell<Scanner> = RefCell::new(Scanner::default());
}

/// Ícones já lidos, por programa. A leitura é lenta e acontece em outra thread.
static ICONS: Mutex<Option<HashMap<String, Option<Arc<Img>>>>> = Mutex::new(None);

fn cached_icon(path: &str) -> Option<Option<Arc<Img>>> {
    ICONS.lock().ok()?.as_ref()?.get(path).cloned()
}

fn with<R>(f: impl FnOnce(&mut Mission) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

pub fn register_classes() {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (name, proc) in [
            (CLASS, key_proc as unsafe extern "system" fn(_, _, _, _) -> _),
            (STAGE, stage_proc),
            (VIEW, view_proc),
        ] {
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
    if !cfg.mission_enabled {
        return destroy();
    }
    if KEY.with(|k| k.borrow().as_ref().is_some_and(|k| k.combo == cfg.mission_key)) {
        return;
    }
    destroy();
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, HINSTANCE::from(inst), None,
        ) else {
            return;
        };
        let (m, name) = if cfg.mission_key == 1 { (MOD_CONTROL, "Ctrl+↑") } else { (MOD_CONTROL | MOD_ALT, "Ctrl+Alt+↑") };
        let own = cfg.mission_key == 2;
        if own {
            crate::keys::bind_mission(Some(hwnd));
        }
        let ok = own || RegisterHotKey(hwnd, 1, m | MOD_NOREPEAT, VK_UP.0 as u32).is_ok();
        KEY.with(|k| *k.borrow_mut() = Some(Key { hwnd, combo: cfg.mission_key }));
        if !ok {
            crate::error_box(&format!(
                "O atalho {name} já está em uso por outro programa.\n\nEscolha outro em Ajustes > Mission Control, ou use o ícone da barra superior."
            ));
        }
    }
}

/// Fecha tudo na hora, sem animação.
pub fn destroy() {
    finish();
    if let Some(k) = KEY.with(|k| k.borrow_mut().take()) {
        unsafe {
            crate::keys::bind_mission(None);
            let _ = UnregisterHotKey(k.hwnd, 1);
            let _ = DestroyWindow(k.hwnd);
        }
    }
}

pub fn toggle() {
    if UI.with(|u| u.try_borrow().map_or(true, |u| u.is_some())) {
        close(None, true);
    } else if let Err(e) = open() {
        finish();
        crate::error_box(&format!("Não foi possível abrir o Mission Control.\n\n{e}"));
    }
}

fn finish() {
    let m = UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.take()));
    drop(m);
}

impl Drop for Mission {
    fn drop(&mut self) {
        unsafe {
            for i in &self.items {
                let _ = DwmUnregisterThumbnail(i.thumb);
                if let Some(l) = i.lights {
                    let _ = DwmUnregisterThumbnail(l.0);
                }
            }
            for s in &self.stages {
                let _ = DestroyWindow(s.view);
                let _ = DestroyWindow(s.stage);
            }
        }
    }
}

fn frame_rect(h: HWND) -> Option<Rf> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).ok()? };
    (r.right > r.left && r.bottom > r.top).then(|| Rf::of(&r))
}

/// Janelas abertas, da frente para trás, incluindo a de ajustes.
fn windows_open() -> Vec<AppWindow> {
    let mut v = SCAN.with(|s| s.borrow_mut().scan());
    unsafe {
        if let Ok(own) = FindWindowW(settings::CLASS, None) {
            if !own.is_invalid() && IsWindowVisible(own).as_bool() {
                // Procura a posição dela entre as outras.
                let mut below = GetWindow(own, GW_HWNDNEXT).unwrap_or_default();
                let mut at = v.len();
                while !below.is_invalid() {
                    if let Some(i) = v.iter().position(|w| w.hwnd == below) {
                        at = i;
                        break;
                    }
                    below = GetWindow(below, GW_HWNDNEXT).unwrap_or_default();
                }
                v.insert(at, AppWindow { hwnd: own, path: apps::SETTINGS.into() });
            }
        }
    }
    v
}

fn open() -> Result<()> {
    unsafe {
        let gfx = gfx::shared()?;
        let previous = GetForegroundWindow();
        let cfg = config::get();
        let mut m = Mission {
            gfx, stages: vec![], items: vec![], phase: Phase::Opening, start: Instant::now(), sel: None, previous, mouse: cursor(), empty: None,
        };
        for mon in monitors() {
            let s = m.create_stage(mon)?;
            m.stages.push(s);
        }
        let mut z: Vec<AppWindow> = windows_open();
        z.reverse(); // a primeira miniatura registrada fica por baixo
        for a in z {
            let minimized = IsIconic(a.hwnd).as_bool();
            if minimized && !cfg.mission_minimized {
                continue;
            }
            let at = MonitorFromWindow(a.hwnd, MONITOR_DEFAULTTONEAREST).0 as isize;
            let Some(stage) = m.stages.iter().position(|s| s.mon.handle == at) else { continue };
            let st = &m.stages[stage];
            let from = if minimized {
                // Sem imagem para mostrar: vira um cartão com o ícone.
                let r = Rf::of(&st.mon.rect);
                let (w, h) = (r.w * 0.3, r.w * 0.3 * 0.62);
                Rf { x: r.x + (r.w - w) / 2.0, y: r.y + r.h - h, w, h }
            } else {
                match frame_rect(a.hwnd) {
                    Some(r) => r,
                    None => continue,
                }
            };
            let mut thumb = 0;
            let mut lights = None;
            if !minimized {
                let Ok(t) = DwmRegisterThumbnail(st.stage, a.hwnd) else { continue };
                thumb = t;
                lights = buttons::overlay_of(a.hwnd).and_then(|o| {
                    let mut r = RECT::default();
                    GetWindowRect(o, &mut r).ok()?;
                    let r = Rf::of(&r);
                    Some((DwmRegisterThumbnail(st.stage, o).ok()?, Rf { x: r.x - from.x, y: r.y - from.y, ..r }))
                });
            }
            m.items.push(Item {
                hwnd: a.hwnd, title: title(a.hwnd), path: a.path, stage, minimized, thumb, lights, from, to: from, now: from, visuals: vec![],
            });
        }
        m.place();
        m.captions();
        m.start = Instant::now();
        m.move_all(0.0);
        m.show();
        m.load_icons();
        UI.with(|u| *u.borrow_mut() = Some(m));
        Ok(())
    }
}

/// Volta tudo ao lugar. Com uma escolha, ela vem para a frente.
fn close(choice: Option<usize>, give_back: bool) {
    // A troca de foco dispara mensagens para cá; por isso acontece fora do empréstimo.
    let focus = with(|m| {
        if m.phase == Phase::Closing {
            return None;
        }
        m.phase = Phase::Closing;
        m.hide_captions();
        if let Some(i) = choice.filter(|i| *i < m.items.len()) {
            m.raise(i);
            return Some(Some(m.items[i].hwnd));
        }
        Some(give_back.then_some(m.previous))
    })
    .flatten();
    // Já estava fechando.
    let Some(focus) = focus else { return };
    if let Some(h) = focus.filter(|h| !h.is_invalid()) {
        if choice.is_some() {
            apps::activate_now(h);
        } else {
            unsafe {
                let _ = SetForegroundWindow(h);
            }
        }
    }
    with(|m| {
        for i in m.items.iter_mut() {
            i.from = i.now;
            i.to = if i.minimized { i.now } else { frame_rect(i.hwnd).unwrap_or(i.now) };
        }
        m.start = Instant::now();
    });
}

/// Um passo da animação, chamado pelo laço principal. `true` = ainda há movimento.
pub fn frame() -> bool {
    let r = with(|m| m.step());
    if r == Some(None) {
        finish();
    }
    r.flatten().unwrap_or(false)
}

impl Mission {
    fn create_stage(&self, mon: Monitor) -> Result<Stage> {
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None)?.into();
            let r = mon.rect;
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            let stage = CreateWindowExW(ex | WS_EX_NOACTIVATE, STAGE, PCWSTR::null(), WS_POPUP, r.left, r.top, w, h, None, None, inst, None)?;
            let view = match CreateWindowExW(
                ex | WS_EX_NOREDIRECTIONBITMAP, VIEW, wide!("Mission Control"), WS_POPUP, r.left, r.top, w, h, stage, None, inst, None,
            ) {
                Ok(v) => v,
                Err(e) => {
                    let _ = DestroyWindow(stage);
                    return Err(e);
                }
            };
            for h in [stage, view] {
                let on = TRUE;
                // Invisível até estar tudo no lugar, e sem a animação de abertura do Windows.
                let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &on as *const _ as *const _, 4);
                let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as *const _, 4);
            }
            let c = &self.gfx.compositor;
            let build = || -> Result<_> {
                let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(view, true)?;
                let root = c.CreateContainerVisual()?;
                target.SetRoot(&root)?;
                let layer = c.CreateContainerVisual()?;
                layer.SetOpacity(0.0)?;
                let ring = c.CreateShapeVisual()?;
                ring.SetIsVisible(false)?;
                let ring_geo = c.CreateRoundedRectangleGeometry()?;
                ring_geo.SetCornerRadius(Vector2 { X: 7.0 * mon.scale, Y: 7.0 * mon.scale })?;
                let shape = c.CreateSpriteShapeWithGeometry(&ring_geo)?;
                shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(0, 122, 255, 1.0))?)?;
                shape.SetStrokeThickness(4.0 * mon.scale)?;
                ring.Shapes()?.Append(&shape)?;
                root.Children()?.InsertAtTop(&layer)?;
                root.Children()?.InsertAtTop(&ring)?;
                Ok((target, layer, ring, ring_geo))
            };
            match build() {
                Ok((target, layer, ring, ring_geo)) => {
                    let paper = wallpaper(&mon);
                    if let Some(p) = &paper {
                        SetWindowLongPtrW(stage, GWLP_USERDATA, &**p as *const Paper as isize);
                    }
                    Ok(Stage { mon, stage, view, _paper: paper, _target: target, layer, ring, ring_geo })
                }
                Err(e) => {
                    let _ = DestroyWindow(view);
                    let _ = DestroyWindow(stage);
                    Err(e)
                }
            }
        }
    }

    /// Calcula o lugar de cada janela no seu monitor.
    fn place(&mut self) {
        for (n, st) in self.stages.iter().enumerate() {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let area = unsafe {
                if GetMonitorInfoW(HMONITOR(st.mon.handle as *mut _), &mut mi).as_bool() { Rf::of(&mi.rcWork) } else { Rf::of(&st.mon.rect) }
            };
            let s = st.mon.scale;
            let pad = 36.0 * s;
            let area = Rf { x: area.x + pad, y: area.y + pad * 0.7, w: area.w - pad * 2.0, h: area.h - pad * 1.4 };
            let here: Vec<usize> = (0..self.items.len()).filter(|i| self.items[*i].stage == n).collect();
            let sizes: Vec<Rf> = here
                .iter()
                .map(|i| {
                    let it = &self.items[*i];
                    if it.minimized { it.from } else { frame_rect(it.hwnd).unwrap_or(it.from) }
                })
                .collect();
            for (i, r) in here.iter().zip(arrange(area, &sizes, GAP * s, CAPTION * s)) {
                self.items[*i].to = r;
                if self.items[*i].minimized {
                    // O cartão surge direto no lugar.
                    self.items[*i].from = r;
                }
            }
        }
    }

    fn step(&mut self) -> Option<bool> {
        let len = match self.phase {
            Phase::Open => return Some(false),
            Phase::Opening => OPENING,
            Phase::Closing => CLOSING,
        };
        let t = (self.start.elapsed().as_secs_f32() / len.as_secs_f32()).min(1.0);
        self.move_all(1.0 - (1.0 - t).powi(3));
        if t < 1.0 {
            return Some(true);
        }
        if self.phase == Phase::Closing {
            return None;
        }
        self.phase = Phase::Open;
        self.show_captions();
        Some(false)
    }

    fn move_all(&mut self, t: f32) {
        for i in 0..self.items.len() {
            let it = &mut self.items[i];
            it.now = it.from.mix(it.to, t);
            if it.minimized {
                continue;
            }
            let o = self.stages[it.stage].mon.rect;
            let put = |thumb: isize, r: Rf| unsafe {
                let (x, y) = (r.x - o.left as f32, r.y - o.top as f32);
                let p = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_SOURCECLIENTAREAONLY,
                    rcDestination: RECT {
                        left: x.round() as i32,
                        top: y.round() as i32,
                        right: (x + r.w).round() as i32,
                        bottom: (y + r.h).round() as i32,
                    },
                    fVisible: TRUE,
                    fSourceClientAreaOnly: FALSE,
                    ..Default::default()
                };
                let _ = DwmUpdateThumbnailProperties(thumb, &p);
            };
            put(it.thumb, it.now);
            if let Some((l, r)) = it.lights {
                let full = frame_rect(it.hwnd).map_or(it.now.w, |f| f.w).max(1.0);
                let k = it.now.w / full;
                put(l, Rf { x: it.now.x + r.x * k, y: it.now.y + r.y * k, w: r.w * k, h: r.h * k });
            }
        }
    }

    /// Mostra o palco já pronto, com a dock e a barra superior por cima dele.
    fn show(&self) {
        unsafe {
            for s in &self.stages {
                for h in [s.stage, s.view] {
                    let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    let _ = UpdateWindow(h);
                }
            }
            for s in &self.stages {
                let off = FALSE;
                for h in [s.stage, s.view] {
                    let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &off as *const _ as *const _, 4);
                }
            }
            // O teclado vai para o monitor onde está o mouse.
            let at = MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY).0 as isize;
            if let Some(s) = self.stages.iter().find(|s| s.mon.handle == at).or(self.stages.first()) {
                take_focus(s.view);
                SetTimer(s.view, T_CHECK, 500, None);
            }
            // Depois do foco, que traz o painel para cima de tudo.
            for c in [bar::CLASS, dock::VIEW_CLASS, dock::INPUT_CLASS] {
                if let Ok(h) = FindWindowW(c, None) {
                    let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
        }
    }

    /// Recoloca a miniatura por cima das outras.
    fn raise(&mut self, i: usize) {
        let stage = self.stages[self.items[i].stage].stage;
        let it = &mut self.items[i];
        if it.minimized {
            return;
        }
        unsafe {
            if let Ok(t) = DwmRegisterThumbnail(stage, it.hwnd) {
                let _ = DwmUnregisterThumbnail(std::mem::replace(&mut it.thumb, t));
            }
            if let (Some(l), Some(o)) = (it.lights.as_mut(), buttons::overlay_of(it.hwnd)) {
                if let Ok(t) = DwmRegisterThumbnail(stage, o) {
                    let _ = DwmUnregisterThumbnail(std::mem::replace(&mut l.0, t));
                }
            }
        }
    }

    // -------------------------------------------------------------- legendas

    fn captions(&mut self) {
        for i in 0..self.items.len() {
            let v = self.caption(i).unwrap_or_default();
            let it = &mut self.items[i];
            if let Ok(c) = self.stages[it.stage].layer.Children() {
                for old in it.visuals.drain(..) {
                    let _ = c.Remove(&old);
                }
                for n in &v {
                    let _ = c.InsertAtTop(n);
                }
            }
            it.visuals = v;
        }
        if self.items.is_empty() && self.empty.is_none() {
            self.empty = self.message().ok();
        }
    }

    fn message(&self) -> Result<SpriteVisual> {
        let at = unsafe { MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY).0 as isize };
        let st = self.stages.iter().find(|s| s.mon.handle == at).unwrap_or(&self.stages[0]);
        let (brush, size) = self.gfx.label("Nenhuma janela aberta", st.mon.scale, true)?;
        let r = Rf::of(&st.mon.rect);
        let v = self.gfx.compositor.CreateSpriteVisual()?;
        v.SetBrush(&brush)?;
        v.SetSize(size)?;
        v.SetOffset(Vector3 { X: ((r.w - size.X) / 2.0).round(), Y: ((r.h - size.Y) / 2.0).round(), Z: 0.0 })?;
        st.layer.Children()?.InsertAtTop(&v)?;
        Ok(v)
    }

    /// Ícone e título abaixo da janela; nas minimizadas, também o cartão.
    fn caption(&self, i: usize) -> Result<Vec<SpriteVisual>> {
        let it = &self.items[i];
        let st = &self.stages[it.stage];
        let (s, o) = (st.mon.scale, st.mon.rect);
        let r = Rf { x: it.to.x - o.left as f32, y: it.to.y - o.top as f32, ..it.to };
        let icon = cached_icon(&it.path).flatten();
        let c = &self.gfx.compositor;
        let mut out = vec![];
        let mut sprite = |brush: &CompositionSurfaceBrush, x: f32, y: f32, w: f32, h: f32| -> Result<()> {
            let v = c.CreateSpriteVisual()?;
            v.SetBrush(brush)?;
            v.SetSize(Vector2 { X: w, Y: h })?;
            v.SetOffset(Vector3 { X: x.round(), Y: y.round(), Z: 0.0 })?;
            out.push(v);
            Ok(())
        };
        if it.minimized {
            let (w, h) = (r.w.ceil(), r.h.ceil());
            let b = self.gfx.surface(w, h, |ctx| unsafe {
                let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, radiusX: 9.0 * s, radiusY: 9.0 * s };
                ctx.FillRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&rgba(40, 40, 44, 0.72), None)?);
                ctx.DrawRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&rgba(255, 255, 255, 0.18), None)?, 1.0, None);
                if let Some(img) = &icon {
                    let side = (h * 0.5).min(64.0 * s);
                    self.gfx.draw_at(ctx, img, (w - side) / 2.0, (h - side) / 2.0, side)?;
                }
                Ok(())
            })?;
            sprite(&b, r.x, r.y, w, h)?;
        }
        unsafe {
            let f = self.gfx.dwrite.CreateTextFormat(
                &HSTRING::from(FONT), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 13.0 * s, wide!("pt-BR"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTrimming(
                &DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() },
                &self.gfx.dwrite.CreateEllipsisTrimmingSign(&f)?,
            )?;
            let (h, side, pad) = ((26.0 * s).ceil(), 18.0 * s, 9.0 * s);
            let lead = if icon.is_some() { side + 6.0 * s } else { 0.0 };
            let text: Vec<u16> = it.title.encode_utf16().collect();
            // Pode passar um pouco da largura da janela, até quase encostar na vizinha.
            let room = (r.w + (GAP - 8.0) * s - pad * 2.0 - lead).clamp(20.0 * s, 460.0 * s);
            let l = self.gfx.dwrite.CreateTextLayout(&text, &f, room, h)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            let w = (m.width.min(room) + lead + pad * 2.0).ceil();
            let b = self.gfx.surface(w, h, |ctx| {
                ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, radiusX: h / 2.0, radiusY: h / 2.0 };
                ctx.FillRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&rgba(20, 20, 22, 0.62), None)?);
                if let Some(img) = &icon {
                    self.gfx.draw_at(ctx, img, pad, (h - side) / 2.0, side)?;
                }
                let ink = ctx.CreateSolidColorBrush(&rgba(255, 255, 255, 0.95), None)?;
                ctx.DrawTextLayout(D2D_POINT_2F { x: pad + lead, y: 0.0 }, &l, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
                Ok(())
            })?;
            sprite(&b, r.x + (r.w - w) / 2.0, r.y + r.h + 7.0 * s, w, h)?;
        }
        Ok(out)
    }

    fn show_captions(&mut self) {
        for s in &self.stages {
            let fade = || -> Result<()> {
                let a = self.gfx.compositor.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(1.0, 1.0)?;
                a.SetDuration(windows::Foundation::TimeSpan { Duration: 1_200_000 })?;
                s.layer.StartAnimation(&HSTRING::from("Opacity"), &a)
            };
            if fade().is_err() {
                let _ = s.layer.SetOpacity(1.0);
            }
        }
        // Se o mouse já estiver mexendo, o destaque aparece no próximo movimento.
        self.draw_ring();
    }

    fn hide_captions(&mut self) {
        for s in &self.stages {
            let _ = s.layer.StopAnimation(&HSTRING::from("Opacity"));
            let _ = s.layer.SetOpacity(0.0);
            let _ = s.ring.SetIsVisible(false);
        }
    }

    fn draw_ring(&self) {
        for (n, st) in self.stages.iter().enumerate() {
            let it = self.sel.and_then(|i| self.items.get(i)).filter(|i| i.stage == n && self.phase == Phase::Open);
            let Some(it) = it else {
                let _ = st.ring.SetIsVisible(false);
                continue;
            };
            let (s, o) = (st.mon.scale, st.mon.rect);
            let g = 4.0 * s;
            let place = || -> Result<()> {
                st.ring.SetOffset(Vector3 { X: (it.to.x - o.left as f32 - g * 2.0).round(), Y: (it.to.y - o.top as f32 - g * 2.0).round(), Z: 0.0 })?;
                let (w, h) = (it.to.w.round() + g * 4.0, it.to.h.round() + g * 4.0);
                st.ring.SetSize(Vector2 { X: w, Y: h })?;
                st.ring_geo.SetOffset(Vector2 { X: g, Y: g })?;
                st.ring_geo.SetSize(Vector2 { X: w - g * 2.0, Y: h - g * 2.0 })?;
                st.ring.SetIsVisible(true)
            };
            let _ = place();
        }
    }

    fn select(&mut self, i: Option<usize>) {
        if i != self.sel {
            self.sel = i;
            self.draw_ring();
        }
    }

    fn at(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (x as f32, y as f32);
        self.items.iter().position(|i| {
            let cap = CAPTION * self.stages[i.stage].mon.scale;
            x >= i.to.x && x < i.to.x + i.to.w && y >= i.to.y && y < i.to.y + i.to.h + cap
        })
    }

    /// Setas e Tab. A primeira tecla marca a janela que estava em uso.
    fn navigate(&mut self, k: VIRTUAL_KEY, back: bool) {
        let n = self.items.len();
        if n == 0 || self.phase == Phase::Closing {
            return;
        }
        let next = match (self.sel, k) {
            (None, _) => self.items.iter().position(|i| i.hwnd == self.previous).unwrap_or(n - 1),
            // A lista vai de trás para a frente; Tab segue da mais recente para a mais antiga.
            (Some(i), VK_TAB) => if back { (i + 1) % n } else { (i + n - 1) % n },
            (Some(i), _) => {
                let rects: Vec<Rf> = self.items.iter().map(|i| i.to).collect();
                let (dx, dy) = match k {
                    VK_LEFT => (-1.0, 0.0),
                    VK_RIGHT => (1.0, 0.0),
                    VK_UP => (0.0, -1.0),
                    _ => (0.0, 1.0),
                };
                neighbor(&rects, i, dx, dy)
            }
        };
        self.select(Some(next));
    }

    /// Alguma janela fechou enquanto o painel estava aberto: rearruma as outras.
    fn check(&mut self) {
        if self.phase != Phase::Open {
            return;
        }
        let before = self.items.len();
        let picked = self.sel.map(|i| self.items[i].hwnd);
        for i in (0..before).rev() {
            if unsafe { !IsWindow(self.items[i].hwnd).as_bool() } {
                let it = self.items.remove(i);
                unsafe {
                    let _ = DwmUnregisterThumbnail(it.thumb);
                    if let Some(l) = it.lights {
                        let _ = DwmUnregisterThumbnail(l.0);
                    }
                }
                if let Ok(c) = self.stages[it.stage].layer.Children() {
                    it.visuals.iter().for_each(|v| {
                        let _ = c.Remove(v);
                    });
                }
            }
        }
        if self.items.len() != before {
            self.sel = picked.and_then(|h| self.items.iter().position(|i| i.hwnd == h));
            self.hide_captions();
            self.items.iter_mut().for_each(|i| i.from = i.now);
            self.place();
            self.captions();
            self.phase = Phase::Opening;
            self.start = Instant::now();
        }
    }

    fn load_icons(&self) {
        let mut need: Vec<String> = self.items.iter().map(|i| i.path.clone()).filter(|p| cached_icon(p).is_none()).collect();
        need.sort();
        need.dedup();
        let Some(h) = self.stages.first().map(|s| s.view.0 as isize).filter(|_| !need.is_empty()) else { return };
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            for p in need {
                let i = apps::small_icon(&p).map(Arc::new);
                if let Ok(mut m) = ICONS.lock() {
                    m.get_or_insert_with(HashMap::new).insert(p, i);
                }
            }
            let _ = PostMessageW(HWND(h as *mut _), WM_ICONS, WPARAM(0), LPARAM(0));
            CoUninitialize();
        });
    }
}

// ------------------------------------------------------------------ mensagens

unsafe extern "system" fn key_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => toggle(),
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn stage_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            // Durante a abertura o estado ainda não está guardado; o papel vem pelo ponteiro da janela.
            let paper = GetWindowLongPtrW(h, GWLP_USERDATA) as *const Paper;
            if let Some(p) = paper.as_ref() {
                let mut bi = BITMAPINFO::default();
                bi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: p.w,
                    biHeight: -p.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                };
                SetStretchBltMode(dc, HALFTONE);
                StretchDIBits(dc, 0, 0, r.right, r.bottom, 0, 0, p.w, p.h, Some(p.px.as_ptr() as *const _), &bi, DIB_RGB_COLORS, SRCCOPY);
            } else {
                let b = CreateSolidBrush(COLORREF(0x0026_201e));
                FillRect(dc, &r, b);
                let _ = DeleteObject(b);
            }
            let _ = EndPaint(h, &ps);
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn view_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Posição na tela, a mesma medida usada na organização.
    let point = || {
        let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
        let _ = ClientToScreen(h, &mut p);
        p
    };
    match msg {
        // Clicar no outro monitor não troca o foco entre as nossas janelas.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let now = cursor();
            let p = point();
            with(|m| {
                // As janelas chegam sob o mouse parado; isso não é escolha.
                if now != m.mouse && m.phase == Phase::Open {
                    m.mouse = now;
                    let i = m.at(p.x, p.y);
                    m.select(i);
                }
            });
        }
        WM_LBUTTONUP => {
            let p = point();
            // Clique no vazio volta para onde estava.
            if let Some(i) = with(|m| m.at(p.x, p.y)) {
                close(i, i.is_none());
            }
        }
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_ESCAPE => close(None, true),
            VK_RETURN | VK_SPACE => {
                let i = with(|m| m.sel).flatten();
                close(i, i.is_none());
            }
            k @ (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_TAB) => {
                let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                with(|m| m.navigate(k, back));
            }
            _ => {}
        },
        // Soltar o Alt do atalho não deve abrir o menu da janela.
        WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_KEYMENU as usize => {}
        WM_ICONS => {
            with(|m| {
                if m.phase != Phase::Closing {
                    m.captions();
                }
            });
        }
        WM_TIMER => {
            // Sem o foco, o painel não receberia o Esc: fecha em vez de ficar preso na tela.
            let front = GetForegroundWindow();
            if with(|m| m.phase == Phase::Open && !m.stages.iter().any(|s| s.view == front)) == Some(true) {
                close(None, false);
            } else {
                with(|m| m.check());
            }
        }
        // Outro programa veio para a frente (dock, Alt+Tab): sai do caminho sem tirar o foco dele.
        WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => close(None, false),
        WM_DISPLAYCHANGE => {
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_CLOSE => finish(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(area: Rf, w: &[Rf]) -> Vec<Rf> {
        let v = arrange(area, w, 20.0, 30.0);
        assert_eq!(v.len(), w.len());
        for (i, a) in v.iter().enumerate() {
            assert!(a.w <= w[i].w + 0.1 && a.h <= w[i].h + 0.1, "ampliou {a:?}");
            assert!((a.w / a.h - w[i].w / w[i].h).abs() < 0.02, "deformou {a:?}");
            assert!(a.x >= area.x - 0.1 && a.x + a.w <= area.x + area.w + 0.1, "saiu {a:?}");
            assert!(a.y >= area.y - 0.1 && a.y + a.h + 30.0 <= area.y + area.h + 0.1, "saiu {a:?}");
            for b in &v[i + 1..] {
                let apart = a.x + a.w <= b.x + 0.1 || b.x + b.w <= a.x + 0.1 || a.y + a.h + 30.0 <= b.y + 0.1 || b.y + b.h + 30.0 <= a.y + 0.1;
                assert!(apart, "sobrepôs {a:?} {b:?}");
            }
        }
        v
    }

    #[test]
    fn arrange_never_overlaps() {
        let area = Rf { x: -1600.0, y: 40.0, w: 1600.0, h: 900.0 };
        let full = Rf { x: -1600.0, y: 0.0, w: 1600.0, h: 900.0 };
        for n in 1..=30 {
            check(area, &vec![full; n]);
        }
        // Tamanhos variados, com diálogo pequeno e janela estreita.
        let mix: Vec<Rf> = (0..14)
            .map(|i| Rf { x: -1600.0 + 90.0 * i as f32, y: 37.0 * (i % 5) as f32, w: 200.0 + 230.0 * (i % 6) as f32, h: 120.0 + 210.0 * (i % 4) as f32 })
            .collect();
        for n in 1..=14 {
            check(area, &mix[..n]);
        }
        assert!(arrange(area, &[], 20.0, 30.0).is_empty());
    }

    #[test]
    fn keeps_sides_and_size() {
        let area = Rf { x: 0.0, y: 0.0, w: 1920.0, h: 1000.0 };
        let l = Rf { x: 0.0, y: 0.0, w: 960.0, h: 900.0 };
        let r = Rf { x: 960.0, ..l };
        let v = check(area, &[r, l]);
        assert!(v[1].x < v[0].x);
        // Uma janela pequena sozinha fica do tamanho que é.
        let one = Rf { x: 5.0, y: 5.0, w: 400.0, h: 300.0 };
        assert_eq!((check(area, &[one])[0].w, check(area, &[one])[0].h), (400.0, 300.0));
    }

    #[test]
    fn arrows() {
        let g: Vec<Rf> = (0..4).map(|i| Rf { x: 100.0 * (i % 2) as f32, y: 100.0 * (i / 2) as f32, w: 80.0, h: 80.0 }).collect();
        assert_eq!(neighbor(&g, 0, 1.0, 0.0), 1);
        assert_eq!(neighbor(&g, 0, 0.0, 1.0), 2);
        assert_eq!(neighbor(&g, 3, -1.0, 0.0), 2);
        assert_eq!(neighbor(&g, 0, -1.0, 0.0), 0);
    }
}
