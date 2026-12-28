//! Busca do Spotlight, em uma thread própria que só existe enquanto o painel está aberto.
//! Programas vêm do menu Iniciar; arquivos, do índice de busca que o Windows já mantém.
use crate::apps::{self, Img};
use crate::util::w;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Result, GUID, PCWSTR, VARIANT};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_RESULTS: u32 = WM_APP + 30;
const MAX_APPS: usize = 5;
const MAX_FILES: usize = 6;

#[derive(Clone)]
pub struct Hit {
    pub name: String,
    pub path: String,
    /// Pasta do arquivo; vazio em programas.
    pub detail: String,
    pub icon: Option<Arc<Img>>,
}

pub struct Results {
    pub generation: u64,
    pub apps: Vec<Hit>,
    /// None enquanto a consulta ao índice não termina.
    pub files: Option<Vec<Hit>>,
}

static OUT: Mutex<Option<Results>> = Mutex::new(None);

pub fn take() -> Option<Results> {
    OUT.lock().ok()?.take()
}

pub struct Engine(Sender<(u64, String)>);

impl Engine {
    pub fn start(hwnd: HWND, files: bool) -> Self {
        let (tx, rx) = channel();
        let h = hwnd.0 as isize;
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            worker(h, files, rx);
            CoUninitialize();
        });
        Self(tx)
    }

    pub fn ask(&self, generation: u64, text: String) {
        let _ = self.0.send((generation, text));
    }
}

fn worker(hwnd: isize, with_files: bool, rx: Receiver<(u64, String)>) {
    let mut icons: HashMap<String, Option<Arc<Img>>> = HashMap::new();
    let mut index: Option<Index> = None;
    let mut next = None;
    let publish = |r: Results| {
        if let Ok(mut o) = OUT.lock() {
            *o = Some(r);
        }
        unsafe {
            let _ = PostMessageW(HWND(hwnd as *mut _), WM_RESULTS, WPARAM(0), LPARAM(0));
        }
    };
    let list = installed();
    loop {
        // Só a última digitação importa.
        let Some(mut job) = next.take().or_else(|| rx.recv().ok()) else { return };
        while let Ok(j) = rx.try_recv() {
            job = j;
        }
        let (generation, text) = job;
        let cached = |icons: &HashMap<String, Option<Arc<Img>>>, v: &[Hit]| -> Vec<Hit> {
            v.iter().map(|h| Hit { icon: icons.get(&icon_key(h)).cloned().flatten(), ..h.clone() }).collect()
        };
        let apps = find_apps(&list, &text);
        let want_files = with_files && text.trim().chars().count() >= 2;
        publish(Results { generation, apps: cached(&icons, &apps), files: (!want_files).then(Vec::new) });
        let files = if want_files {
            if index.is_none() {
                index = Index::open().ok();
            }
            let found = index.as_ref().map(|i| i.find(&text)).unwrap_or(Ok(vec![]));
            if found.is_err() {
                index = None; // o serviço pode ter reiniciado; reconecta na próxima
            }
            found.unwrap_or_default()
        } else {
            vec![]
        };
        if want_files {
            publish(Results { generation, apps: cached(&icons, &apps), files: Some(cached(&icons, &files)) });
        }
        // Ícones por último, para o texto aparecer sem esperar por eles.
        let mut loaded = false;
        for h in apps.iter().chain(&files) {
            if let Ok(j) = rx.try_recv() {
                next = Some(j);
                break;
            }
            icons.entry(icon_key(h)).or_insert_with(|| {
                loaded = true;
                apps::small_icon(&h.path).map(Arc::new)
            });
        }
        if loaded && next.is_none() {
            publish(Results { generation, apps: cached(&icons, &apps), files: Some(cached(&icons, &files)) });
        }
    }
}

/// Arquivos do mesmo tipo dividem o ícone; programas e atalhos têm o seu.
fn icon_key(h: &Hit) -> String {
    let ext = Path::new(&h.path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if h.detail.is_empty() || ext.is_empty() || matches!(ext.as_str(), "exe" | "lnk" | "ico" | "url") {
        h.path.to_lowercase()
    } else {
        format!(".{ext}")
    }
}

// ------------------------------------------------------------------ comparação

/// Minúsculas e sem acento: "relatório" encontra "Relatorio".
pub fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn words(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

/// Quanto maior, melhor. `None` = não corresponde. Os dois textos já passaram por `fold`.
pub fn score(name: &str, query: &str) -> Option<i32> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if name == q {
        return Some(1000);
    }
    if name.starts_with(q) {
        return Some(900);
    }
    let nw = words(name);
    let qw = words(q);
    if !qw.is_empty() && qw.iter().all(|a| nw.iter().any(|b| b.starts_with(a))) {
        return Some(800);
    }
    let initials: String = nw.iter().filter_map(|w| w.chars().next()).collect();
    if q.chars().count() >= 2 && initials.starts_with(q) {
        return Some(600);
    }
    (!qw.is_empty() && qw.iter().all(|a| name.contains(a))).then_some(500)
}

// ------------------------------------------------------------------ programas

type AppList = Arc<Vec<(String, String, String)>>;

/// (nome, nome para comparação, caminho). A lista é refeita a cada 5 minutos, se for usada.
fn installed() -> AppList {
    static CACHE: Mutex<Option<(Instant, AppList)>> = Mutex::new(None);
    let mut c = match CACHE.lock() {
        Ok(c) => c,
        Err(e) => e.into_inner(),
    };
    if let Some((t, l)) = c.as_ref() {
        if t.elapsed() < Duration::from_secs(300) {
            return l.clone();
        }
    }
    let l: AppList = Arc::new(read_installed().unwrap_or_default());
    if !l.is_empty() {
        *c = Some((Instant::now(), l.clone()));
    }
    l
}

/// Lê a lista logo após o programa abrir, para a primeira busca já ser rápida.
pub fn warm_up() {
    std::thread::spawn(|| unsafe {
        std::thread::sleep(Duration::from_secs(2));
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        installed();
        CoUninitialize();
    });
}

fn read_installed() -> Result<Vec<(String, String, String)>> {
    unsafe {
        let p = w("shell:AppsFolder");
        let folder: IShellItem = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let text = |i: &IShellItem, kind| -> Option<String> {
            let s = i.GetDisplayName(kind).ok()?;
            let r = s.to_string().ok();
            CoTaskMemFree(Some(s.0 as *const _));
            r
        };
        let mut out = vec![];
        loop {
            let mut one = [None];
            let mut n = 0;
            if items.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(i) = one[0].take() else { break };
            let (Some(name), Some(id)) = (text(&i, SIGDN_NORMALDISPLAY), text(&i, SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let f = fold(&name);
            if f.starts_with("desinstalar") || f.starts_with("uninstall") {
                continue;
            }
            out.push((name, f, format!("shell:AppsFolder\\{id}")));
        }
        Ok(out)
    }
}

fn find_apps(list: &[(String, String, String)], text: &str) -> Vec<Hit> {
    let q = fold(text);
    let mut v: Vec<(i32, &(String, String, String))> = list
        .iter()
        .filter_map(|a| {
            let s = score(&a.1, &q)?;
            // Manuais e páginas ficam abaixo dos programas.
            let lower = a.2.to_lowercase();
            let doc = [".html", ".htm", ".url", ".chm", ".txt", ".pdf"].iter().any(|e| lower.ends_with(e)) || lower.contains("http");
            Some((s - if doc { 450 } else { 0 }, a))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1 .1.len().cmp(&b.1 .1.len())).then(a.1 .1.cmp(&b.1 .1)));
    v.into_iter()
        .take(MAX_APPS)
        .map(|(_, a)| Hit { name: a.0.clone(), path: a.2.clone(), detail: String::new(), icon: None })
        .collect()
}

// ------------------------------------------------------------------ arquivos

/// Conexão ADO com o índice do Windows Search.
struct Index(IDispatch);

impl Index {
    fn open() -> Result<Self> {
        unsafe {
            let id: GUID = CLSIDFromProgID(windows::core::w!("ADODB.Connection"))?;
            let c: IDispatch = CoCreateInstance(&id, None, CLSCTX_INPROC_SERVER)?;
            call(&c, "Open", &["Provider=Search.CollatorDSO;Extended Properties='Application=Windows';".into()])?;
            Ok(Self(c))
        }
    }

    fn find(&self, text: &str) -> Result<Vec<Hit>> {
        let Some(sql) = query(text) else { return Ok(vec![]) };
        let rows = call(&self.0, "Execute", &[VARIANT::from(sql.as_str())])?;
        let rows = dispatch(&rows).ok_or(E_NOINTERFACE)?;
        // Todas as linhas de uma vez; dá erro quando não há nenhuma.
        let Ok(all) = call(&rows, "GetString", &[2.into(), (-1).into(), "\u{1}".into(), "\u{2}".into(), "".into()]) else {
            return Ok(vec![]);
        };
        let q = fold(text);
        let mut v: Vec<(i32, Hit)> = all
            .to_string()
            .split('\u{2}')
            .filter_map(|r| {
                let mut c = r.split('\u{1}');
                let (path, name) = (real_path(c.next()?), c.next()?.to_string());
                if path.is_empty() || name.is_empty() {
                    return None;
                }
                Some((score(&fold(&name), &q).unwrap_or(400), Hit { detail: short_folder(&path), name, path, icon: None }))
            })
            .collect();
        // Ordenação estável: em caso de empate, o modificado há menos tempo continua na frente.
        v.sort_by_key(|x| -x.0);
        Ok(v.into_iter().map(|x| x.1).take(MAX_FILES).collect())
    }
}

/// Monta a consulta. O texto digitado nunca entra cru no SQL.
fn query(text: &str) -> Option<String> {
    let clean: String = text.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let ws: Vec<&str> = clean.split_whitespace().take(6).collect();
    if ws.is_empty() {
        return None;
    }
    let contains = ws.iter().map(|w| format!("\"{w}*\"")).collect::<Vec<_>>().join(" AND ");
    let like = ws.iter().map(|w| format!("System.FileName LIKE '%{w}%'")).collect::<Vec<_>>().join(" AND ");
    Some(format!(
        "SELECT TOP 60 System.ItemUrl, System.ItemNameDisplay FROM SystemIndex WHERE SCOPE='file:' \
         AND System.ItemType <> '.lnk' AND (CONTAINS(System.FileName, '{contains}') OR ({like})) \
         ORDER BY System.DateModified DESC"
    ))
}

/// `file:C:/Users/eu/a.txt` -> `C:\Users\eu\a.txt`. O caminho de exibição do índice vem traduzido
/// (`C:\Usuários`) e não existe no disco.
fn real_path(url: &str) -> String {
    let p = url.strip_prefix("file:").unwrap_or(url).replace('/', "\\");
    let bare = p.trim_start_matches('\\');
    // Sem letra de unidade, é um caminho de rede e as barras iniciais fazem parte dele.
    if bare.as_bytes().get(1) == Some(&b':') { bare.to_string() } else { p }
}

/// `C:\Users\eu\Desktop\obra\planta.dwg` -> `Desktop › obra`
fn short_folder(path: &str) -> String {
    let parent = Path::new(path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let v: Vec<&str> = parent.split('\\').filter(|s| !s.is_empty()).collect();
    let s = v[v.len().saturating_sub(2)..].join(" › ");
    if s.is_empty() { parent } else { s }
}

/// O mesmo layout do VARIANT do Windows, para ler um objeto de dentro dele.
#[repr(C)]
struct RawVariant {
    vt: u16,
    reserved: [u16; 3],
    value: *mut c_void,
    extra: *mut c_void,
}

fn dispatch(v: &VARIANT) -> Option<IDispatch> {
    const VT_DISPATCH: u16 = 9;
    const _: () = assert!(size_of::<RawVariant>() == size_of::<VARIANT>());
    unsafe {
        let r = &*(v as *const VARIANT as *const RawVariant);
        if r.vt != VT_DISPATCH {
            return None;
        }
        windows::core::Interface::from_raw_borrowed(&r.value).cloned()
    }
}

/// Chama um método por nome (automação COM).
fn call(o: &IDispatch, name: &str, args: &[VARIANT]) -> Result<VARIANT> {
    unsafe {
        let n = w(name);
        let mut id = 0;
        o.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(n.as_ptr()), 1, 0x0400, &mut id)?;
        // A automação recebe os argumentos de trás para a frente.
        let mut a: Vec<VARIANT> = args.iter().rev().cloned().collect();
        let p = DISPPARAMS { rgvarg: a.as_mut_ptr() as *mut _, cArgs: a.len() as u32, ..Default::default() };
        let mut out = VARIANT::default();
        o.Invoke(id, &GUID::zeroed(), 0x0400, DISPATCH_METHOD, &p, Some(&mut out as *mut _ as *mut _), None, None)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        let s = |n: &str, q: &str| score(&fold(n), &fold(q));
        assert_eq!(s("Bloco de Notas", "bloco de notas"), Some(1000));
        assert!(s("Bloco de Notas", "blo") > s("Bloco de Notas", "notas"));
        assert!(s("Bloco de Notas", "notas") > s("Bloco de Notas", "bdn"));
        assert_eq!(s("Relatório Final", "relatorio"), Some(900));
        assert_eq!(s("Relatório Final", "final rel"), Some(800));
        assert_eq!(s("Bloco de Notas", "xyz"), None);
        assert_eq!(s("Bloco", "  "), None);
    }

    #[test]
    fn sql_is_safe() {
        let q = query("a'); DROP \"x\" %_[").unwrap();
        assert!(q.contains("\"a*\" AND \"DROP*\" AND \"x*\""));
        assert!(!q.contains("a')"));
        assert_eq!(query("'\"%"), None);
    }

    #[test]
    fn folder() {
        assert_eq!(short_folder("C:\\Users\\eu\\Desktop\\obra\\a.dwg"), "Desktop › obra");
        assert_eq!(short_folder("C:\\a.txt"), "C:");
        assert_eq!(real_path("file:C:/Users/eu/a b.txt"), "C:\\Users\\eu\\a b.txt");
        assert_eq!(real_path("file:///D:/x.txt"), "D:\\x.txt");
        assert_eq!(real_path("file://srv/obra/x.txt"), "\\\\srv\\obra\\x.txt");
    }

    /// Consulta de verdade ao índice e ao menu Iniciar deste PC; mostra só contagens e tempos.
    #[test]
    fn real_search() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let t = Instant::now();
        let list = installed();
        println!("programas: {} em {} ms", list.len(), t.elapsed().as_millis());
        assert!(!list.is_empty());
        println!("'edge' -> {:?}", find_apps(&list, "edge").iter().map(|h| &h.name).collect::<Vec<_>>());
        let i = Index::open().unwrap();
        for q in ["mac-dock", "cargo toml", "relatorio", "zzqqxxnada", "ad"] {
            let t = Instant::now();
            let r = i.find(q).unwrap();
let there = r.iter().filter(|h| Path::new(&h.path).exists()).count();
            println!("arquivos '{q}': {} em {} ms, existem {there}", r.len(), t.elapsed().as_millis());
            assert_eq!(there, r.len());
        }
        let t = Instant::now();
        let ok = find_apps(&list, "e").iter().filter(|h| apps::small_icon(&h.path).is_some()).count();
        println!("icones: {ok} em {} ms", t.elapsed().as_millis());
    }
}
