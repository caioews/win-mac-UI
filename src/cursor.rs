//! Cursor do macOS, trocado só na memória: o esquema escolhido no Windows não é alterado, e volta
//! quando o programa fecha. Os desenhos ficam em `cursores\`, ao lado do executável.
use crate::config::{self, exe_dir};
use crate::util::w;
use crate::{settings, taskbar};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use windows::core::{w as wide, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Janela oculta que percebe quando o Windows recarrega os cursores dele.
pub const CLASS: PCWSTR = wide!("MacDockCursor");
const T_AGAIN: usize = 1;

/// Tamanhos que existem prontos nos arquivos, sem precisar ampliar.
const SIZES: [i32; 3] = [32, 48, 64];

const FILES: [(SYSTEM_CURSOR_ID, &str); 17] = [
    (OCR_NORMAL, "Pointer.cur"),
    (OCR_HAND, "Link.cur"),
    (OCR_IBEAM, "Text.cur"),
    (OCR_WAIT, "Busy.ani"),
    (OCR_APPSTARTING, "Work.ani"),
    (OCR_CROSS, "Cross.cur"),
    (OCR_UP, "Alternate.cur"),
    (OCR_SIZENWSE, "Dng1.cur"),
    (OCR_SIZENESW, "Dng2.cur"),
    (OCR_SIZEWE, "Horz.cur"),
    (OCR_SIZENS, "Vert.cur"),
    (OCR_SIZEALL, "Move.cur"),
    (OCR_NO, "Unavailiable.cur"),
    // Sem nome na biblioteca: ajuda, caneta, local e pessoa.
    (SYSTEM_CURSOR_ID(32651), "Help.cur"),
    (SYSTEM_CURSOR_ID(32631), "Handwriting.cur"),
    (SYSTEM_CURSOR_ID(32671), "Pin.cur"),
    (SYSTEM_CURSOR_ID(32672), "Person.cur"),
];

static ON: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Janela e tamanho em uso.
    static NOW: RefCell<Option<(HWND, u32)>> = const { RefCell::new(None) };
}

pub fn register_class() {
    unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            ..Default::default()
        });
    }
}

pub fn apply() {
    let cfg = config::get();
    if !cfg.cursor_enabled {
        return destroy();
    }
    let now = NOW.with(|n| *n.borrow());
    if now.is_some_and(|n| n.1 == cfg.cursor_size) {
        return;
    }
    let hwnd = match now {
        Some(n) => n.0,
        None => unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let Ok(h) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, HINSTANCE::from(inst), None,
            ) else {
                return;
            };
            h
        },
    };
    NOW.with(|n| *n.borrow_mut() = Some((hwnd, cfg.cursor_size)));
    // O vigia devolve o cursor se este processo for encerrado à força.
    taskbar::spawn_watchdog();
    ON.store(true, SeqCst);
    if !set(cfg.cursor_size) {
        restore();
        crate::error_box("Não encontrei os cursores do Mac.\n\nEles ficam na pasta \"cursores\", ao lado do mac-dock.exe.");
    }
}

/// `false` se faltar o cursor principal.
fn set(size: u32) -> bool {
    let px = SIZES[(size as usize).min(SIZES.len() - 1)];
    let dir = exe_dir().join("cursores");
    let mut ok = false;
    for (id, file) in FILES {
        let path = w(&dir.join(file).to_string_lossy());
        unsafe {
            // O Windows fica com o cursor entregue aqui e cuida de liberá-lo.
            if let Ok(h) = LoadImageW(None, PCWSTR(path.as_ptr()), IMAGE_CURSOR, px, px, LR_LOADFROMFILE) {
                let done = SetSystemCursor(HCURSOR(h.0), id).is_ok();
                ok |= done && id == OCR_NORMAL;
            }
        }
    }
    ok
}

pub fn destroy() {
    restore();
    if let Some(n) = NOW.with(|n| n.borrow_mut().take()) {
        unsafe {
            let _ = DestroyWindow(n.0);
        }
    }
}

/// Só age se este processo tiver trocado o cursor.
pub fn restore() {
    if ON.swap(false, SeqCst) {
        reload();
    }
}

/// Recarrega os cursores escolhidos no Windows.
pub fn reload() {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    const SPI_SETCURSORSIZE: usize = 0x2029;
    match msg {
        // Nestes momentos o Windows pode voltar para os cursores dele.
        WM_DISPLAYCHANGE | WM_POWERBROADCAST | WM_THEMECHANGED => {
            SetTimer(h, T_AGAIN, 700, None);
        }
        WM_SETTINGCHANGE if wp.0 == SPI_SETCURSORS.0 as usize || wp.0 == SPI_SETCURSORSIZE => {
            SetTimer(h, T_AGAIN, 700, None);
        }
        WM_TIMER => {
            let _ = KillTimer(h, T_AGAIN);
            if let Some(n) = NOW.with(|n| *n.borrow()).filter(|_| ON.load(SeqCst)) {
                set(n.1);
            }
        }
        crate::WM_SHOW_SETTINGS => settings::open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(1)
}
