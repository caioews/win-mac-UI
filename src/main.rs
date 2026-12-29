#![windows_subsystem = "windows"]
//! Dock no estilo do macOS para o Windows 11.
//!
//! Sem argumentos: abre a dock (ou os ajustes, se ela já estiver aberta).
//! `--sair`: encerra a que está aberta e devolve a barra de tarefas.

mod apps;
mod bar;
mod buttons;
mod config;
mod control;
mod cursor;
mod dock;
mod genie;
mod gfx;
mod keys;
mod menus;
mod mission;
mod overflow;
mod search;
mod settings;
mod spotlight;
mod startup;
mod status;
mod taskbar;
mod tray;
mod util;
mod wallpaper;
mod web;

use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetCurrentThreadId, TerminateProcess};
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_SHOW_SETTINGS: u32 = WM_APP + 1;
pub const WM_REMOTE_QUIT: u32 = WM_APP + 2;
pub const WM_REBUILD: u32 = WM_APP + 3;

pub fn taskbar_created() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

pub fn find_running() -> Option<HWND> {
    [dock::INPUT_CLASS, bar::CLASS, buttons::CLASS, spotlight::CLASS, mission::CLASS, cursor::CLASS, genie::CLASS, settings::CLASS]
        .into_iter()
        .find_map(|c| unsafe { FindWindowW(c, None).ok() }.filter(|h| !h.is_invalid()))
}

pub fn error_box(text: &str) {
    let t = util::w(text);
    unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Dock"), MB_OK | MB_ICONWARNING) };
}

/// Aplica a configuração a todas as modificações.
pub fn apply() {
    bar::apply();
    dock::apply();
    buttons::apply();
    spotlight::apply();
    mission::apply();
    cursor::apply();
    genie::apply();
    wallpaper::apply();
}

/// O driver de vídeo reiniciou: recria tudo, mas só depois de sair da janela atual.
pub fn request_rebuild() {
    unsafe {
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_REBUILD, WPARAM(0), LPARAM(0));
    }
}

pub fn quit() {
    unsafe { PostQuitMessage(0) };
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--vigia") => {
            if let Some(pid) = args.get(2).and_then(|p| p.parse().ok()) {
                taskbar::watchdog(pid);
            }
            return;
        }
        Some("--fundo") => {
            if let Some(pid) = args.get(2).and_then(|p| p.parse().ok()) {
                wallpaper::run(pid);
            }
            return;
        }
        Some("--sair") => {
            if let Some(h) = find_running() {
                unsafe {
                    let _ = PostMessageW(h, WM_REMOTE_QUIT, WPARAM(0), LPARAM(0));
                }
            } else {
                taskbar::restore();
                cursor::reload();
                genie::reload();
            }
            return;
        }
        _ => {}
    }

    unsafe {
        // Uma dock por vez; abrir de novo mostra os ajustes.
        let mutex = CreateMutexW(None, true, w!("Local\\MacDock"));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            if let Some(h) = find_running() {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(h, WM_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return;
        }

        std::panic::set_hook(Box::new(|info| {
            taskbar::restore();
            cursor::restore();
            genie::restore_windows();
            let _ = std::fs::write(config::exe_dir().join("erro.log"), info.to_string());
        }));

        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Exigido pelo Windows.UI.Composition; precisa viver até o fim.
        let _queue = CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        });

        config::load();
        let first_run = config::get().pins.is_none();
        if first_run {
            config::update(|c| c.pins = Some(apps::initial_pins()));
            config::save();
        }
        dock::register_classes();
        bar::register_class();
        control::register_class();
        overflow::register_class();
        buttons::register_classes();
        spotlight::register_classes();
        mission::register_classes();
        cursor::register_class();
        genie::register_classes();
        settings::register_class();
        apply();
        startup::relax();
        if !config::get().anything_on() {
            settings::open();
        }

        let mut msg = MSG::default();
        'main: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'main;
                }
                if msg.message == WM_REBUILD && msg.hwnd.is_invalid() {
                    genie::destroy();
                    control::close(false);
                    overflow::close(false);
                    mission::destroy();
                    spotlight::destroy();
                    bar::destroy();
                    dock::destroy();
                    apply();
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let moving = genie::frame() | mission::frame();
            if dock::frame() || moving {
                // Acompanha a taxa do monitor; o mínimo evita girar em falso com a tela desligada.
                let t = Instant::now();
                let _ = DwmFlush();
                if t.elapsed() < Duration::from_millis(1) {
                    std::thread::sleep(Duration::from_millis(4));
                }
            } else {
                let _ = WaitMessage();
            }
        }
        // A barra de tarefas volta primeiro, aconteça o que acontecer depois.
        taskbar::restore();
        wallpaper::destroy();
        cursor::destroy();
        genie::destroy();
        control::close(false);
        overflow::close(false);
        mission::destroy();
        buttons::destroy();
        spotlight::destroy();
        settings::close();
        bar::destroy();
        dock::destroy();
        // Encerra sem rodar a finalização das DLLs: com objetos de vídeo ainda vivos, ela pode falhar.
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
}
