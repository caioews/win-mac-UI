//! Configuração salva em `config.toml`, ao lado do executável.
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Pin {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub args: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Config {
    pub dock_enabled: bool,
    pub hide_taskbar: bool,
    pub start_with_windows: bool,
    /// Abre antes dos outros programas, por uma tarefa agendada.
    pub start_first: bool,

    pub icon_size: f32,
    pub spacing: f32,
    pub zoom_enabled: bool,
    pub zoom: f32,
    pub zoom_range: f32,

    /// 0 = automático, 1 = claro, 2 = escuro
    pub theme: u32,
    pub blur: bool,
    pub opacity: f32,
    pub radius: f32,
    pub margin: f32,
    pub icon_tile: bool,
    pub indicators: bool,
    pub labels: bool,

    pub bounce: bool,
    pub auto_hide: bool,
    pub reserve_space: bool,
    pub click_minimizes: bool,
    pub show_running: bool,
    pub show_launchpad: bool,
    pub show_settings: bool,
    pub show_trash: bool,
    /// 0 = principal; 1.. = ordem dos demais monitores
    pub monitor: u32,

    pub bar_enabled: bool,
    pub bar_app: bool,
    pub bar_menus: bool,
    pub bar_clock: bool,
    pub bar_date: bool,
    pub bar_seconds: bool,
    /// Seta com os programas em segundo plano.
    pub bar_tray: bool,
    pub bar_network: bool,
    pub bar_volume: bool,
    pub bar_battery: bool,
    pub bar_percent: bool,
    /// Botão que mostra a área de trabalho.
    pub bar_desktop: bool,
    pub bar_blur: bool,
    pub bar_opacity: f32,
    pub bar_monitor: u32,

    pub buttons_enabled: bool,
    /// Cinza nas janelas sem foco, como no macOS.
    pub buttons_gray: bool,
    /// Executáveis que ficam com os botões originais.
    pub buttons_except: Vec<String>,

    /// Animação gênio ao minimizar.
    pub genie_enabled: bool,

    pub spotlight_enabled: bool,
    /// 0 = Alt+Espaço, 1 = Ctrl+Espaço, 2 = tecla Windows
    pub spotlight_key: u32,
    pub spotlight_files: bool,
    pub spotlight_icon: bool,

    pub mission_enabled: bool,
    /// 0 = Ctrl+Alt+↑, 1 = Ctrl+↑, 2 = Win+Tab
    pub mission_key: u32,
    pub mission_minimized: bool,
    pub mission_icon: bool,

    pub cursor_enabled: bool,
    /// 0 = normal, 1 = grande, 2 = extra
    pub cursor_size: u32,

    /// Papel de parede animado.
    pub wall_enabled: bool,
    /// 0 = vídeo, 1 = página HTML
    pub wall_kind: u32,
    pub wall_video: String,
    pub wall_html: String,
    /// Título da página, para mostrar nos ajustes.
    pub wall_html_name: String,
    /// Pausa quando as janelas cobrem a área de trabalho.
    pub wall_cover: bool,
    /// Pausa fora da tomada.
    pub wall_battery: bool,
    /// No máximo 30 quadros por segundo.
    pub wall_limit: bool,

    /// Rede, volume e bateria abrem a Central de Controle em vez do painel do Windows.
    pub control_enabled: bool,

    pub pins: Option<Vec<Pin>>,
}

/// AutoCAD e Civil 3D usam o mesmo executável.
pub fn default_exceptions() -> Vec<String> {
    vec!["acad.exe".into(), "acadlt.exe".into()]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dock_enabled: true,
            hide_taskbar: true,
            start_with_windows: false,
            start_first: false,
            icon_size: 52.0,
            spacing: 6.0,
            zoom_enabled: true,
            zoom: 1.7,
            zoom_range: 2.6,
            theme: 0,
            blur: true,
            opacity: 35.0,
            radius: 20.0,
            margin: 6.0,
            icon_tile: true,
            indicators: true,
            labels: true,
            bounce: true,
            auto_hide: false,
            reserve_space: true,
            click_minimizes: true,
            show_running: true,
            show_launchpad: true,
            show_settings: true,
            show_trash: true,
            monitor: 0,
            bar_enabled: true,
            bar_app: true,
            bar_menus: true,
            bar_clock: true,
            bar_date: true,
            bar_seconds: false,
            bar_tray: true,
            bar_network: true,
            bar_volume: true,
            bar_battery: true,
            bar_percent: true,
            bar_desktop: true,
            bar_blur: true,
            bar_opacity: 45.0,
            bar_monitor: 0,
            buttons_enabled: true,
            buttons_gray: true,
            buttons_except: default_exceptions(),
            genie_enabled: true,
            spotlight_enabled: true,
            spotlight_key: 2,
            spotlight_files: true,
            spotlight_icon: true,
            mission_enabled: true,
            mission_key: 2,
            mission_minimized: true,
            mission_icon: true,
            // Os desenhos podem não estar junto do programa.
            cursor_enabled: exe_dir().join("cursores").is_dir(),
            cursor_size: 0,
            wall_enabled: false,
            wall_kind: 0,
            wall_video: String::new(),
            wall_html: String::new(),
            wall_html_name: String::new(),
            wall_cover: true,
            wall_battery: true,
            wall_limit: true,
            control_enabled: true,
            pins: None,
        }
    }
}

impl Config {
    /// Arquivo do papel de parede no tipo escolhido; vazio se ainda não há um.
    pub fn wall_file(&self) -> &str {
        if self.wall_kind == 1 { &self.wall_html } else { &self.wall_video }
    }

    /// Há alguma modificação ligada? Sem nenhuma, o programa não precisa ficar aberto.
    pub fn anything_on(&self) -> bool {
        self.dock_enabled || self.bar_enabled || self.buttons_enabled || self.spotlight_enabled || self.mission_enabled || self.cursor_enabled || self.genie_enabled || self.wall_enabled
    }

    /// Impede que valores editados à mão no arquivo quebrem o layout.
    fn sanitize(&mut self) {
        fn fix(v: &mut f32, lo: f32, hi: f32, def: f32) {
            *v = if v.is_finite() { v.clamp(lo, hi) } else { def };
        }
        fix(&mut self.icon_size, 28.0, 96.0, 52.0);
        fix(&mut self.spacing, 0.0, 24.0, 6.0);
        fix(&mut self.zoom, 1.0, 2.5, 1.7);
        fix(&mut self.zoom_range, 1.0, 5.0, 2.6);
        fix(&mut self.opacity, 0.0, 100.0, 35.0);
        fix(&mut self.radius, 0.0, 40.0, 20.0);
        fix(&mut self.margin, 0.0, 30.0, 6.0);
        fix(&mut self.bar_opacity, 0.0, 100.0, 45.0);
        self.theme = self.theme.min(2);
        self.spotlight_key = self.spotlight_key.min(2);
        self.mission_key = self.mission_key.min(2);
        self.cursor_size = self.cursor_size.min(2);
        self.wall_kind = self.wall_kind.min(1);
    }
}

thread_local! {
    static CFG: RefCell<Config> = RefCell::new(Config::default());
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn icons_dir() -> PathBuf {
    exe_dir().join("icones")
}

/// Onde a escolha do papel de parede animado começa.
pub fn wallpapers_dir() -> PathBuf {
    exe_dir().join("wallpapers")
}

fn file() -> PathBuf {
    exe_dir().join("config.toml")
}

pub fn load() {
    let mut cfg = match std::fs::read_to_string(file()) {
        Ok(text) => match toml::from_str::<Config>(&text) {
            Ok(c) => c,
            Err(_) => {
                // Guarda o arquivo com erro em vez de sobrescrevê-lo.
                let _ = std::fs::copy(file(), exe_dir().join("config.invalido.toml"));
                Config::default()
            }
        },
        Err(_) => Config::default(),
    };
    cfg.sanitize();
    CFG.with(|c| *c.borrow_mut() = cfg);
}

pub fn save() {
    let text = toml::to_string_pretty(&get()).unwrap_or_default();
    let tmp = exe_dir().join("config.toml.tmp");
    if !text.is_empty() && std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, file());
    }
}

pub fn get() -> Config {
    CFG.with(|c| c.borrow().clone())
}

pub fn update<R>(f: impl FnOnce(&mut Config) -> R) -> R {
    CFG.with(|c| f(&mut c.borrow_mut()))
}
