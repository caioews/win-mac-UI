use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Conferência periódica, a cada 2 s. A folga deixa o Windows juntar os despertares e poupar energia.
pub fn slow_timer(h: HWND, id: usize) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetCoalescableTimer(h, id, 2000, None, 500);
    }
}

pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_w(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn title(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

pub fn lo(l: isize) -> i32 {
    (l & 0xffff) as i16 as i32
}
pub fn hi(l: isize) -> i32 {
    ((l >> 16) & 0xffff) as i16 as i32
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Monitor {
    pub handle: isize,
    pub rect: RECT,
    pub scale: f32,
}

/// Monitor principal primeiro.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        let v = &mut *(l.0 as *mut Vec<(bool, Monitor)>);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut mi).as_bool() {
            let (mut x, mut y) = (96, 96);
            let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
            v.push((
                mi.dwFlags & 1 == 0,
                Monitor { handle: m.0 as isize, rect: mi.rcMonitor, scale: x as f32 / 96.0 },
            ));
        }
        TRUE
    }
    let mut v: Vec<(bool, Monitor)> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| m.0);
    v.into_iter().map(|m| m.1).collect()
}

pub fn windows_is_dark() -> bool {
    let (key, val) = (
        w("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w("AppsUseLightTheme"),
    );
    let mut data = 1u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut _ as *mut _),
            Some(&mut size),
        );
    }
    data == 0
}

pub fn is_dark(theme: u32) -> bool {
    match theme {
        1 => false,
        2 => true,
        _ => windows_is_dark(),
    }
}

/// Liga ou desliga o início automático (chave Run do usuário).
pub fn set_autostart(on: bool) -> bool {
    let key = w("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w("MacDock");
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return false };
            let v = w(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(v.as_ptr() as *const _),
                (v.len() * 2) as u32,
            )
            .is_ok()
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
            r.is_ok() || r == ERROR_FILE_NOT_FOUND
        }
    }
}

/// Traz a janela para a frente com o teclado. O Windows pode negar o foco a quem não recebeu a
/// última entrada; uma tecla sem função resolve isso.
pub fn take_focus(h: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    unsafe {
        let _ = SetForegroundWindow(h);
        if GetForegroundWindow() != h {
            use crate::keys::{input, send, NOTHING};
            send(&[input(NOTHING, false), input(NOTHING, true)]);
            let _ = SetForegroundWindow(h);
        }
        let _ = SetFocus(h);
    }
}

/// A janela em uso cobre o monitor inteiro? (vídeo, jogo, apresentação)
pub fn foreground_fullscreen(m: &RECT) -> bool {
    unsafe {
        let h = GetForegroundWindow();
        let mut r = RECT::default();
        if h.is_invalid() || GetWindowRect(h, &mut r).is_err() {
            return false;
        }
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
            && r.left < m.right && r.top < m.bottom
            // Janela maximizada comum também cobre a tela, mas mantém a barra de título.
            && style & WS_CAPTION.0 != WS_CAPTION.0
            && !matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "XamlExplorerHostIslandWindow" | "Windows.UI.Core.CoreWindow" | crate::mission::VIEW_NAME)
    }
}
