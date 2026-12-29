//! A dock. Duas janelas: uma só desenha (cliques passam por ela) e outra, invisível, recebe o mouse
//! apenas na área ocupada pela dock.
use crate::apps::{self, key_of, AppWindow, Scanner, LAUNCHPAD, SETTINGS, TRASH};
use crate::config::{self, Config, Pin};
use crate::gfx::{self, color, rgba, Gfx};
use crate::util::*;
use crate::{settings, taskbar};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use windows::core::{w as wide, Interface, Result, PCWSTR};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

pub const INPUT_CLASS: PCWSTR = wide!("MacDockInput");
pub const VIEW_CLASS: PCWSTR = wide!("MacDockView");
const WM_TRASH: u32 = WM_APP + 10;

const T_TICK: usize = 1;
const T_REFRESH: usize = 2;
const T_ICONS: usize = 3;
const T_HIDE: usize = 4;

thread_local! {
    static DOCK: RefCell<Option<Dock>> = const { RefCell::new(None) };
}

/// Devolve None se a dock estiver desligada ou já em uso (mensagem reentrante).
fn with<R>(f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|d| d.try_borrow_mut().ok().and_then(|mut d| d.as_mut().map(f)))
}

struct Item {
    key: String,
    path: String,
    args: String,
    name: String,
    /// Posição em `config.pins`, se for fixado.
    pin: Option<usize>,
    windows: Vec<HWND>,
    separator: bool,
    leaving: bool,
    visual: SpriteVisual,
    dot: SpriteVisual,
    grow: f32,
    bounce: Option<(Instant, usize)>,
    last_x: f32,
    shift: f32,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    x: f32,
    w: f32,
    size: f32,
}

/// Medidas em pixels físicos, relativas à janela de desenho.
#[derive(Clone, Copy, Default)]
struct Geo {
    s: f32,
    icon: f32,
    gap: f32,
    pad: f32,
    sep: f32,
    plate_h: f32,
    margin: f32,
    w: f32,
    h: f32,
}

struct Drag {
    index: usize,
    start: POINT,
    moving: bool,
}

pub struct Dock {
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    view: HWND,
    input: HWND,
    plate: ContainerVisual,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    clip: RectangleClip,
    border: ShapeVisual,
    border_geo: CompositionRoundedRectangleGeometry,
    border_shape: CompositionSpriteShape,
    icons: ContainerVisual,
    label: SpriteVisual,
    label_size: Vector2,
    label_for: Option<String>,

    cfg: Config,
    dark: bool,
    mon: Monitor,
    geo: Geo,
    items: Vec<Item>,
    slots: Vec<Slot>,
    plate_x: (f32, f32),
    icon_px: f32,
    scanner: Scanner,

    mouse: Option<POINT>,
    tracking: bool,
    amount: f32,
    slide: f32,
    revealed: bool,
    menu_open: bool,
    drag: Option<Drag>,
    dirty: bool,
    moving: bool,
    last: Instant,
    reorder: bool,
    input_rect: RECT,
    fullscreen: bool,
    appbar: bool,
    hooks: Vec<HWINEVENTHOOK>,
    notify: u32,
}

// ------------------------------------------------------------------ API

/// Liga, desliga ou atualiza a dock conforme a configuração atual.
pub fn apply() {
    let cfg = config::get();
    if !cfg.dock_enabled {
        let old = DOCK.with(|d| d.borrow_mut().take());
        drop(old);
        taskbar::restore();
        return;
    }
    if cfg.hide_taskbar {
        if !taskbar::is_hidden() {
            taskbar::hide();
        }
    } else {
        taskbar::restore();
    }
    let exists = DOCK.with(|d| d.borrow().is_some());
    if exists {
        with(|d| d.configure(cfg));
    } else {
        match Dock::new(cfg) {
            Ok(d) => {
                DOCK.with(|c| *c.borrow_mut() = Some(d));
                with(|d| {
                    d.refresh();
                    d.dirty = true;
                });
            }
            Err(e) => {
                taskbar::restore();
                crate::error_box(&format!("Não foi possível criar a dock.\n\n{e}"));
            }
        }
    }
}

pub fn destroy() {
    let old = DOCK.with(|d| d.borrow_mut().take());
    drop(old);
}

/// Avança a animação. `true` = ainda há movimento.
pub fn frame() -> bool {
    with(|d| d.frame()).unwrap_or(false)
}

/// Ícone de uma janela, para a animação gênio: centro, altura e largura, em pixels da tela.
/// `None` se a dock não estiver nesse monitor.
pub fn target(h: HWND, monitor: isize) -> Option<(f32, f32, f32)> {
    with(|d| {
        if d.mon.handle != monitor {
            return None;
        }
        let own = class_name(h) == from_w(unsafe { settings::CLASS.as_wide() });
        let i = d.items.iter().position(|i| i.windows.contains(&h) || (own && i.path == SETTINGS));
        let (x, size) = match i.and_then(|i| d.slots.get(i)) {
            Some(s) => (s.x + s.w / 2.0, s.size),
            None => ((d.plate_x.0 + d.plate_x.1) / 2.0, d.geo.icon),
        };
        let g = d.geo;
        let floor = d.plate_top() + g.plate_h - g.pad;
        let bottom = d.mon.rect.bottom as f32;
        Some((d.mon.rect.left as f32 + x, (bottom - g.h + floor - size / 2.0).min(bottom), size * 0.8))
    })
    .flatten()
}

/// Para a barra superior, que recebe do shell o aviso de tela cheia.
pub fn check_fullscreen() {
    with(|d| d.check_fullscreen());
}

pub fn register_classes() {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (name, proc) in [(INPUT_CLASS, input_proc as unsafe extern "system" fn(_, _, _, _) -> _), (VIEW_CLASS, view_proc)] {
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

// ------------------------------------------------------------------ dock

impl Dock {
    fn new(cfg: Config) -> Result<Self> {
        unsafe {
            let gfx = gfx::shared()?;
            let inst: HINSTANCE = GetModuleHandleW(None)?.into();
            let view = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                VIEW_CLASS, wide!("Dock"), WS_POPUP, 0, 0, 10, 10, None, None, inst, None,
            )?;
            let input = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_ACCEPTFILES,
                INPUT_CLASS, wide!("Dock"), WS_POPUP, 0, 0, 10, 10, None, None, inst, None,
            )?;
            // Alfa 1/255: invisível, mas ainda recebe o mouse.
            SetLayeredWindowAttributes(input, COLORREF(0), 1, LWA_ALPHA)?;
            let on = TRUE;
            let _ = DwmSetWindowAttribute(view, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);

            let c = &gfx.compositor;
            let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(view, true)?;
            let root = c.CreateContainerVisual()?;
            target.SetRoot(&root)?;

            let plate = c.CreateContainerVisual()?;
            let backdrop = c.CreateSpriteVisual()?;
            backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
            let tint = c.CreateSpriteVisual()?;
            let clip = c.CreateRectangleClip()?;
            plate.SetClip(&clip)?;
            plate.Children()?.InsertAtTop(&backdrop)?;
            plate.Children()?.InsertAtTop(&tint)?;

            let border = c.CreateShapeVisual()?;
            let border_geo = c.CreateRoundedRectangleGeometry()?;
            let border_shape = c.CreateSpriteShapeWithGeometry(&border_geo)?;
            border.Shapes()?.Append(&border_shape)?;

            let icons = c.CreateContainerVisual()?;
            let label = c.CreateSpriteVisual()?;
            label.SetOpacity(0.0)?;
            for v in [plate.cast::<Visual>()?, border.cast()?, icons.cast()?, label.cast()?] {
                root.Children()?.InsertAtTop(&v)?;
            }

            let mut hooks = vec![];
            for (a, b) in [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ] {
                hooks.push(SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS));
            }
            slow_timer(input, T_TICK);

            // Aviso do sistema quando a lixeira muda (cheia/vazia).
            let mut notify = 0;
            if let Ok(pidl) = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) {
                let entry = SHChangeNotifyEntry { pidl, fRecursive: FALSE };
                notify = SHChangeNotifyRegister(
                    input,
                    SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                    (SHCNE_UPDATEIMAGE.0 | SHCNE_UPDATEDIR.0 | SHCNE_CREATE.0 | SHCNE_DELETE.0) as i32,
                    WM_TRASH,
                    1,
                    &entry,
                );
                CoTaskMemFree(Some(pidl as *const _));
            }

            let mut d = Dock {
                _target: target, view, input, plate, backdrop, tint, clip, border, border_geo, border_shape, icons, label, gfx,
                label_size: Vector2::default(), label_for: None,
                dark: is_dark(cfg.theme), cfg, mon: Monitor { handle: 0, rect: RECT::default(), scale: 1.0 },
                geo: Geo::default(), items: vec![], slots: vec![], plate_x: (0.0, 0.0), icon_px: 0.0,
                scanner: Scanner::default(), mouse: None, tracking: false, amount: 0.0, slide: 0.0, revealed: true,
                menu_open: false, drag: None, dirty: true, moving: false, last: Instant::now(), reorder: false,
                input_rect: RECT::default(), fullscreen: false, appbar: false, hooks, notify,
            };
            d.refresh();
            d.place();
            d.style()?;
            let _ = ShowWindow(view, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(input, SW_SHOWNOACTIVATE);
            Ok(d)
        }
    }

    fn configure(&mut self, cfg: Config) {
        let old = std::mem::replace(&mut self.cfg, cfg);
        if old.icon_tile != self.cfg.icon_tile {
            self.icon_px = 0.0;
        }
        if !self.cfg.auto_hide {
            self.revealed = true;
        } else if !old.auto_hide {
            self.revealed = self.mouse.is_some();
        }
        self.dark = is_dark(self.cfg.theme);
        self.label_for = None;
        self.refresh();
        self.place();
        let _ = self.style();
        self.dirty = true;
    }

    /// Escolhe o monitor, calcula as medidas e posiciona a janela de desenho.
    fn place(&mut self) {
        let mons = monitors();
        let Some(m) = mons.get(self.cfg.monitor as usize).or(mons.first()).copied() else { return };
        self.mon = m;
        self.measure();
        let g = self.geo;
        unsafe {
            let _ = SetWindowPos(
                self.view, HWND_TOPMOST, m.rect.left, m.rect.bottom - g.h as i32, g.w as i32, g.h as i32,
                SWP_NOACTIVATE | SWP_NOREDRAW,
            );
            SetTimer(self.input, T_ICONS, 150, None);
        }
        self.reserve();
    }

    fn measure(&mut self) {
        let s = self.mon.scale;
        let w = (self.mon.rect.right - self.mon.rect.left) as f32;
        let mut icon = self.cfg.icon_size * s;
        let mut gap = self.cfg.spacing * s;
        let sep = 14.0 * s;
        let n = self.items.iter().filter(|i| !i.separator).count() as f32;
        let total = n * (icon + gap) + sep + icon * 0.4;
        if total > w * 0.95 {
            let k = (w * 0.95 - sep) / (total - sep);
            icon *= k;
            gap *= k;
        }
        let pad = (icon * 0.13).max(7.0 * s).round();
        let zoom = if self.cfg.zoom_enabled { self.cfg.zoom } else { 1.0 };
        let margin = self.cfg.margin * s;
        icon = icon.round();
        self.geo = Geo {
            s, icon, gap, pad, sep, margin, w,
            plate_h: icon + pad * 2.0,
            h: (icon * zoom.max(1.6) + pad * 2.0 + margin + 48.0 * s).ceil(),
        };
    }

    /// Reserva a faixa da dock para que janelas maximizadas não passem por baixo dela.
    fn reserve(&mut self) {
        let want = self.cfg.reserve_space && !self.cfg.auto_hide;
        unsafe {
            let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.view, uCallbackMessage: WM_APP + 11, ..Default::default() };
            if !want {
                if self.appbar {
                    SHAppBarMessage(ABM_REMOVE, &mut d);
                    self.appbar = false;
                }
                return;
            }
            if !self.appbar {
                self.appbar = SHAppBarMessage(ABM_NEW, &mut d) != 0;
            }
            let h = (self.geo.plate_h + self.geo.margin * 2.0) as i32;
            d.uEdge = ABE_BOTTOM;
            d.rc = self.mon.rect;
            d.rc.top = d.rc.bottom - h;
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            d.rc.top = d.rc.bottom - h;
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
    }

    fn style(&mut self) -> Result<()> {
        let c = &self.gfx.compositor;
        let g = self.geo;
        let a = self.cfg.opacity / 100.0;
        let tint = if self.dark { color(28, 28, 32, a) } else { color(245, 246, 250, a) };
        self.tint.SetBrush(&c.CreateColorBrushWithColor(tint)?)?;
        self.backdrop.SetIsVisible(self.cfg.blur)?;
        let r = (self.cfg.radius * g.s).min(g.plate_h / 2.0);
        let v = Vector2 { X: r, Y: r };
        self.clip.SetTopLeftRadius(v)?;
        self.clip.SetTopRightRadius(v)?;
        self.clip.SetBottomLeftRadius(v)?;
        self.clip.SetBottomRightRadius(v)?;
        self.border_geo.SetCornerRadius(v)?;
        let line = if self.dark { color(255, 255, 255, 0.22) } else { color(255, 255, 255, 0.55) };
        self.border_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(line)?)?;
        self.border_shape.SetStrokeThickness(1.0)?;

        let dot = self.gfx.dot((5.0 * g.s).round(), if self.dark { rgba(255, 255, 255, 0.85) } else { rgba(0, 0, 0, 0.7) })?;
        let sep = c.CreateColorBrushWithColor(if self.dark { color(255, 255, 255, 0.28) } else { color(0, 0, 0, 0.22) })?;
        for i in &self.items {
            i.dot.SetBrush(&dot)?;
            if i.separator {
                i.visual.SetBrush(&sep)?;
            }
        }
        Ok(())
    }

    /// Redesenha os ícones se o tamanho em pixels mudou.
    fn render_icons(&mut self) {
        let zoom = if self.cfg.zoom_enabled { self.cfg.zoom } else { 1.0 };
        let px = (self.geo.icon * zoom).ceil();
        if px == self.icon_px {
            return;
        }
        self.icon_px = px;
        for i in 0..self.items.len() {
            self.render_icon(i);
        }
    }

    fn render_icon(&self, i: usize) {
        let it = &self.items[i];
        if !it.separator && self.icon_px > 0.0 {
            if let Ok(b) = self.gfx.icon(&it.path, self.icon_px, self.cfg.icon_tile) {
                let _ = it.visual.SetBrush(&b);
            }
        }
    }

    /// Compara programas fixados e abertos com o que está na dock.
    fn refresh(&mut self) {
        let wins = self.scanner.scan();
        let list = self.desired(&wins);
        let mut old = std::mem::take(&mut self.items);
        let first = old.is_empty();
        let mut added = vec![];
        let mut changed = false;
        for (order, (path, args, name, pin, windows)) in list.into_iter().enumerate() {
            let key = key_of(&path);
            if let Some(p) = old.iter().position(|i| i.key == key) {
                let mut it = old.remove(p);
                changed |= p != 0 || it.leaving;
                self.dirty |= it.windows.is_empty() != windows.is_empty();
                it.leaving = false;
                it.pin = pin;
                it.args = args;
                it.windows = windows;
                self.items.push(it);
                continue;
            }
            let c = &self.gfx.compositor;
            let (Ok(visual), Ok(dot)) = (c.CreateSpriteVisual(), c.CreateSpriteVisual()) else { continue };
            if let Ok(ch) = self.icons.Children() {
                let _ = ch.InsertAtTop(&visual);
                let _ = ch.InsertAtTop(&dot);
            }
            changed = true;
            added.push(order);
            self.items.push(Item {
                separator: path == "app:separador",
                key, path, args, name, pin, windows, leaving: false, visual, dot,
                grow: if first { 1.0 } else { 0.0 }, bounce: None, last_x: f32::NAN, shift: 0.0,
            });
        }
        // Os que saíram encolhem antes de sumir.
        for mut it in old {
            if !it.leaving {
                it.leaving = true;
                changed = true;
            }
            it.pin = None;
            it.windows.clear();
            let at = self.items.iter().position(|i| i.separator).unwrap_or(self.items.len());
            self.items.insert(at, it);
        }
        if changed {
            let before = self.geo.icon;
            self.measure();
            if self.geo.icon != before && !first {
                unsafe { SetTimer(self.input, T_ICONS, 150, None) };
            }
            for i in 0..self.items.len() {
                if self.items[i].grow == 0.0 {
                    self.render_icon(i);
                }
            }
            if !added.is_empty() {
                let _ = self.style();
            }
        }
        // Sem novidade, nada é redesenhado.
        self.dirty |= changed;
        self.check_fullscreen();
    }

    #[allow(clippy::type_complexity)]
    fn desired(&self, wins: &[AppWindow]) -> Vec<(String, String, String, Option<usize>, Vec<HWND>)> {
        let of = |path: &str| -> Vec<HWND> {
            let k = key_of(path);
            wins.iter().filter(|w| key_of(&w.path) == k).map(|w| w.hwnd).collect()
        };
        let special = |p: &str| (p.to_string(), String::new(), apps::display_name(p), None, vec![]);
        let mut out = vec![];
        if self.cfg.show_launchpad {
            out.push(special(LAUNCHPAD));
        }
        for (i, p) in self.cfg.pins.iter().flatten().enumerate() {
            if !out.iter().any(|o: &(String, _, _, _, _)| key_of(&o.0) == key_of(&p.path)) {
                out.push((p.path.clone(), p.args.clone(), p.name.clone(), Some(i), of(&p.path)));
            }
        }
        if self.cfg.show_running {
            // Mantém a ordem em que os programas apareceram; novos entram no fim.
            let mut extra: Vec<String> = self
                .items
                .iter()
                .filter(|i| i.pin.is_none() && !i.windows.is_empty())
                .map(|i| i.path.clone())
                .collect();
            extra.extend(wins.iter().map(|w| w.path.clone()));
            for path in extra {
                let k = key_of(&path);
                let ws = of(&path);
                if !ws.is_empty() && !out.iter().any(|o| key_of(&o.0) == k) {
                    let name = self.items.iter().find(|i| i.key == k).map(|i| i.name.clone());
                    out.push((path.clone(), String::new(), name.unwrap_or_else(|| apps::display_name(&path)), None, ws));
                }
            }
        }
        if self.cfg.show_settings || self.cfg.show_trash {
            if !out.is_empty() {
                out.push(("app:separador".into(), String::new(), String::new(), None, vec![]));
            }
            if self.cfg.show_settings {
                out.push(special(SETTINGS));
            }
            if self.cfg.show_trash {
                out.push(special(TRASH));
            }
        }
        out
    }

    /// Em tela cheia (vídeo, jogo, apresentação) a dock some.
    fn check_fullscreen(&mut self) {
        let full = foreground_fullscreen(&self.mon.rect);
        if full != self.fullscreen {
            self.fullscreen = full;
            let cmd = if full { SW_HIDE } else { SW_SHOWNOACTIVATE };
            unsafe {
                let _ = ShowWindow(self.view, cmd);
                let _ = ShowWindow(self.input, cmd);
            }
            self.dirty = true;
        }
    }

    // ---------------------------------------------------------- animação

    fn frame(&mut self) -> bool {
        if !self.dirty && !self.moving {
            return false;
        }
        let now = Instant::now();
        let dt = if self.moving { (now - self.last).as_secs_f32().min(0.05) } else { 1.0 / 60.0 };
        self.last = now;
        self.dirty = false;
        let moving = std::cell::Cell::new(false);
        let ease = |v: &mut f32, to: f32, speed: f32, eps: f32| {
            *v += (to - *v) * (1.0 - (-dt * speed).exp());
            if (*v - to).abs() < eps {
                *v = to;
            } else {
                moving.set(true);
            }
        };
        let dragging = self.drag.as_ref().is_some_and(|d| d.moving);
        let zoomed = self.cfg.zoom_enabled && self.mouse.is_some() && !dragging;
        ease(&mut self.amount, zoomed as u8 as f32, 16.0, 0.004);
        let hidden = self.cfg.auto_hide && !self.revealed;
        ease(&mut self.slide, hidden as u8 as f32, 13.0, 0.004);
        for i in &mut self.items {
            ease(&mut i.grow, if i.leaving { 0.0 } else { 1.0 }, 14.0, 0.01);
            ease(&mut i.shift, 0.0, 16.0, 0.3);
            if let Some((t, had)) = i.bounce {
                let e = t.elapsed().as_secs_f32();
                let opened = i.windows.len() > had;
                // Termina sempre no chão, nunca no meio do pulo.
                if e > 9.0 || (e % 0.62 < dt * 1.5 && e > 0.6 && opened) {
                    i.bounce = None;
                }
                moving.set(true);
            }
        }
        self.items.retain(|i| {
            let keep = !(i.leaving && i.grow == 0.0);
            if !keep {
                for v in [&i.visual, &i.dot] {
                    if let Ok(p) = v.Parent() {
                        let _ = p.Children().and_then(|c| c.Remove(v));
                    }
                }
            }
            keep
        });
        self.moving = false;
        self.layout();
        let _ = self.draw();
        self.sync_input();
        self.moving |= moving.get();
        self.moving
    }

    /// Posição de cada ícone com a ampliação em volta do mouse.
    fn layout(&mut self) {
        let g = self.geo;
        let rest: Vec<f32> = self
            .items
            .iter()
            .map(|i| if i.separator { g.sep } else { (g.icon + g.gap) * i.grow })
            .collect();
        let total: f32 = rest.iter().sum();
        let left = (g.w - total) / 2.0;
        let mx = self
            .mouse
            .map(|p| (p.x - self.mon.rect.left) as f32)
            .unwrap_or_else(|| self.last_mx())
            .clamp(left, left + total.max(0.1));
        let range = (g.icon + g.gap) * self.cfg.zoom_range;
        let (mut x, mut grown, mut anchor) = (left, 0.0, 0.0);
        let mut slots = Vec::with_capacity(rest.len());
        for (i, w0) in self.items.iter().zip(&rest) {
            let mut w1 = *w0;
            let mut size = g.icon * i.grow;
            if !i.separator {
                let d = ((x + w0 / 2.0) - mx).abs();
                if d < range {
                    let f = (d / range * std::f32::consts::FRAC_PI_2).cos().powi(2);
                    let extra = size * (self.cfg.zoom - 1.0) * f * self.amount;
                    size += extra;
                    w1 += extra;
                }
            }
            // O ponto sob o mouse não se desloca durante a ampliação.
            if mx >= x && *w0 > 0.0 {
                anchor = grown + ((mx - x) / w0).min(1.0) * w1;
            }
            slots.push(Slot { x: grown, w: w1, size });
            x += w0;
            grown += w1;
        }
        let origin = mx - anchor;
        for s in &mut slots {
            s.x += origin;
        }
        if self.reorder {
            for (i, s) in self.items.iter_mut().zip(&slots) {
                if i.last_x.is_finite() {
                    i.shift = i.last_x - s.x;
                }
            }
            self.reorder = false;
            self.moving = true;
            self.dirty = true;
        }
        for (i, s) in self.items.iter_mut().zip(&slots) {
            i.last_x = s.x + i.shift;
        }
        self.slots = slots;
        let edge = (g.pad - g.gap / 2.0).max(2.0);
        self.plate_x = (origin - edge, origin + grown + edge);
        LAST_MX.with(|c| c.set(mx));
    }

    fn last_mx(&self) -> f32 {
        LAST_MX.with(|c| c.get())
    }

    fn plate_top(&self) -> f32 {
        let g = self.geo;
        g.h - g.margin - g.plate_h + self.slide * (g.plate_h + g.margin + 2.0)
    }

    fn draw(&mut self) -> Result<()> {
        let g = self.geo;
        let still = self.amount == 0.0;
        let snap = |v: f32| if still { v.round() } else { v };
        let (x0, x1) = (snap(self.plate_x.0), snap(self.plate_x.1));
        let top = snap(self.plate_top());
        let size = Vector2 { X: x1 - x0, Y: g.plate_h };
        self.plate.SetOffset(Vector3 { X: x0, Y: top, Z: 0.0 })?;
        self.plate.SetSize(size)?;
        self.backdrop.SetSize(size)?;
        self.tint.SetSize(size)?;
        self.clip.SetRight(size.X)?;
        self.clip.SetBottom(size.Y)?;
        self.border.SetOffset(Vector3 { X: x0, Y: top, Z: 0.0 })?;
        self.border.SetSize(size)?;
        self.border_geo.SetOffset(Vector2 { X: 0.5, Y: 0.5 })?;
        self.border_geo.SetSize(Vector2 { X: size.X - 1.0, Y: size.Y - 1.0 })?;

        let floor = top + g.plate_h - g.pad;
        let dot = (5.0 * g.s).round();
        for (n, (i, s)) in self.items.iter().zip(&self.slots).enumerate() {
            let x = s.x + i.shift;
            if i.separator {
                let h = g.icon * 0.8;
                i.visual.SetSize(Vector2 { X: g.s.max(1.0).round(), Y: h })?;
                i.visual.SetOffset(Vector3 { X: snap(x + s.w / 2.0), Y: snap(top + (g.plate_h - h) / 2.0), Z: 0.0 })?;
                i.dot.SetOpacity(0.0)?;
                continue;
            }
            let hop = i.bounce.map_or(0.0, |(t, _)| {
                (t.elapsed().as_secs_f32() / 0.62 * std::f32::consts::PI).sin().abs() * g.icon * 0.45
            });
            let mut pos = (x + (s.w - s.size) / 2.0, floor - s.size - hop);
            let mut opacity = i.grow;
            let held = self.drag.as_ref().is_some_and(|d| d.moving && d.index == n);
            if let Some(c) = self.mouse.filter(|_| held) {
                pos = (
                    (c.x - self.mon.rect.left) as f32 - s.size / 2.0,
                    ((c.y - self.mon.rect.bottom) as f32 + g.h - s.size / 2.0).min(floor - s.size),
                );
                if self.dragged_out(c) {
                    opacity = 0.45;
                }
            }
            i.visual.SetSize(Vector2 { X: s.size, Y: s.size })?;
            i.visual.SetOffset(Vector3 { X: snap(pos.0), Y: snap(pos.1), Z: 0.0 })?;
            i.visual.SetOpacity(opacity)?;
            let show = self.cfg.indicators && !i.windows.is_empty();
            i.dot.SetOpacity(if show { i.grow } else { 0.0 })?;
            i.dot.SetSize(Vector2 { X: dot, Y: dot })?;
            i.dot.SetOffset(Vector3 {
                X: snap(x + (s.w - dot) / 2.0),
                Y: snap(top + g.plate_h - (g.pad + dot) / 2.0),
                Z: 0.0,
            })?;
        }
        self.draw_label(floor)
    }

    fn draw_label(&mut self, floor: f32) -> Result<()> {
        let dragging = self.drag.as_ref().is_some_and(|d| d.moving);
        let hit = self
            .mouse
            .filter(|_| self.cfg.labels && !dragging && !self.menu_open && self.slide < 0.5)
            .and_then(|p| self.hit(p));
        let Some(i) = hit else {
            self.label.SetOpacity(0.0)?;
            return Ok(());
        };
        if self.label_for.as_ref() != Some(&self.items[i].key) {
            let (b, size) = self.gfx.label(&self.items[i].name, self.geo.s, self.dark)?;
            self.label.SetBrush(&b)?;
            self.label.SetSize(size)?;
            self.label_size = size;
            self.label_for = Some(self.items[i].key.clone());
        }
        let s = self.slots[i];
        let x = (s.x + s.w / 2.0 - self.label_size.X / 2.0).clamp(4.0, (self.geo.w - self.label_size.X - 4.0).max(4.0));
        self.label.SetOffset(Vector3 {
            X: x.round(),
            Y: (floor - s.size - self.label_size.Y - 9.0 * self.geo.s).round(),
            Z: 0.0,
        })?;
        self.label.SetOpacity(1.0)?;
        Ok(())
    }

    /// Ajusta a área que recebe o mouse ao que está visível.
    fn sync_input(&mut self) {
        let g = self.geo;
        let m = self.mon.rect;
        let mut r = RECT {
            left: m.left + self.plate_x.0 as i32,
            right: m.left + self.plate_x.1.ceil() as i32,
            bottom: m.bottom,
            top: m.bottom - g.h as i32 + self.plate_top() as i32,
        };
        if self.cfg.auto_hide && !self.revealed {
            r.top = m.bottom - 2;
        } else if self.mouse.is_some() {
            let tallest = self.slots.iter().map(|s| s.size).fold(g.icon, f32::max);
            r.top -= (tallest - g.icon).max(0.0) as i32;
        }
        if r != self.input_rect {
            self.input_rect = r;
            unsafe {
                let _ = SetWindowPos(self.input, HWND_TOPMOST, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOREDRAW);
            }
        }
    }

    // ---------------------------------------------------------- mouse

    fn hit(&self, p: POINT) -> Option<usize> {
        let x = (p.x - self.mon.rect.left) as f32;
        let i = self.slots.iter().position(|s| x >= s.x && x < s.x + s.w)?;
        (!self.items.get(i)?.separator && !self.items[i].leaving).then_some(i)
    }

    /// O mouse está sobre a placa ou sobre um ícone ampliado?
    fn inside(&self, p: POINT) -> bool {
        let y = (p.y - self.mon.rect.bottom) as f32 + self.geo.h;
        let x = (p.x - self.mon.rect.left) as f32;
        if x < self.plate_x.0 || x > self.plate_x.1 || p.y >= self.mon.rect.bottom + 1 {
            return false;
        }
        let top = self.plate_top();
        if y >= top || (self.cfg.auto_hide && !self.revealed) {
            return true;
        }
        let floor = top + self.geo.plate_h - self.geo.pad;
        self.hit(p).is_some_and(|i| y >= floor - self.slots[i].size)
    }

    fn dragged_out(&self, p: POINT) -> bool {
        ((self.mon.rect.bottom - p.y) as f32) > self.geo.plate_h * 2.0 + self.geo.margin
    }

    fn mouse_move(&mut self, p: POINT) {
        if !self.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.input, dwHoverTime: 0 };
            self.tracking = unsafe { TrackMouseEvent(&mut t).is_ok() };
        }
        if let Some(d) = &mut self.drag {
            if !d.moving && (p.x - d.start.x).abs().max((p.y - d.start.y).abs()) as f32 > 7.0 * self.geo.s {
                d.moving = self.items.get(d.index).is_some_and(|i| i.pin.is_some());
            }
            if d.moving {
                self.mouse = Some(p);
                self.drag_over(p);
                self.dirty = true;
                return;
            }
        }
        if self.inside(p) {
            self.mouse = Some(p);
            if self.cfg.auto_hide {
                self.revealed = true;
                unsafe {
                    let _ = KillTimer(self.input, T_HIDE);
                }
            }
        } else if self.drag.is_none() {
            self.leave();
        }
        self.dirty = true;
    }

    fn leave(&mut self) {
        if self.menu_open {
            return;
        }
        self.mouse = None;
        if self.cfg.auto_hide {
            unsafe { SetTimer(self.input, T_HIDE, 350, None) };
        }
        self.dirty = true;
    }

    fn drag_over(&mut self, p: POINT) {
        let Some(from) = self.drag.as_ref().map(|d| d.index) else { return };
        let Some(to) = self.hit(p) else { return };
        if to == from || self.dragged_out(p) {
            return;
        }
        let (Some(a), Some(b)) = (self.items[from].pin, self.items[to].pin) else { return };
        if let Some(pins) = &mut self.cfg.pins {
            let pin = pins.remove(a);
            pins.insert(b, pin);
        }
        let it = self.items.remove(from);
        self.items.insert(to, it);
        // As posições em `pins` mudaram junto com a ordem na dock.
        let mut n: Vec<usize> = self.items.iter().filter_map(|i| i.pin).collect();
        n.sort_unstable();
        for (i, p) in self.items.iter_mut().filter(|i| i.pin.is_some()).zip(n) {
            i.pin = Some(p);
        }
        if let Some(d) = &mut self.drag {
            d.index = to;
        }
        self.reorder = true;
    }

    /// Fim do clique/arraste. Devolve o item clicado.
    fn release(&mut self, p: POINT) -> Option<usize> {
        let d = self.drag.take()?;
        self.dirty = true;
        if d.moving {
            if self.dragged_out(p) {
                if let (Some(n), Some(pins)) = (self.items.get(d.index).and_then(|i| i.pin), &mut self.cfg.pins) {
                    pins.remove(n);
                }
            }
            self.save_pins();
            self.refresh();
            if !self.inside(p) {
                self.leave();
            }
            return None;
        }
        self.hit(p).filter(|i| *i == d.index)
    }

    fn save_pins(&self) {
        let pins = self.cfg.pins.clone();
        config::update(|c| c.pins = pins);
        config::save();
    }

    fn add_pin(&mut self, pin: Pin) {
        let pins = self.cfg.pins.get_or_insert_with(Vec::new);
        if !pins.iter().any(|p| key_of(&p.path) == key_of(&pin.path)) {
            pins.push(pin);
            self.save_pins();
            self.reorder = true;
            self.refresh();
        }
    }
}

thread_local! {
    static LAST_MX: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

impl Drop for Dock {
    fn drop(&mut self) {
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
            if self.notify != 0 {
                let _ = SHChangeNotifyDeregister(self.notify);
            }
            if self.appbar {
                let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.view, ..Default::default() };
                SHAppBarMessage(ABM_REMOVE, &mut d);
            }
            let _ = DestroyWindow(self.input);
            let _ = DestroyWindow(self.view);
        }
    }
}

// ------------------------------------------------------------------ ações (fora do empréstimo da dock)

fn start_bounce(i: usize) {
    with(|d| {
        if d.cfg.bounce {
            d.items[i].bounce = Some((Instant::now(), d.items[i].windows.len()));
            d.dirty = true;
        }
    });
}

fn click(i: usize) {
    let Some((path, args, wins, minimizes)) =
        with(|d| (d.items[i].path.clone(), d.items[i].args.clone(), d.items[i].windows.clone(), d.cfg.click_minimizes))
    else {
        return;
    };
    match path.as_str() {
        SETTINGS => return settings::open(),
        LAUNCHPAD => return press_win(),
        _ => {}
    }
    if wins.is_empty() {
        if path != TRASH {
            start_bounce(i);
        }
        apps::launch(&path, &args);
        return;
    }
    unsafe {
        let front = GetForegroundWindow();
        if wins.contains(&front) && !IsIconic(front).as_bool() {
            if wins.len() == 1 {
                if minimizes {
                    crate::genie::before_minimize(front);
                    let _ = ShowWindowAsync(front, SW_MINIMIZE);
                }
            } else {
                // Várias janelas: vai para a que está há mais tempo sem uso.
                apps::activate(*wins.last().unwrap());
            }
        } else {
            apps::activate(*wins.iter().find(|h| !IsIconic(**h).as_bool()).unwrap_or(&wins[0]));
        }
    }
}

fn new_instance(i: usize) {
    if let Some((path, args)) = with(|d| (d.items[i].path.clone(), d.items[i].args.clone())) {
        if !path.starts_with("app:") {
            start_bounce(i);
            apps::launch(&path, &args);
        }
    }
}

/// Abre o menu Iniciar, mesmo que a tecla Windows esteja com o Spotlight.
fn press_win() {
    crate::keys::send(&[crate::keys::input(VK_LWIN, false), crate::keys::input(VK_LWIN, true)]);
}

const M_NEW: u32 = 1;
const M_PIN: u32 = 2;
const M_UNPIN: u32 = 3;
const M_ICON: u32 = 4;
const M_ICON_RESET: u32 = 5;
const M_CLOSE: u32 = 6;
const M_SETTINGS: u32 = 7;
const M_QUIT: u32 = 8;
const M_EMPTY: u32 = 9;
const M_OPEN: u32 = 10;
const M_WINDOW: u32 = 100;

fn menu(at: Option<usize>) {
    let item = with(|d| {
        d.menu_open = true;
        d.dirty = true;
        at.map(|i| {
            let it = &d.items[i];
            (it.path.clone(), it.args.clone(), it.name.clone(), it.windows.clone(), it.pin)
        })
    });
    let Some(item) = item else { return };
    frame();
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let add = |id: u32, text: &str| {
            let t = w(&text.replace('&', "&&"));
            let _ = AppendMenuW(m, MF_STRING, id as usize, PCWSTR(t.as_ptr()));
        };
        let line = || {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        };
        match &item {
            Some((path, _, _, _, _)) if path == TRASH => {
                add(M_OPEN, "Abrir");
                add(M_EMPTY, "Esvaziar Lixeira…");
                line();
            }
            Some((path, _, _, wins, pin)) if !path.starts_with("app:") => {
                for (n, h) in wins.iter().take(20).enumerate() {
                    let t: String = title(*h).chars().take(60).collect();
                    add(M_WINDOW + n as u32, &t);
                }
                if !wins.is_empty() {
                    line();
                }
                add(M_NEW, if wins.is_empty() { "Abrir" } else { "Nova janela" });
                if pin.is_some() {
                    add(M_UNPIN, "Remover da Dock");
                } else {
                    add(M_PIN, "Manter na Dock");
                }
                if !wins.is_empty() {
                    add(M_CLOSE, "Encerrar");
                }
                line();
            }
            _ => {}
        }
        if let Some((path, ..)) = &item {
            add(M_ICON, "Trocar ícone…");
            if apps::custom_icon(path).is_some() {
                add(M_ICON_RESET, "Restaurar ícone original");
            }
            line();
        }
        add(M_SETTINGS, "Ajustes…");
        add(M_QUIT, "Sair da Dock");

        let owner = with(|d| d.input).unwrap_or_default();
        let p = cursor();
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_CENTERALIGN | TPM_RIGHTBUTTON, p.x, p.y - 12, 0, owner, None).0 as u32;
        let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        with(|d| {
            d.menu_open = false;
            if !d.inside(cursor()) {
                d.leave();
            }
        });

        match (cmd, item) {
            (M_SETTINGS, _) => settings::open(),
            (M_QUIT, _) => crate::quit(),
            (0, _) | (_, None) => {}
            (cmd, Some((path, args, name, wins, pin))) => match cmd {
                M_NEW | M_OPEN => apps::launch(&path, &args),
                M_PIN => {
                    with(|d| d.add_pin(Pin { name, path, args }));
                }
                M_UNPIN => {
                    with(|d| {
                        if let (Some(n), Some(pins)) = (pin, &mut d.cfg.pins) {
                            if pins.get(n).is_some_and(|p| p.path == path) {
                                pins.remove(n);
                            }
                        }
                        d.save_pins();
                        d.refresh();
                    });
                }
                M_CLOSE => {
                    for h in wins {
                        let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                // O próprio Windows pede a confirmação.
                M_EMPTY => {
                    let _ = SHEmptyRecycleBinW(owner, None, 0);
                }
                M_ICON => change_icon(&path),
                M_ICON_RESET => {
                    if let Some(f) = apps::custom_icon(&path) {
                        let _ = std::fs::remove_file(f);
                        reload_icon(&path);
                    }
                }
                n if n >= M_WINDOW => {
                    if let Some(h) = wins.get((n - M_WINDOW) as usize) {
                        apps::activate(*h);
                    }
                }
                _ => {}
            },
        }
    }
}

fn reload_icon(path: &str) {
    with(|d| {
        if let Some(i) = d.items.iter().position(|i| i.path == path) {
            d.render_icon(i);
            d.dirty = true;
        }
    });
}

fn change_icon(path: &str) {
    let Some(file) = settings::pick_file("Escolher ícone", "Imagens (*.png; *.ico)\0*.png;*.ico\0") else { return };
    if apps::load_image(&file).is_none() {
        return crate::error_box("Não foi possível ler essa imagem.");
    }
    let dir = config::icons_dir();
    let _ = std::fs::create_dir_all(&dir);
    let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let dest = dir.join(format!("{}.{ext}", apps::icon_slug(path)));
    if file != dest {
        if let Err(e) = std::fs::copy(&file, &dest) {
            return crate::error_box(&format!("Não foi possível copiar o ícone.\n\n{e}"));
        }
        // Só pode haver um formato por programa.
        let other = dest.with_extension(if ext == "png" { "ico" } else { "png" });
        let _ = std::fs::remove_file(other);
    }
    reload_icon(path);
}

// ------------------------------------------------------------------ janelas

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
    if obj != 0 || h.is_invalid() {
        return;
    }
    if event == EVENT_OBJECT_SHOW && taskbar::is_bar(h) {
        taskbar::rehide();
        return;
    }
    if event != EVENT_OBJECT_DESTROY && GetAncestor(h, GA_PARENT) != GetDesktopWindow() {
        return;
    }
    with(|d| SetTimer(d.input, T_REFRESH, 120, None));
}

fn event_point(h: HWND, lp: LPARAM) -> POINT {
    let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(h, &mut p);
    }
    p
}

unsafe extern "system" fn view_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    DefWindowProcW(h, msg, wp, lp)
}

unsafe extern "system" fn input_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            with(|d| d.mouse_move(event_point(h, lp)));
        }
        WM_MOUSELEAVE => {
            with(|d| {
                d.tracking = false;
                if d.drag.is_none() {
                    d.leave();
                }
            });
        }
        WM_LBUTTONDOWN => {
            let hit = with(|d| {
                let p = event_point(h, lp);
                d.drag = d.hit(p).filter(|_| d.inside(p)).map(|index| Drag { index, start: p, moving: false });
                d.drag.is_some()
            });
            if hit == Some(true) {
                SetCapture(h);
            }
        }
        WM_LBUTTONUP => {
            let i = with(|d| d.release(event_point(h, lp))).flatten();
            let _ = ReleaseCapture();
            if let Some(i) = i {
                click(i);
            }
        }
        WM_CAPTURECHANGED => {
            with(|d| {
                if d.drag.take().is_some() {
                    d.dirty = true;
                }
            });
        }
        WM_MBUTTONUP => {
            if let Some(i) = with(|d| d.hit(event_point(h, lp))).flatten() {
                new_instance(i);
            }
        }
        WM_RBUTTONUP => {
            if let Some(i) = with(|d| d.hit(event_point(h, lp))) {
                menu(i);
            }
        }
        WM_DROPFILES => {
            let drop = HDROP(wp.0 as *mut _);
            for i in 0..DragQueryFileW(drop, u32::MAX, None) {
                let mut buf = [0u16; 1024];
                DragQueryFileW(drop, i, Some(&mut buf));
                if let Some(p) = apps::pin_from_file(std::path::Path::new(&from_w(&buf))) {
                    with(|d| d.add_pin(p));
                }
            }
            DragFinish(drop);
        }
        WM_TIMER => {
            match wp.0 {
                T_TICK => {
                    taskbar::rehide();
                    if with(|d| {
                        d.refresh();
                        d.gfx.lost()
                    }) == Some(true)
                    {
                        // Recria fora deste procedimento, pois a janela atual será destruída.
                        crate::request_rebuild();
                    }
                }
                T_REFRESH => {
                    let _ = KillTimer(h, T_REFRESH);
                    with(|d| d.refresh());
                }
                T_ICONS => {
                    let _ = KillTimer(h, T_ICONS);
                    with(|d| {
                        d.render_icons();
                        d.dirty = true;
                    });
                }
                T_HIDE => {
                    let _ = KillTimer(h, T_HIDE);
                    with(|d| {
                        if d.mouse.is_none() && !d.menu_open {
                            d.revealed = false;
                            d.dirty = true;
                        }
                    });
                }
                _ => {}
            }
        }
        WM_TRASH => reload_icon(TRASH),
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
            with(|d| {
                let dark = is_dark(d.cfg.theme);
                let mons = monitors();
                let mon = mons.get(d.cfg.monitor as usize).or(mons.first()).copied();
                if mon.is_some_and(|m| m != d.mon) || dark != d.dark {
                    let cfg = d.cfg.clone();
                    d.configure(cfg);
                }
            });
            settings::theme_changed();
        }
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        WM_ENDSESSION if wp.0 != 0 => {
            config::save();
            taskbar::restore();
        }
        _ => {
            if msg == crate::taskbar_created() {
                // O Explorer abriu ou reiniciou: refaz a ocultação e a reserva de espaço, e relê os
                // ícones, que podem ter falhado sem ele.
                SetTimer(h, T_ICONS, 1500, None);
                if taskbar::is_hidden() {
                    taskbar::hide();
                }
                with(|d| {
                    d.appbar = false;
                    d.reserve();
                });
            }
            return DefWindowProcW(h, msg, wp, lp);
        }
    }
    LRESULT(0)
}
