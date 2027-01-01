//! Janelas abertas, identificação dos programas, abertura e ícones.
use crate::config::{icons_dir, Pin};
use crate::util::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::core::{Interface, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::Storage::Packaging::Appx::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const LAUNCHPAD: &str = "app:launchpad";
pub const SETTINGS: &str = "app:ajustes";
pub const TRASH: &str = "app:lixeira";
const APPS_FOLDER: &str = "shell:AppsFolder\\";
const PKEY_AUMID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

#[derive(Clone)]
pub struct AppWindow {
    pub hwnd: HWND,
    pub path: String,
}

/// Mesmo programa = mesma chave.
pub fn key_of(path: &str) -> String {
    path.to_lowercase()
}

/// Guarda o caminho por (janela, processo): consultar o processo a cada evento seria desperdício.
#[derive(Default)]
pub struct Scanner {
    cache: HashMap<(isize, u32), String>,
}

impl Scanner {
    /// Janelas que apareceriam na barra de tarefas, da frente para trás.
    pub fn scan(&mut self) -> Vec<AppWindow> {
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
            (*(l.0 as *mut Vec<HWND>)).push(h);
            TRUE
        }
        let mut all: Vec<HWND> = vec![];
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
        }
        let own = std::process::id();
        let mut next = HashMap::new();
        let mut out = vec![];
        for h in all {
            if !is_app_window(h) {
                continue;
            }
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid == own {
                continue;
            }
            let k = (h.0 as isize, pid);
            let path = match self.cache.get(&k) {
                Some(p) => p.clone(),
                None => window_path(h, pid).unwrap_or_default(),
            };
            if !path.is_empty() {
                next.insert(k, path.clone());
                out.push(AppWindow { hwnd: h, path });
            }
        }
        self.cache = next;
        out
    }
}

/// Nome do executável dono da janela, em minúsculas (`acad.exe`).
pub fn exe_of(h: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        r.ok()?;
        String::from_utf16_lossy(&buf[..n as usize]).rsplit('\\').next().map(|s| s.to_lowercase())
    }
}

/// Programa dono da janela.
pub fn path_of(h: HWND) -> Option<String> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    window_path(h, pid)
}

pub fn is_app_window(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let forced = ex & WS_EX_APPWINDOW.0 != 0;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 && !forced {
            return false;
        }
        let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && !forced {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        if cloaked != 0 || GetWindowTextLengthW(h) == 0 {
            return false;
        }
        !matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    }
}

fn window_aumid(h: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let v = store.GetValue(&PKEY_AUMID).ok()?;
        let s = v.to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn window_path(h: HWND, pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let exe = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n)
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..n as usize]));
        // Apps da Microsoft Store abrem pelo identificador, não pelo .exe.
        let mut id = [0u16; 256];
        let mut len = id.len() as u32;
        let packaged = (GetApplicationUserModelId(p, &mut len, PWSTR(id.as_mut_ptr())) == ERROR_SUCCESS)
            .then(|| from_w(&id));
        let _ = CloseHandle(p);
        let exe = exe?;
        if exe.to_lowercase().ends_with("\\applicationframehost.exe") {
            return window_aumid(h).map(|a| format!("{APPS_FOLDER}{a}"));
        }
        Some(match packaged {
            Some(a) if !a.is_empty() => format!("{APPS_FOLDER}{a}"),
            _ => exe,
        })
    }
}

pub fn display_name(path: &str) -> String {
    match path {
        LAUNCHPAD => return "Launchpad".into(),
        SETTINGS => return "Ajustes".into(),
        TRASH => return "Lixeira".into(),
        _ => {}
    }
    let lower = path.to_lowercase();
    if lower.ends_with("\\explorer.exe") {
        return "Explorador de Arquivos".into();
    }
    if lower.ends_with(".exe") {
        if let Some(d) = file_description(path) {
            return d;
        }
    } else if let Some(n) = shell_name(path) {
        return n;
    }
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| path.into())
}

fn shell_name(path: &str) -> Option<String> {
    unsafe {
        let p = w(path);
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None).ok()?;
        let s = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let r = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        r
    }
}

fn file_description(path: &str) -> Option<String> {
    unsafe {
        let p = w(path);
        let size = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(p.as_ptr()), 0, size, data.as_mut_ptr() as *mut _).ok()?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        let q = w("\\VarFileInfo\\Translation");
        if !VerQueryValueW(data.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool() || len < 4 {
            return None;
        }
        let (lang, code) = (*(ptr as *const u16), *(ptr as *const u16).add(1));
        let q = w(&format!("\\StringFileInfo\\{lang:04x}{code:04x}\\FileDescription"));
        if !VerQueryValueW(data.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut ptr, &mut len).as_bool() || len == 0 {
            return None;
        }
        let s = from_w(std::slice::from_raw_parts(ptr as *const u16, len as usize));
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Converte um .lnk ou .exe em item fixado.
pub fn pin_from_file(file: &Path) -> Option<Pin> {
    let ext = file.extension()?.to_string_lossy().to_lowercase();
    let name = file.file_stem()?.to_string_lossy().into_owned();
    let full = file.to_string_lossy().into_owned();
    if ext == "exe" {
        return Some(Pin { name: display_name(&full), path: full, args: String::new() });
    }
    if ext != "lnk" {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let p = w(&full);
        pf.Load(PCWSTR(p.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), 0);
        let target = from_w(&buf);
        let mut args = [0u16; 2048];
        let _ = link.GetArguments(&mut args);
        if target.to_lowercase().ends_with(".exe") {
            Some(Pin { name, path: target, args: from_w(&args) })
        } else {
            Some(Pin { name, path: full, args: String::new() })
        }
    }
}

/// Primeira execução: aproveita o que já está fixado na barra de tarefas.
pub fn initial_pins() -> Vec<Pin> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let explorer = format!("{windir}\\explorer.exe");
    let mut pins = vec![Pin { name: display_name(&explorer), path: explorer, args: String::new() }];
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = PathBuf::from(appdata)
            .join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
        let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if f.file_name().is_some_and(|n| n.eq_ignore_ascii_case("File Explorer.lnk")) {
                continue;
            }
            if let Some(p) = pin_from_file(&f) {
                if !pins.iter().any(|q| key_of(&q.path) == key_of(&p.path)) {
                    pins.push(p);
                }
            }
        }
    }
    pins
}

pub fn launch(path: &str, args: &str) {
    let (file, args) = match path {
        TRASH => ("shell:RecycleBinFolder", ""),
        p => (p, args),
    };
    let f = w(file);
    let a = w(args);
    let dir = Path::new(file)
        .parent()
        .filter(|d| d.is_absolute())
        .map(|d| w(&d.to_string_lossy()))
        .unwrap_or_else(|| vec![0]);
    unsafe {
        ShellExecuteW(
            None,
            None,
            PCWSTR(f.as_ptr()),
            if args.is_empty() { PCWSTR::null() } else { PCWSTR(a.as_ptr()) },
            if dir.len() > 1 { PCWSTR(dir.as_ptr()) } else { PCWSTR::null() },
            SW_SHOWNORMAL,
        );
    }
}

/// Traz a janela para a frente; se estava minimizada, com a animação gênio.
pub fn activate(h: HWND) {
    if unsafe { IsIconic(h).as_bool() } && crate::genie::bring_back(h) {
        return;
    }
    activate_now(h);
}

pub fn activate_now(h: HWND) {
    unsafe {
        // O Windows recusa o pedido para programas em modo administrador; este outro comando,
        // parecido com o Alt+Tab, é aceito.
        if IsIconic(h).as_bool() && !ShowWindowAsync(h, SW_RESTORE).as_bool() {
            return SwitchToThisWindow(h, TRUE);
        }
        let _ = SetForegroundWindow(h);
    }
}

// ---------------------------------------------------------------- ícones

/// Imagem BGRA com alfa pré-multiplicado, de cima para baixo.
pub struct Img {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
    pub custom: bool,
}

/// Nome do arquivo de ícone personalizado: `chrome.exe` -> `chrome`.
pub fn icon_slug(path: &str) -> String {
    if let Some(id) = path.strip_prefix("app:") {
        return id.into();
    }
    if let Some(id) = path.strip_prefix(APPS_FOLDER) {
        // Família_xxxx!App -> Família
        return id.split(['_', '!']).next().unwrap_or(id).to_lowercase();
    }
    Path::new(path).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn custom_icon(path: &str) -> Option<PathBuf> {
    let slug = icon_slug(path);
    ["png", "ico"].iter().map(|e| icons_dir().join(format!("{slug}.{e}"))).find(|p| p.exists())
}

pub fn icon(path: &str) -> Option<Img> {
    if let Some(mut img) = custom_icon(path).and_then(|p| load_image(&p)) {
        img.custom = true;
        return Some(trim(img, 1.0));
    }
    // Launchpad e Ajustes têm desenho próprio.
    if path == LAUNCHPAD || path == SETTINGS {
        return None;
    }
    let source = if path == TRASH { "shell:RecycleBinFolder" } else { path };
    shell_icon(source, 256).map(|i| trim(i, 0.7))
}

pub fn load_image(p: &Path) -> Option<Img> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let name = w(&p.to_string_lossy());
        let dec = f
            .CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        // .ico traz vários tamanhos: usa o maior.
        let mut best: Option<(u32, IWICBitmapFrameDecode)> = None;
        for i in 0..dec.GetFrameCount().ok()? {
            let fr = dec.GetFrame(i).ok()?;
            let (mut a, mut b) = (0, 0);
            fr.GetSize(&mut a, &mut b).ok()?;
            if best.as_ref().map_or(true, |x| a > x.0) {
                best = Some((a, fr));
            }
        }
        let frame = best?.1;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let (mut iw, mut ih) = (0, 0);
        conv.GetSize(&mut iw, &mut ih).ok()?;
        if iw == 0 || ih == 0 || iw > 4096 || ih > 4096 {
            return None;
        }
        let mut px = vec![0u8; (iw * ih * 4) as usize];
        conv.CopyPixels(std::ptr::null(), iw * 4, &mut px).ok()?;
        Some(Img { w: iw, h: ih, px, custom: false })
    }
}

/// Ícone pequeno, para listas.
pub fn small_icon(path: &str) -> Option<Img> {
    if let Some(img) = custom_icon(path).and_then(|p| load_image(&p)) {
        return Some(trim(img, 1.0));
    }
    shell_icon(path, 64).map(|i| trim(i, 0.7))
}

fn shell_icon(path: &str, px: i32) -> Option<Img> {
    unsafe {
        let p = w(path);
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(p.as_ptr()), None).ok()?;
        let bmp = f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let img = from_hbitmap(bmp);
        let _ = DeleteObject(bmp);
        img
    }
}

unsafe fn from_hbitmap(bmp: HBITMAP) -> Option<Img> {
    let mut b = BITMAP::default();
    if GetObjectW(bmp, size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as *mut _)) == 0 {
        return None;
    }
    let (iw, ih) = (b.bmWidth, b.bmHeight.abs());
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: iw,
        biHeight: -ih,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut px = vec![0u8; (iw * ih * 4) as usize];
    let dc = GetDC(None);
    let n = GetDIBits(dc, bmp, 0, ih as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    if n == 0 {
        return None;
    }
    if px.chunks_exact(4).all(|c| c[3] == 0) {
        px.chunks_exact_mut(4).for_each(|c| c[3] = 255);
    }
    for c in px.chunks_exact_mut(4) {
        let a = c[3];
        c[0] = c[0].min(a);
        c[1] = c[1].min(a);
        c[2] = c[2].min(a);
    }
    Some(Img { w: iw as u32, h: ih as u32, px, custom: false })
}

/// Copia o desenho de um ícone que pertence a outro programa.
pub fn from_hicon(icon: isize) -> Option<Img> {
    unsafe {
        let mut i = ICONINFO::default();
        GetIconInfo(HICON(icon as *mut _), &mut i).ok()?;
        let mut img = (!i.hbmColor.is_invalid()).then(|| from_hbitmap(i.hbmColor)).flatten();
        if let (Some(c), Some(m)) = (&mut img, from_hbitmap(i.hbmMask)) {
            // Ícones antigos não têm transparência própria: ela vem da máscara (branco = vazio).
            if (c.w, c.h) == (m.w, m.h) && c.px.chunks_exact(4).all(|p| p[3] == 255) {
                for (p, k) in c.px.chunks_exact_mut(4).zip(m.px.chunks_exact(4)) {
                    if k[0] > 127 {
                        p.fill(0);
                    }
                }
            }
        }
        let _ = DeleteObject(i.hbmColor);
        let _ = DeleteObject(i.hbmMask);
        img
    }
}

/// Recorta a borda vazia quando o desenho ocupa menos que `limit` da imagem.
fn trim(img: Img, limit: f32) -> Img {
    let (mut x0, mut y0, mut x1, mut y1) = (img.w, img.h, 0u32, 0u32);
    for y in 0..img.h {
        for x in 0..img.w {
            if img.px[((y * img.w + x) * 4 + 3) as usize] > 40 {
                x0 = x0.min(x);
                x1 = x1.max(x + 1);
                y0 = y0.min(y);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return img;
    }
    let side = (x1 - x0).max(y1 - y0);
    if side as f32 >= img.w.max(img.h) as f32 * limit {
        return img;
    }
    // Mantém quadrado e centralizado.
    let mut px = vec![0u8; (side * side * 4) as usize];
    let (dx, dy) = ((side - (x1 - x0)) / 2, (side - (y1 - y0)) / 2);
    for y in y0..y1 {
        let s = ((y * img.w + x0) * 4) as usize;
        let d = (((y - y0 + dy) * side + dx) * 4) as usize;
        let n = ((x1 - x0) * 4) as usize;
        px[d..d + n].copy_from_slice(&img.px[s..s + n]);
    }
    Img { w: side, h: side, px, custom: img.custom }
}

/// O ícone já é um quadrado cheio? (nesse caso basta arredondar, sem moldura)
pub fn is_full(img: &Img) -> bool {
    let opaque = img.px.chunks_exact(4).filter(|c| c[3] > 200).count();
    opaque as f32 > 0.9 * (img.w * img.h) as f32
}
