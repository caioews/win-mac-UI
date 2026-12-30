//! Tela de configurações desenhada em Direct2D, no estilo dos Ajustes do macOS.
//! As mudanças valem na hora e são gravadas ao soltar o controle.
use crate::config::{self, Config};
use crate::gfx::{rgba, FONT};
use crate::util::*;
use crate::{apps, startup, web};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::core::{w as wide, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_NODEREFERENCELINKS, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = wide!("MacDockSettings");
const W: f32 = 720.0;
const H: f32 = 844.0;
const SIDE: f32 = 190.0;
const ROW: f32 = 42.0;
const PAGES: [&str; 11] = ["Dock", "Aparência", "Comportamento", "Itens", "Barra superior", "Janelas", "Spotlight", "Mission Control", "Cursor", "Papel de parede", "Windows"];
const T_ANIM: usize = 1;

type Bool = fn(&mut Config) -> &mut bool;
type Num = fn(&mut Config) -> &mut f32;
type Opt = fn(&mut Config) -> &mut u32;

#[derive(Clone)]
enum Ctl {
    Toggle(Bool),
    Slider(Num, f32, f32, f32, &'static str),
    Seg(Opt, Vec<String>),
    Button(&'static str, fn()),
    /// Botão que escolhe um arquivo; o nome dele aparece sob o rótulo.
    File(String, fn()),
    Text(String),
}

struct Row {
    label: &'static str,
    hint: String,
    ctl: Ctl,
    on: bool,
    rect: D2D_RECT_F,
    /// Primeira / última linha do cartão.
    first: bool,
    last: bool,
}

fn groups(page: usize, c: &Config) -> Vec<Vec<(&'static str, &'static str, Ctl, bool)>> {
    use Ctl::*;
    let on = c.dock_enabled;
    let names = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match page {
        0 => vec![
            vec![("Ativar a Dock", "", Toggle(|c| &mut c.dock_enabled), true)],
            vec![
                ("Tamanho dos ícones", "", Slider(|c| &mut c.icon_size, 28.0, 96.0, 1.0, "px"), on),
                ("Espaço entre ícones", "", Slider(|c| &mut c.spacing, 0.0, 24.0, 1.0, "px"), on),
            ],
            vec![
                ("Ampliar ao passar o mouse", "", Toggle(|c| &mut c.zoom_enabled), on),
                ("Intensidade", "", Slider(|c| &mut c.zoom, 1.1, 2.5, 0.05, "×"), on && c.zoom_enabled),
                ("Alcance", "", Slider(|c| &mut c.zoom_range, 1.0, 5.0, 0.1, "ícones"), on && c.zoom_enabled),
            ],
        ],
        1 => vec![
            vec![("Tema", "", Seg(|c| &mut c.theme, names(&["Automático", "Claro", "Escuro"])), on || c.bar_enabled)],
            vec![
                ("Desfocar o que está atrás", "", Toggle(|c| &mut c.blur), on),
                ("Opacidade do fundo", "", Slider(|c| &mut c.opacity, 0.0, 100.0, 1.0, "%"), on),
                ("Arredondamento", "", Slider(|c| &mut c.radius, 0.0, 40.0, 1.0, "px"), on),
                ("Distância da borda da tela", "", Slider(|c| &mut c.margin, 0.0, 30.0, 1.0, "px"), on),
            ],
            vec![
                ("Moldura do macOS nos ícones", "", Toggle(|c| &mut c.icon_tile), on),
                ("Ponto nos programas abertos", "", Toggle(|c| &mut c.indicators), on),
                ("Nome ao passar o mouse", "", Toggle(|c| &mut c.labels), on),
            ],
        ],
        2 => {
            let mut v = vec![
                vec![
                    ("Ocultar a Dock automaticamente", "", Toggle(|c| &mut c.auto_hide), on),
                    ("Janelas não cobrem a Dock", "", Toggle(|c| &mut c.reserve_space), on && !c.auto_hide),
                ],
                vec![
                    ("Clicar no programa ativo minimiza", "", Toggle(|c| &mut c.click_minimizes), on),
                    ("Ícone pula ao abrir", "", Toggle(|c| &mut c.bounce), on),
                ],
            ];
            let n = monitors().len();
            if n > 1 {
                let l = (0..n).map(|i| if i == 0 { "Principal".into() } else { format!("{}", i + 1) }).collect();
                v.push(vec![("Monitor", "", Seg(|c| &mut c.monitor, l), on)]);
            }
            v
        }
        3 => vec![
            vec![
                ("Programas abertos", "", Toggle(|c| &mut c.show_running), on),
                ("Launchpad", "Abre o menu Iniciar", Toggle(|c| &mut c.show_launchpad), on),
                ("Ajustes", "", Toggle(|c| &mut c.show_settings), on),
                ("Lixeira", "", Toggle(|c| &mut c.show_trash), on),
            ],
            vec![
                ("Fixar um programa", "", Button("Escolher…", add_program), on),
                ("Ícones personalizados", "", Button("Abrir pasta", open_icons), true),
            ],
        ],
        4 => {
            let on = c.bar_enabled;
            let mut v = vec![
                vec![("Ativar a barra superior", "", Toggle(|c| &mut c.bar_enabled), true)],
                vec![
                    ("Nome do programa ativo", "", Toggle(|c| &mut c.bar_app), on),
                    ("Menus do programa", "", Toggle(|c| &mut c.bar_menus), on && c.bar_app),
                ],
                vec![
                    ("Relógio", "", Toggle(|c| &mut c.bar_clock), on),
                    ("Mostrar a data", "", Toggle(|c| &mut c.bar_date), on && c.bar_clock),
                    ("Mostrar os segundos", "", Toggle(|c| &mut c.bar_seconds), on && c.bar_clock),
                ],
                vec![
                    ("Programas em segundo plano", "", Toggle(|c| &mut c.bar_tray), on),
                    ("Rede", "", Toggle(|c| &mut c.bar_network), on),
                    ("Volume", "Role o mouse sobre o ícone para ajustar", Toggle(|c| &mut c.bar_volume), on),
                    ("Bateria", "", Toggle(|c| &mut c.bar_battery), on),
                    ("Mostrar a porcentagem", "", Toggle(|c| &mut c.bar_percent), on && c.bar_battery),
                    ("Central de Controle", "Abre em rede, volume e bateria", Toggle(|c| &mut c.control_enabled), on),
                    ("Botão da área de trabalho", "", Toggle(|c| &mut c.bar_desktop), on),
                ],
                vec![
                    ("Desfocar o que está atrás", "", Toggle(|c| &mut c.bar_blur), on),
                    ("Opacidade do fundo", "", Slider(|c| &mut c.bar_opacity, 0.0, 100.0, 1.0, "%"), on),
                ],
            ];
            let n = monitors().len();
            if n > 1 {
                let l = (0..n).map(|i| if i == 0 { "Principal".into() } else { format!("{}", i + 1) }).collect();
                v[4].push(("Monitor", "", Seg(|c| &mut c.bar_monitor, l), on));
            }
            v
        }
        5 => {
            let on = c.buttons_enabled;
            let list = if c.buttons_except.is_empty() { "nenhum".into() } else { c.buttons_except.join(", ") };
            vec![
                vec![
                    ("Botões vermelho, amarelo e verde", "", Toggle(|c| &mut c.buttons_enabled), true),
                    ("Cinza nas janelas sem foco", "", Toggle(|c| &mut c.buttons_gray), on),
                ],
                vec![("Animação gênio ao minimizar", "Substitui a animação de janelas do Windows", Toggle(|c| &mut c.genie_enabled), true)],
                vec![
                    ("Sem os botões", "", Text(list), on),
                    ("Adicionar programa", "", Button("Escolher…", add_exception), on),
                    ("Voltar à lista padrão", "Somente AutoCAD e Civil 3D", Button("Restaurar", reset_exceptions), on),
                ],
            ]
        }
        6 => {
            let on = c.spotlight_enabled;
            vec![
                vec![("Ativar o Spotlight", "", Toggle(|c| &mut c.spotlight_enabled), true)],
                vec![("Atalho", if c.spotlight_key == 2 { "Menu Iniciar: Ctrl+Esc" } else { "" }, Seg(|c| &mut c.spotlight_key, names(&["Alt+Espaço", "Ctrl+Espaço", "Windows"])), on)],
                vec![
                    ("Buscar arquivos", "Usa o índice de busca do Windows", Toggle(|c| &mut c.spotlight_files), on),
                    ("Lupa na barra superior", "", Toggle(|c| &mut c.spotlight_icon), on && c.bar_enabled),
                ],
            ]
        }
        7 => {
            let on = c.mission_enabled;
            vec![
                vec![("Ativar o Mission Control", "", Toggle(|c| &mut c.mission_enabled), true)],
                vec![("Atalho", "", Seg(|c| &mut c.mission_key, names(&["Ctrl+Alt+↑", "Ctrl+↑", "Win+Tab"])), on)],
                vec![
                    ("Mostrar janelas minimizadas", "", Toggle(|c| &mut c.mission_minimized), on),
                    ("Ícone na barra superior", "", Toggle(|c| &mut c.mission_icon), on && c.bar_enabled),
                ],
            ]
        }
        8 => vec![vec![
            ("Cursor do Mac", "", Toggle(|c| &mut c.cursor_enabled), true),
            ("Tamanho", "", Seg(|c| &mut c.cursor_size, names(&["Normal", "Grande", "Extra"])), c.cursor_enabled),
        ]],
        9 => {
            let on = c.wall_enabled;
            let file = if c.wall_kind == 1 {
                ("Página", "", File(c.wall_html_name.clone(), choose_wallpaper), true)
            } else {
                let name = std::path::Path::new(&c.wall_video).file_name().map(|n| n.to_string_lossy().into_owned());
                ("Vídeo", "", File(name.unwrap_or_default(), choose_wallpaper), true)
            };
            vec![
                vec![
                    ("Papel de parede animado", "", Toggle(|c| &mut c.wall_enabled), true),
                    ("Tipo", "", Seg(|c| &mut c.wall_kind, names(&["Vídeo", "HTML"])), true),
                    file,
                    ("Buscar live wallpapers", "desktophut.com", Button("Abrir site", find_wallpapers), true),
                ],
                vec![
                    ("Pausar com janela em tela cheia", "", Toggle(|c| &mut c.wall_cover), on),
                    ("Pausar na bateria", "", Toggle(|c| &mut c.wall_battery), on),
                    ("Limitar a 30 quadros por segundo", "", Toggle(|c| &mut c.wall_limit), on),
                ],
            ]
        }
        _ => vec![
            vec![(
                "Ocultar a barra de tarefas",
                "Win+A: rede e volume. Win+N: relógio e avisos.",
                Toggle(|c| &mut c.hide_taskbar),
                on,
            )],
            vec![
                ("Iniciar com o Windows", "", Toggle(|c| &mut c.start_with_windows), true),
                ("Abrir antes dos outros programas", "Pede permissão de administrador", Toggle(|c| &mut c.start_first), c.start_with_windows),
            ],
            vec![
                ("Voltar aos valores padrão", "Mantém os programas fixados", Button("Restaurar", reset), true),
                ("Encerrar e devolver a barra de tarefas", "", Button("Sair", crate::quit), true),
            ],
        ],
    }
}

fn layout(page: usize, c: &Config) -> Vec<Row> {
    let mut y = 64.0;
    let mut out = vec![];
    for g in groups(page, c) {
        let n = g.len();
        for (i, (label, hint, ctl, on)) in g.into_iter().enumerate() {
            let hint = if let Ctl::File(name, _) = &ctl { name.clone() } else { hint.to_string() };
            let h = if hint.is_empty() { ROW } else { ROW + 12.0 };
            out.push(Row {
                label, hint, ctl, on,
                rect: D2D_RECT_F { left: SIDE + 24.0, top: y, right: W - 24.0, bottom: y + h },
                first: i == 0,
                last: i + 1 == n,
            });
            y += h;
        }
        y += 16.0;
    }
    out
}

struct Ui {
    hwnd: HWND,
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    scale: f32,
    page: usize,
    mouse: (f32, f32),
    /// Linha do controle deslizante em uso.
    drag: Option<usize>,
    pressed: Option<Hit>,
    knobs: Vec<f32>,
    dark: bool,
    tracking: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Close,
    Minimize,
    Page(usize),
    Row(usize, usize),
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

pub fn register_class() {
    unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
    }
}

pub fn open() {
    if let Some(h) = with(|u| u.hwnd) {
        return apps::activate(h);
    }
    if let Err(e) = create() {
        crate::error_box(&format!("Não foi possível abrir os ajustes.\n\n{e}"));
    }
}

fn create() -> Result<()> {
    unsafe {
        let m = MonitorFromPoint(cursor(), MONITOR_DEFAULTTOPRIMARY);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let scale = dx as f32 / 96.0;
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut mi);
        let (pw, ph) = ((W * scale) as i32, (H * scale) as i32);
        let r = mi.rcWork;
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW, CLASS, wide!("Ajustes"),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            r.left + (r.right - r.left - pw) / 2, (r.top + (r.bottom - r.top - ph) / 2).max(r.top), pw, ph,
            None, None, HINSTANCE::from(GetModuleHandleW(None)?), None,
        )?;
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const _, 4);
        let ui = Ui {
            hwnd,
            factory: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
            dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
            rt: None, scale, page: 0, mouse: (-1.0, -1.0), drag: None, pressed: None, knobs: vec![],
            dark: is_dark(config::get().theme), tracking: false,
        };
        UI.with(|u| *u.borrow_mut() = Some(ui));
        // Aplica o quadro sem barra de título nativa.
        let _ = SetWindowPos(hwnd, None, 0, 0, pw, ph, SWP_NOMOVE | SWP_NOZORDER | SWP_FRAMECHANGED);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        Ok(())
    }
}

pub fn close() {
    if let Some(h) = with(|u| u.hwnd) {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

pub fn theme_changed() {
    with(|u| {
        u.dark = is_dark(config::get().theme);
        u.redraw();
    });
}

// ------------------------------------------------------------------ botões

fn add_program() {
    let Some(f) = pick_file("Fixar um programa", "Programas (*.exe; *.lnk)\0*.exe;*.lnk\0") else { return };
    if let Some(p) = apps::pin_from_file(&f) {
        config::update(|c| {
            let pins = c.pins.get_or_insert_with(Vec::new);
            if !pins.iter().any(|q| apps::key_of(&q.path) == apps::key_of(&p.path)) {
                pins.push(p);
            }
        });
        config::save();
        crate::apply();
    }
}

fn add_exception() {
    let Some(f) = pick_file("Programa que fica com os botões originais", "Programas (*.exe)\0*.exe\0") else { return };
    if let Some(n) = f.file_name().map(|n| n.to_string_lossy().to_lowercase()) {
        if !crate::buttons::is_exception(&config::get(), &n) {
            crate::buttons::toggle_exception(&n);
        }
    }
}

fn reset_exceptions() {
    config::update(|c| c.buttons_except = config::default_exceptions());
    config::save();
    crate::apply();
}

/// Escolher um arquivo já liga o papel de parede animado.
fn choose_wallpaper() {
    let html = config::get().wall_kind == 1;
    let dir = config::wallpapers_dir();
    let _ = std::fs::create_dir_all(&dir);
    let f = if html {
        pick_in(Some(dir), "Página do papel de parede", "Páginas HTML\0*.html;*.htm\0")
    } else {
        pick_in(Some(dir), "Vídeo do papel de parede", "Vídeos\0*.mp4;*.m4v;*.mov;*.wmv;*.mkv;*.webm;*.avi\0")
    };
    let Some(f) = f else { return };
    config::update(|c| {
        let path = f.to_string_lossy().into_owned();
        if html {
            c.wall_html_name = web::title_of(&f);
            c.wall_html = path;
        } else {
            c.wall_video = path;
        }
        c.wall_enabled = true;
    });
    config::save();
    crate::apply();
}

fn find_wallpapers() {
    apps::launch("https://www.desktophut.com/", "");
}

fn open_icons() {
    let d = config::icons_dir();
    let _ = std::fs::create_dir_all(&d);
    apps::launch(&d.to_string_lossy(), "");
}

fn reset() {
    config::update(|c| {
        *c = Config { pins: c.pins.take(), start_with_windows: c.start_with_windows, start_first: c.start_first, ..Default::default() };
    });
    config::save();
    crate::apply();
    theme_changed();
}

pub fn pick_file(title: &str, filter: &str) -> Option<PathBuf> {
    pick_in(None, title, filter)
}

/// `filter`: nome e extensões, cada um terminado em `\0`. Com `dir`, abre sempre nessa pasta.
fn pick_in(dir: Option<PathBuf>, title: &str, filter: &str) -> Option<PathBuf> {
    let owner = with(|u| u.hwnd).unwrap_or_default();
    let (name, spec) = filter.trim_end_matches('\0').split_once('\0')?;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = d.SetTitle(&HSTRING::from(title));
        let (name, spec) = (HSTRING::from(name), HSTRING::from(spec));
        let _ = d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }]);
        // Mantém o caminho do atalho escolhido, em vez do destino dele.
        let _ = d.SetOptions(d.GetOptions().ok()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR | FOS_NODEREFERENCELINKS);
        if let Some(i) = dir.and_then(|p| SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(p.as_path()), None).ok()) {
            let _ = d.SetFolder(&i);
        }
        d.Show(owner).ok()?;
        let p = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = PathBuf::from(from_w(p.as_wide()));
        CoTaskMemFree(Some(p.0 as *const _));
        Some(path)
    }
}

// ------------------------------------------------------------------ interação

const SLIDER_W: f32 = 170.0;

fn slider_track(r: &D2D_RECT_F) -> (f32, f32) {
    let right = r.right - 84.0;
    (right - SLIDER_W, right)
}

fn seg_width(n: usize) -> f32 {
    if n > 3 { 64.0 } else { 88.0 }
}

fn inside(r: &D2D_RECT_F, (x, y): (f32, f32)) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn button_rect(r: &D2D_RECT_F) -> D2D_RECT_F {
    let c = (r.top + r.bottom) / 2.0;
    D2D_RECT_F { left: r.right - 118.0, top: c - 14.0, right: r.right - 14.0, bottom: c + 14.0 }
}

fn seg_rect(r: &D2D_RECT_F, n: usize, i: usize) -> D2D_RECT_F {
    let sw = seg_width(n);
    let left = r.right - 14.0 - sw * n as f32 + sw * i as f32;
    let c = (r.top + r.bottom) / 2.0;
    D2D_RECT_F { left, top: c - 14.0, right: left + sw, bottom: c + 14.0 }
}

impl Ui {
    fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn hit(&self, rows: &[Row]) -> Option<Hit> {
        let (x, y) = self.mouse;
        if (12.0..32.0).contains(&y) {
            if (12.0..32.0).contains(&x) {
                return Some(Hit::Close);
            }
            if (32.0..52.0).contains(&x) {
                return Some(Hit::Minimize);
            }
        }
        if x < SIDE {
            let i = ((y - 58.0) / 34.0).floor();
            return (i >= 0.0 && (i as usize) < PAGES.len()).then(|| Hit::Page(i as usize));
        }
        for (i, r) in rows.iter().enumerate().filter(|(_, r)| r.on && inside(&r.rect, self.mouse)) {
            return match &r.ctl {
                Ctl::Toggle(_) => Some(Hit::Row(i, 0)),
                Ctl::Slider(..) => {
                    let (a, b) = slider_track(&r.rect);
                    (x > a - 12.0 && x < b + 12.0).then_some(Hit::Row(i, 0))
                }
                Ctl::Seg(_, l) => (0..l.len()).find(|k| inside(&seg_rect(&r.rect, l.len(), *k), self.mouse)).map(|k| Hit::Row(i, k)),
                Ctl::Text(_) => None,
                Ctl::Button(..) | Ctl::File(..) => inside(&button_rect(&r.rect), self.mouse).then_some(Hit::Row(i, 0)),
            };
        }
        None
    }

    fn slide(&self, r: &Row) {
        if let Ctl::Slider(f, lo, hi, step, _) = r.ctl {
            let (a, b) = slider_track(&r.rect);
            let t = ((self.mouse.0 - a) / (b - a)).clamp(0.0, 1.0);
            let v = ((lo + (hi - lo) * t) / step).round() * step;
            config::update(|c| *f(c) = v.clamp(lo, hi));
        }
    }

    // -------------------------------------------------------------- desenho

    fn text(&self, rt: &ID2D1RenderTarget, s: &str, size: f32, bold: bool, r: D2D_RECT_F, align: DWRITE_TEXT_ALIGNMENT, c: D2D1_COLOR_F) -> Result<()> {
        unsafe {
            let f = self.dwrite.CreateTextFormat(
                &HSTRING::from(FONT), None,
                if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, wide!("pt-BR"),
            )?;
            f.SetTextAlignment(align)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            // Texto que não cabe termina em reticências.
            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            f.SetTrimming(&cut, &self.dwrite.CreateEllipsisTrimmingSign(&f)?)?;
            let t: Vec<u16> = s.encode_utf16().collect();
            let b = rt.CreateSolidColorBrush(&c, None)?;
            rt.DrawText(&t, &f, &r, &b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            Ok(())
        }
    }

    /// Devolve `true` se alguma chave ainda está em movimento.
    fn paint(&mut self) -> Result<bool> {
        let mut cfg = config::get();
        let rows = layout(self.page, &cfg);
        let hot = self.hit(&rows);
        let mut moving = false;
        if self.knobs.len() != rows.len() {
            self.knobs = rows
                .iter()
                .map(|r| if let Ctl::Toggle(f) = &r.ctl { *f(&mut cfg) as u8 as f32 } else { 0.0 })
                .collect();
        }
        unsafe {
            if self.rt.is_none() {
                let mut r = RECT::default();
                GetClientRect(self.hwnd, &mut r)?;
                let dpi = 96.0 * self.scale;
                self.rt = Some(self.factory.CreateHwndRenderTarget(
                    &D2D1_RENDER_TARGET_PROPERTIES { dpiX: dpi, dpiY: dpi, ..Default::default() },
                    &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd: self.hwnd,
                        pixelSize: D2D_SIZE_U { width: r.right as u32, height: r.bottom as u32 },
                        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                    },
                )?);
            }
            let hrt = self.rt.clone().unwrap();
            let rt: &ID2D1RenderTarget = &hrt;
            let d = self.dark;
            let pick = |dark: D2D1_COLOR_F, light: D2D1_COLOR_F| if d { dark } else { light };
            let bg = pick(rgba(30, 30, 32, 1.0), rgba(242, 242, 246, 1.0));
            let side = pick(rgba(40, 40, 43, 1.0), rgba(228, 229, 234, 1.0));
            let card = pick(rgba(44, 44, 47, 1.0), rgba(255, 255, 255, 1.0));
            let line = pick(rgba(255, 255, 255, 0.09), rgba(0, 0, 0, 0.08));
            let fg = pick(rgba(255, 255, 255, 0.92), rgba(0, 0, 0, 0.88));
            let dim = pick(rgba(255, 255, 255, 0.55), rgba(0, 0, 0, 0.55));
            let off = pick(rgba(255, 255, 255, 0.28), rgba(0, 0, 0, 0.28));
            let track = pick(rgba(255, 255, 255, 0.18), rgba(0, 0, 0, 0.14));
            let accent = rgba(0, 122, 255, 1.0);
            let white = rgba(255, 255, 255, 1.0);
            let brush = |c: D2D1_COLOR_F| rt.CreateSolidColorBrush(&c, None);
            let round = |r: D2D_RECT_F, k: f32, c: D2D1_COLOR_F| -> Result<()> {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: k, radiusY: k }, &brush(c)?);
                Ok(())
            };
            let circle = |x: f32, y: f32, k: f32, c: D2D1_COLOR_F| -> Result<()> {
                rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: k, radiusY: k }, &brush(c)?);
                Ok(())
            };
            let stroke = |x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: D2D1_COLOR_F| -> Result<()> {
                rt.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, &brush(c)?, w, None);
                Ok(())
            };

            rt.BeginDraw();
            rt.Clear(Some(&bg));
            rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: SIDE, bottom: H }, &brush(side)?);
            stroke(SIDE, 0.0, SIDE, H, 1.0, line)?;

            // Semáforo
            circle(22.0, 22.0, 6.5, rgba(255, 95, 87, 1.0))?;
            circle(42.0, 22.0, 6.5, rgba(254, 188, 46, 1.0))?;
            circle(62.0, 22.0, 6.5, track)?;
            if matches!(hot, Some(Hit::Close | Hit::Minimize)) {
                let k = rgba(0, 0, 0, 0.6);
                stroke(19.7, 19.7, 24.3, 24.3, 1.3, k)?;
                stroke(24.3, 19.7, 19.7, 24.3, 1.3, k)?;
                stroke(38.8, 22.0, 45.2, 22.0, 1.4, k)?;
            }

            for (i, p) in PAGES.iter().enumerate() {
                let y = 58.0 + 34.0 * i as f32;
                let r = D2D_RECT_F { left: 10.0, top: y, right: SIDE - 10.0, bottom: y + 32.0 };
                let sel = i == self.page;
                if sel {
                    round(r, 7.0, accent)?;
                } else if hot == Some(Hit::Page(i)) {
                    round(r, 7.0, line)?;
                }
                let tr = D2D_RECT_F { left: 22.0, ..r };
                self.text(rt, p, 13.5, false, tr, DWRITE_TEXT_ALIGNMENT_LEADING, if sel { white } else { fg })?;
            }
            self.text(
                rt, PAGES[self.page], 16.0, true,
                D2D_RECT_F { left: SIDE + 24.0, top: 12.0, right: W - 24.0, bottom: 52.0 },
                DWRITE_TEXT_ALIGNMENT_LEADING, fg,
            )?;

            // Cartões
            let mut top = 0.0;
            for r in &rows {
                if r.first {
                    top = r.rect.top;
                }
                if r.last {
                    let area = D2D_RECT_F { top, ..r.rect };
                    round(area, 10.0, card)?;
                    rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: area, radiusX: 10.0, radiusY: 10.0 }, &brush(line)?, 1.0, None);
                }
            }

            for (i, r) in rows.iter().enumerate() {
                let q = r.rect;
                let cy = (q.top + q.bottom) / 2.0;
                if !r.last {
                    stroke(q.left + 14.0, q.bottom, q.right, q.bottom, 1.0, line)?;
                }
                let mut tr = D2D_RECT_F { left: q.left + 14.0, right: q.right - 60.0, ..q };
                if matches!(r.ctl, Ctl::Button(..) | Ctl::File(..)) {
                    tr.right = button_rect(&q).left - 8.0;
                }
                if !r.hint.is_empty() {
                    let hr = D2D_RECT_F { top: cy + 1.0, bottom: cy + 21.0, ..tr };
                    self.text(rt, &r.hint, 11.5, false, hr, DWRITE_TEXT_ALIGNMENT_LEADING, if r.on { dim } else { off })?;
                    tr.top = cy - 20.0;
                    tr.bottom = cy + 2.0;
                }
                let color = if r.on { fg } else { off };
                self.text(rt, r.label, 13.5, false, tr, DWRITE_TEXT_ALIGNMENT_LEADING, color)?;
                match &r.ctl {
                    Ctl::Toggle(f) => {
                        let to = *f(&mut cfg) as u8 as f32;
                        let k = &mut self.knobs[i];
                        *k += (to - *k) * 0.35;
                        if (*k - to).abs() < 0.02 {
                            *k = to;
                        } else {
                            moving = true;
                        }
                        let k = *k;
                        let b = D2D_RECT_F { left: q.right - 54.0, top: cy - 11.5, right: q.right - 14.0, bottom: cy + 11.5 };
                        round(b, 11.5, track)?;
                        round(b, 11.5, D2D1_COLOR_F { a: k * if r.on { 1.0 } else { 0.4 }, ..accent })?;
                        circle(b.left + 11.5 + k * 17.0, cy, 9.5, if r.on { white } else { rgba(255, 255, 255, 0.6) })?;
                    }
                    Ctl::Slider(f, lo, hi, step, unit) => {
                        let v = *f(&mut cfg);
                        let (a, b) = slider_track(&q);
                        let x = a + (b - a) * ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
                        round(D2D_RECT_F { left: a, top: cy - 2.0, right: b, bottom: cy + 2.0 }, 2.0, track)?;
                        round(
                            D2D_RECT_F { left: a, top: cy - 2.0, right: x, bottom: cy + 2.0 }, 2.0,
                            D2D1_COLOR_F { a: if r.on { 1.0 } else { 0.35 }, ..accent },
                        )?;
                        circle(x, cy, 9.0, rgba(0, 0, 0, 0.18))?;
                        circle(x, cy, 8.2, if r.on { white } else { rgba(200, 200, 205, 1.0) })?;
                        let n = if *step >= 1.0 { format!("{v:.0}") } else if *step >= 0.1 { format!("{v:.1}") } else { format!("{v:.2}") };
                        let s = format!("{} {}", n.replace('.', ","), unit);
                        let vr = D2D_RECT_F { left: b + 10.0, right: q.right - 10.0, ..q };
                        self.text(rt, &s, 12.0, false, vr, DWRITE_TEXT_ALIGNMENT_TRAILING, if r.on { dim } else { off })?;
                    }
                    Ctl::Seg(f, l) => {
                        let v = *f(&mut cfg) as usize;
                        let all = D2D_RECT_F { right: q.right - 14.0, ..seg_rect(&q, l.len(), 0) };
                        round(all, 7.0, track)?;
                        for (k, s) in l.iter().enumerate() {
                            let sr = seg_rect(&q, l.len(), k);
                            let sel = k == v;
                            if sel {
                                let p = D2D_RECT_F { left: sr.left + 2.0, top: sr.top + 2.0, right: sr.right - 2.0, bottom: sr.bottom - 2.0 };
                                round(p, 5.5, if r.on { accent } else { off })?;
                            }
                            self.text(rt, s, 12.5, false, sr, DWRITE_TEXT_ALIGNMENT_CENTER, if sel { white } else { color })?;
                        }
                    }
                    Ctl::Text(s) => {
                        let r2 = D2D_RECT_F { left: q.left + 130.0, right: q.right - 14.0, ..q };
                        self.text(rt, s, 12.5, false, r2, DWRITE_TEXT_ALIGNMENT_TRAILING, if r.on { dim } else { off })?;
                    }
                    Ctl::Button(..) | Ctl::File(..) => {
                        let s = if let Ctl::Button(s, _) = &r.ctl { s } else { "Escolher…" };
                        let b = button_rect(&q);
                        round(b, 7.0, track)?;
                        if hot == Some(Hit::Row(i, 0)) {
                            round(b, 7.0, line)?;
                        }
                        self.text(rt, s, 12.5, false, b, DWRITE_TEXT_ALIGNMENT_CENTER, color)?;
                    }
                }
            }
            if rt.EndDraw(None, None).is_err() {
                self.rt = None; // recriado na próxima pintura
                moving = true;
            }
        }
        Ok(moving)
    }
}

/// Executa um clique concluído (sem empréstimo ativo, pois pode abrir diálogos).
fn activate_hit(h: Hit) {
    let hwnd = with(|u| u.hwnd).unwrap_or_default();
    match h {
        Hit::Close => unsafe {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        Hit::Minimize => unsafe {
            crate::genie::before_minimize(hwnd);
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        Hit::Page(p) => {
            with(|u| {
                u.page = p;
                u.knobs.clear();
            });
        }
        Hit::Row(i, k) => {
            let page = with(|u| u.page).unwrap_or(0);
            let rows = layout(page, &config::get());
            let Some(r) = rows.get(i).filter(|r| r.on) else { return };
            match &r.ctl {
                Ctl::Toggle(f) => {
                    let before = config::get();
                    config::update(|c| *f(c) = !*f(c));
                    // Ligar sem vídeo escolhido abre a escolha; ela mesma aplica.
                    let c = config::get();
                    if c.wall_enabled && c.wall_file().is_empty() {
                        config::update(|c| c.wall_enabled = false);
                        choose_wallpaper();
                        return with(|u| u.redraw()).unwrap_or(());
                    }
                    let (old, new) = (startup::mode(&before), startup::mode(&config::get()));
                    if let Err(e) = startup::change(hwnd, old, new) {
                        config::update(|c| (c.start_with_windows, c.start_first) = (before.start_with_windows, before.start_first));
                        if let startup::Fail::Error = e {
                            crate::error_box("O Windows não permitiu alterar o início automático.");
                        }
                        theme_changed();
                    }
                    config::save();
                    crate::apply();
                }
                Ctl::Seg(f, _) => {
                    let kind = config::get().wall_kind;
                    config::update(|c| *f(c) = k as u32);
                    // Trocar o tipo sem arquivo escolhido abre a escolha; desistir mantém o anterior.
                    let c = config::get();
                    if c.wall_enabled && c.wall_file().is_empty() {
                        choose_wallpaper();
                        if config::get().wall_file().is_empty() {
                            config::update(|c| c.wall_kind = kind);
                        }
                    }
                    config::save();
                    crate::apply();
                    theme_changed();
                }
                Ctl::Button(_, act) | Ctl::File(_, act) => act(),
                Ctl::Slider(..) | Ctl::Text(_) => {}
            }
        }
    }
    with(|u| u.redraw());
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let set_mouse = || {
        with(|u| u.mouse = (lo(lp.0) as f32 / u.scale, hi(lp.0) as f32 / u.scale));
    };
    match msg {
        WM_NCCALCSIZE if wp.0 != 0 => return LRESULT(0),
        WM_NCHITTEST => {
            let mut p = POINT { x: lo(lp.0), y: hi(lp.0) };
            let _ = ScreenToClient(h, &mut p);
            let s = with(|u| u.scale).unwrap_or(1.0);
            let (x, y) = (p.x as f32 / s, p.y as f32 / s);
            let drag = y < 52.0 && !(x < 74.0 && y < 36.0);
            return LRESULT(if drag { HTCAPTION } else { HTCLIENT } as isize);
        }
        WM_NCLBUTTONDBLCLK => return LRESULT(0),
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            if let Some(Ok(true)) = with(|u| u.paint()) {
                SetTimer(h, T_ANIM, 15, None);
            }
            let _ = ValidateRect(h, None);
            return LRESULT(0);
        }
        WM_TIMER => {
            let _ = KillTimer(h, T_ANIM);
            with(|u| u.redraw());
        }
        WM_DPICHANGED => {
            let r = *(lp.0 as *const RECT);
            with(|u| {
                u.scale = (wp.0 & 0xffff) as f32 / 96.0;
                u.rt = None;
            });
            let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            with(|u| u.redraw());
        }
        WM_SIZE => {
            with(|u| u.rt = None);
        }
        WM_MOUSEMOVE => {
            set_mouse();
            let sliding = with(|u| {
                if !u.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                    u.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                u.redraw();
                let i = u.drag?;
                u.slide(&layout(u.page, &config::get())[i]);
                Some(())
            })
            .flatten();
            if sliding.is_some() {
                crate::apply();
            }
        }
        WM_MOUSELEAVE => {
            with(|u| {
                u.tracking = false;
                u.mouse = (-1.0, -1.0);
                u.redraw();
            });
        }
        WM_LBUTTONDOWN => {
            set_mouse();
            SetCapture(h);
            let sliding = with(|u| {
                let rows = layout(u.page, &config::get());
                u.pressed = u.hit(&rows);
                if let Some(Hit::Row(i, _)) = u.pressed {
                    if matches!(rows[i].ctl, Ctl::Slider(..)) {
                        u.drag = Some(i);
                        u.slide(&rows[i]);
                    }
                }
                u.redraw();
                u.drag.is_some()
            });
            if sliding == Some(true) {
                crate::apply();
            }
        }
        WM_LBUTTONUP => {
            set_mouse();
            let hit = with(|u| {
                let rows = layout(u.page, &config::get());
                let was = u.pressed.take();
                if u.drag.take().is_some() {
                    config::save();
                    return None;
                }
                u.hit(&rows).filter(|h| Some(*h) == was)
            })
            .flatten();
            let _ = ReleaseCapture();
            if let Some(hit) = hit {
                activate_hit(hit);
            }
        }
        WM_CAPTURECHANGED => {
            with(|u| {
                u.pressed = None;
                if u.drag.take().is_some() {
                    config::save();
                }
            });
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        WM_SETTINGCHANGE => theme_changed(),
        crate::WM_SHOW_SETTINGS => open(),
        crate::WM_REMOTE_QUIT => crate::quit(),
        WM_CLOSE => {
            let _ = DestroyWindow(h);
        }
        WM_DESTROY => {
            let ui = UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.take()));
            drop(ui);
            // Sem dock e sem janela não há motivo para continuar aberto.
            if !config::get().anything_on() {
                crate::quit();
            }
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}
