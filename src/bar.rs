//! Barra superior no estilo do macOS: volume, bateria, rede e relógio.
use crate::config::{self, Config};
use crate::gfx::{self, color, rgba, Gfx, FONT};
use crate::menus::{self, Active, Source};
use crate::status::*;
use crate::util::*;
use crate::{dock, settings, tray};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::{w as wide, Interface, Result, HSTRING, PCWSTR};
use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

pub const CLASS: PCWSTR = wide!("MacDockBar");
const HEIGHT: f32 = 28.0;
const WM_APPBAR: u32 = WM_APP + 11;

const T_CLOCK: usize = 1;
const T_TICK: usize = 2;
const T_FULL: usize = 3;
const T_SWITCH: usize = 4;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Tray,
    Volume,
    Battery,
    Network,
    Desktop,
    Mission,
    Search,
    Clock,
    /// Nome do programa (0) e menus dele.
    Menu(usize),
    More,
}

/// Tudo o que aparece desenhado. Só redesenha quando isto muda.
#[derive(Clone, PartialEq, Default)]
struct Content {
    /// Largura do relógio; o texto fica em camada própria, porque muda sozinho.
    clock: Option<f32>,
    tray: bool,
    network: Option<Network>,
    volume: Option<Volume>,
    battery: Option<Battery>,
    percent: bool,
    search: bool,
    mission: bool,
    desktop: bool,
    hover: Option<Kind>,
    dark: bool,
    scale: f32,
}

/// Lado esquerdo: nome do programa ativo e menus.
#[derive(Clone, PartialEq, Default)]
struct Left {
    texts: Vec<String>,
    lit: Option<Kind>,
    dark: bool,
    scale: f32,
    limit: f32,
}

struct Bar {
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    hwnd: HWND,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    line: SpriteVisual,
    content: SpriteVisual,
    clock: SpriteVisual,
    /// Texto, tema, escala e largura do relógio na tela.
    shown_clock: (String, bool, f32, f32),
    left: SpriteVisual,
    active: Active,
    shown_left: Left,
    left_areas: Vec<(Kind, f32, f32)>,
    /// Menu aberto, próximo a abrir (mouse passou para outro título) e o último fechado.
    open: Option<Kind>,
    switch: Option<Kind>,
    closed: Option<(Instant, Kind)>,
    cfg: Config,
    dark: bool,
    mon: Monitor,
    shown: Content,
    /// Áreas clicáveis, em pixels a partir da esquerda da barra.
    areas: Vec<(Kind, f32, f32)>,
    hover: Option<Kind>,
    tracking: bool,
    wheel: i32,
    ticks: u32,
    audio: Option<Audio>,
    _net: Option<NetWatch>,
    power: Vec<HPOWERNOTIFY>,
    hook: HWINEVENTHOOK,
    appbar: bool,
    fullscreen: bool,
}

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Bar) -> R) -> Option<R> {
    BAR.with(|b| b.try_borrow_mut().ok().and_then(|mut b| b.as_mut().map(f)))
}

pub fn register_class() {
    unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
    }
}

/// Liga, desliga ou atualiza a barra conforme a configuração atual.
pub fn apply() {
    let cfg = config::get();
    if !cfg.bar_enabled {
        return destroy();
    }
    if BAR.with(|b| b.borrow().is_some()) {
        with(|b| b.configure(cfg));
        return;
    }
    match Bar::new(cfg) {
        Ok(b) => BAR.with(|c| *c.borrow_mut() = Some(b)),
        Err(e) => crate::error_box(&format!("Não foi possível criar a barra superior.\n\n{e}")),
    }
}

pub fn destroy() {
    let old = BAR.with(|b| b.borrow_mut().take());
    drop(old);
}

impl Bar {
    fn new(cfg: Config) -> Result<Self> {
        unsafe {
            let gfx = gfx::shared()?;
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS, wide!("Barra superior"), WS_POPUP, 0, 0, 10, 10, None, None,
                HINSTANCE::from(GetModuleHandleW(None)?), None,
            )?;
            let on = TRUE;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
            let c = &gfx.compositor;
            let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
            let root = c.CreateContainerVisual()?;
            target.SetRoot(&root)?;
            let backdrop = c.CreateSpriteVisual()?;
            backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
            let (tint, line, content, clock, left) = (c.CreateSpriteVisual()?, c.CreateSpriteVisual()?, c.CreateSpriteVisual()?, c.CreateSpriteVisual()?, c.CreateSpriteVisual()?);
            for v in [&backdrop, &tint, &line, &content, &clock, &left] {
                root.Children()?.InsertAtTop(v)?;
            }
            let power = [GUID_BATTERY_PERCENTAGE_REMAINING, GUID_ACDC_POWER_SOURCE]
                .iter()
                .filter_map(|g| RegisterPowerSettingNotification(HANDLE(hwnd.0), g, DEVICE_NOTIFY_WINDOW_HANDLE).ok())
                .collect();
            let hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            slow_timer(hwnd, T_TICK);
            refresh_network(hwnd);
            let mut b = Bar {
                _target: target, hwnd, backdrop, tint, line, content, clock, shown_clock: Default::default(), left, gfx,
                active: Active::default(), shown_left: Left::default(), left_areas: vec![], open: None, switch: None, closed: None,
                dark: is_dark(cfg.theme), cfg, mon: Monitor { handle: 0, rect: RECT::default(), scale: 1.0 },
                shown: Content::default(), areas: vec![], hover: None, tracking: false, wheel: 0, ticks: 0,
                audio: Audio::new(hwnd).ok(), _net: NetWatch::new(hwnd).ok(), power, hook, appbar: false, fullscreen: false,
            };
            b.place();
            b.style()?;
            menus::set_theme(b.dark);
            b.update();
            b.sync_tray();
            b.track();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            b.check_fullscreen();
            Ok(b)
        }
    }

    fn configure(&mut self, cfg: Config) {
        let dark = is_dark(cfg.theme);
        let mon = pick_monitor(&cfg);
        if cfg == self.cfg && dark == self.dark && mon == Some(self.mon) {
            return;
        }
        self.cfg = cfg;
        self.dark = dark;
        if mon != Some(self.mon) {
            self.place();
        }
        menus::set_theme(self.dark);
        let _ = self.style();
        self.update();
        self.sync_tray();
        self.track();
    }

    fn sync_tray(&self) {
        if self.cfg.bar_tray {
            tray::start(self.hwnd);
        } else {
            tray::stop();
        }
    }

    fn height(&self) -> i32 {
        (HEIGHT * self.mon.scale).round() as i32
    }

    /// Ocupa o topo do monitor e reserva essa faixa para as janelas não passarem por baixo.
    fn place(&mut self) {
        let Some(m) = pick_monitor(&self.cfg) else { return };
        self.mon = m;
        let h = self.height();
        unsafe {
            let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() };
            if !self.appbar {
                self.appbar = SHAppBarMessage(ABM_NEW, &mut d) != 0;
            }
            d.uEdge = ABE_TOP;
            d.rc = RECT { bottom: m.rect.top + h, ..m.rect };
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            d.rc.bottom = d.rc.top + h;
            SHAppBarMessage(ABM_SETPOS, &mut d);
            let _ = SetWindowPos(
                self.hwnd, HWND_TOPMOST, m.rect.left, m.rect.top, m.rect.right - m.rect.left, h,
                SWP_NOACTIVATE | SWP_NOREDRAW,
            );
        }
    }

    fn style(&self) -> Result<()> {
        let c = &self.gfx.compositor;
        let a = self.cfg.bar_opacity / 100.0;
        let size = Vector2 { X: (self.mon.rect.right - self.mon.rect.left) as f32, Y: self.height() as f32 };
        self.backdrop.SetSize(size)?;
        self.backdrop.SetIsVisible(self.cfg.bar_blur)?;
        self.tint.SetSize(size)?;
        self.tint.SetBrush(&c.CreateColorBrushWithColor(if self.dark { color(24, 24, 28, a) } else { color(246, 247, 250, a) })?)?;
        self.line.SetSize(Vector2 { X: size.X, Y: 1.0 })?;
        self.line.SetOffset(Vector3 { X: 0.0, Y: size.Y - 1.0, Z: 0.0 })?;
        self.line.SetBrush(&c.CreateColorBrushWithColor(if self.dark { color(255, 255, 255, 0.10) } else { color(0, 0, 0, 0.10) })?)?;
        Ok(())
    }

    /// Lê os dados atuais e redesenha apenas se algo visível mudou.
    fn update(&mut self) {
        let mut clock_width = None;
        unsafe {
            if self.cfg.bar_clock {
                let (text, wait) = clock(self.cfg.bar_date, self.cfg.bar_seconds);
                clock_width = self.draw_clock(text).ok();
                SetTimer(self.hwnd, T_CLOCK, wait, None);
            } else {
                let _ = KillTimer(self.hwnd, T_CLOCK);
            }
        }
        let c = &self.cfg;
        let next = Content {
            clock: clock_width,
            tray: c.bar_tray,
            network: c.bar_network.then(network),
            volume: self.audio.as_ref().filter(|_| c.bar_volume).and_then(|a| a.get()),
            battery: if c.bar_battery { battery() } else { None },
            percent: c.bar_percent,
            search: c.spotlight_enabled && c.spotlight_icon,
            mission: c.mission_enabled && c.mission_icon,
            desktop: c.bar_desktop,
            hover: self.hover,
            dark: self.dark,
            scale: self.mon.scale,
        };
        if next != self.shown && self.draw(&next).is_ok() {
            self.shown = next;
        }
        self.update_left();
    }

    /// Relê o programa ativo e seus menus.
    fn track(&mut self) {
        if self.cfg.bar_app {
            if self.open.is_none() {
                self.active = menus::track(&self.active, self.cfg.bar_menus);
            }
        } else {
            self.active = Active::default();
        }
        self.update_left();
    }

    fn update_left(&mut self) {
        let width = (self.mon.rect.right - self.mon.rect.left) as f32;
        let next = Left {
            texts: self.active.titles.iter().map(|t| t.text.clone()).collect(),
            lit: self.open.or(self.hover.filter(|k| matches!(k, Kind::Menu(_) | Kind::More))),
            dark: self.dark,
            scale: self.mon.scale,
            limit: self.areas.first().map_or(width, |a| a.1),
        };
        if next != self.shown_left && self.draw_left(&next).is_ok() {
            self.shown_left = next;
        }
    }

    fn draw_left(&mut self, l: &Left) -> Result<()> {
        if l.texts.is_empty() {
            self.left_areas.clear();
            return self.left.SetIsVisible(false);
        }
        let s = l.scale;
        let h = self.height() as f32;
        let (start, pad) = (8.0 * s, 9.0 * s);
        let layout = |text: &str, bold: bool| unsafe {
            let f = self.gfx.dwrite.CreateTextFormat(
                &HSTRING::from(FONT), None,
                if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 13.0 * s, wide!("pt-BR"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            // Nomes muito longos (títulos de janela) são cortados.
            let t: Vec<u16> = text.chars().take(48).collect::<String>().encode_utf16().collect();
            let x = self.gfx.dwrite.CreateTextLayout(&t, &f, 2000.0, h)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            x.GetMetrics(&mut m)?;
            Ok::<_, windows::core::Error>((x, m.width.ceil() + pad * 2.0))
        };
        let more = layout("»", false)?;
        let mut parts = vec![];
        let mut x = start;
        for (i, t) in l.texts.iter().enumerate() {
            let (tl, w) = layout(t, i == 0)?;
            let last = i + 1 == l.texts.len();
            if i > 0 && x + w + if last { 0.0 } else { more.1 } > l.limit {
                parts.push((Kind::More, more.0, x, more.1));
                x += more.1;
                break;
            }
            parts.push((Kind::Menu(i), tl, x, w));
            x += w;
        }
        let width = x.ceil();
        let brush = self.gfx.surface(width, h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let fg = ink(l.dark);
            let ink = ctx.CreateSolidColorBrush(&fg, None)?;
            for (kind, tl, x, w) in &parts {
                if l.lit == Some(*kind) {
                    let r = D2D_RECT_F { left: *x, top: 3.0 * s, right: x + w, bottom: h - 3.0 * s };
                    let b = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: 0.16, ..fg }, None)?;
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 5.0 * s, radiusY: 5.0 * s }, &b);
                }
                ctx.DrawTextLayout(D2D_POINT_2F { x: x + pad, y: 0.0 }, tl, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            Ok(())
        })?;
        self.left_areas = parts.iter().map(|p| (p.0, p.2, p.2 + p.3)).collect();
        self.left.SetBrush(&brush)?;
        self.left.SetSize(Vector2 { X: width, Y: h })?;
        self.left.SetIsVisible(true)
    }

    fn source(&self, k: Kind) -> Option<Source> {
        match k {
            Kind::Menu(i) => self.active.titles.get(i).map(|t| t.source),
            // O "»" ocupa o último lugar; antes dele estão os títulos que couberam.
            Kind::More => Some(Source::More(self.left_areas.len().saturating_sub(1))),
            _ => None,
        }
    }

    /// Redesenha só o texto do relógio, se mudou. Devolve a largura dele.
    fn draw_clock(&mut self, text: String) -> Result<f32> {
        let (dark, s, h) = (self.dark, self.mon.scale, self.height() as f32);
        let old = &self.shown_clock;
        if old.0 == text && old.1 == dark && old.2 == s {
            return Ok(old.3);
        }
        let (layout, w) = self.text(&text, 13.0 * s, true, h)?;
        let brush = self.gfx.surface(w.max(1.0), h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let ink = ctx.CreateSolidColorBrush(&ink(dark), None)?;
            ctx.DrawTextLayout(D2D_POINT_2F { x: 0.0, y: 0.0 }, &layout, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
            Ok(())
        })?;
        self.clock.SetBrush(&brush)?;
        self.clock.SetSize(Vector2 { X: w, Y: h })?;
        self.shown_clock = (text, dark, s, w);
        Ok(w)
    }

    fn text(&self, text: &str, size: f32, bold: bool, h: f32) -> Result<(IDWriteTextLayout, f32)> {
        unsafe {
            let f = self.gfx.dwrite.CreateTextFormat(
                &HSTRING::from(FONT), None,
                if bold { DWRITE_FONT_WEIGHT_MEDIUM } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, wide!("pt-BR"),
            )?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let t: Vec<u16> = text.encode_utf16().collect();
            let l = self.gfx.dwrite.CreateTextLayout(&t, &f, 2000.0, h)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            Ok((l, m.width.ceil()))
        }
    }

    fn draw(&mut self, c: &Content) -> Result<()> {
        let s = c.scale;
        let h = self.height() as f32;
        let pct_layout = match c.battery.filter(|_| c.percent) {
            Some(b) => Some(self.text(&format!("{}%", b.percent), 12.0 * s, false, h)?),
            None => None,
        };

        // Da esquerda para a direita, na ordem do macOS.
        let pad = 9.0 * s;
        let mut parts: Vec<(Kind, f32)> = vec![];
        if c.volume.is_some() {
            parts.push((Kind::Volume, 19.0 * s));
        }
        if c.tray {
            parts.push((Kind::Tray, 11.0 * s));
        }
        if c.battery.is_some() {
            parts.push((Kind::Battery, 27.0 * s + pct_layout.as_ref().map_or(0.0, |p| p.1 + 6.0 * s)));
        }
        if c.network.is_some() {
            parts.push((Kind::Network, 18.0 * s));
        }
        if c.desktop {
            parts.push((Kind::Desktop, 18.0 * s));
        }
        if c.mission {
            parts.push((Kind::Mission, 18.0 * s));
        }
        if c.search {
            parts.push((Kind::Search, 16.0 * s));
        }
        if let Some(w) = c.clock {
            parts.push((Kind::Clock, w));
        }
        self.clock.SetIsVisible(c.clock.is_some())?;
        let total: f32 = parts.iter().map(|p| p.1 + pad * 2.0).sum();
        if parts.is_empty() {
            self.areas.clear();
            return self.content.SetIsVisible(false);
        }
        let width = (total + 4.0 * s).ceil();
        let left = (self.mon.rect.right - self.mon.rect.left) as f32 - width;

        let mut areas = vec![];
        let brush = self.gfx.surface(width, h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let fg = ink(c.dark);
            let ink = ctx.CreateSolidColorBrush(&fg, None)?;
            let faint = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: 0.30, ..fg }, None)?;
            let pen = Pen { gfx: &self.gfx, ctx, ink: &ink, faint: &faint, s, cy: (h / 2.0).round() };
            let mut x = 0.0;
            for (kind, w) in &parts {
                let end = x + w + pad * 2.0;
                if c.hover == Some(*kind) {
                    let r = D2D_RECT_F { left: x + 2.0 * s, top: 3.0 * s, right: end - 2.0 * s, bottom: h - 3.0 * s };
                    let b = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: 0.14, ..fg }, None)?;
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 5.0 * s, radiusY: 5.0 * s }, &b);
                }
                let x0 = x + pad;
                match kind {
                    Kind::Tray => pen.arrow(x0)?,
                    Kind::Volume => pen.volume(x0, c.volume.unwrap())?,
                    Kind::Network => pen.network(x0, c.network.unwrap())?,
                    Kind::Desktop => pen.desktop(x0),
                    Kind::Mission => pen.mission(x0),
                    Kind::Search => pen.search(x0),
                    Kind::Battery => {
                        let mut bx = x0;
                        if let Some((l, pw)) = &pct_layout {
                            ctx.DrawTextLayout(D2D_POINT_2F { x: x0, y: 0.0 }, l, &ink, D2D1_DRAW_TEXT_OPTIONS_NONE);
                            bx += pw + 6.0 * s;
                        }
                        pen.battery(bx, c.battery.unwrap())?;
                    }
                    Kind::Menu(_) | Kind::More | Kind::Clock => {}
                }
                areas.push((*kind, left + x, left + end));
                x = end;
            }
            Ok(())
        })?;
        if let Some(a) = areas.iter().find(|a| a.0 == Kind::Tray) {
            let r = self.mon.rect;
            let (left, right) = (r.left + a.1 as i32, r.left + a.2 as i32);
            tray::set_anchor(RECT { left, top: r.top, right, bottom: r.top + self.height() });
        }
        if let Some(a) = areas.iter().find(|a| a.0 == Kind::Clock) {
            self.clock.SetOffset(Vector3 { X: a.1 + pad, Y: 0.0, Z: 0.0 })?;
        }
        self.areas = areas;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { X: width, Y: h })?;
        self.content.SetOffset(Vector3 { X: left, Y: 0.0, Z: 0.0 })?;
        self.content.SetIsVisible(true)
    }

    fn hit(&self, x: i32) -> Option<Kind> {
        self.left_areas.iter().chain(&self.areas).find(|a| x as f32 >= a.1 && (x as f32) < a.2).map(|a| a.0)
    }

    fn set_hover(&mut self, k: Option<Kind>) {
        if k != self.hover {
            self.hover = k;
            self.update();
        }
    }

    fn check_fullscreen(&mut self) {
        let full = foreground_fullscreen(&self.mon.rect);
        if full != self.fullscreen {
            self.fullscreen = full;
            unsafe {
                let _ = ShowWindow(self.hwnd, if full { SW_HIDE } else { SW_SHOWNOACTIVATE });
            }
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        unsafe {
            // Os avisos param antes de a janela deixar de existir.
            tray::stop();
            self.audio = None;
            self._net = None;
            for p in self.power.drain(..) {
                let _ = UnregisterPowerSettingNotification(p);
            }
            let _ = UnhookWinEvent(self.hook);
            if self.appbar {
                let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
                SHAppBarMessage(ABM_REMOVE, &mut d);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn ink(dark: bool) -> D2D1_COLOR_F {
    if dark { rgba(255, 255, 255, 0.95) } else { rgba(0, 0, 0, 0.88) }
}

fn pick_monitor(cfg: &Config) -> Option<Monitor> {
    let m = monitors();
    m.get(cfg.bar_monitor as usize).or(m.first()).copied()
}

// ------------------------------------------------------------------ ícones

pub struct Pen<'a> {
    pub gfx: &'a Gfx,
    pub ctx: &'a ID2D1DeviceContext,
    pub ink: &'a ID2D1SolidColorBrush,
    pub faint: &'a ID2D1SolidColorBrush,
    pub s: f32,
    pub cy: f32,
}

impl Pen<'_> {
    /// Seta para baixo, na direção do painel que ela abre.
    fn arrow(&self, x: f32) -> Result<()> {
        let p = [(0.5, -2.4), (5.5, 2.6), (10.5, -2.4)].map(|(a, y)| (x + a * self.s, self.cy + y * self.s));
        unsafe { self.ctx.DrawGeometry(&self.path(&p, false)?, self.ink, 1.7 * self.s, None) };
        Ok(())
    }

    pub fn path(&self, points: &[(f32, f32)], closed: bool) -> Result<ID2D1PathGeometry1> {
        unsafe {
            let g = self.gfx.factory.CreatePathGeometry()?;
            let k = g.Open()?;
            let p = |i: usize| D2D_POINT_2F { x: points[i].0, y: points[i].1 };
            k.BeginFigure(p(0), if closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            for i in 1..points.len() {
                k.AddLine(p(i));
            }
            k.EndFigure(if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            k.Close()?;
            Ok(g)
        }
    }

    /// Arco centrado em `dir` (graus; 0 = direita, -90 = para cima).
    fn arc(&self, x: f32, y: f32, r: f32, dir: f32, half: f32, width: f32, b: &ID2D1SolidColorBrush) -> Result<()> {
        let pts: Vec<_> = (0..=20)
            .map(|i| {
                let a = (dir - half + half * 2.0 * i as f32 / 20.0).to_radians();
                (x + r * a.cos(), y + r * a.sin())
            })
            .collect();
        unsafe { self.ctx.DrawGeometry(&self.path(&pts, false)?, b, width, None) };
        Ok(())
    }

    fn slash(&self, x: f32) {
        let (s, cy) = (self.s, self.cy);
        unsafe {
            self.ctx.DrawLine(
                D2D_POINT_2F { x: x + 2.5 * s, y: cy - 6.5 * s },
                D2D_POINT_2F { x: x + 15.5 * s, y: cy + 6.5 * s },
                self.ink, 1.5 * s, None,
            );
        }
    }

    pub fn volume(&self, x: f32, v: Volume) -> Result<()> {
        let (s, cy) = (self.s, self.cy);
        let off = v.muted || v.level < 0.005;
        let body = [(0.0, -2.2), (2.8, -2.2), (6.8, -5.6), (6.8, 5.6), (2.8, 2.2), (0.0, 2.2)].map(|(a, b)| (x + a * s, cy + b * s));
        let b = if off { self.faint } else { self.ink };
        unsafe { self.ctx.FillGeometry(&self.path(&body, true)?, b, None) };
        for i in 0..3 {
            let on = !off && v.level > i as f32 / 3.0;
            self.arc(x + 6.6 * s, cy, (3.4 + 3.0 * i as f32) * s, 0.0, 42.0, 1.4 * s, if on { self.ink } else { self.faint })?;
        }
        if off {
            self.slash(x);
        }
        Ok(())
    }

    /// Tela vazia, só com a dock embaixo.
    fn desktop(&self, x: f32) {
        let s = self.s;
        let r = D2D_RECT_F { left: x + 0.8 * s, top: self.cy - 5.6 * s, right: x + 17.2 * s, bottom: self.cy + 5.6 * s };
        let y = self.cy + 2.7 * s;
        unsafe {
            self.ctx.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 2.0 * s, radiusY: 2.0 * s }, self.ink, 1.4 * s, None);
            self.ctx.DrawLine(D2D_POINT_2F { x: x + 5.0 * s, y }, D2D_POINT_2F { x: x + 13.0 * s, y }, self.ink, 1.6 * s, None);
        }
    }

    /// Três janelas lado a lado.
    fn mission(&self, x: f32) {
        let s = self.s;
        for (x0, y0, w, h) in [(0.8, -5.6, 7.2, 11.2), (10.2, -5.6, 7.0, 4.6), (10.2, 1.0, 7.0, 4.6)] {
            let r = D2D_RECT_F { left: x + x0 * s, top: self.cy + y0 * s, right: x + (x0 + w) * s, bottom: self.cy + (y0 + h) * s };
            unsafe {
                self.ctx.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 1.6 * s, radiusY: 1.6 * s }, self.ink, 1.4 * s, None);
            }
        }
    }

    fn search(&self, x: f32) {
        let (s, r) = (self.s, 4.9 * self.s);
        let (cx, cy) = (x + 6.8 * s, self.cy - 1.2 * s);
        unsafe {
            self.ctx.DrawEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r }, self.ink, 1.6 * s, None);
            self.ctx.DrawLine(
                D2D_POINT_2F { x: cx + r * 0.74, y: cy + r * 0.74 }, D2D_POINT_2F { x: cx + r * 1.65, y: cy + r * 1.65 }, self.ink, 1.8 * s, None,
            );
        }
    }

    pub fn network(&self, x: f32, n: Network) -> Result<()> {
        let (s, cy) = (self.s, self.cy);
        let (bars, internet) = match n {
            Network::Wired { internet } => {
                // Dois computadores ligados por cabo: <··>
                let b = if internet { self.ink } else { self.faint };
                for (px, d) in [(5.0, -1.0f32), (13.0, 1.0)] {
                    let p = [(px, -4.5), (px + d * 4.5, 0.0), (px, 4.5)].map(|(a, y)| (x + a * s, cy + y * s));
                    unsafe { self.ctx.DrawGeometry(&self.path(&p, false)?, b, 1.5 * s, None) };
                }
                for px in [6.0, 9.0, 12.0] {
                    unsafe {
                        self.ctx.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: x + px * s, y: cy }, radiusX: 0.95 * s, radiusY: 0.95 * s }, b);
                    }
                }
                return Ok(());
            }
            Network::Wifi { bars, internet } => (bars.max(1), internet),
            Network::Offline => (0, true),
        };
        let (px, py) = (x + 9.0 * s, cy + 5.6 * s);
        let wedge = |on: bool| if on { self.ink } else { self.faint };
        // Ponto em forma de leque e dois arcos.
        let mut fan = vec![(px, py)];
        fan.extend((0..=12).map(|i| {
            let a = (-135.0 + 90.0 * i as f32 / 12.0f32).to_radians();
            (px + 3.4 * s * a.cos(), py + 3.4 * s * a.sin())
        }));
        unsafe { self.ctx.FillGeometry(&self.path(&fan, true)?, wedge(bars >= 1), None) };
        self.arc(px, py, 6.4 * s, -90.0, 45.0, 2.3 * s, wedge(bars >= 2))?;
        self.arc(px, py, 10.4 * s, -90.0, 45.0, 2.3 * s, wedge(bars >= 3))?;
        if bars == 0 {
            self.slash(x);
        } else if !internet {
            // Conectado, mas sem internet: exclamação.
            let c = unsafe { self.ctx.CreateSolidColorBrush(&rgba(255, 159, 10, 1.0), None)? };
            let ex = x + 16.6 * s;
            unsafe {
                self.ctx.DrawLine(D2D_POINT_2F { x: ex, y: cy - 1.0 * s }, D2D_POINT_2F { x: ex, y: cy + 3.2 * s }, &c, 1.8 * s, None);
                self.ctx.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: ex, y: cy + 5.4 * s }, radiusX: s, radiusY: s }, &c);
            }
        }
        Ok(())
    }

    fn battery(&self, x: f32, b: Battery) -> Result<()> {
        let (s, cy) = (self.s, self.cy);
        let (w, h) = (23.0 * s, 11.5 * s);
        let r = |inset: f32, frac: f32| D2D_RECT_F {
            left: x + inset, top: cy - h / 2.0 + inset, right: x + inset + (w - inset * 2.0) * frac, bottom: cy + h / 2.0 - inset,
        };
        unsafe {
            let k = 3.4 * s;
            self.ctx.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r(0.5 * s, 1.0), radiusX: k, radiusY: k }, self.faint, 1.1 * s, None);
            // Polo
            let pole = D2D_RECT_F { left: x + w + 1.0 * s, top: cy - 2.0 * s, right: x + w + 2.4 * s, bottom: cy + 2.0 * s };
            self.ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: pole, radiusX: 0.8 * s, radiusY: 0.8 * s }, self.faint);
            let fill = if b.plugged {
                self.ctx.CreateSolidColorBrush(&rgba(52, 199, 89, 1.0), None)?
            } else if b.percent <= 20 {
                self.ctx.CreateSolidColorBrush(&rgba(255, 69, 58, 1.0), None)?
            } else {
                self.ink.clone()
            };
            let frac = (b.percent as f32 / 100.0).max(0.08);
            self.ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r(2.0 * s, frac), radiusX: 1.9 * s, radiusY: 1.9 * s }, &fill);
            if b.plugged {
                // Raio
                let (bx, by) = (x + w / 2.0, cy);
                let p = [(0.9, -5.0), (-3.0, 0.8), (-0.3, 0.8), (-0.9, 5.0), (3.0, -0.8), (0.3, -0.8)].map(|(a, y)| (bx + a * s, by + y * s));
                let white = self.ctx.CreateSolidColorBrush(&rgba(255, 255, 255, 1.0), None)?;
                self.ctx.FillGeometry(&self.path(&p, true)?, &white, None);
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ janela

/// Abre os painéis do próprio Windows: Win+A (rede, volume, bateria) ou Win+N (calendário e avisos).
fn open_panel(k: Kind) {
    win_key(if k == Kind::Clock { b'N' } else { b'A' });
}

/// Win+letra. Win+D mostra a área de trabalho e, de novo, devolve as janelas como estavam.
fn win_key(letter: u8) {
    let letter = VIRTUAL_KEY(letter as u16);
    use crate::keys::{input, send};
    send(&[input(VK_LWIN, false), input(letter, false), input(letter, true), input(VK_LWIN, true)]);
}

fn menu(h: HWND) {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, 1, wide!("Ajustes…"));
        let _ = AppendMenuW(m, MF_STRING, 2, wide!("Sair"));
        let p = cursor();
        let _ = SetForegroundWindow(h);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, None).0;
        let _ = PostMessageW(h, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match cmd {
            1 => settings::open(),
            2 => crate::quit(),
            _ => {}
        }
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    with(|b| {
        b.check_fullscreen();
        b.track();
    });
}

/// Abre o menu e, como no macOS, passa para o vizinho quando o mouse vai para outro título.
fn open_menu(h: HWND, mut kind: Kind) {
    let mut action = None;
    // Só o próprio clique de fechar chega tão rápido: não reabre o mesmo menu.
    if with(|b| b.closed.is_some_and(|(t, k)| k == kind && t.elapsed() < Duration::from_millis(200))) == Some(true) {
        return;
    }
    let Some(target) = with(|b| b.active.hwnd) else { return };
    loop {
        let Some((active, source, x, y)) = with(|b| {
            let x = b.left_areas.iter().find(|a| a.0 == kind)?.1;
            let r = (b.active.clone(), b.source(kind)?, b.mon.rect.left + x as i32, b.mon.rect.top + b.height());
            b.open = Some(kind);
            b.switch = None;
            b.update_left();
            Some(r)
        })
        .flatten() else {
            break;
        };
        if let Some(a) = menus::direct(&active, source) {
            action = Some(a);
            break;
        }
        let Some(m) = menus::begin(&active, source) else { break };
        let cmd = unsafe {
            let _ = SetForegroundWindow(h);
            SetTimer(h, T_SWITCH, 30, None);
            let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_LEFTBUTTON, x, y, 0, h, None).0;
            let _ = KillTimer(h, T_SWITCH);
            c as u32
        };
        action = menus::finish(m, cmd);
        match with(|b| b.switch.take()).flatten() {
            Some(next) if action.is_none() => kind = next,
            _ => break,
        }
    }
    with(|b| {
        b.open = None;
        b.closed = Some((Instant::now(), kind));
        b.update_left();
    });
    match action {
        Some(a) => menus::run(a),
        // Fechou sem escolher: o foco volta para o programa, se ninguém o pegou.
        None => unsafe {
            if GetForegroundWindow() == h && !target.is_invalid() {
                let _ = SetForegroundWindow(target);
            }
        },
    }
    with(|b| b.track());
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            with(|b| {
                if !b.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    b.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                b.set_hover(b.hit(lo(lp.0)));
            });
        }
        WM_MOUSELEAVE => {
            with(|b| {
                b.tracking = false;
                b.wheel = 0;
                b.set_hover(None);
            });
        }
        WM_LBUTTONDOWN => {
            if let Some(k @ (Kind::Menu(_) | Kind::More)) = with(|b| b.hit(lo(lp.0))).flatten() {
                open_menu(h, k);
            }
        }
        WM_INITMENUPOPUP => menus::fill(HMENU(wp.0 as *mut _)),
        WM_LBUTTONUP => {
            match with(|b| b.hit(lo(lp.0))).flatten() {
                None | Some(Kind::Menu(_) | Kind::More) => {}
                Some(Kind::Search) => crate::spotlight::toggle(),
                Some(Kind::Mission) => crate::mission::toggle(),
                Some(Kind::Tray) => {
                    let at = with(|b| {
                        let a = b.areas.iter().find(|a| a.0 == Kind::Tray)?;
                        Some((b.mon, (b.mon.rect.left + ((a.1 + a.2) / 2.0) as i32, b.mon.rect.top + b.height())))
                    });
                    if let Some((m, at)) = at.flatten() {
                        crate::overflow::toggle(m, at);
                    }
                }
                Some(Kind::Desktop) => win_key(b'D'),
                Some(Kind::Network | Kind::Volume | Kind::Battery) if config::get().control_enabled => {
                    if let Some((m, top)) = with(|b| (b.mon, b.mon.rect.top + b.height())) {
                        crate::control::toggle(m, top);
                    }
                }
                Some(k) => open_panel(k),
            }
        }
        WM_RBUTTONUP => menu(h),
        // Rolar sobre o alto-falante muda o volume (2% por passo, como as teclas do teclado).
        WM_MOUSEWHEEL => {
            let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(h, &mut p);
            with(|b| {
                if b.hit(p.x) == Some(Kind::Volume) {
                    b.wheel += hi(wp.0 as isize);
                    let steps = b.wheel / 120;
                    b.wheel -= steps * 120;
                    if let (true, Some(a)) = (steps != 0, &b.audio) {
                        a.step(steps as f32 * 0.02);
                    }
                }
            });
        }
        WM_TIMER => match wp.0 {
            T_CLOCK => {
                with(|b| b.update());
            }
            T_TICK => {
                // A força do sinal não gera aviso; é relida a cada 30 s.
                let read = with(|b| {
                    b.ticks = (b.ticks + 1) % 15;
                    b.cfg.bar_network && b.ticks == 0
                });
                // Logo após o login, o serviço de som pode ainda não estar pronto.
                with(|b| {
                    if b.audio.is_none() && b.cfg.bar_volume {
                        b.audio = Audio::new(h).ok();
                        b.update();
                    }
                    if b._net.is_none() {
                        b._net = NetWatch::new(h).ok();
                    }
                });
                if read == Some(true) {
                    refresh_network(h);
                }
                if with(|b| {
                    b.check_fullscreen();
                    b.track();
                    b.gfx.lost()
                }) == Some(true)
                {
                    crate::request_rebuild();
                }
            }
            T_SWITCH => {
                let next = with(|b| {
                    let mut p = cursor();
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(h, &mut p);
                    let k = (p.y >= 0 && p.y < b.height()).then(|| b.hit(p.x)).flatten();
                    b.switch = k.filter(|k| matches!(k, Kind::Menu(_) | Kind::More) && b.open != Some(*k));
                    b.switch.is_some()
                });
                if next == Some(true) {
                    let _ = EndMenu();
                }
            }
            T_FULL => {
                let _ = KillTimer(h, T_FULL);
                with(|b| b.check_fullscreen());
                dock::check_fullscreen();
            }
            _ => {}
        },
        WM_VOLUME | WM_NET_READY | WM_TIMECHANGE => {
            with(|b| b.update());
        }
        WM_AUDIO_DEVICE => {
            with(|b| {
                if let Some(a) = &mut b.audio {
                    a.connect();
                }
                b.update();
            });
        }
        WM_NET_CHANGED => refresh_network(h),
        WM_POWERBROADCAST => {
            with(|b| b.update());
            if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                refresh_network(h);
            }
            return LRESULT(1);
        }
        WM_APPBAR => {
            // O shell avisa quando algo entra ou sai de tela cheia; espera a janela assentar.
            if wp.0 as u32 == ABN_FULLSCREENAPP {
                SetTimer(h, T_FULL, 120, None);
            }
        }
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
            with(|b| {
                let cfg = b.cfg.clone();
                b.configure(cfg);
            });
        }
        tray::WM_TRAY => crate::overflow::refresh(),
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => {
            if msg == crate::taskbar_created() {
                with(|b| {
                    b.appbar = false;
                    b.place();
                });
            }
            return DefWindowProcW(h, msg, wp, lp);
        }
    }
    LRESULT(0)
}
