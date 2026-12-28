//! Início junto com o Windows.
//!
//! O modo comum usa a chave Run do usuário, que o Windows processa devagar, um programa por vez. O
//! prioritário usa uma tarefa agendada, disparada no login. Só a criação e a remoção dela pedem
//! administrador; a dock abre sem privilégios, como sempre.
use crate::config::Config;
use crate::util::{set_autostart, w};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::core::{w as wide, BSTR, PCWSTR, VARIANT};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const TASK: &str = "MacDock";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Off,
    Normal,
    First,
}

pub fn mode(c: &Config) -> Mode {
    match (c.start_with_windows, c.start_first) {
        (false, _) => Mode::Off,
        (true, false) => Mode::Normal,
        (true, true) => Mode::First,
    }
}

pub enum Fail {
    /// A pessoa recusou o pedido de administrador.
    Refused,
    Error,
}

/// Troca o modo de início. Em caso de falha, o anterior continua valendo.
pub fn change(owner: HWND, from: Mode, to: Mode) -> Result<(), Fail> {
    if from == to {
        return Ok(());
    }
    if to == Mode::First {
        create(owner)?;
    } else if from == Mode::First && exists() {
        admin(owner, &format!("/delete /tn \"{TASK}\" /f"))?;
    }
    // Os dois juntos abririam o programa duas vezes.
    if set_autostart(to == Mode::Normal) {
        Ok(())
    } else {
        Err(Fail::Error)
    }
}

/// A tarefa ainda existe? Pode ter sido apagada por fora; na dúvida, diz que sim.
fn exists() -> bool {
    let find = || unsafe {
        let s: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_ALL)?;
        let none = VARIANT::default();
        s.Connect(&none, &none, &none, &none)?;
        s.GetFolder(&BSTR::from("\\"))?.GetTask(&BSTR::from(TASK))
    };
    !matches!(find(), Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult())
}

/// Depois de abrir, a dock volta à prioridade comum para não disputar com os outros programas.
pub fn relax() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Sem atraso, com prioridade alta e também na bateria, que por padrão impediria a tarefa.
fn xml(user: &str, exe: &str) -> String {
    let (user, exe) = (escape(user), escape(exe));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>1</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command></Exec></Actions>
</Task>
"#
    )
}

fn create(owner: HWND) -> Result<(), Fail> {
    let exe = std::env::current_exe().map_err(|_| Fail::Error)?;
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    let file = std::env::temp_dir().join(format!("mac-dock-{}.xml", std::process::id()));
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(xml(&user, &exe.to_string_lossy()).encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(&file, &bytes).map_err(|_| Fail::Error)?;
    // Aberto só para leitura até o fim: ninguém troca o conteúdo enquanto o administrador é pedido.
    let lock = std::fs::OpenOptions::new().read(true).share_mode(1).open(&file).map_err(|_| Fail::Error)?;
    let r = if std::fs::read(&file).is_ok_and(|b| b == bytes) {
        admin(owner, &format!("/create /tn \"{TASK}\" /xml \"{}\" /f", file.display()))
    } else {
        Err(Fail::Error)
    };
    drop(lock);
    let _ = std::fs::remove_file(&file);
    r
}

/// Roda o `schtasks` do próprio Windows como administrador e espera o resultado.
fn admin(owner: HWND, args: &str) -> Result<(), Fail> {
    unsafe {
        let mut dir = [0u16; 260];
        let n = GetSystemDirectoryW(Some(&mut dir)) as usize;
        let exe = PathBuf::from(std::ffi::OsString::from_wide(&dir[..n.min(260)])).join("schtasks.exe");
        let (exe, args) = (w(&exe.to_string_lossy()), w(args));
        let mut i = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
            hwnd: owner,
            lpVerb: wide!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut i) {
            return Err(if e.code() == ERROR_CANCELLED.to_hresult() { Fail::Refused } else { Fail::Error });
        }
        let mut code = 1;
        if WaitForSingleObject(i.hProcess, 15000) == WAIT_OBJECT_0 {
            let _ = GetExitCodeProcess(i.hProcess, &mut code);
        }
        let _ = CloseHandle(i.hProcess);
        if code == 0 { Ok(()) } else { Err(Fail::Error) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        let c = |a, b| Config { start_with_windows: a, start_first: b, ..Default::default() };
        assert_eq!(mode(&c(false, true)), Mode::Off);
        assert_eq!(mode(&c(true, false)), Mode::Normal);
        assert_eq!(mode(&c(true, true)), Mode::First);
    }

    #[test]
    fn task_file_escapes_paths() {
        let x = xml("PC\\Zé", "C:\\a & b\\<x>.exe");
        if let Ok(f) = std::env::var("MACDOCK_XML") {
            let exe = std::env::var("MACDOCK_EXE").unwrap();
            let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap(), std::env::var("USERNAME").unwrap());
            std::fs::write(f, xml(&user, &exe)).unwrap();
        }
        assert!(x.contains("<Command>C:\\a &amp; b\\&lt;x&gt;.exe</Command>") && x.contains("PC\\Zé"));
    }
}
