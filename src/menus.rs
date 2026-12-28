//! Programa ativo e seus menus.
//!
//! Menus clássicos do Win32 podem ser lidos de fora do programa. Fazemos uma cópia, mostramos na barra
//! e devolvemos ao programa o comando escolhido. Quem não tem menu clássico recebe um genérico.
use crate::apps::{self, key_of, Scanner};
use crate::util::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;
use windows::core::PWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    /// Ocultar, encerrar...
    App,
    /// Posição na barra de menus do programa.
    Classic(u32),
    File,
    Edit,
    Window,
    /// Menus que não couberam, a partir deste.
    More(usize),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Title {
    pub text: String,
    pub source: Source,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Active {
    /// Nulo quando a área de trabalho está em uso.
    pub hwnd: HWND,
    pub path: String,
    /// O primeiro é sempre o nome do programa.
    pub titles: Vec<Title>,
}

fn explorer() -> String {
    format!("{}\\explorer.exe", std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()))
}

/// Descobre o programa ativo. Painéis do Windows e janelas auxiliares mantêm o anterior.
pub fn track(prev: &Active, menus: bool) -> Active {
    let hwnd = unsafe {
        let front = GetForegroundWindow();
        let root = GetAncestor(front, GA_ROOTOWNER);
        if matches!(class_name(front).as_str(), "Progman" | "WorkerW") {
            HWND::default()
        } else if let Some(h) = [root, front].into_iter().find(|h| !h.is_invalid() && !own(*h) && apps::is_app_window(*h)) {
            h
        } else if IsWindow(prev.hwnd).as_bool() && IsWindowVisible(prev.hwnd).as_bool() {
            prev.hwnd
        } else {
            HWND::default()
        }
    };
    let same = hwnd == prev.hwnd && !prev.titles.is_empty();
    let path = if same {
        prev.path.clone()
    } else if hwnd.is_invalid() {
        explorer()
    } else {
        apps::path_of(hwnd).unwrap_or_default()
    };
    let name = if same || (path == prev.path && !prev.titles.is_empty()) {
        prev.titles[0].text.clone()
    } else if path.is_empty() {
        title(hwnd)
    } else {
        apps::display_name(&path)
    };
    let mut titles = vec![Title { text: name, source: Source::App }];
    if menus {
        titles.extend(menu_titles(hwnd));
    }
    Active { hwnd, path, titles }
}

fn own(h: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid == std::process::id()
}

pub fn menu_titles(hwnd: HWND) -> Vec<Title> {
    let bar = if hwnd.is_invalid() { HMENU::default() } else { unsafe { GetMenu(hwnd) } };
    if !bar.is_invalid() {
        let v: Vec<Title> = (0..count(bar))
            .filter_map(|pos| Some((pos, item(bar, pos)?)))
            .map(|(pos, i)| Title { text: clean(&i.text), source: Source::Classic(pos) })
            .filter(|t| !t.text.is_empty())
            .collect();
        if !v.is_empty() {
            return v;
        }
    }
    let mut v = vec![Title { text: "Arquivo".into(), source: Source::File }];
    // Em terminais, Ctrl+C interrompe o que está rodando: melhor não oferecer.
    let class = class_name(hwnd);
    if !hwnd.is_invalid() {
        if class != "ConsoleWindowClass" && class != "CASCADIA_HOSTING_WINDOW_CLASS" {
            v.push(Title { text: "Editar".into(), source: Source::Edit });
        }
        v.push(Title { text: "Janela".into(), source: Source::Window });
    }
    v
}

/// "&Arquivo\tAlt+A" -> "Arquivo"
fn clean(s: &str) -> String {
    let s = s.split('\t').next().unwrap_or("");
    s.replace("&&", "\u{1}").replace('&', "").replace('\u{1}', "&").trim().to_string()
}

// ------------------------------------------------------------------ leitura

struct MenuItem {
    text: String,
    id: u32,
    sub: HMENU,
    state: MENU_ITEM_STATE,
    kind: MENU_ITEM_TYPE,
}

fn count(m: HMENU) -> u32 {
    unsafe { GetMenuItemCount(m).clamp(0, 500) as u32 }
}

fn item(m: HMENU, pos: u32) -> Option<MenuItem> {
    let mut buf = [0u16; 512];
    let mut i = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING | MIIM_ID | MIIM_SUBMENU | MIIM_STATE | MIIM_FTYPE,
        dwTypeData: PWSTR(buf.as_mut_ptr()),
        cch: buf.len() as u32 - 1,
        ..Default::default()
    };
    unsafe { GetMenuItemInfoW(m, pos, true, &mut i).ok()? };
    Some(MenuItem { text: from_w(&buf), id: i.wID, sub: i.hSubMenu, state: i.fState, kind: i.fType })
}

// ------------------------------------------------------------------ menu aberto

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Command(HWND, u32),
    /// Programas com MNS_NOTIFYBYPOS recebem menu e posição em vez do código.
    ByPosition(HWND, HMENU, u32),
    Key(HWND, u8),
    Launch(String),
    Activate(HWND),
    Minimize(Vec<HWND>),
    Maximize(HWND),
    Close(Vec<HWND>),
    /// Liga/desliga os botões do macOS neste executável.
    Buttons(String),
}

struct Session {
    target: HWND,
    by_position: bool,
    /// Cópia -> (original, posição no menu pai). Preenchida só quando o submenu abre.
    pending: HashMap<isize, (HMENU, u32)>,
    actions: Vec<Action>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// Deixa o programa atualizar o menu (itens marcados, desativados, recentes) antes da cópia.
fn notify(target: HWND, msg: u32, menu: HMENU, pos: u32) {
    unsafe {
        SendMessageTimeoutW(target, msg, WPARAM(menu.0 as usize), LPARAM(pos as isize), SMTO_ABORTIFHUNG, 300, None);
    }
}

fn insert(m: HMENU, text: &str, state: MENU_ITEM_STATE, kind: MENU_ITEM_TYPE, id: u32, sub: HMENU) {
    let mut t = w(text);
    let i = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING | MIIM_ID | MIIM_SUBMENU | MIIM_STATE | MIIM_FTYPE,
        fType: kind,
        fState: state,
        wID: id,
        hSubMenu: sub,
        dwTypeData: PWSTR(t.as_mut_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = InsertMenuItemW(m, u32::MAX, true, &i);
    }
}

fn separator(m: HMENU) {
    unsafe {
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    }
}

impl Session {
    fn add(&mut self, m: HMENU, text: &str, enabled: bool, checked: bool, action: Action) {
        self.actions.push(action);
        let mut state = if enabled { MFS_ENABLED } else { MFS_DISABLED };
        if checked {
            state |= MFS_CHECKED;
        }
        insert(m, text, state, MFT_STRING, self.actions.len() as u32, HMENU::default());
    }

    /// Copia um nível do menu do programa.
    fn copy(&mut self, from: HMENU, to: HMENU) {
        let mut shown = 0;
        for pos in 0..count(from) {
            let Some(i) = item(from, pos) else { continue };
            if i.kind.0 & MFT_SEPARATOR.0 != 0 {
                separator(to);
                continue;
            }
            if i.text.is_empty() {
                continue; // desenhado pelo próprio programa: não há texto para copiar
            }
            shown += 1;
            let kind = MENU_ITEM_TYPE(i.kind.0 & (MFT_RADIOCHECK.0 | MFT_MENUBREAK.0 | MFT_MENUBARBREAK.0));
            let state = MENU_ITEM_STATE(i.state.0 & (MFS_CHECKED.0 | MFS_DISABLED.0 | MFS_DEFAULT.0));
            if i.sub.is_invalid() {
                self.actions.push(if self.by_position {
                    Action::ByPosition(self.target, from, pos)
                } else {
                    Action::Command(self.target, i.id)
                });
                insert(to, &i.text, state, kind, self.actions.len() as u32, HMENU::default());
            } else if let Ok(sub) = unsafe { CreatePopupMenu() } {
                self.pending.insert(sub.0 as isize, (i.sub, pos));
                insert(to, &i.text, state, kind, 0, sub);
            }
        }
        if shown == 0 {
            insert(to, "Abra este menu na janela do programa", MFS_DISABLED, MFT_STRING, 0, HMENU::default());
        }
    }

    fn fill(&mut self, m: HMENU) {
        if let Some((from, pos)) = self.pending.remove(&(m.0 as isize)) {
            notify(self.target, WM_INITMENUPOPUP, from, pos);
            self.copy(from, m);
        }
    }

    fn build(&mut self, a: &Active, source: Source, m: HMENU) {
        let h = a.hwnd;
        let some = !h.is_invalid();
        let minimized = unsafe { some && IsIconic(h).as_bool() };
        match source {
            Source::Classic(pos) => {
                let bar = unsafe { GetMenu(h) };
                notify(h, WM_INITMENU, bar, 0);
                let Some(i) = item(bar, pos) else { return };
                self.pending.insert(m.0 as isize, (i.sub, pos));
                self.fill(m);
            }
            Source::App => {
                let all = Scanner::default().scan();
                let (mine, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|w| key_of(&w.path) == key_of(&a.path));
                let list = |v: Vec<apps::AppWindow>| v.into_iter().map(|w| w.hwnd).collect::<Vec<_>>();
                let (mine, others) = (list(mine), list(others));
                let name = a.titles[0].text.replace('&', "&&");
                self.add(m, &format!("Ocultar {name}"), !mine.is_empty(), false, Action::Minimize(mine.clone()));
                self.add(m, "Ocultar outros", !others.is_empty(), false, Action::Minimize(others));
                separator(m);
                let cfg = crate::config::get();
                if cfg.buttons_enabled {
                    if let Some(exe) = apps::exe_of(h).filter(|_| some) {
                        let on = !crate::buttons::is_exception(&cfg, &exe);
                        self.add(m, "Botões do macOS", true, on, Action::Buttons(exe));
                        separator(m);
                    }
                }
                self.add(m, &format!("Encerrar {name}"), !mine.is_empty(), false, Action::Close(mine));
            }
            Source::File => {
                self.add(m, "Nova janela", !a.path.is_empty(), false, Action::Launch(a.path.clone()));
                self.add(m, "Fechar janela", some, false, Action::Close(vec![h]));
            }
            Source::Edit => {
                for (text, key) in [("Desfazer\tCtrl+Z", b'Z'), ("Refazer\tCtrl+Y", b'Y')] {
                    self.add(m, text, true, false, Action::Key(h, key));
                }
                separator(m);
                for (text, key) in [("Recortar\tCtrl+X", b'X'), ("Copiar\tCtrl+C", b'C'), ("Colar\tCtrl+V", b'V'), ("Selecionar tudo\tCtrl+A", b'A')] {
                    self.add(m, text, true, false, Action::Key(h, key));
                }
            }
            Source::Window => {
                let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
                let zoomed = unsafe { IsZoomed(h).as_bool() };
                self.add(m, "Minimizar", !minimized && style & WS_MINIMIZEBOX.0 != 0, false, Action::Minimize(vec![h]));
                self.add(m, if zoomed { "Restaurar tamanho" } else { "Maximizar" }, style & WS_MAXIMIZEBOX.0 != 0, false, Action::Maximize(h));
                separator(m);
                for x in Scanner::default().scan().into_iter().filter(|x| key_of(&x.path) == key_of(&a.path)).take(20) {
                    let t: String = title(x.hwnd).chars().take(60).collect();
                    self.add(m, &t.replace('&', "&&"), true, x.hwnd == h, Action::Activate(x.hwnd));
                }
            }
            Source::More(from) => {
                for t in a.titles.iter().skip(from) {
                    let Ok(sub) = (unsafe { CreatePopupMenu() }) else { continue };
                    if let Source::Classic(pos) = t.source {
                        let Some(i) = item(unsafe { GetMenu(h) }, pos) else { continue };
                        self.pending.insert(sub.0 as isize, (i.sub, pos));
                    } else {
                        self.build(a, t.source, sub);
                    }
                    insert(m, &t.text.replace('&', "&&"), MFS_ENABLED, MFT_STRING, 0, sub);
                }
            }
        }
    }
}

/// Item da barra que é um comando direto, sem submenu.
pub fn direct(a: &Active, source: Source) -> Option<Action> {
    let Source::Classic(pos) = source else { return None };
    let bar = unsafe { GetMenu(a.hwnd) };
    let i = item(bar, pos)?;
    i.sub.is_invalid().then(|| if by_position(bar) { Action::ByPosition(a.hwnd, bar, pos) } else { Action::Command(a.hwnd, i.id) })
}

fn by_position(bar: HMENU) -> bool {
    let mut mi = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_STYLE, ..Default::default() };
    unsafe { !bar.is_invalid() && GetMenuInfo(bar, &mut mi).is_ok() && mi.dwStyle.0 & MNS_NOTIFYBYPOS.0 != 0 }
}

/// Monta o menu. Quem chama deve encerrar com `finish`.
pub fn begin(a: &Active, source: Source) -> Option<HMENU> {
    unsafe {
        let m = CreatePopupMenu().ok()?;
        let bar = if a.hwnd.is_invalid() { HMENU::default() } else { GetMenu(a.hwnd) };
        let mut s = Session { target: a.hwnd, by_position: by_position(bar), pending: HashMap::new(), actions: vec![] };
        s.build(a, source, m);
        SESSION.with(|c| *c.borrow_mut() = Some(s));
        Some(m)
    }
}

/// Resposta ao WM_INITMENUPOPUP: preenche o submenu que vai aparecer.
pub fn fill(m: HMENU) {
    SESSION.with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            if let Some(s) = c.as_mut() {
                s.fill(m);
            }
        }
    });
}

/// Libera o menu e devolve a ação do item escolhido (0 = nenhum).
pub fn finish(m: HMENU, cmd: u32) -> Option<Action> {
    unsafe {
        let _ = DestroyMenu(m);
    }
    let s = SESSION.with(|c| c.borrow_mut().take())?;
    s.actions.into_iter().nth(cmd.checked_sub(1)? as usize)
}

// ------------------------------------------------------------------ execução

/// Devolve o foco ao programa e espera ele assumir: "Colar", por exemplo, depende do foco.
fn focus(h: HWND) -> bool {
    unsafe {
        let _ = SetForegroundWindow(h);
        for _ in 0..25 {
            let f = GetForegroundWindow();
            if f == h || GetAncestor(f, GA_ROOTOWNER) == h {
                std::thread::sleep(Duration::from_millis(20));
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

pub fn run(a: Action) {
    unsafe {
        match a {
            Action::Command(h, id) => {
                focus(h);
                let _ = PostMessageW(h, WM_COMMAND, WPARAM((id & 0xffff) as usize), LPARAM(0));
            }
            Action::ByPosition(h, m, pos) => {
                focus(h);
                let _ = PostMessageW(h, WM_MENUCOMMAND, WPARAM(pos as usize), LPARAM(m.0 as isize));
            }
            Action::Key(h, k) => {
                // Sem o foco no programa certo, a tecla iria para outra janela.
                if focus(h) {
                    let key = |vk: u16, up: bool| INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(vk),
                                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                                ..Default::default()
                            },
                        },
                    };
                    let k = k as u16;
                    let keys = [key(VK_CONTROL.0, false), key(k, false), key(k, true), key(VK_CONTROL.0, true)];
                    SendInput(&keys, size_of::<INPUT>() as i32);
                }
            }
            Action::Buttons(exe) => crate::buttons::toggle_exception(&exe),
            Action::Launch(p) => apps::launch(&p, ""),
            Action::Activate(h) => apps::activate(h),
            Action::Minimize(v) => {
                if let [h] = v[..] {
                    crate::genie::before_minimize(h);
                }
                for h in v {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                }
            }
            Action::Maximize(h) => {
                let _ = ShowWindowAsync(h, if IsZoomed(h).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                let _ = SetForegroundWindow(h);
            }
            Action::Close(v) => {
                for h in v {
                    let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

/// Menus escuros quando o tema é escuro. A função do Windows não é documentada; se faltar, ficam claros.
pub fn set_theme(dark: bool) {
    unsafe {
        let Ok(ux) = LoadLibraryW(windows::core::w!("uxtheme.dll")) else { return };
        let ord = |n: usize| GetProcAddress(ux, windows::core::PCSTR(n as *const u8));
        if let (Some(mode), Some(flush)) = (ord(135), ord(136)) {
            let mode: extern "system" fn(i32) -> i32 = std::mem::transmute(mode);
            let flush: extern "system" fn() = std::mem::transmute(flush);
            mode(if dark { 2 } else { 3 });
            flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Usa a janela de teste indicada em MACDOCK_TESTE (outro processo, sem foco).
    #[test]
    fn classic_menu_of_another_process() {
        let Ok(v) = std::env::var("MACDOCK_TESTE") else { return };
        let hwnd = HWND(v.parse::<isize>().unwrap() as *mut _);
        let titles = menu_titles(hwnd);
        println!("titulos: {:?}", titles.iter().map(|t| &t.text).collect::<Vec<_>>());
        assert_eq!(titles.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["Arquivo", "Exibir & ver"]);
        let mut all = vec![Title { text: "Teste".into(), source: Source::App }];
        all.extend(titles.clone());
        let a = Active { hwnd, path: "x".into(), titles: all };
        let dump = |m: HMENU| (0..count(m)).filter_map(|p| item(m, p)).map(|i| (i.text, i.state.0, i.id, i.sub)).collect::<Vec<_>>();

        // Item criado pelo programa só na abertura do menu, item marcado e desativado.
        let m = begin(&a, titles[0].source).unwrap();
        let d = dump(m);
        println!("arquivo: {d:?}");
        assert_eq!(d[0].0, "&Salvar\tCtrl+S");
        assert!(d.iter().any(|i| i.0 == "Dinâmico"));
        assert!(d.iter().any(|i| i.0 == "Desativado" && i.1 & MFS_DISABLED.0 != 0));
        let act = finish(m, d[0].2).unwrap();
        let Action::Command(h, id) = act else { panic!() };
        unsafe { PostMessageW(h, WM_COMMAND, WPARAM(id as usize), LPARAM(0)).unwrap() };

        // Submenu preenchido só quando abre.
        let m = begin(&a, titles[1].source).unwrap();
        let d = dump(m);
        assert!(d.iter().any(|i| i.0 == "Marcado" && i.1 & MFS_CHECKED.0 != 0));
        let sub = d.iter().find(|i| !i.3.is_invalid()).unwrap().3;
        assert_eq!(count(sub), 0);
        fill(sub);
        let s = dump(sub);
        println!("submenu: {s:?}");
        assert_eq!(s[0].0, "Nível 2");
        let Action::Command(h, id) = finish(m, s[0].2).unwrap() else { panic!() };
        unsafe { PostMessageW(h, WM_COMMAND, WPARAM(id as usize), LPARAM(0)).unwrap() };

        // Menus que não couberam viram submenus.
        let m = begin(&a, Source::More(1)).unwrap();
        assert_eq!(dump(m).len(), 2);
        assert_eq!(finish(m, 0), None);
    }

    #[test]
    fn generic_menu() {
        let t = menu_titles(HWND::default());
        assert_eq!(t.len(), 1);
        let a = Active { hwnd: HWND::default(), path: explorer(), titles: vec![Title { text: "A & B".into(), source: Source::App }] };
        for s in [Source::App, Source::File, Source::Edit, Source::Window] {
            let m = begin(&a, s).unwrap();
            assert!(count(m) > 1);
            assert_eq!(finish(m, 0), None);
        }
    }

    #[test]
    fn text_cleanup() {
        assert_eq!(clean("&Arquivo\tAlt+A"), "Arquivo");
        assert_eq!(clean("P&&D"), "P&D");
    }
}
