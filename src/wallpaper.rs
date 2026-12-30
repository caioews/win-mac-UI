//! Papel de parede animado: um vídeo em repetição, sem som, ou uma página HTML (`web.rs`), atrás dos
//! ícones da área de trabalho.
//!
//! Roda em processo próprio (`--fundo <pid>`), que só existe com a opção ligada e termina junto com o
//! principal. A placa de vídeo decodifica e redimensiona; este processo dorme entre um quadro e outro
//! e para de vez quando ninguém está vendo. O papel de parede do Windows não é alterado.
use crate::config;
use crate::util::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use windows::core::{implement, w as wide, Interface, Result, BSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = wide!("MacDockWallpaper");
const VIEW: PCWSTR = wide!("MacDockWallpaperView");
const WM_RELOAD: u32 = WM_APP + 1;
/// O primeiro quadro está pronto: só agora as janelas aparecem.
const WM_READY: u32 = WM_APP + 2;
const WM_FAIL: u32 = WM_APP + 3;
const T_CHECK: usize = 1;
const T_LAYOUT: usize = 2;
/// O motor da página foi encerrado.
const WM_LOST: u32 = WM_APP + 4;
const T_RESTART: usize = 3;
const T_SOON: usize = 4;
/// Código de saída quando o arquivo não abre; evita insistir nele.
const BAD_VIDEO: i32 = 3;

// ------------------------------------------------------------------ processo principal

/// Tipo, arquivo, pausa com a tela coberta, pausa na bateria e limite de quadros.
type Key = (u32, String, bool, bool, bool);

thread_local! {
    static CHILD: RefCell<Option<(Child, Key)>> = const { RefCell::new(None) };
}

/// Abre, atualiza ou encerra o processo do vídeo conforme a configuração (já gravada em arquivo).
pub fn apply() {
    let c = config::get();
    if !c.wall_enabled || c.wall_file().is_empty() {
        return destroy();
    }
    let key = (c.wall_kind, c.wall_file().to_string(), c.wall_cover, c.wall_battery, c.wall_limit);
    // Entre vídeos, o mesmo processo continua; com página envolvida, começa outro.
    let swap = |old: &Key| (old.0, &old.1) != (key.0, &key.1) && (old.0 == 1 || key.0 == 1);
    if CHILD.with(|s| s.borrow().as_ref().is_some_and(|(_, old)| swap(old))) {
        destroy();
    }
    CHILD.with(|s| {
        let mut s = s.borrow_mut();
        if let Some((child, old)) = s.as_mut() {
            match child.try_wait() {
                Ok(None) => {
                    if *old != key {
                        *old = key;
                        if let Ok(h) = unsafe { FindWindowW(CLASS, None) } {
                            let _ = unsafe { PostMessageW(h, WM_RELOAD, WPARAM(0), LPARAM(0)) };
                        }
                    }
                    return;
                }
                Ok(Some(code)) if code.code() == Some(BAD_VIDEO) && *old == key => return,
                _ => {}
            }
        }
        *s = std::env::current_exe()
            .and_then(|e| std::process::Command::new(e).arg("--fundo").arg(std::process::id().to_string()).spawn())
            .ok()
            .map(|c| (c, key));
    });
}

pub fn destroy() {
    if let Some((mut c, _)) = CHILD.with(|s| s.borrow_mut().take()) {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Anota em `wallpaper.log`, ao lado do programa, por que algo falhou.
pub fn log(why: &str) {
    use std::io::Write;
    let file = config::exe_dir().join("wallpaper.log");
    let fresh = std::fs::metadata(&file).map_or(true, |m| m.len() > 64 * 1024);
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).append(!fresh).truncate(fresh).open(file) {
        let _ = writeln!(f, "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {why}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    }
}

// ------------------------------------------------------------------ o que está à vista

/// Área, em pixels, que nenhuma das janelas cobre.
fn uncovered(area: RECT, windows: &[RECT]) -> i64 {
    let mut left = vec![area];
    for w in windows {
        let mut next = vec![];
        for r in left {
            let i = RECT { left: r.left.max(w.left), top: r.top.max(w.top), right: r.right.min(w.right), bottom: r.bottom.min(w.bottom) };
            if i.left >= i.right || i.top >= i.bottom {
                next.push(r);
                continue;
            }
            let parts = [
                RECT { bottom: i.top, ..r },
                RECT { top: i.bottom, ..r },
                RECT { top: i.top, bottom: i.bottom, right: i.left, ..r },
                RECT { top: i.top, bottom: i.bottom, left: i.right, ..r },
            ];
            next.extend(parts.into_iter().filter(|p| p.left < p.right && p.top < p.bottom));
        }
        left = next;
        if left.is_empty() {
            break;
        }
    }
    left.iter().map(|r| (r.right - r.left) as i64 * (r.bottom - r.top) as i64).sum()
}

/// Janela em camadas, mas sem transparência nenhuma, como a de alguns programas feitos em Electron.
unsafe fn solid(h: HWND) -> bool {
    let (mut alpha, mut flags) = (0, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)).is_ok() && flags == LWA_ALPHA && alpha == 255
}

/// Janelas opacas de outros programas. Na dúvida, a janela fica de fora e o vídeo continua.
fn opaque_windows(parent: u32) -> Vec<RECT> {
    struct Ctx(Vec<RECT>, u32);
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let c = &mut *(lp.0 as *mut Ctx);
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return TRUE;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if ex.contains(WS_EX_TRANSPARENT) || (ex.contains(WS_EX_LAYERED) && !solid(h)) {
            return TRUE;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if pid == c.1 || cloaked != 0 || matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow") {
            return TRUE;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32).is_ok() {
            c.0.push(r);
        }
        TRUE
    }
    let mut c = Ctx(vec![], parent);
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut c as *mut _ as isize));
    }
    c.0
}

/// A área útil exclui a dock e a barra: a faixa atrás delas não justifica manter o vídeo rodando.
fn desktop_visible(parent: u32) -> bool {
    let windows = opaque_windows(parent);
    monitors().iter().any(|m| {
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if unsafe { GetMonitorInfoW(HMONITOR(m.handle as *mut _), &mut i) }.as_bool() { i.rcWork } else { m.rect };
        let total = (work.right - work.left) as i64 * (work.bottom - work.top) as i64;
        uncovered(work, &windows) * 100 > total * 3
    })
}

fn saving_power(on_battery: bool) -> bool {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.is_ok() && (s.SystemStatusFlag == 1 || (on_battery && s.ACLineStatus == 0))
}

fn locked() -> bool {
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(d) => {
                let _ = CloseDesktop(d);
                false
            }
            Err(_) => true,
        }
    }
}

// ------------------------------------------------------------------ janelas

struct View {
    hwnd: HWND,
    w: i32,
    h: i32,
    rect: RECT,
}

struct Host {
    main: HWND,
    parent: u32,
    views: Vec<View>,
    /// Vídeo: canal com quem desenha. Página HTML: `None`.
    tx: Option<Sender<Msg>>,
    restarts: u32,
    ready: bool,
    /// `None`: a página ou o vídeo ainda não sabe se deve rodar.
    playing: Option<bool>,
    display_on: bool,
    /// Pausar com a tela coberta.
    cover: bool,
    /// Pausar na bateria.
    battery: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    HOST.with(|h| h.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Onde pôr o vídeo: (janela mãe, irmã que deve ficar acima dele).
unsafe fn desktop() -> Option<(HWND, HWND)> {
    let progman = FindWindowW(wide!("Progman"), None).ok()?;
    // Pede ao Explorer para separar os ícones do papel de parede.
    SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_ABORTIFHUNG, 1000, None);
    if let Ok(icons) = FindWindowExW(progman, None, wide!("SHELLDLL_DefView"), None) {
        return Some((progman, icons));
    }
    // Versões anteriores: os ícones vão para um WorkerW e o fundo fica no seguinte.
    let mut at = HWND::default();
    while let Ok(h) = FindWindowExW(None, at, wide!("WorkerW"), None) {
        if FindWindowExW(h, None, wide!("SHELLDLL_DefView"), None).is_ok() {
            return FindWindowExW(None, h, wide!("WorkerW"), None).ok().map(|b| (b, HWND_TOP));
        }
        at = h;
    }
    None
}

impl Host {
    /// Cria uma janela por monitor atrás dos ícones.
    fn attach(&mut self) {
        unsafe {
            for v in self.views.drain(..) {
                let _ = DestroyWindow(v.hwnd);
            }
            self.ready = false;
            if self.tx.is_none() {
                crate::web::close();
            }
            let Some((parent, above)) = desktop() else { return };
            let mut o = RECT::default();
            let _ = GetWindowRect(parent, &mut o);
            let module = HINSTANCE::from(GetModuleHandleW(None).unwrap_or_default());
            for m in monitors() {
                let (w, h) = (m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
                let Ok(v) = CreateWindowExW(
                    WS_EX_NOACTIVATE, VIEW, None, WS_CHILD | WS_DISABLED,
                    m.rect.left - o.left, m.rect.top - o.top, w, h, parent, None, module, None,
                ) else { continue };
                let _ = SetWindowPos(v, above, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                self.views.push(View { hwnd: v, w, h, rect: m.rect });
            }
        }
        match &self.tx {
            Some(tx) => drop(tx.send(Msg::Targets(self.views.iter().map(|v| (v.hwnd.0 as isize, v.w, v.h)).collect()))),
            None => crate::web::attach(self.views.iter().map(|v| (v.hwnd, v.rect)).collect()),
        }
    }

    fn check(&mut self) {
        // O Explorer reiniciou e levou as janelas junto.
        if self.views.is_empty() || self.views.iter().any(|v| unsafe { !IsWindow(v.hwnd).as_bool() }) {
            self.attach();
        }
        if self.tx.is_none() {
            crate::web::let_mouse_through();
        }
        let play = self.display_on && !saving_power(self.battery) && !locked() && (!self.cover || desktop_visible(self.parent));
        if self.playing != Some(play) {
            self.playing = Some(play);
            match &self.tx {
                Some(tx) => drop(tx.send(Msg::Play(play))),
                None => crate::web::play(play),
            }
        }
    }

    /// Ainda vale tentar de novo?
    fn retry(&mut self) -> bool {
        self.restarts += 1;
        self.restarts <= 3
    }

    fn load(&mut self) {
        let c = config::get();
        self.cover = c.wall_cover;
        self.battery = c.wall_battery;
        match &self.tx {
            Some(tx) => drop(tx.send(Msg::Load(PathBuf::from(c.wall_video), c.wall_limit))),
            None => crate::web::limit(c.wall_limit),
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            if wp.0 == T_RESTART {
                let _ = KillTimer(h, T_RESTART);
                crate::web::close();
                open_page(h);
                with(|s| s.attach());
            }
            if wp.0 == T_LAYOUT {
                let _ = KillTimer(h, T_LAYOUT);
                with(|s| s.attach());
            }
            if wp.0 == T_SOON {
                let _ = KillTimer(h, T_SOON);
            }
            with(|s| s.check());
        }
        // Espera os monitores se acomodarem.
        WM_DISPLAYCHANGE => {
            SetTimer(h, T_LAYOUT, 800, None);
        }
        WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => {
            let s = &*(lp.0 as *const POWERBROADCAST_SETTING);
            if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE {
                let on = s.Data[0] != 0;
                with(|s| {
                    s.display_on = on;
                    s.check();
                });
            }
            return LRESULT(1);
        }
        WM_RELOAD => {
            config::load();
            with(|s| {
                s.load();
                s.check();
            });
        }
        WM_READY => {
            with(|s| {
                if !s.ready {
                    s.ready = true;
                    for v in &s.views {
                        let _ = ShowWindow(v.hwnd, SW_SHOWNOACTIVATE);
                    }
                }
            });
        }
        WM_FAIL => {
            // Ao iniciar o Windows, o Explorer pode recriar a área de trabalho no meio da abertura: basta
            // pôr janelas novas. Outras falhas da página ganham algumas tentativas antes do aviso.
            if with(|s| s.tx.is_none() && s.views.iter().any(|v| !IsWindow(v.hwnd).as_bool())) == Some(true) {
                with(|s| s.check());
                return LRESULT(0);
            }
            if with(|s| s.tx.is_none() && s.retry()) == Some(true) {
                SetTimer(h, T_RESTART, 2000, None);
                return LRESULT(0);
            }
            log(&format!("desistiu de abrir {}", config::get().wall_file()));
            with(|s| {
                for v in &s.views {
                    let _ = ShowWindow(v.hwnd, SW_HIDE);
                }
            });
            crate::error_box(if with(|s| s.tx.is_none()) == Some(true) {
                "O Windows não conseguiu abrir esta página como papel de parede."
            } else {
                "O Windows não conseguiu abrir este vídeo. Escolha outro, de preferência MP4 (H.264)."
            });
            std::process::exit(BAD_VIDEO);
        }
        WM_LOST => {
            // Tenta de novo algumas vezes; depois disso, fica o papel de parede comum.
            if with(|s| s.retry()) == Some(true) {
                SetTimer(h, T_RESTART, 2000, None);
            } else {
                PostQuitMessage(0);
            }
        }
        WM_INPUT => {
            crate::web::input(lp);
            return DefWindowProcW(h, msg, wp, lp);
        }
        WM_CLOSE => PostQuitMessage(0),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    with(|s| SetTimer(s.main, T_SOON, 150, None));
}

unsafe extern "system" fn view_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn open_page(main: HWND) {
    let c = config::get();
    crate::web::open(main, Path::new(&c.wall_html), c.wall_limit, (WM_READY, WM_FAIL, WM_LOST));
    with(|s| s.playing = None);
}

/// Corpo do processo `--fundo`.
pub fn run(parent: u32) {
    config::load();
    // Um disco externo pode não estar ligado agora: fica o papel de parede comum, sem aviso.
    if !Path::new(config::get().wall_file()).is_file() {
        return;
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        // Modo de eficiência: o Windows usa a menor frequência e os núcleos econômicos.
        let eco = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &eco as *const _ as *const _, size_of_val(&eco) as u32);

        let module = HINSTANCE::from(GetModuleHandleW(None).unwrap_or_default());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module, lpszClassName: CLASS, ..Default::default() });
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(view_proc), hInstance: module, lpszClassName: VIEW, ..Default::default() });
        let Ok(main) = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, None, WS_POPUP, 0, 0, 0, 0, None, None, module, None) else { return };

        let id = main.0 as isize;
        std::thread::spawn(move || {
            if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent) {
                WaitForSingleObject(p, INFINITE);
            }
            let _ = PostMessageW(HWND(id as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
        });
        let tx = (config::get().wall_kind == 0).then(|| {
            let (tx, rx) = channel();
            let events = tx.clone();
            std::thread::spawn(move || render(id, rx, events));
            tx
        });
        let page = tx.is_none();

        HOST.with(|h| *h.borrow_mut() = Some(Host { main, parent, views: vec![], tx, restarts: 0, ready: false, playing: None, display_on: true, cover: true, battery: false }));
        if page {
            open_page(main);
        }
        with(|s| {
            s.load();
            s.check();
            let _ = RegisterPowerSettingNotification(HANDLE(s.main.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
        });
        // As janelas avisam quando algo muda; a conferência periódica pega o que não gera aviso.
        for (a, b) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ] {
            SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        }
        slow_timer(main, T_CHECK);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
        crate::web::close();
        with(|s| s.views.drain(..).for_each(|v| drop(DestroyWindow(v.hwnd))));
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
}

// ------------------------------------------------------------------ vídeo

enum Msg {
    Load(PathBuf, bool),
    Targets(Vec<(isize, i32, i32)>),
    Play(bool),
    Event(u32),
}

#[implement(IMFMediaEngineNotify)]
struct Notify(Sender<Msg>);

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        let _ = self.0.send(Msg::Event(event));
        Ok(())
    }
}

struct Target {
    swap: IDXGISwapChain1,
    src: MFVideoNormalizedRect,
    dst: RECT,
}

struct Player {
    dev: ID3D11Device,
    engine: IMFMediaEngine,
    targets: Vec<Target>,
    _manager: IMFDXGIDeviceManager,
}

/// Preenche a tela e corta a sobra. Devolve o trecho do vídeo e o tamanho da imagem, que nunca passa
/// do original: ampliar fica por conta do Windows, de graça.
fn cover(video: (u32, u32), screen: (i32, i32)) -> (MFVideoNormalizedRect, i32, i32) {
    let (vw, vh, sw, sh) = (video.0.max(1) as f32, video.1.max(1) as f32, screen.0.max(1) as f32, screen.1.max(1) as f32);
    let k = (sw / vw).max(sh / vh);
    let (cw, ch) = ((sw / k / vw).min(1.0), (sh / k / vh).min(1.0));
    let (x, y) = ((1.0 - cw) / 2.0, (1.0 - ch) / 2.0);
    let s = k.min(1.0);
    let size = |v: f32| ((v / k * s).round() as i32).max(8);
    (MFVideoNormalizedRect { left: x, top: y, right: x + cw, bottom: y + ch }, size(sw), size(sh))
}

impl Player {
    fn new(tx: Sender<Msg>) -> Result<Self> {
        unsafe {
            let mut dev = None;
            D3D11CreateDevice(
                None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None, D3D11_SDK_VERSION, Some(&mut dev), None, None,
            )?;
            let dev = dev.unwrap();
            let _ = dev.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&dev, token)?;
            let mut a = None;
            MFCreateAttributes(&mut a, 3)?;
            let a = a.unwrap();
            let notify: IMFMediaEngineNotify = Notify(tx).into();
            a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            a.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
            a.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let f: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = f.CreateInstance(MF_MEDIA_ENGINE_FORCEMUTE.0 as u32, &a)?;
            engine.SetLoop(true)?;
            Ok(Self { dev, engine, targets: vec![], _manager: manager })
        }
    }

    fn set_targets(&mut self, windows: &[(isize, i32, i32)]) -> Result<()> {
        self.targets.clear();
        unsafe {
            let (mut w, mut h) = (0, 0);
            self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
            let factory: IDXGIFactory2 = self.dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
            for &(id, sw, sh) in windows {
                let (src, bw, bh) = cover((w, h), (sw, sh));
                let d = DXGI_SWAP_CHAIN_DESC1 {
                    Width: bw as u32,
                    Height: bh as u32,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                    ..Default::default()
                };
                let swap = factory.CreateSwapChainForHwnd(&self.dev, HWND(id as *mut _), &d, None, None)?;
                self.targets.push(Target { swap, src, dst: RECT { left: 0, top: 0, right: bw, bottom: bh } });
            }
        }
        Ok(())
    }

    /// Há quadro novo? Devolve o instante dele no vídeo, em unidades de 100 ns.
    fn tick(&self) -> Option<i64> {
        let mut t = 0i64;
        let r = unsafe { (Interface::vtable(&self.engine).OnVideoStreamTick)(Interface::as_raw(&self.engine), &mut t) };
        (r == S_OK).then_some(t)
    }

    fn draw(&self) -> Result<()> {
        for t in &self.targets {
            unsafe {
                let b: ID3D11Texture2D = t.swap.GetBuffer(0)?;
                self.engine.TransferVideoFrame(&b, Some(&t.src), &t.dst, None)?;
                t.swap.Present(0, DXGI_PRESENT(0)).ok()?;
            }
        }
        Ok(())
    }

    fn lost(&self) -> bool {
        unsafe { self.dev.GetDeviceRemovedReason() }.is_err()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

/// Quanto esperar pelo próximo quadro: um pouco menos que a duração `frame`, em 100 ns.
fn pause_after(frame: i64, limit: bool) -> Duration {
    let ms = frame as f32 / 10_000.0;
    let ms = if limit { ms.max(33.3) } else { ms };
    Duration::from_secs_f32((ms - 3.0).max(2.0) / 1000.0)
}

/// Menor distância já vista entre quadros. Um atraso isolado não pode alongar as esperas seguintes.
fn shortest(frame: i64, step: i64) -> i64 {
    if step >= 50_000 { frame.min(step) } else { frame }
}

/// Até conhecer o vídeo, supõe 24 quadros por segundo.
const SLOWEST: i64 = 416_667;

fn render(main: isize, rx: Receiver<Msg>, tx: Sender<Msg>) {
    let post = |m| unsafe {
        let _ = PostMessageW(HWND(main as *mut _), m, WPARAM(0), LPARAM(0));
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
            return post(WM_FAIL);
        }
    }
    let (mut file, mut limit, mut windows, mut play) = (PathBuf::new(), false, vec![], false);
    let mut player: Option<Player> = None;
    // `loaded`: o tamanho do vídeo já é conhecido. `fresh`: falta mostrar o primeiro quadro.
    let (mut loaded, mut fresh, mut last, mut frame) = (false, true, 0i64, SLOWEST);
    let mut lost_at: Option<Instant> = None;
    loop {
        // Pausado, dorme até chegar uma mensagem. O primeiro quadro sempre é mostrado.
        let running = player.is_some() && loaded && !windows.is_empty() && (play || fresh);
        let m = if running || lost_at.is_some() {
            match rx.try_recv() {
                Ok(m) => Some(m),
                Err(TryRecvError::Empty) => None,
                Err(_) => return,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        };
        let mut reload = false;
        let mut retarget = false;
        match m {
            Some(Msg::Load(f, l)) => {
                limit = l;
                reload = f != file;
                file = f;
            }
            Some(Msg::Targets(t)) => {
                windows = t;
                retarget = true;
            }
            Some(Msg::Play(p)) => {
                play = p;
                if let Some(q) = player.as_ref().filter(|_| loaded && !fresh) {
                    let _ = unsafe { if play { q.engine.Play() } else { q.engine.Pause() } };
                }
            }
            Some(Msg::Event(e)) => {
                let e = MF_MEDIA_ENGINE_EVENT(e as i32);
                let gone = player.as_ref().is_some_and(|p| p.lost());
                if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA && !loaded {
                    let Some(p) = player.as_ref() else { continue };
                    if !unsafe { p.engine.HasVideo() }.as_bool() {
                        return post(WM_FAIL);
                    }
                    loaded = true;
                    retarget = true;
                    let _ = unsafe { p.engine.Play() };
                } else if e == MF_MEDIA_ENGINE_EVENT_ERROR && !gone {
                    return post(WM_FAIL);
                }
            }
            None if lost_at.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) => reload = true,
            None if lost_at.is_some() => std::thread::sleep(Duration::from_millis(200)),
            None => {
                let p = player.as_ref().unwrap();
                let start = Instant::now();
                match p.tick() {
                    Some(t) => {
                        if p.draw().is_err() {
                            if p.lost() {
                                // Driver reiniciado: começa de novo em instantes.
                                player = None;
                                lost_at = Some(Instant::now());
                            } else {
                                // A janela pode ter sumido com o Explorer; virão novas.
                                std::thread::sleep(Duration::from_millis(200));
                            }
                            continue;
                        }
                        if fresh {
                            fresh = false;
                            post(WM_READY);
                            if !play {
                                let _ = unsafe { p.engine.Pause() };
                            }
                        }
                        frame = shortest(frame, t - last);
                        last = t;
                        std::thread::sleep(pause_after(frame, limit).saturating_sub(start.elapsed()));
                    }
                    None => std::thread::sleep(Duration::from_millis(3)),
                }
            }
        }
        if reload {
            lost_at = None;
            (loaded, fresh, last, frame) = (false, true, 0, SLOWEST);
            drop(player.take());
            // Avisos do vídeo anterior não valem para o novo; o resto continua na fila.
            let kept: Vec<Msg> = rx.try_iter().filter(|m| !matches!(m, Msg::Event(_))).collect();
            kept.into_iter().for_each(|m| drop(tx.send(m)));
            let p = Player::new(tx.clone()).and_then(|p| unsafe {
                p.engine.SetSource(&BSTR::from(file.to_string_lossy().as_ref()))?;
                Ok(p)
            });
            match p {
                Ok(p) => player = Some(p),
                Err(_) => return post(WM_FAIL),
            }
        } else if retarget && loaded {
            fresh = true;
            if let Some(p) = player.as_mut() {
                let _ = p.set_targets(&windows);
                let _ = unsafe { p.engine.Play() };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: fn(i32, i32, i32, i32) -> RECT = |left, top, right, bottom| RECT { left, top, right, bottom };

    #[test]
    fn covered_area() {
        let a = R(0, 0, 100, 100);
        assert_eq!(uncovered(a, &[]), 10000);
        assert_eq!(uncovered(a, &[R(-5, -5, 105, 105)]), 0);
        // Duas metades cobrem tudo; sobrepostas não contam duas vezes.
        assert_eq!(uncovered(a, &[R(0, 0, 50, 100), R(50, 0, 100, 100)]), 0);
        assert_eq!(uncovered(a, &[R(10, 10, 60, 60), R(10, 10, 60, 60)]), 7500);
        assert_eq!(uncovered(a, &[R(200, 0, 300, 100)]), 10000);
    }

    #[test]
    fn fills_the_screen() {
        // Mesmo formato: usa o vídeo inteiro.
        let (s, w, h) = cover((1920, 1200), (1920, 1200));
        assert!(s.left == 0.0 && s.right == 1.0 && s.top == 0.0 && (w, h) == (1920, 1200));
        // 16:9 em tela 16:10: corta os lados. 4K reduz para a tela; 720p não é ampliado.
        let (s, w, h) = cover((3840, 2160), (1920, 1200));
        assert!((s.left - 0.05).abs() < 0.001 && s.top == 0.0 && (w, h) == (1920, 1200));
        assert_eq!((cover((1280, 720), (1920, 1200)).1, cover((1280, 720), (1920, 1200)).2), (1152, 720));
    }

    #[test]
    fn sleeps_between_frames() {
        assert!(pause_after(166_667, false).as_millis() == 13 && pause_after(166_667, true).as_millis() == 30);
        assert!(pause_after(416_667, true).as_millis() == 38);
        // Quadro perdido e volta ao início do vídeo não mudam a espera.
        assert!(shortest(333_333, 666_666) == 333_333 && shortest(333_333, -9) == 333_333 && shortest(SLOWEST, 166_667) == 166_667);
    }

    /// Gera um vídeo para testes: `MACDOCK_VIDEO=x.mp4 MACDOCK_FMT=1920x1080x30 cargo test video_de_teste -- --ignored`
    #[test]
    #[ignore]
    fn video_de_teste() {
        let out = std::env::var("MACDOCK_VIDEO").unwrap();
        let f: Vec<u32> = std::env::var("MACDOCK_FMT").unwrap().split('x').map(|v| v.parse().unwrap()).collect();
        let (w, h, fps) = (f[0], f[1], f[2]);
        let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
            let name = crate::util::w(&out);
            let sink = MFCreateSinkWriterFromURL(PCWSTR(name.as_ptr()), None, None).unwrap();
            let kind = |sub| {
                let t = MFCreateMediaType().unwrap();
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
                t.SetGUID(&MF_MT_SUBTYPE, &sub).unwrap();
                t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
                t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h)).unwrap();
                t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1)).unwrap();
                t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1)).unwrap();
                t
            };
            let t = kind(MFVideoFormat_H264);
            t.SetUINT32(&MF_MT_AVG_BITRATE, 12_000_000).unwrap();
            let s = sink.AddStream(&t).unwrap();
            sink.SetInputMediaType(s, &kind(MFVideoFormat_NV12), None).unwrap();
            sink.BeginWriting().unwrap();
            let (len, step) = (w * h * 3 / 2, 10_000_000 / fps as i64);
            let total = fps * 4;
            for n in 0..total {
                let b = MFCreateMemoryBuffer(len).unwrap();
                let mut p = std::ptr::null_mut();
                b.Lock(&mut p, None, None).unwrap();
                let px = std::slice::from_raw_parts_mut(p, len as usize);
                // Faixa clara que atravessa a tela sobre um degradê azulado.
                let bar = n * w / total;
                for y in 0..h {
                    for x in 0..w {
                        let on = (x + w - bar) % w < w / 12;
                        px[(y * w + x) as usize] = if on { 210 } else { (40 + y * 90 / h) as u8 };
                    }
                }
                for (i, v) in px[(w * h) as usize..].iter_mut().enumerate() {
                    *v = if i % 2 == 0 { 165 } else { 110 };
                }
                b.Unlock().unwrap();
                b.SetCurrentLength(len).unwrap();
                let m = MFCreateSample().unwrap();
                m.AddBuffer(&b).unwrap();
                m.SetSampleTime(n as i64 * step).unwrap();
                m.SetSampleDuration(step).unwrap();
                sink.WriteSample(s, &m).unwrap();
            }
            sink.Finalize().unwrap();
        }
    }
}
