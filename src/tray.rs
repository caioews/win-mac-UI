//! Ícones dos programas em segundo plano.
//!
//! Os programas enviam os ícones para a primeira janela chamada `Shell_TrayWnd`. Uma janela oculta
//! com esse nome recebe os avisos, guarda uma cópia e repassa tudo à barra do Windows, que continua
//! completa: ao desligar, ou se este programa fechar, nada se perde.
use crate::apps::{self, Img};
use crate::util::class_name;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use windows::core::{w as wide, GUID, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{SHAllocShared, SHFreeShared, SHLockShared, SHUnlockShared};
use windows::Win32::UI::WindowsAndMessaging::*;

const TRAY: PCWSTR = wide!("Shell_TrayWnd");
/// A lista mudou; enviado à janela indicada em `start`.
pub const WM_TRAY: u32 = WM_APP + 30;
const WM_STOP: u32 = WM_APP + 31;
const T_TOP: usize = 1;
const T_AGAIN: usize = 2;

/// Marca dos avisos de ícone.
const MAGIC: u32 = 0x3475_3423;

#[derive(Clone)]
pub struct Entry {
    pub hwnd: isize,
    pub uid: u32,
    guid: Option<GUID>,
    callback: u32,
    version: u32,
    pub tip: String,
    pub img: Option<Arc<Img>>,
    hidden: bool,
    system: bool,
}

impl Entry {
    fn same(&self, o: &Entry) -> bool {
        match (self.guid, o.guid) {
            (Some(a), Some(b)) => a == b,
            _ => self.hwnd == o.hwnd && self.uid == o.uid,
        }
    }
}

static LIST: Mutex<Vec<Entry>> = Mutex::new(vec![]);
static HOST: AtomicIsize = AtomicIsize::new(0);
static LISTENER: AtomicIsize = AtomicIsize::new(0);
/// Onde os programas devem abrir as janelinhas deles.
static ANCHOR: Mutex<RECT> = Mutex::new(RECT { left: 0, top: 0, right: 0, bottom: 0 });

/// Ícones visíveis e clicáveis de programas ainda abertos, sempre na mesma ordem.
pub fn icons() -> Vec<Entry> {
    let mut l = LIST.lock().unwrap_or_else(|e| e.into_inner());
    l.retain(|e| unsafe { IsWindow(HWND(e.hwnd as *mut _)).as_bool() });
    let mut v: Vec<Entry> = l.iter().filter(|e| !e.hidden && !e.system && e.callback != 0 && e.img.is_some()).cloned().collect();
    drop(l);
    v.sort_by_cached_key(|e| (apps::exe_of(HWND(e.hwnd as *mut _)).unwrap_or_default().to_lowercase(), e.uid));
    v
}

pub fn set_anchor(r: RECT) {
    *ANCHOR.lock().unwrap_or_else(|e| e.into_inner()) = r;
}

/// Começa a receber os ícones. As mudanças são avisadas a `listener`.
pub fn start(listener: HWND) {
    LISTENER.store(listener.0 as isize, SeqCst);
    if HOST.load(SeqCst) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    // Em thread própria: os programas esperam a resposta, mesmo com a dock ocupada.
    std::thread::spawn(move || unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: inst,
            lpszClassName: TRAY,
            ..Default::default()
        });
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, TRAY, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, inst, None,
        )
        .unwrap_or_default();
        HOST.store(h.0 as isize, SeqCst);
        let _ = tx.send(());
        if h.is_invalid() {
            return;
        }
        // Programas com menos privilégios (os da Loja, por exemplo) também podem avisar.
        let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
        raise(h);
        SetWindowLongPtrW(h, GWLP_USERDATA, real().0 as isize);
        crate::util::slow_timer(h, T_TOP);
        // Alguns programas perdem o primeiro pedido.
        SetTimer(h, T_AGAIN, 8000, None);
        ask_again();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    });
    let _ = rx.recv();
}

pub fn stop() {
    LISTENER.store(0, SeqCst);
    let h = HOST.swap(0, SeqCst);
    if h != 0 {
        unsafe {
            // Espera a janela sumir, para os próximos avisos irem direto ao Windows.
            SendMessageTimeoutW(HWND(h as *mut _), WM_STOP, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 500, None);
        }
        LIST.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// É a janela deste módulo, e não a barra de tarefas?
pub fn is_ours(h: HWND) -> bool {
    let own = HOST.load(SeqCst);
    own != 0 && h.0 as isize == own
}

/// A barra de tarefas do Windows.
fn real() -> HWND {
    unsafe {
        let mut prev = HWND::default();
        while let Ok(h) = FindWindowExW(None, prev, TRAY, None) {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != std::process::id() {
                return h;
            }
            prev = h;
        }
        HWND::default()
    }
}

unsafe fn raise(h: HWND) {
    let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING);
}

/// Pede aos programas abertos que enviem os ícones de novo, como após o reinício do Explorer.
fn ask_again() {
    unsafe extern "system" fn cb(h: HWND, _: LPARAM) -> BOOL {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        // A dock e a barra superior não precisam se registrar de novo.
        if pid != std::process::id() && !matches!(class_name(h).as_str(), "MacDockBar" | "MacDockInput") {
            let _ = PostMessageW(h, crate::taskbar_created(), WPARAM(0), LPARAM(0));
        }
        TRUE
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(0));
    }
}

fn changed() {
    let l = LISTENER.load(SeqCst);
    if l != 0 {
        unsafe {
            let _ = PostMessageW(HWND(l as *mut _), WM_TRAY, WPARAM(0), LPARAM(0));
        }
    }
}

// ------------------------------------------------------------------ avisos

fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn text_at(b: &[u8], i: usize, chars: usize) -> String {
    let t: Vec<u16> = b.get(i..i + chars * 2).unwrap_or_default().chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    crate::util::from_w(&t)
}

/// Relógio, volume, rede, energia e avisos do Windows: a barra superior já mostra.
fn is_system(g: &GUID) -> bool {
    g.data1 & 0xffff_fff0 == 0x7820_ae70 && g.data2 == 0x23e3
}

/// Um aviso de `Shell_NotifyIcon`. `true` = a lista mudou.
fn notify(list: &mut Vec<Entry>, b: &[u8]) -> bool {
    let (msg, n) = (u32_at(b, 4), b.get(8..).unwrap_or_default());
    let flags = u32_at(n, 12);
    let mut e = Entry {
        hwnd: u32_at(n, 4) as i32 as isize, uid: u32_at(n, 8), guid: None, callback: 0, version: 0, tip: String::new(), img: None,
        hidden: false, system: false,
    };
    if flags & 0x20 != 0 && n.len() >= 952 {
        let g = GUID {
            data1: u32_at(n, 936), data2: u32_at(n, 940) as u16, data3: (u32_at(n, 940) >> 16) as u16,
            data4: n[944..952].try_into().unwrap(),
        };
        e.system = is_system(&g);
        e.guid = Some(g);
    }
    let at = list.iter().position(|o| o.same(&e));
    match msg {
        // Novo ou alterado. Uma alteração de ícone desconhecido vem de quem não atendeu ao pedido inicial.
        0 | 1 => {
            let i = at.unwrap_or_else(|| {
                list.push(e.clone());
                list.len() - 1
            });
            let o = &mut list[i];
            if e.hwnd != 0 {
                o.hwnd = e.hwnd;
                o.uid = e.uid;
            }
            if flags & 1 != 0 {
                o.callback = u32_at(n, 16);
            }
            if flags & 2 != 0 {
                o.img = apps::from_hicon(u32_at(n, 20) as i32 as isize).map(Arc::new);
            }
            if flags & 4 != 0 {
                o.tip = text_at(n, 24, 128);
            }
            if flags & 8 != 0 && u32_at(n, 284) & 1 != 0 {
                o.hidden = u32_at(n, 280) & 1 != 0;
            }
            true
        }
        2 => at.map(|i| list.remove(i)).is_some(),
        4 => {
            if let Some(i) = at {
                list[i].version = u32_at(n, 800);
            }
            false
        }
        _ => false,
    }
}

unsafe fn forward(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    let to = HWND(GetWindowLongPtrW(h, GWLP_USERDATA) as *mut _);
    let mut r = 0usize;
    if !to.is_invalid() {
        SendMessageTimeoutW(to, msg, wp, lp, SMTO_ABORTIFHUNG, 3000, Some(&mut r));
    }
    r as isize
}

/// Pedidos da dock e da barra superior sobre a posição delas (`SHAppBarMessage`). O dado vai e volta
/// em memória compartilhada; como quem pede e quem recebe são o mesmo processo, o Windows usa memória
/// comum, que o Explorer não enxerga. Aqui ele é refeito para o Explorer.
unsafe fn own_appbar(h: HWND, wp: WPARAM, b: &[u8]) -> isize {
    const LEN: usize = 40;
    let own = std::process::id();
    let mut pid = 0;
    GetWindowThreadProcessId(HWND(GetWindowLongPtrW(h, GWLP_USERDATA) as *mut _), Some(&mut pid));
    let data = SHLockShared(HANDLE(u64::from_le_bytes(b[48..56].try_into().unwrap()) as *mut _), own) as *mut u8;
    if data.is_null() || pid == 0 {
        return 0;
    }
    let there = SHAllocShared(Some(data as *const _), LEN as u32, pid);
    let mut m = b.to_vec();
    m[48..56].copy_from_slice(&(there.0 as u64).to_le_bytes());
    m[56..60].copy_from_slice(&pid.to_le_bytes());
    let c = COPYDATASTRUCT { dwData: 0, cbData: m.len() as u32, lpData: m.as_ptr() as *mut _ };
    let r = forward(h, WM_COPYDATA, wp, LPARAM(&c as *const _ as isize));
    let back = SHLockShared(there, pid) as *const u8;
    if !back.is_null() {
        std::ptr::copy_nonoverlapping(back, data, LEN);
        let _ = SHUnlockShared(back as *const _);
    }
    let _ = SHFreeShared(there, pid);
    let _ = SHUnlockShared(data as *const _);
    r
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA if lp.0 != 0 => {
            let c = &*(lp.0 as *const COPYDATASTRUCT);
            let b = if c.lpData.is_null() { &[][..] } else { std::slice::from_raw_parts(c.lpData as *const u8, c.cbData as usize) };
            if u32_at(b, 0) == MAGIC && c.dwData == 1 {
                let r = forward(h, msg, wp, lp);
                let known = {
                    let mut l = LIST.lock().unwrap_or_else(|e| e.into_inner());
                    if notify(&mut l, b) {
                        drop(l);
                        changed();
                        true
                    } else {
                        false
                    }
                };
                // O Windows recusa um ícone que ele já tem, mas o programa não precisa saber.
                return LRESULT(r.max(known as isize));
            }
            if u32_at(b, 0) == MAGIC && c.dwData == 3 {
                let a = *ANCHOR.lock().unwrap_or_else(|e| e.into_inner());
                let pack = |x: i32, y: i32| LRESULT(((y as u16 as u32) << 16 | x as u16 as u32) as i32 as isize);
                match u32_at(b, 4) {
                    1 if a.right > a.left => return pack(a.left, a.top),
                    2 if a.right > a.left => return pack(a.right - a.left, a.bottom - a.top),
                    _ => {}
                }
            }
            // Endereço de memória em vez de identificador: o pedido saiu deste processo.
            if c.dwData == 0 && b.len() == 64 && u32_at(b, 52) != 0 {
                return LRESULT(own_appbar(h, wp, b));
            }
            return LRESULT(forward(h, msg, wp, lp));
        }
        WM_TIMER if wp.0 == T_AGAIN => {
            let _ = KillTimer(h, T_AGAIN);
            ask_again();
            return LRESULT(0);
        }
        WM_TIMER => {
            let r = real();
            if GetWindowLongPtrW(h, GWLP_USERDATA) != r.0 as isize {
                // O Explorer reiniciou; os programas já vão se registrar de novo, mas talvez direto nele.
                SetWindowLongPtrW(h, GWLP_USERDATA, r.0 as isize);
                raise(h);
                if !r.is_invalid() {
                    ask_again();
                }
            } else if FindWindowW(TRAY, None).unwrap_or_default() != h {
                raise(h);
            }
            return LRESULT(0);
        }
        WM_STOP => {
            let _ = DestroyWindow(h);
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        // Comandos que outros programas mandam para a barra de tarefas.
        WM_COMMAND | WM_HOTKEY | WM_USER..=0x7fff => {
            let to = HWND(GetWindowLongPtrW(h, GWLP_USERDATA) as *mut _);
            if !to.is_invalid() {
                let _ = PostMessageW(to, msg, wp, lp);
            }
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(h, msg, wp, lp)
}

// ------------------------------------------------------------------ cliques

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Click {
    Left,
    Double,
    Right,
}

/// Entrega o clique ao programa, como a barra do Windows faria.
pub fn click(e: &Entry, c: Click, at: POINT) {
    let h = HWND(e.hwnd as *mut _);
    let list: &[u32] = match c {
        Click::Left => &[WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_USER],
        Click::Double => &[WM_LBUTTONDBLCLK, WM_LBUTTONUP],
        Click::Right => &[WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU],
    };
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        // O menu do programa só fecha direito se ele puder receber o foco.
        let _ = AllowSetForegroundWindow(pid);
        for m in list {
            // Seleção e menu são avisos à parte só nas versões novas do protocolo.
            if matches!(*m, WM_USER | WM_CONTEXTMENU) && e.version < 3 {
                continue;
            }
            let (wp, lp) = if e.version >= 4 {
                ((at.y as u16 as u32) << 16 | at.x as u16 as u32, e.uid << 16 | m)
            } else {
                (e.uid, *m)
            };
            let _ = PostMessageW(h, e.callback, WPARAM(wp as usize), LPARAM(lp as i32 as isize));
        }
    }
}

/// Nome para mostrar: a dica do programa ou, sem ela, o nome do executável.
pub fn name(e: &Entry) -> String {
    let t = e.tip.lines().next().unwrap_or("").trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let p = apps::exe_of(HWND(e.hwnd as *mut _)).unwrap_or_default();
    Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `NOTIFYICONDATAW` como viaja entre os programas: identificadores de 32 bits.
    const SIZE: usize = 956;

    fn message(msg: u32, hwnd: u32, uid: u32, flags: u32, tip: &str) -> Vec<u8> {
        let mut b = vec![0u8; 8 + SIZE];
        let mut put = |i: usize, v: u32| b[i..i + 4].copy_from_slice(&v.to_le_bytes());
        put(0, MAGIC);
        put(4, msg);
        put(8, SIZE as u32);
        put(12, hwnd);
        put(16, uid);
        put(20, flags);
        put(24, 0x500);
        put(808, 4);
        for (i, c) in tip.encode_utf16().enumerate() {
            b[32 + i * 2..34 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    #[test]
    fn adds_changes_and_removes() {
        let mut l = vec![];
        assert!(notify(&mut l, &message(0, 7, 1, 1 | 4, "Ação")));
        assert!(notify(&mut l, &message(0, 7, 2, 1, "")));
        assert!(!notify(&mut l, &message(4, 7, 1, 0, "")));
        assert_eq!((l.len(), l[0].tip.as_str(), l[0].callback, l[0].version), (2, "Ação", 0x500, 4));
        // Só o que a mensagem diz que mudou é trocado.
        notify(&mut l, &message(1, 7, 1, 4, "novo"));
        assert_eq!((l[0].tip.as_str(), l[0].callback), ("novo", 0x500));
        assert!(notify(&mut l, &message(2, 7, 1, 0, "")));
        assert!(!notify(&mut l, &message(2, 7, 1, 0, "")));
        assert_eq!((l.len(), l[0].uid), (1, 2));
        // Mensagem cortada não derruba nada.
        notify(&mut l, &[1, 2, 3]);
    }

    /// Recebe os ícones de verdade por alguns segundos: `cargo test bandeja -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bandeja() {
        use windows::Win32::UI::Shell::*;
        let state = || {
            let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, ..Default::default() };
            let s = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) };
            let p = unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut d) };
            (s, p, d.rc.left, d.rc.top, d.rc.right, d.rc.bottom)
        };
        println!("barra antes: {:?}", state());
        start(HWND::default());
        println!("primeira da fila: {}", is_ours(unsafe { FindWindowW(TRAY, None) }.unwrap_or_default()));
        std::thread::sleep(std::time::Duration::from_secs(4));
        for e in LIST.lock().unwrap().iter() {
            let exe = apps::exe_of(HWND(e.hwnd as *mut _)).unwrap_or_default();
            println!("{} | {} | v{} cb={:#x} img={:?} oculto={} sistema={} guid={:?}", exe, e.tip.replace(['\r', '\n'], " "), e.version, e.callback, e.img.as_ref().map(|i| i.w), e.hidden, e.system, e.guid);
        }
        println!("barra durante: {:?}", state());
        unsafe {
            let h = CreateWindowExW(WS_EX_TOOLWINDOW, wide!("STATIC"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            let mut n = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 9, uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE, uCallbackMessage: 0x500, hIcon: LoadIconW(None, IDI_APPLICATION).unwrap(), ..Default::default() };
            n.szTip[0] = 'T' as u16;
            set_anchor(RECT { left: 100, top: 40, right: 130, bottom: 64 });
            println!("adicionar: {}", Shell_NotifyIconW(NIM_ADD, &n).as_bool());
            let id = NOTIFYICONIDENTIFIER { cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32, hWnd: h, uID: 9, ..Default::default() };
            println!("posição (100,40,130,64): {:?}", Shell_NotifyIconGetRect(&id));
            println!("meu ícone na lista: {}", icons().iter().any(|e| e.uid == 9 && e.tip == "T"));
            stop();
            // Se o repasse funcionou, o Windows já conhece o ícone e aceita alterá-lo.
            println!("o Windows também recebeu: {}", Shell_NotifyIconW(NIM_MODIFY, &n).as_bool());
            println!("remover: {}", Shell_NotifyIconW(NIM_DELETE, &n).as_bool());
        }
        println!("barra depois: {:?}", state());
    }
}
