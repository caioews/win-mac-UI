//! Dados da barra superior: relógio, bateria, volume e rede.
//! Tudo chega por aviso do Windows; nada fica consultando o sistema em laço.
use std::sync::atomic::{AtomicU32, Ordering};
use windows::core::{implement, Result, PCWSTR};
use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Power::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_VOLUME: u32 = WM_APP + 20;
pub const WM_AUDIO_DEVICE: u32 = WM_APP + 21;
/// O Windows avisou que a rede mudou.
pub const WM_NET_CHANGED: u32 = WM_APP + 22;
/// A leitura da rede terminou; o resultado está em `network()`.
pub const WM_NET_READY: u32 = WM_APP + 23;

/// Janelas só podem ser guardadas entre threads como número.
fn post(hwnd: isize, msg: u32) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(0), LPARAM(0));
    }
}

// ------------------------------------------------------------------ relógio

/// Texto do relógio e quantos ms faltam para ele mudar.
pub fn clock(date: bool, seconds: bool) -> (String, u32) {
    const DAYS: [&str; 7] = ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."];
    const MONTHS: [&str; 12] = ["jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez."];
    let t = unsafe { GetLocalTime() };
    let mut s = String::new();
    if date {
        let day = DAYS[t.wDayOfWeek as usize % 7];
        let month = MONTHS[(t.wMonth as usize).clamp(1, 12) - 1];
        s = format!("{day} {} de {month}  ", t.wDay);
    }
    s += &format!("{:02}:{:02}", t.wHour, t.wMinute);
    let mut wait = 1000 - (t.wMilliseconds as u32).min(999);
    if seconds {
        s += &format!(":{:02}", t.wSecond);
    } else {
        wait += (59 - (t.wSecond as u32).min(59)) * 1000;
    }
    (s, wait + 15)
}

// ------------------------------------------------------------------ bateria

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Battery {
    pub percent: u8,
    pub plugged: bool,
}

/// None em computadores sem bateria.
pub fn battery() -> Option<Battery> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    // 128 = sem bateria; 255 = desconhecido.
    (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100)
        .then_some(Battery { percent: s.BatteryLifePercent, plugged: s.ACLineStatus == 1 })
}

// ------------------------------------------------------------------ volume

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Volume {
    pub level: f32,
    pub muted: bool,
}

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient)]
struct AudioEvents(isize);

impl IAudioEndpointVolumeCallback_Impl for AudioEvents_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        post(self.0, WM_VOLUME);
        Ok(())
    }
}

impl IMMNotificationClient_Impl for AudioEvents_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            post(self.0, WM_AUDIO_DEVICE);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

pub struct Audio {
    devices: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    on_volume: IAudioEndpointVolumeCallback,
    endpoint: Option<IAudioEndpointVolume>,
}

impl Audio {
    pub fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = AudioEvents(hwnd.0 as isize).into();
            let on_volume: IAudioEndpointVolumeCallback = AudioEvents(hwnd.0 as isize).into();
            devices.RegisterEndpointNotificationCallback(&client)?;
            let mut a = Self { devices, client, on_volume, endpoint: None };
            a.connect();
            Ok(a)
        }
    }

    /// Passa a acompanhar a saída de som padrão atual (fone, alto-falante, HDMI...).
    pub fn connect(&mut self) {
        self.disconnect();
        unsafe {
            self.endpoint = self
                .devices
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                .ok();
            if let Some(e) = &self.endpoint {
                let _ = e.RegisterControlChangeNotify(&self.on_volume);
            }
        }
    }

    fn disconnect(&mut self) {
        if let Some(e) = self.endpoint.take() {
            unsafe {
                let _ = e.UnregisterControlChangeNotify(&self.on_volume);
            }
        }
    }

    /// None quando não há saída de som.
    pub fn get(&self) -> Option<Volume> {
        let e = self.endpoint.as_ref()?;
        unsafe {
            Some(Volume { level: e.GetMasterVolumeLevelScalar().ok()?, muted: e.GetMute().ok()?.as_bool() })
        }
    }

    /// Ajusta o volume e, se estava mudo, volta a tocar.
    pub fn set(&self, level: f32) {
        if let Some(e) = &self.endpoint {
            unsafe {
                let _ = e.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
            }
            self.mute(false);
        }
    }

    pub fn mute(&self, on: bool) {
        if let Some(e) = &self.endpoint {
            unsafe {
                let _ = e.SetMute(on, std::ptr::null());
            }
        }
    }

    pub fn step(&self, delta: f32) {
        if let (Some(e), Some(v)) = (&self.endpoint, self.get()) {
            unsafe {
                let _ = e.SetMasterVolumeLevelScalar((v.level + delta).clamp(0.0, 1.0), std::ptr::null());
            }
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.disconnect();
        unsafe {
            let _ = self.devices.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

// ------------------------------------------------------------------ rede

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Network {
    Offline,
    /// 0 a 3 arcos; `internet` = falso quando conectado sem acesso.
    Wifi { bars: u8, internet: bool },
    Wired { internet: bool },
}

static NET: AtomicU32 = AtomicU32::new(0);

pub fn network() -> Network {
    let v = NET.load(Ordering::Relaxed);
    let internet = v & 0x100 != 0;
    match v & 0xf0 {
        0x10 => Network::Wifi { bars: (v & 0xf) as u8, internet },
        0x20 => Network::Wired { internet },
        _ => Network::Offline,
    }
}

fn read_network() -> Result<u32> {
    // Sem rede, o Windows devolve um perfil nulo, que aqui vira erro.
    let p = NetworkInformation::GetInternetConnectionProfile()?;
    let internet = p.GetNetworkConnectivityLevel()? == NetworkConnectivityLevel::InternetAccess;
    let flag = (internet as u32) << 8;
    if p.IsWlanConnectionProfile()? {
        let bars = p.GetSignalBars().and_then(|b| b.Value()).unwrap_or(5).min(5) as u32;
        // O Windows usa 0 a 5; o desenho tem 3 arcos.
        Ok(flag | 0x10 | (bars * 3).div_ceil(5))
    } else {
        Ok(flag | 0x20)
    }
}

/// Lê em segundo plano, pois a consulta pode demorar e travaria a animação da dock.
pub fn refresh_network(hwnd: HWND) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let v = read_network().unwrap_or(0);
        if NET.swap(v, Ordering::Relaxed) != v {
            post(h, WM_NET_READY);
        }
        unsafe { CoUninitialize() };
    });
}

/// Assinatura do aviso de mudança de rede; cancelada ao ser descartada.
pub struct NetWatch(windows::Foundation::EventRegistrationToken);

impl NetWatch {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let h = hwnd.0 as isize;
        NetworkInformation::NetworkStatusChanged(&NetworkStatusChangedEventHandler::new(move |_| {
            post(h, WM_NET_CHANGED);
            Ok(())
        }))
        .map(Self)
    }
}

impl Drop for NetWatch {
    fn drop(&mut self) {
        let _ = NetworkInformation::RemoveNetworkStatusChanged(self.0);
    }
}
