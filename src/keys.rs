//! Tecla Windows sozinha e Win+Tab, que o Windows reserva para si e não aceita como atalho comum.
//!
//! Um gancho de teclado olha só essas teclas; as outras passam direto e nada é guardado. Ele roda em
//! thread própria, para nunca atrasar a digitação, e some junto com o programa.
use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::channel;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Marca das teclas enviadas pelo próprio programa: o gancho as deixa passar.
pub const OWN: usize = 0x4d41_4344;

/// Janelas que recebem `WM_HOTKEY`; 0 = o Windows fica com a tecla.
static SPOTLIGHT: AtomicIsize = AtomicIsize::new(0);
static MISSION: AtomicIsize = AtomicIsize::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);

pub fn bind_spotlight(h: Option<HWND>) {
    SPOTLIGHT.store(h.map_or(0, |h| h.0 as isize), SeqCst);
    update();
}

pub fn bind_mission(h: Option<HWND>) {
    MISSION.store(h.map_or(0, |h| h.0 as isize), SeqCst);
    update();
}

/// O gancho só existe enquanto alguém o usa.
fn update() {
    let want = SPOTLIGHT.load(SeqCst) != 0 || MISSION.load(SeqCst) != 0;
    let id = THREAD.load(SeqCst);
    if want && id == 0 {
        let (tx, rx) = channel();
        std::thread::spawn(move || unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let module = GetModuleHandleW(None).unwrap_or_default();
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), HINSTANCE::from(module), 0);
            let mut msg = MSG::default();
            // Cria a fila de mensagens antes de divulgar o número da thread.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let _ = tx.send(if hook.is_ok() { GetCurrentThreadId() } else { 0 });
            if let Ok(hook) = hook {
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
                let _ = UnhookWindowsHookEx(hook);
            }
        });
        let id = rx.recv().unwrap_or(0);
        THREAD.store(id, SeqCst);
        if id == 0 {
            crate::error_box("Não foi possível usar a tecla Windows.\n\nEscolha outro atalho em Ajustes.");
        }
    } else if !want && id != 0 {
        THREAD.store(0, SeqCst);
        unsafe {
            let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Pass,
    Swallow,
    Mission,
    /// Solta a tecla Windows sem que o menu Iniciar abra.
    Release,
    Spotlight,
}

#[derive(Default)]
struct State {
    /// Só a tecla Windows foi apertada até agora.
    alone: bool,
    /// O Tab foi retirado, então o Windows acha que ela foi apertada sozinha.
    used: bool,
    tab: bool,
}

impl State {
    /// `win` e `mods`: teclas já seguradas antes desta (mods = Ctrl, Alt ou Shift).
    fn step(&mut self, vk: VIRTUAL_KEY, up: bool, win: bool, mods: bool, spotlight: bool, mission: bool) -> Act {
        match (vk, up) {
            (VK_LWIN | VK_RWIN, false) => {
                if !win {
                    self.alone = !mods;
                    self.used = false;
                }
                Act::Pass
            }
            (VK_LWIN | VK_RWIN, true) => {
                let (alone, used) = (std::mem::take(&mut self.alone), std::mem::take(&mut self.used));
                if alone && spotlight {
                    Act::Spotlight
                } else if used {
                    Act::Release
                } else {
                    Act::Pass
                }
            }
            (VK_TAB, false) if win && !mods && mission => {
                self.alone = false;
                self.used = true;
                // Segurar o Tab repete a tecla, mas o painel só abre uma vez.
                if std::mem::replace(&mut self.tab, true) { Act::Swallow } else { Act::Mission }
            }
            (VK_TAB, true) if std::mem::take(&mut self.tab) => Act::Swallow,
            (_, false) => {
                self.alone = false;
                Act::Pass
            }
            _ => Act::Pass,
        }
    }
}

pub fn input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if vk == VK_LWIN || vk == VK_RWIN {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, dwExtraInfo: OWN, ..Default::default() } },
    }
}

/// Tecla não atribuída a nada: serve para o Windows ver "alguma tecla" sem efeito nenhum.
pub const NOTHING: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

pub fn send(keys: &[INPUT]) {
    unsafe { SendInput(keys, size_of::<INPUT>() as i32) };
}

unsafe extern "system" fn proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }
    let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
    if code != HC_ACTION as i32 || k.dwExtraInfo == OWN {
        return CallNextHookEx(None, code, wp, lp);
    }
    let vk = VIRTUAL_KEY(k.vkCode as u16);
    let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
    // O estado real das teclas, e não o que passou por aqui: Win+L, por exemplo, solta a tecla
    // Windows na tela de bloqueio, onde o gancho não enxerga.
    let held = |v: VIRTUAL_KEY| GetAsyncKeyState(v.0 as i32) < 0;
    let win = held(VK_LWIN) || held(VK_RWIN);
    let mods = held(VK_CONTROL) || held(VK_MENU) || held(VK_SHIFT);
    let (s, m) = (SPOTLIGHT.load(SeqCst), MISSION.load(SeqCst));
    let act = STATE.with(|st| st.borrow_mut().step(vk, up, win, mods, s != 0, m != 0));
    match act {
        Act::Pass => return CallNextHookEx(None, code, wp, lp),
        Act::Swallow => {}
        Act::Mission => {
            let _ = PostMessageW(HWND(m as *mut _), WM_HOTKEY, WPARAM(1), LPARAM(0));
        }
        Act::Release | Act::Spotlight => {
            send(&[input(NOTHING, false), input(NOTHING, true), input(vk, true)]);
            if act == Act::Spotlight {
                let _ = PostMessageW(HWND(s as *mut _), WM_HOTKEY, WPARAM(1), LPARAM(0));
            }
        }
    }
    LRESULT(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const E: VIRTUAL_KEY = VIRTUAL_KEY(0x45);

    #[test]
    fn windows_key_alone() {
        let mut s = State::default();
        assert_eq!(s.step(VK_LWIN, false, false, false, true, true), Act::Pass);
        // Segurar repete a tecla.
        assert_eq!(s.step(VK_LWIN, false, true, false, true, true), Act::Pass);
        assert_eq!(s.step(VK_LWIN, true, true, false, true, true), Act::Spotlight);
        // Desligado: o Windows abre o Iniciar normalmente.
        s.step(VK_LWIN, false, false, false, false, true);
        assert_eq!(s.step(VK_LWIN, true, true, false, false, true), Act::Pass);
    }

    #[test]
    fn combinations_stay_with_windows() {
        let mut s = State::default();
        s.step(VK_LWIN, false, false, false, true, true);
        assert_eq!(s.step(E, false, true, false, true, true), Act::Pass);
        assert_eq!(s.step(E, true, true, false, true, true), Act::Pass);
        // A repetição depois da combinação não a transforma em toque simples.
        s.step(VK_LWIN, false, true, false, true, true);
        assert_eq!(s.step(VK_LWIN, true, true, false, true, true), Act::Pass);
        // Shift+Win (tecla Copilot, por exemplo).
        s.step(VK_LWIN, false, false, true, true, true);
        assert_eq!(s.step(VK_LWIN, true, true, true, true, true), Act::Pass);
    }

    #[test]
    fn windows_tab() {
        let mut s = State::default();
        s.step(VK_LWIN, false, false, false, true, true);
        assert_eq!(s.step(VK_TAB, false, true, false, true, true), Act::Mission);
        assert_eq!(s.step(VK_TAB, false, true, false, true, true), Act::Swallow);
        assert_eq!(s.step(VK_TAB, true, true, false, true, true), Act::Swallow);
        assert_eq!(s.step(VK_LWIN, true, true, false, true, true), Act::Release);
        // Tab comum e Alt+Tab não mudam.
        assert_eq!(s.step(VK_TAB, false, false, false, true, true), Act::Pass);
        assert_eq!(s.step(VK_TAB, true, false, false, true, true), Act::Pass);
        assert_eq!(s.step(VK_TAB, false, false, true, true, true), Act::Pass);
        // Desligado: abre a Visão de Tarefas do Windows.
        s.step(VK_LWIN, false, false, false, true, false);
        assert_eq!(s.step(VK_TAB, false, true, false, true, false), Act::Pass);
        assert_eq!(s.step(VK_LWIN, true, true, false, true, false), Act::Pass);
    }
}
