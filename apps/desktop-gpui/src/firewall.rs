//! Firewall configuration is an explicit action of this client. Only the
//! short-lived settings dialog runs elevated, before the tray mutex or service.
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::{ffi::OsStringExt, process::CommandExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_CANCELLED},
    System::{
        SystemInformation::GetSystemDirectoryW,
        Threading::{CREATE_NO_WINDOW, INFINITE, WaitForSingleObject},
    },
    UI::{
        Shell::{
            SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            ShellExecuteExW,
        },
        WindowsAndMessaging::{MB_ICONWARNING, MessageBoxW, SW_SHOWNORMAL},
    },
};
use windows::core::{HSTRING, PCWSTR, w};

const SCRIPT: &str = include_str!("../../../tools/windows/setup-firewall.ps1");

fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: the Windows API writes at most the slice length.
    let count = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if count == 0 || count >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..count])))
}

pub fn warn() {
    // SAFETY: both literals are static null-terminated UTF-16.
    unsafe {
        MessageBoxW(
            None,
            w!("无法打开接收配置。请检查系统权限和 Windows PowerShell 是否可用。"),
            w!("MiConnectLite · 局域网接收"),
            MB_ICONWARNING,
        );
    }
}

/// Run on a worker thread so the panel stays responsive during UAC.
pub fn open() -> io::Result<()> {
    let exe = HSTRING::from(std::env::current_exe()?.as_os_str());
    let dir = HSTRING::from(system_directory()?.as_os_str());
    let mut request = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: w!("--configure-lan"),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: all strings live through the synchronous shell call. The returned
    // process handle is ours to close, including when the wait fails.
    unsafe {
        if let Err(error) = ShellExecuteExW(&mut request) {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(());
            }
            return Err(io::Error::other(error));
        }
        if !request.hProcess.is_invalid() {
            WaitForSingleObject(request.hProcess, INFINITE);
            let _ = CloseHandle(request.hProcess);
        }
    }
    Ok(())
}

/// The privileged entry point accepts no target path and never reads a script
/// from the install directory. The embedded dialog asks before changing rules.
pub fn configure() -> io::Result<()> {
    let dir = system_directory()?;
    let mut process = Command::new(dir.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .current_dir(dir)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-STA", "-Command",
               "[Console]::InputEncoding=[Text.Encoding]::UTF8; & ([scriptblock]::Create([Console]::In.ReadToEnd())) -Client $env:MCL_LAN_CLIENT"])
        .env("MCL_LAN_CLIENT", std::env::current_exe()?)
        .stdin(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()?;
    let sent = process
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing stdin"))?
        .write_all(SCRIPT.trim_start_matches('\u{feff}').as_bytes());
    let status = process.wait()?;
    sent?;
    if !status.success() {
        std::process::exit(1);
    }
    Ok(())
}
