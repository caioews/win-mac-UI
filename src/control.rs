//! Central de Controle: Wi-Fi, Bluetooth, modo escuro, telas, brilho e som em um painel só.
//! Abre pelos ícones de rede, volume e bateria da barra superior e só existe enquanto está aberta.
use crate::bar::Pen;
use crate::config;
use crate::gfx::{self, color, rgba, Gfx, FONT};
use crate::keys;
use crate::status::*;
use crate::util::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::Mutex;
use windows::core::{w as wide, Interface, Result, HSTRING, PCWSTR};
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Foundation::Numerics::Vector2;
use windows::Networking::Connectivity::NetworkInformation;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;

const PANEL: PCWSTR = wide!("MacDockControl");
/// Os rádios foram lidos; o resultado está em `RADIOS`.
const WM_RADIOS: u32 = WM_APP + 50;
const T_REFRESH: usize = 1;

const WIDTH: f32 = 320.0;
const PAD: f32 = 12.0;
const GAP: f32 = 10.0;
const TILE_H: f32 = 56.0;
const CARD_H: f32 = 64.0;
const TRACK_H: f32 = 22.0;

// ------------------------------------------------------------------ brilho

const LCD_QUERY: u32 = 0x0023_0498;
const LCD_SET: u32 = 0x0023_049c;

fn lcd<R>(f: impl FnOnce(HANDLE) -> Option<R>) -> Option<R> {
    unsafe {
        let access = GENERIC_READ.0 | GENERIC_WRITE.0;
        let h = CreateFileW(
            wide!("\\\\.\\LCD"), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None,
        )
        .ok()?;
        let r = f(h);
        let _ = CloseHandle(h);
        r
    }
}

/// Brilho da tela do notebook, de 0 a 1. `None` se o PC não tiver esse controle.
fn brightness() -> Option<f32> {
    // Política, brilho na tomada e brilho na bateria.
    let mut b = [0u8; 3];
    let mut n = 0;
    lcd(|h| unsafe { DeviceIoControl(h, LCD_QUERY, None, 0, Some(b.as_mut_ptr() as *mut _), 3, Some(&mut n), None).ok() })?;
    let on_battery = battery().is_some_and(|b| !b.plugged);
    (n == 3).then(|| b[if on_battery { 2 } else { 1 }].min(100) as f32 / 100.0)
}

fn set_brightness(v: f32) {
    // Nunca chega a zero: em algumas telas isso apaga a imagem.
    let p = (v * 100.0).round().clamp(1.0, 100.0) as u8;
    let b = [3u8, p, p];
    let mut n = 0;
    lcd(|h| unsafe { DeviceIoControl(h, LCD_SET, Some(b.as_ptr() as *const _), 3, None, 0, Some(&mut n), None).ok() });
}

// ------------------------------------------------------------------ rádios

#[derive(Clone, PartialEq, Default)]
struct Radios {
    /// `None` = o PC não tem.
    wifi: Option<bool>,
    bluetooth: Option<bool>,
    /// Nome da rede conectada.
    name: String,
}

static RADIOS: Mutex<Option<Radios>> = Mutex::new(None);
/// Uma consulta de cada vez.
static BUSY: AtomicBool = AtomicBool::new(false);

fn known() -> Radios {
    RADIOS.lock().ok().and_then(|r| r.clone()).unwrap_or_default()
}

/// Lê os rádios em segundo plano; com `change`, liga ou desliga um deles antes.
fn radios(hwnd: HWND, change: Option<(RadioKind, bool)>) {
    if BUSY.swap(true, SeqCst) && change.is_none() {
        return;
    }
    let h = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let read = || -> Result<Radios> {
            let mut out = Radios::default();
            let list = Radio::GetRadiosAsync()?.get()?;
            for r in &list {
                let kind = r.Kind()?;
                if let Some((_, on)) = change.filter(|c| c.0 == kind) {
                    let _ = Radio::RequestAccessAsync()?.get()?;
                    let _ = r.SetStateAsync(if on { RadioState::On } else { RadioState::Off })?.get()?;
                }
                let on = Some(r.State()? == RadioState::On);
                match kind {
                    RadioKind::WiFi => out.wifi = on,
                    RadioKind::Bluetooth => out.bluetooth = on,
                    _ => {}
                }
            }
            if let Ok(p) = NetworkInformation::GetInternetConnectionProfile() {
                if p.IsWlanConnectionProfile().unwrap_or(false) {
                    out.name = p.ProfileName().map(|n| n.to_string()).unwrap_or_default();
                }
            }
            Ok(out)
        };
        if let Ok(r) = read() {
            if let Ok(mut s) = RADIOS.lock() {
                *s = Some(r);
            }
        }
        BUSY.store(false, SeqCst);
        let _ = PostMessageW(HWND(h as *mut _), WM_RADIOS, WPARAM(change.is_some() as usize), LPARAM(0));
        CoUninitialize();
    });
}

// ------------------------------------------------------------------ modo escuro

fn set_windows_dark(dark: bool) {
    let key = w("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let light = !dark as u32;
    unsafe {
        for name in ["AppsUseLightTheme", "SystemUsesLightTheme"] {
            let name = w(name);
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()), REG_DWORD.0, Some(&light as *const _ as *const _), 4,
            );
        }
    }
    // Avisa os programas em outra thread: algum pode demorar a responder.
    std::thread::spawn(|| unsafe {
        let what = w("ImmersiveColorSet");
        SendMessageTimeoutW(
            HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(what.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None,
        );
    });
}

// ------------------------------------------------------------------ painel

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Wifi,
    WifiMore,
    Bluetooth,
    BluetoothMore,
    Dark,
    Screens,
    Brightness,
    Mute,
    Volume,
    Output,
}

/// Retângulo sem escala.
type Area = (f32, f32, f32, f32);

#[derive(Clone, PartialEq)]
struct View {
    radios: Radios,
    network: Network,
    win_dark: bool,
    brightness: Option<f32>,
    volume: Option<Volume>,
    hover: Option<Hit>,
    dark: bool,
}

struct Panel {
    gfx: Rc<Gfx>,
    _target: DesktopWindowTarget,
    hwnd: HWND,
    tint: SpriteVisual,
    content: SpriteVisual,
    s: f32,
    audio: Option<Audio>,
    now: View,
    shown: Option<View>,
    drag: Option<Hit>,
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
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PANEL,
            ..Default::default()
        });
    }
}

/// `top`: onde a barra superior termina.
pub fn toggle(mon: Monitor, top: i32) {
    if UI.with(|u| u.try_borrow().map_or(true, |u| u.is_some())) {
        close(true);
    } else if let Err(e) = open(mon, top) {
        crate::error_box(&format!("Não foi possível abrir a Central de Controle.\n\n{e}"));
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

fn height(brightness: bool) -> f32 {
    PAD * 2.0 + (TILE_H + GAP) * 2.0 + CARD_H + if brightness { CARD_H + GAP } else { 0.0 }
}

fn tile(i: usize) -> Area {
    let w = (WIDTH - PAD * 2.0 - GAP) / 2.0;
    (PAD + (i % 2) as f32 * (w + GAP), PAD + (i / 2) as f32 * (TILE_H + GAP), w, TILE_H)
}

fn card(i: usize) -> Area {
    (PAD, PAD + (TILE_H + GAP) * 2.0 + i as f32 * (CARD_H + GAP), WIDTH - PAD * 2.0, CARD_H)
}

fn track(c: Area) -> Area {
    (c.0 + 12.0, c.1 + CARD_H - TRACK_H - 10.0, c.2 - 24.0, TRACK_H)
}

fn inside(a: Area, x: f32, y: f32) -> bool {
    x >= a.0 && x < a.0 + a.2 && y >= a.1 && y < a.1 + a.3
}

fn hit(x: f32, y: f32, brightness: bool) -> Option<Hit> {
    for i in 0..4 {
        let t = tile(i);
        if inside(t, x, y) {
            // O círculo liga e desliga; o resto do bloco abre as opções.
            let circle = x < t.0 + 48.0;
            return Some(match i {
                0 if circle => Hit::Wifi,
                0 => Hit::WifiMore,
                1 if circle => Hit::Bluetooth,
                1 => Hit::BluetoothMore,
                2 => Hit::Dark,
                _ => Hit::Screens,
            });
        }
    }
    let sound = card(brightness as usize);
    if brightness && inside(card(0), x, y) {
        return (y >= track(card(0)).1 - 4.0).then_some(Hit::Brightness);
    }
    if inside(sound, x, y) {
        let t = track(sound);
        return if y < t.1 - 4.0 {
            (x > sound.0 + sound.2 - 80.0).then_some(Hit::Output)
        } else if x < t.0 + TRACK_H + 4.0 {
            Some(Hit::Mute)
        } else {
            Some(Hit::Volume)
        };
    }
    None
}

/// Valor de 0 a 1 para a posição do mouse sobre a trilha.
fn value_at(t: Area, x: f32) -> f32 {
    ((x - t.0 - TRACK_H / 2.0) / (t.2 - TRACK_H)).clamp(0.0, 1.0)
}

fn open(mon: Monitor, top: i32) -> Result<()> {
    unsafe {
        let gfx = gfx::shared()?;
        let s = mon.scale;
        let bright = brightness();
        let (w, h) = ((WIDTH * s).round() as i32, (height(bright.is_some()) * s).round() as i32);
        let margin = (8.0 * s) as i32;
        let previous = GetForegroundWindow();
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, PANEL, wide!("Central de Controle"), WS_POPUP,
            mon.rect.right - w - margin, top + margin * 3 / 4, w, h, None, None, HINSTANCE::from(GetModuleHandleW(None)?), None,
        )?;
        let build = || -> Result<Panel> {
            let on = TRUE;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
            let c = &gfx.compositor;
            let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, true)?;
            let root = c.CreateContainerVisual()?;
            target.SetRoot(&root)?;
            let size = Vector2 { X: w as f32, Y: h as f32 };
            let clip = c.CreateRectangleClip()?;
            root.SetClip(&clip)?;
            let r = Vector2 { X: 18.0 * s, Y: 18.0 * s };
            clip.SetTopLeftRadius(r)?;
            clip.SetTopRightRadius(r)?;
            clip.SetBottomLeftRadius(r)?;
            clip.SetBottomRightRadius(r)?;
            clip.SetRight(size.X)?;
            clip.SetBottom(size.Y)?;
            let backdrop = c.CreateSpriteVisual()?;
            backdrop.SetBrush(&c.CreateHostBackdropBrush()?)?;
            let (tint, content) = (c.CreateSpriteVisual()?, c.CreateSpriteVisual()?);
            for v in [&backdrop, &tint, &content] {
                v.SetSize(size)?;
                root.Children()?.InsertAtTop(v)?;
            }
            let audio = Audio::new(hwnd).ok();
            let now = View {
                radios: known(),
                network: network(),
                win_dark: windows_is_dark(),
                brightness: bright,
                volume: audio.as_ref().and_then(|a| a.get()),
                hover: None,
                dark: is_dark(config::get().theme),
            };
            let mut p = Panel {
                _target: target, hwnd, tint, content, s, audio, now, shown: None, drag: None, tracking: false, previous, gfx: gfx.clone(),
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
        radios(hwnd, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        take_focus(hwnd);
        // O brilho e a rede podem mudar por fora enquanto o painel está aberto.
        SetTimer(hwnd, T_REFRESH, 1500, None);
        Ok(())
    }
}

impl Panel {
    fn redraw(&mut self) {
        let _ = self.draw();
    }

    fn draw(&mut self) -> Result<()> {
        if self.shown.as_ref() == Some(&self.now) {
            return Ok(());
        }
        let v = self.now.clone();
        let s = self.s;
        if self.shown.as_ref().map(|o| o.dark) != Some(v.dark) {
            let c = if v.dark { color(30, 30, 34, 0.72) } else { color(240, 241, 245, 0.74) };
            self.tint.SetBrush(&self.gfx.compositor.CreateColorBrushWithColor(c)?)?;
        }
        let (w, h) = (WIDTH * s, height(v.brightness.is_some()) * s);
        let fg = if v.dark { rgba(255, 255, 255, 0.95) } else { rgba(0, 0, 0, 0.88) };
        let dim = D2D1_COLOR_F { a: 0.55, ..fg };
        let write = |ctx: &ID2D1DeviceContext, t: &str, size: f32, bold: bool, r: Area, right: bool, b: &ID2D1SolidColorBrush| -> Result<()> {
            unsafe {
                let f = self.gfx.dwrite.CreateTextFormat(
                    &HSTRING::from(FONT), None, if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, wide!("pt-BR"),
                )?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetTextAlignment(if right { DWRITE_TEXT_ALIGNMENT_TRAILING } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
                f.SetTrimming(
                    &DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() },
                    &self.gfx.dwrite.CreateEllipsisTrimmingSign(&f)?,
                )?;
                let text: Vec<u16> = t.encode_utf16().collect();
                let l = self.gfx.dwrite.CreateTextLayout(&text, &f, r.2 * s, r.3 * s)?;
                ctx.DrawTextLayout(D2D_POINT_2F { x: r.0 * s, y: r.1 * s }, &l, b, D2D1_DRAW_TEXT_OPTIONS_NONE);
                Ok(())
            }
        };
        let brush = self.gfx.surface(w, h, |ctx| unsafe {
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let solid = |c: D2D1_COLOR_F| ctx.CreateSolidColorBrush(&c, None);
            let (ink, soft) = (solid(fg)?, solid(dim)?);
            let (white, white_faint) = (solid(rgba(255, 255, 255, 1.0))?, solid(rgba(255, 255, 255, 0.4))?);
            let (blue, gray) = (solid(rgba(0, 122, 255, 1.0))?, solid(D2D1_COLOR_F { a: 0.16, ..fg })?);
            let block = solid(if v.dark { rgba(255, 255, 255, 0.09) } else { rgba(255, 255, 255, 0.55) })?;
            let lit = solid(D2D1_COLOR_F { a: 0.07, ..fg })?;
            let edge = solid(D2D1_COLOR_F { a: 0.14, ..fg })?;
            let rounded = |a: Area, r: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: a.0 * s, top: a.1 * s, right: (a.0 + a.2) * s, bottom: (a.1 + a.3) * s },
                radiusX: r * s,
                radiusY: r * s,
            };
            let pt = |x: f32, y: f32| D2D_POINT_2F { x: x * s, y: y * s };
            let ellipse = |x: f32, y: f32, r: f32| D2D1_ELLIPSE { point: pt(x, y), radiusX: r * s, radiusY: r * s };

            let state = |on: Option<bool>| match on {
                Some(true) => "Ligado",
                Some(false) => "Desligado",
                None => "Indisponível",
            };
            let wifi = if v.radios.wifi == Some(true) && !v.radios.name.is_empty() { v.radios.name.as_str() } else { state(v.radios.wifi) };
            let tiles = [
                ("Wi-Fi", wifi, v.radios.wifi == Some(true), [Hit::Wifi, Hit::WifiMore]),
                ("Bluetooth", state(v.radios.bluetooth), v.radios.bluetooth == Some(true), [Hit::Bluetooth, Hit::BluetoothMore]),
                ("Modo escuro", state(Some(v.win_dark)), v.win_dark, [Hit::Dark, Hit::Dark]),
                ("Telas", "Projetar", false, [Hit::Screens, Hit::Screens]),
            ];
            for (i, (name, text, on, hits)) in tiles.into_iter().enumerate() {
                let t = tile(i);
                ctx.FillRoundedRectangle(&rounded(t, 13.0), &block);
                if v.hover.is_some_and(|h| hits.contains(&h)) {
                    ctx.FillRoundedRectangle(&rounded(t, 13.0), &lit);
                }
                let (cx, cy) = (t.0 + 26.0, t.1 + TILE_H / 2.0);
                ctx.FillEllipse(&ellipse(cx, cy, 15.5), if on { &blue } else { &gray });
                let pen = |b, f| Pen { gfx: &self.gfx, ctx, ink: b, faint: f, s: s * 0.86, cy: cy * s };
                let (b, f) = if on { (&white, &white_faint) } else { (&ink, &soft) };
                match i {
                    0 => {
                        let bars = if let Network::Wifi { bars, .. } = v.network { bars } else { 3 };
                        pen(b, f).network((cx - 7.8) * s, if on { Network::Wifi { bars, internet: true } } else { Network::Wifi { bars: 3, internet: true } })?;
                    }
                    1 => {
                        // Runa do Bluetooth, em um traço só.
                        let p = [(-3.6, -3.6), (3.6, 3.6), (0.0, 7.2), (0.0, -7.2), (3.6, -3.6), (-3.6, 3.6)].map(|(x, y)| ((cx + x) * s, (cy + y) * s));
                        ctx.DrawGeometry(&pen(b, f).path(&p, false)?, b, 1.5 * s, None);
                    }
                    2 => {
                        // Lua: arco de fora e volta por dentro.
                        let mut p = vec![];
                        for k in 0..=24 {
                            let a = (-65.0 - 230.0 * k as f32 / 24.0f32).to_radians();
                            p.push(((cx + 7.4 * a.cos()) * s, (cy + 7.4 * a.sin()) * s));
                        }
                        let (x0, y0) = (cx + 7.4 * (-65.0f32).to_radians().cos(), cy + 7.4 * (-65.0f32).to_radians().sin());
                        let (x1, y1) = (cx + 7.4 * 65.0f32.to_radians().cos(), cy + 7.4 * 65.0f32.to_radians().sin());
                        let (mx, my) = ((x0 + x1) / 2.0 + 1.4, (y0 + y1) / 2.0);
                        let r = ((x0 - mx).powi(2) + (y0 - my).powi(2)).sqrt();
                        let (a1, a0) = ((y1 - my).atan2(x1 - mx), (y0 - my).atan2(x0 - mx) + std::f32::consts::TAU);
                        for k in 1..24 {
                            let a = a1 + (a0 - a1) * k as f32 / 24.0;
                            p.push(((mx + r * a.cos()) * s, (my + r * a.sin()) * s));
                        }
                        ctx.FillGeometry(&pen(b, f).path(&p, true)?, b, None);
                    }
                    _ => {
                        ctx.DrawRoundedRectangle(&rounded((cx - 8.0, cy - 6.0, 11.0, 8.0), 1.4), b, 1.4 * s, None);
                        ctx.FillRoundedRectangle(&rounded((cx - 1.5, cy - 1.5, 9.5, 7.5), 1.4), b);
                    }
                }
                let tx = t.0 + 49.0;
                let tw = t.2 - 49.0 - 8.0;
                write(ctx, name, 13.0, true, (tx, t.1 + 10.0, tw, 18.0), false, &ink)?;
                write(ctx, text, 11.5, false, (tx, t.1 + 28.0, tw, 17.0), false, &soft)?;
            }

            let slider = |c: Area, title: &str, value: f32| -> Result<Area> {
                ctx.FillRoundedRectangle(&rounded(c, 13.0), &block);
                write(ctx, title, 13.0, true, (c.0 + 13.0, c.1 + 8.0, 120.0, 18.0), false, &ink)?;
                let t = track(c);
                ctx.FillRoundedRectangle(&rounded(t, TRACK_H / 2.0), &gray);
                let fill = (t.0, t.1, TRACK_H + (t.2 - TRACK_H) * value, t.3);
                ctx.FillRoundedRectangle(&rounded(fill, TRACK_H / 2.0), &white);
                ctx.DrawRoundedRectangle(&rounded(fill, TRACK_H / 2.0), &edge, 1.0, None);
                Ok(t)
            };
            // Os ícones ficam sobre a parte branca da trilha.
            let mark = solid(rgba(90, 90, 96, 1.0))?;
            if let Some(b) = v.brightness {
                let t = slider(card(0), "Tela", b)?;
                let (cx, cy) = (t.0 + TRACK_H / 2.0 + 1.0, t.1 + TRACK_H / 2.0);
                ctx.FillEllipse(&ellipse(cx, cy, 3.0), &mark);
                for k in 0..8 {
                    let a = k as f32 * std::f32::consts::FRAC_PI_4;
                    ctx.DrawLine(pt(cx + 4.6 * a.cos(), cy + 4.6 * a.sin()), pt(cx + 6.4 * a.cos(), cy + 6.4 * a.sin()), &mark, 1.3 * s, None);
                }
            }
            let c = card(v.brightness.is_some() as usize);
            let level = v.volume.map_or(0.0, |x| if x.muted { 0.0 } else { x.level });
            let t = slider(c, "Som", level)?;
            let mark_faint = solid(rgba(90, 90, 96, 0.35))?;
            let pen = Pen { gfx: &self.gfx, ctx, ink: &mark, faint: &mark_faint, s: s * 0.72, cy: (t.1 + TRACK_H / 2.0) * s };
            pen.volume((t.0 + 5.0) * s, v.volume.unwrap_or(Volume { level: 0.0, muted: true }))?;
            write(ctx, "Saída ›", 12.0, false, (c.0 + c.2 - 92.0, c.1 + 8.0, 80.0, 18.0), true, if v.hover == Some(Hit::Output) { &ink } else { &soft })?;

            let frame = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, radiusX: 18.0 * s, radiusY: 18.0 * s,
            };
            ctx.DrawRoundedRectangle(&frame, &edge, 1.0, None);
            Ok(())
        })?;
        self.content.SetBrush(&brush)?;
        self.shown = Some(v);
        Ok(())
    }

    fn slide(&mut self, what: Hit, value: f32) {
        match what {
            Hit::Brightness => {
                set_brightness(value);
                self.now.brightness = Some(value.max(0.01));
            }
            _ => {
                if let Some(a) = &self.audio {
                    a.set(value);
                    self.now.volume = a.get();
                }
            }
        }
        self.redraw();
    }

    fn drag_to(&mut self, x: f32) {
        let Some(d) = self.drag else { return };
        let c = card(if d == Hit::Brightness { 0 } else { self.now.brightness.is_some() as usize });
        self.slide(d, value_at(track(c), x));
    }

    fn refresh(&mut self) {
        // Durante o arraste vale o que o mouse manda.
        if self.drag.is_none() && self.now.brightness.is_some() {
            self.now.brightness = brightness().or(self.now.brightness);
        }
        self.now.network = network();
        self.now.win_dark = windows_is_dark();
        self.now.dark = is_dark(config::get().theme);
        self.redraw();
    }

    /// Faz o que foi clicado. `true` = o painel deve fechar.
    fn click(&mut self, h: Hit) -> bool {
        let open = |uri: PCWSTR| unsafe {
            ShellExecuteW(None, None, uri, None, None, SW_SHOWNORMAL);
        };
        let win = |list: &[VIRTUAL_KEY]| {
            let mut k: Vec<INPUT> = list.iter().map(|v| keys::input(*v, false)).collect();
            k.extend(list.iter().rev().map(|v| keys::input(*v, true)));
            keys::send(&k);
        };
        match h {
            Hit::Wifi | Hit::Bluetooth => {
                let (state, kind) = if h == Hit::Wifi {
                    (&mut self.now.radios.wifi, RadioKind::WiFi)
                } else {
                    (&mut self.now.radios.bluetooth, RadioKind::Bluetooth)
                };
                if let Some(on) = state {
                    *on = !*on;
                    let on = *on;
                    radios(self.hwnd, Some((kind, on)));
                    self.redraw();
                }
                return false;
            }
            Hit::Dark => {
                set_windows_dark(!self.now.win_dark);
                self.refresh();
                return false;
            }
            Hit::Mute => {
                if let (Some(a), Some(v)) = (&self.audio, self.now.volume) {
                    a.mute(!v.muted);
                    self.now.volume = a.get();
                    self.redraw();
                }
                return false;
            }
            Hit::WifiMore => open(wide!("ms-availablenetworks:")),
            Hit::BluetoothMore => open(wide!("ms-settings:bluetooth")),
            Hit::Screens => win(&[VK_LWIN, VIRTUAL_KEY(b'P' as u16)]),
            // Painel de saídas de som do Windows 11.
            Hit::Output => win(&[VK_LWIN, VK_CONTROL, VIRTUAL_KEY(b'V' as u16)]),
            Hit::Brightness | Hit::Volume => return false,
        }
        true
    }

    fn at(&self, lp: LPARAM) -> (f32, f32) {
        (lo(lp.0) as f32 / self.s, hi(lp.0) as f32 / self.s)
    }

    fn hit(&self, (x, y): (f32, f32)) -> Option<Hit> {
        hit(x, y, self.now.brightness.is_some())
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
                let at = p.at(lp);
                if p.drag.is_some() {
                    p.drag_to(at.0);
                } else {
                    p.now.hover = p.hit(at);
                    p.redraw();
                }
            });
        }
        WM_MOUSELEAVE => {
            with(|p| {
                p.tracking = false;
                p.now.hover = None;
                p.redraw();
            });
        }
        WM_LBUTTONDOWN => {
            with(|p| {
                let at = p.at(lp);
                if let Some(k @ (Hit::Brightness | Hit::Volume)) = p.hit(at) {
                    p.drag = Some(k);
                    SetCapture(h);
                    p.drag_to(at.0);
                }
            });
        }
        WM_LBUTTONUP => {
            let dragged = with(|p| p.drag.take().is_some()) == Some(true);
            if dragged {
                let _ = ReleaseCapture();
            } else {
                let done = with(|p| p.hit(p.at(lp)).is_some_and(|k| p.click(k)));
                if done == Some(true) {
                    close(false);
                }
            }
        }
        WM_CAPTURECHANGED => {
            with(|p| p.drag = None);
        }
        WM_MOUSEWHEEL => {
            let mut at = POINT { x: lo(lp.0), y: hi(lp.0) };
            let _ = ScreenToClient(h, &mut at);
            let step = hi(wp.0 as isize) as f32 / 120.0 * 0.02;
            with(|p| {
                let k = p.hit((at.x as f32 / p.s, at.y as f32 / p.s));
                match (k, p.now.brightness, p.now.volume) {
                    (Some(Hit::Brightness), Some(b), _) => p.slide(Hit::Brightness, (b + step).clamp(0.0, 1.0)),
                    (Some(Hit::Volume | Hit::Mute), _, Some(v)) => p.slide(Hit::Volume, (v.level + step).clamp(0.0, 1.0)),
                    _ => {}
                }
            });
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => close(true),
        WM_VOLUME | WM_AUDIO_DEVICE => {
            with(|p| {
                if let Some(a) = &mut p.audio {
                    if msg == WM_AUDIO_DEVICE {
                        a.connect();
                    }
                    p.now.volume = a.get();
                }
                p.redraw();
            });
        }
        WM_RADIOS => {
            with(|p| {
                p.now.radios = known();
                p.redraw();
            });
        }
        WM_TIMER => {
            with(|p| p.refresh());
            radios(h, None);
        }
        WM_SETTINGCHANGE => {
            with(|p| p.refresh());
        }
        // Clicou fora. Fecha depois desta mensagem, pois a janela será destruída.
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
    fn areas() {
        assert_eq!(hit(30.0, 40.0, true), Some(Hit::Wifi));
        assert_eq!(hit(100.0, 40.0, true), Some(Hit::WifiMore));
        assert_eq!(hit(190.0, 40.0, true), Some(Hit::Bluetooth));
        assert_eq!(hit(30.0, 100.0, true), Some(Hit::Dark));
        assert_eq!(hit(250.0, 100.0, true), Some(Hit::Screens));
        assert_eq!(hit(160.0, 190.0, true), Some(Hit::Brightness));
        // Sem controle de brilho, o som sobe para o lugar dele.
        assert_eq!(hit(160.0, 190.0, false), Some(Hit::Volume));
        assert_eq!(hit(160.0, 264.0, true), Some(Hit::Volume));
        assert_eq!(hit(30.0, 264.0, true), Some(Hit::Mute));
        assert_eq!(hit(290.0, 230.0, true), Some(Hit::Output));
        assert_eq!(hit(5.0, 5.0, true), None);
    }

    #[test]
    fn track_values() {
        let t = track(card(0));
        assert_eq!(value_at(t, 0.0), 0.0);
        assert_eq!(value_at(t, WIDTH), 1.0);
        assert!((value_at(t, t.0 + t.2 / 2.0) - 0.5).abs() < 0.001);
    }
}
