//! Oculta a barra de tarefas e garante que ela volte (saída normal, erro ou processo encerrado).
use crate::config::exe_dir;
use crate::util::{class_name, w};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Enquanto a barra está oculta, este arquivo guarda o estado original dela.
fn state_file() -> PathBuf {
    exe_dir().join("taskbar.estado")
}

fn bars() -> Vec<HWND> {
    let mut out = vec![];
    unsafe {
        for class in ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            let class = w(class);
            let mut prev = HWND::default();
            while let Ok(h) = FindWindowExW(None, prev, PCWSTR(class.as_ptr()), None) {
                if h.is_invalid() {
                    break;
                }
                if !crate::tray::is_ours(h) {
                    out.push(h);
                }
                prev = h;
            }
        }
    }
    out
}

fn get_state() -> u32 {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 }
}

fn set_state(state: u32) {
    let mut d = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: bars().first().copied().unwrap_or_default(),
        lParam: LPARAM(state as isize),
        ..Default::default()
    };
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

pub fn is_hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

pub fn hide() {
    // No login, este programa pode abrir antes da barra; ela é ocultada assim que surgir.
    let ready = !bars().is_empty();
    // Se o arquivo já existe, uma execução anterior não restaurou: vale o estado dele.
    if ready && !state_file().exists() && std::fs::write(state_file(), get_state().to_string()).is_err() {
        return; // sem como lembrar o estado original, não mexe na barra
    }
    if !is_hidden() {
        HIDDEN.store(true, Ordering::Relaxed);
        spawn_watchdog();
    }
    if ready {
        set_state(ABS_AUTOHIDE);
        rehide();
    }
}

/// O Explorer às vezes reexibe a barra; isto a oculta de novo.
pub fn rehide() {
    if is_hidden() {
        unsafe {
            for h in bars() {
                if IsWindowVisible(h).as_bool() {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
        }
    }
}

pub fn is_bar(h: HWND) -> bool {
    let c = class_name(h);
    !crate::tray::is_ours(h) && (c == "Shell_TrayWnd" || c == "Shell_SecondaryTrayWnd")
}

/// Pode ser chamada mais de uma vez; só age se houver algo a restaurar.
pub fn restore() {
    HIDDEN.store(false, Ordering::Relaxed);
    let Ok(text) = std::fs::read_to_string(state_file()) else { return };
    unsafe {
        for h in bars() {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    set_state(text.trim().parse().unwrap_or(0));
    let _ = std::fs::remove_file(state_file());
}

/// Segundo processo mínimo: dorme até a dock terminar e devolve a barra se ela não o fez.
pub fn spawn_watchdog() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return; // um vigia basta: ele acompanha este processo até o fim
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .arg("--vigia")
            .arg(std::process::id().to_string())
            .spawn();
    }
}

pub fn watchdog(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, INFINITE);
            let _ = CloseHandle(h);
        }
    }
    // Se outra dock já assumiu, ela cuida de tudo.
    if crate::find_running().is_none() {
        restore();
        crate::cursor::reload();
        crate::genie::reload();
    }
}
