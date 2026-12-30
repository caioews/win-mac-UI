//! Página HTML como papel de parede, pelo WebView2 (o motor do Edge que já vem no Windows).
//!
//! A página fica atrás dos ícones, que recebem o mouse; os movimentos e cliques feitos na área de
//! trabalho são repassados a ela. Como costuma vir da internet, roda isolada: só enxerga a própria
//! pasta, sem rede, sem som, sem abrir janelas nem baixar arquivos.
use crate::util::*;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::core::{s, Interface, Result, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Carregador oficial da Microsoft, gravado ao lado do programa só quando a opção é usada.
const LOADER: &[u8] = include_bytes!("../recursos/WebView2Loader.dll");

/// Sem rede: nenhum endereço é resolvido. A pasta da página é servida por fora disso.
const ARGS: &str = "--host-resolver-rules=\"MAP * ~NOTFOUND\" --disable-background-networking --disable-component-update \
    --renderer-process-limit=1 --autoplay-policy=no-user-gesture-required";

/// Ritmo dos quadros, igual na página e nos workers dela.
const FRAMES: &str = r#"const raf=self.requestAnimationFrame.bind(self),later=self.setTimeout.bind(self);
let q=new Map(),cur=null,n=0,want=true,gap=GAP,last=0,armed=false,seen=0;
const on=()=>want||seen<30;
const arm=()=>{if(armed||!on()||!q.size)return;armed=true;
 const w=gap?last+gap-performance.now()-4:0;w>4?later(()=>raf(tick),w):raf(tick);};
const tick=t=>{armed=false;if(!on())return;if(gap&&t-last<gap-2)return arm();
 last=t;seen++;cur=q;q=new Map();for(const f of cur.values()){try{f(t)}catch(e){console.error(e)}}cur=null;arm();};
self.requestAnimationFrame=f=>{q.set(++n,f);arm();return n;};
self.cancelAnimationFrame=i=>{q.delete(i);cur&&cur.delete(i);};"#;

/// Posto no início dos workers que a página cria a partir de um `Blob`: eles têm quadros próprios.
/// Os criados a partir de um arquivo ficam de fora.
const WORKER: &str = r#"(()=>{if(!self.requestAnimationFrame)return;
FRAMES
const line=new BroadcastChannel('__md');line.onmessage=e=>{if(Array.isArray(e.data)){[want,gap]=e.data;arm();}};line.postMessage('?');
})();"#;

/// Código posto em cada página antes de qualquer outro.
fn script(limit: bool) -> String {
    let fill = |s: &str| s.replace("FRAMES", FRAMES).replace("GAP", &gap(limit).to_string());
    let worker = fill(WORKER).replace('`', "\\`").replace("${", "\\${");
    fill(SCRIPT).replace("WCODE", &format!("`{worker}`"))
}

/// Controla o ritmo dos quadros de qualquer página. `__md(rodar, intervalo)`; pausada, a última
/// imagem continua na tela. Os primeiros quadros sempre saem, para a tela não ficar vazia. Com o
/// limite ligado, os cenários são desenhados sem a ampliação do Windows (os textos não mudam). A pausa inclui as
/// animações CSS e os vídeos, menos nos 3 primeiros segundos; `setInterval` fica de fora.
const SCRIPT: &str = r#"(()=>{
FRAMES
window.wallpaperRegisterAudioListener=()=>{};
const WORKER=WCODE,made=new Map(),create=URL.createObjectURL,revoke=URL.revokeObjectURL,Base=window.Worker,line=new BroadcastChannel('__md');
line.onmessage=e=>{if(e.data==='?')line.postMessage([want,gap]);};
URL.createObjectURL=function(b){const u=create.call(URL,b);b instanceof Blob&&made.set(u,b);return u;};
URL.revokeObjectURL=function(u){made.delete(u);return revoke.call(URL,u);};
window.Worker=class Worker extends Base{constructor(u,o){const b=made.get(String(u));if(!b)return void super(u,o);
 const w=create.call(URL,new Blob([WORKER,'\n',b],{type:b.type||'text/javascript'}));super(w,o);later(()=>revoke.call(URL,w),10000);}};
Object.defineProperty(window,'__md',{value:(w,g)=>{const c=!g!==!gap;want=w;gap=g;c&&window.dispatchEvent(new Event('resize'));arm();still();line.postMessage([w,g]);
 for(let i=0;i<window.length;i++)try{window[i].__md(w,g)}catch(e){}}});
const play=HTMLMediaElement.prototype.play,held=new Set();let stopped=false,started=[];
HTMLMediaElement.prototype.play=function(){if(stopped){held.add(this);return Promise.resolve();}
 started.push(new WeakRef(this));return play.call(this);};
const hold=()=>{for(const a of document.getAnimations())if(a.playState==='running'){a.pause();held.add(a);}
 started=started.filter(r=>r.deref());
 for(const m of new Set([...document.querySelectorAll('video,audio'),...started.map(r=>r.deref())]))if(!m.paused){m.pause();held.add(m);}};
const still=()=>{if(want){stopped=false;const h=[...held];held.clear();
  for(const x of h)try{const p=x instanceof HTMLMediaElement?play.call(x):x.play();p&&p.catch(()=>{});}catch(e){}return;}
 const w=3000-performance.now();if(w>0)return void later(still,w);stopped=true;hold();};
for(const e of['play','animationstart','transitionrun'])document.addEventListener(e,()=>stopped&&hold(),true);
const dpr=Object.getOwnPropertyDescriptor(window,'devicePixelRatio');
if(dpr&&dpr.get)Object.defineProperty(window,'devicePixelRatio',{configurable:true,get:()=>{const v=dpr.get.call(window);return gap?Math.min(v,1):v;}});
})();"#;

struct View {
    mouse: ICoreWebView2CompositionController,
    ctl: ICoreWebView2Controller,
    page: ICoreWebView2,
    /// Posição na tela.
    rect: RECT,
    _visual: (IDCompositionDevice, IDCompositionTarget, IDCompositionVisual),
}

struct State {
    main: HWND,
    ready: u32,
    fail: u32,
    lost: u32,
    file: PathBuf,
    env: Option<ICoreWebView2Environment3>,
    windows: Vec<(HWND, RECT)>,
    views: Vec<View>,
    /// Descarta respostas de pedidos anteriores à última troca de janelas.
    turn: u32,
    play: bool,
    limit: bool,
    /// O botão foi apertado na página: ela recebe tudo até soltar.
    held: bool,
    over: Option<usize>,
    moved: Option<Instant>,
}

thread_local! {
    static WEB: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    WEB.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Mensagens que a janela `main` recebe: página pronta, falha ao abrir e motor encerrado.
pub fn open(main: HWND, file: &Path, limit: bool, (ready, fail, lost): (u32, u32, u32)) {
    // A contagem continua, para respostas da abertura anterior não valerem para esta.
    let turn = with(|s| s.turn + 1).unwrap_or(0);
    let s = State {
        main, ready, fail, lost, file: file.into(), env: None, windows: vec![], views: vec![],
        turn, play: true, limit, held: false, over: None, moved: None,
    };
    WEB.with(|w| *w.borrow_mut() = Some(s));
    start(3);
}

fn post(pick: fn(&State) -> u32) {
    if let Some((h, m)) = with(|s| (s.main, pick(s))) {
        unsafe {
            let _ = PostMessageW(h, m, WPARAM(0), LPARAM(0));
        }
    }
}

/// Registra o motivo e avisa a janela principal, a menos que as janelas já tenham sido trocadas.
fn failed(turn: Option<u32>, why: String) {
    let old = turn.is_some_and(|t| with(|s| s.turn) != Some(t));
    crate::wallpaper::log(&format!("{why}{}", if old { " (tentativa já substituída)" } else { "" }));
    if !old {
        post(|s| s.fail);
    }
}

fn start(tries: u32) {
    // Uma execução anterior pode ainda estar liberando a pasta de dados.
    let again = move |why: String| {
        if tries > 1 {
            std::thread::sleep(Duration::from_millis(700));
            start(tries - 1);
        } else {
            failed(None, why);
        }
    };
    let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |r, env| {
        match env.filter(|_| r.is_ok()).and_then(|e| e.cast::<ICoreWebView2Environment3>().ok()) {
            Some(e) => {
                with(|s| s.env = Some(e));
                create();
            }
            None => again(format!("o motor não abriu: {r:?}")),
        }
        Ok(())
    }));
    if let Err(e) = unsafe { environment(&done) } {
        again(format!("o motor não carregou: {e}"));
    }
}

unsafe fn environment(done: &ICoreWebView2CreateCoreWebView2EnvironmentCompletedHandler) -> Result<()> {
    type Create = unsafe extern "system" fn(PCWSTR, PCWSTR, *mut core::ffi::c_void, *mut core::ffi::c_void) -> HRESULT;
    let dir = crate::config::exe_dir().join("webview");
    let dll = dir.join("WebView2Loader.dll");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::read(&dll).map_or(true, |b| b != LOADER) {
        let _ = std::fs::write(&dll, LOADER);
    }
    let lib = LoadLibraryW(&HSTRING::from(dll.as_path()))?;
    let Some(f) = GetProcAddress(lib, s!("CreateCoreWebView2EnvironmentWithOptions")) else { return Err(E_FAIL.into()) };
    let create: Create = std::mem::transmute(f);
    let o = CoreWebView2EnvironmentOptions::default();
    o.set_additional_browser_arguments(ARGS.into());
    let o: ICoreWebView2EnvironmentOptions = o.into();
    create(PCWSTR::null(), PCWSTR(HSTRING::from(dir.as_path()).as_ptr()), o.as_raw(), done.as_raw()).ok()
}

/// Troca as janelas onde a página aparece.
pub fn attach(windows: Vec<(HWND, RECT)>) {
    close();
    with(|s| s.windows = windows);
    create();
}

pub fn close() {
    let old = with(|s| {
        s.turn += 1;
        s.over = None;
        s.held = false;
        std::mem::take(&mut s.views)
    });
    for v in old.unwrap_or_default() {
        unsafe {
            let _ = v.ctl.Close();
        }
    }
}

fn create() {
    let Some((Some(env), windows, turn)) = with(|s| (s.env.clone(), s.windows.clone(), s.turn)) else { return };
    for (h, rect) in windows {
        let done = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |r, c| {
            if with(|s| s.turn) != Some(turn) {
                if let Some(c) = c.and_then(|c| c.cast::<ICoreWebView2Controller>().ok()) {
                    unsafe {
                        let _ = c.Close();
                    }
                }
                return Ok(());
            }
            match r.and_then(|_| c.ok_or_else(|| E_FAIL.into())).and_then(|c| unsafe { setup(h, rect, c) }) {
                Ok(v) => drop(with(|s| s.views.push(v))),
                Err(e) => failed(Some(turn), format!("a janela da página não abriu: {e}")),
            }
            Ok(())
        }));
        if let Err(e) = unsafe { env.CreateCoreWebView2CompositionController(h, &done) } {
            failed(Some(turn), format!("a janela da página não foi criada: {e}"));
        }
    }
}

/// Endereço fictício da pasta. Um por pasta, para as opções salvas de cada página não se misturarem.
fn host_of(dir: &Path) -> String {
    let mut h = DefaultHasher::new();
    dir.to_string_lossy().to_lowercase().hash(&mut h);
    format!("w{:016x}.example", h.finish())
}

/// Codifica o nome do arquivo para uso em endereço.
fn encode(name: &str) -> String {
    name.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

unsafe fn setup(h: HWND, rect: RECT, mouse: ICoreWebView2CompositionController) -> Result<View> {
    let file = with(|s| s.file.clone()).unwrap_or_default();
    let dir = file.parent().unwrap_or(Path::new("."));
    let base = format!("https://{}/", host_of(dir));

    let dev: IDCompositionDevice = DCompositionCreateDevice2(None)?;
    let target = dev.CreateTargetForHwnd(h, true)?;
    let visual = dev.CreateVisual()?;
    target.SetRoot(&visual)?;
    mouse.SetRootVisualTarget(&visual)?;
    let ctl: ICoreWebView2Controller = mouse.cast()?;
    let c3: ICoreWebView2Controller3 = mouse.cast()?;
    c3.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: 0, G: 0, B: 0 })?;
    c3.SetShouldDetectMonitorScaleChanges(false)?;
    c3.SetRasterizationScale(GetDpiForWindow(h).max(96) as f64 / 96.0)?;
    ctl.SetBounds(RECT { left: 0, top: 0, right: rect.right - rect.left, bottom: rect.bottom - rect.top })?;
    ctl.SetIsVisible(true)?;
    dev.Commit()?;

    let page = ctl.CoreWebView2()?;
    let o = page.Settings()?;
    o.SetIsWebMessageEnabled(false)?;
    o.SetAreHostObjectsAllowed(false)?;
    o.SetAreDefaultScriptDialogsEnabled(false)?;
    o.SetAreDefaultContextMenusEnabled(false)?;
    o.SetAreDevToolsEnabled(false)?;
    o.SetIsStatusBarEnabled(false)?;
    o.SetIsZoomControlEnabled(false)?;
    page.cast::<ICoreWebView2_8>()?.SetIsMuted(true)?;
    page.cast::<ICoreWebView2_3>()?.SetVirtualHostNameToFolderMapping(
        &HSTRING::from(host_of(dir)), &HSTRING::from(dir), COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
    )?;

    let mut t = Default::default();
    let allowed = base.clone();
    page.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(move |_, a| {
        let Some(a) = a else { return Ok(()) };
        let mut u = PWSTR::null();
        a.Uri(&mut u)?;
        let ok = u.to_string().is_ok_and(|u| u.starts_with(&allowed));
        CoTaskMemFree(Some(u.0 as *const _));
        a.SetCancel(!ok)
    })), &mut t)?;
    page.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(|_, a| a.map_or(Ok(()), |a| a.SetHandled(true)))), &mut t)?;
    page.add_PermissionRequested(&PermissionRequestedEventHandler::create(Box::new(|_, a| {
        a.map_or(Ok(()), |a| a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY))
    })), &mut t)?;
    page.cast::<ICoreWebView2_4>()?.add_DownloadStarting(&DownloadStartingEventHandler::create(Box::new(|_, a| {
        a.map_or(Ok(()), |a| a.SetCancel(true))
    })), &mut t)?;
    page.add_ProcessFailed(&ProcessFailedEventHandler::create(Box::new(|_, a| {
        let mut k = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if a.is_some_and(|a| a.ProcessFailedKind(&mut k).is_ok())
            && matches!(k, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED)
        {
            crate::wallpaper::log(&format!("o motor foi encerrado (tipo {})", k.0));
            post(|s| s.lost);
        }
        Ok(())
    })), &mut t)?;
    let turn = with(|s| s.turn);
    page.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |_, a| {
        let mut ok = BOOL(0);
        if a.as_ref().is_some_and(|a| a.IsSuccess(&mut ok).is_ok()) && ok.as_bool() {
            let_mouse_through();
            tell();
            post(|s| s.ready);
        } else {
            let mut e = COREWEBVIEW2_WEB_ERROR_STATUS::default();
            let _ = a.map(|a| a.WebErrorStatus(&mut e));
            failed(turn, format!("a página não carregou (erro {})", e.0));
        }
        Ok(())
    })), &mut t)?;
    let limit = with(|s| s.limit) == Some(true);
    page.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script(limit)), None)?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    page.Navigate(&HSTRING::from(format!("{base}{}", encode(&name))))?;
    Ok(View { mouse, ctl, page, rect, _visual: (dev, target, visual) })
}

/// O motor põe uma janela invisível, do tamanho da página, acima da área de trabalho; ela engoliria
/// os cliques nos ícones. Aqui passa a deixar o mouse atravessar. Repetido de tempos em tempos,
/// porque o motor pode recriá-la.
pub fn let_mouse_through() {
    unsafe extern "system" fn each(h: HWND, pid: LPARAM) -> BOOL {
        let mut p = 0;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p as isize == pid.0 && IsWindowVisible(h).as_bool() {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let (mut alpha, both) = (255, WS_EX_LAYERED | WS_EX_TRANSPARENT);
            let invisible = GetLayeredWindowAttributes(h, None, Some(&mut alpha), None).is_ok() && alpha == 0;
            if invisible && ex as u32 & both.0 == WS_EX_LAYERED.0 {
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_TRANSPARENT.0 as isize);
            }
        }
        TRUE
    }
    let Some(Some(page)) = with(|s| s.views.first().map(|v| v.page.clone())) else { return };
    let mut pid = 0;
    unsafe {
        if page.BrowserProcessId(&mut pid).is_ok() {
            let _ = EnumWindows(Some(each), LPARAM(pid as isize));
        }
    }
}

/// Intervalo mínimo entre quadros, em milissegundos.
fn gap(limit: bool) -> f64 {
    if limit { 1000.0 / 30.0 } else { 0.0 }
}

/// Passa às páginas o ritmo atual.
fn tell() {
    let Some((pages, play, limit)) = with(|s| (s.views.iter().map(|v| v.page.clone()).collect::<Vec<_>>(), s.play, s.limit)) else { return };
    let js = HSTRING::from(format!("window.__md&&__md({play},{})", gap(limit)));
    let level = if play { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW };
    for p in pages {
        unsafe {
            let _ = p.ExecuteScript(&js, None);
            // Parada, a página devolve a memória que não precisa para manter a imagem.
            let _ = p.cast::<ICoreWebView2_19>().and_then(|p| p.SetMemoryUsageTargetLevel(level));
        }
    }
}

pub fn limit(on: bool) {
    with(|s| s.limit = on);
    tell();
}

/// Pausa ou retoma. Pausada, a página não recebe o mouse, e ele deixa de ser acompanhado.
pub fn play(on: bool) {
    let Some(main) = with(|s| {
        s.play = on;
        s.held = false;
        s.main
    }) else { return };
    let d = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { main } else { HWND::default() },
    };
    unsafe {
        let _ = RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32);
    }
    tell();
}

/// O ponto está sobre a área de trabalho, sem outra janela na frente?
unsafe fn on_desktop(p: POINT) -> bool {
    let h = WindowFromPoint(p);
    !h.is_invalid() && matches!(class_name(GetAncestor(h, GA_ROOT)).as_str(), "Progman" | "WorkerW")
}

/// Trata `WM_INPUT`.
pub fn input(lp: LPARAM) {
    const NONE: COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS = COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE;
    const LEFT: COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS = COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON;
    unsafe {
        let mut r = RAWINPUT::default();
        let mut n = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(HRAWINPUT(lp.0 as *mut _), RID_INPUT, Some(&mut r as *mut _ as *mut _), &mut n, size_of::<RAWINPUTHEADER>() as u32);
        if got == u32::MAX || r.header.dwType != RIM_TYPEMOUSE.0 {
            return;
        }
        let b = r.data.mouse.Anonymous.Anonymous;
        let flags = b.usButtonFlags as u32;
        // Mouses rápidos mandam até mil avisos por segundo; a página não precisa de tantos.
        if flags == 0 && with(|s| s.moved.is_some_and(|t| t.elapsed() < Duration::from_millis(15))) != Some(false) {
            return;
        }
        let p = cursor();
        let free = on_desktop(p);
        let mut out: Vec<(ICoreWebView2CompositionController, COREWEBVIEW2_MOUSE_EVENT_KIND, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS, u32, POINT)> = vec![];
        with(|s| {
            s.moved = Some(Instant::now());
            let at = s.views.iter().position(|v| PtInRect(&v.rect, p).as_bool());
            let now = if s.held { s.over } else { at.filter(|_| free) };
            if let Some(old) = s.over.filter(|_| s.over != now).and_then(|i| s.views.get(i)) {
                out.push((old.mouse.clone(), COREWEBVIEW2_MOUSE_EVENT_KIND_LEAVE, NONE, 0, POINT::default()));
            }
            s.over = now;
            let Some(v) = now.and_then(|i| s.views.get(i)) else { return };
            let q = POINT { x: p.x - v.rect.left, y: p.y - v.rect.top };
            let mut send = |k, keys, data| out.push((v.mouse.clone(), k, keys, data, q));
            send(COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, if s.held { LEFT } else { NONE }, 0);
            if flags & RI_MOUSE_LEFT_BUTTON_DOWN != 0 {
                s.held = true;
                send(COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN, LEFT, 0);
            }
            if flags & RI_MOUSE_LEFT_BUTTON_UP != 0 && s.held {
                s.held = false;
                send(COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP, NONE, 0);
            }
            if flags & RI_MOUSE_WHEEL != 0 {
                send(COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, NONE, b.usButtonData as i16 as i32 as u32);
            }
        });
        for (m, k, keys, data, q) in out {
            let _ = m.SendMouseInput(k, keys, data, q);
        }
    }
}

/// Nome para mostrar nos ajustes: o título da página ou, sem ele, o da pasta.
pub fn title_of(file: &Path) -> String {
    let text = std::fs::read(file).map(|b| String::from_utf8_lossy(&b[..b.len().min(1 << 16)]).into_owned()).unwrap_or_default();
    let low = text.to_ascii_lowercase();
    let title = low.find("<title>").and_then(|a| Some(text[a + 7..a + 7 + low[a + 7..].find("</title>")?].split_whitespace().collect::<Vec<_>>().join(" ")));
    title.filter(|t| !t.is_empty()).unwrap_or_else(|| {
        file.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(encode("índex 1.html"), "%C3%ADndex%201.html");
        assert_eq!(host_of(Path::new("C:\\A")), host_of(Path::new("c:\\a")));
        assert_ne!(host_of(Path::new("C:\\A")), host_of(Path::new("C:\\B")));
    }

    #[test]
    fn script_is_filled_in() {
        let s = script(true);
        assert!(!["FRAMES", "GAP", "WCODE"].iter().any(|m| s.contains(m)));
        assert_eq!(s.matches("gap=33.3").count(), 2);
    }

    #[test]
    fn page_name() {
        let d = std::env::temp_dir().join(format!("mac-dock-t{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("index.html");
        std::fs::write(&f, "<html><TITLE> Ink\n é </TITLE>").unwrap();
        assert_eq!(title_of(&f), "Ink é");
        std::fs::write(&f, "<p>").unwrap();
        assert_eq!(title_of(&f), d.file_name().unwrap().to_string_lossy());
        std::fs::remove_dir_all(d).unwrap();
    }
}
