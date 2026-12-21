//! Explorer "Send to phone" activation. Only stage files; transmission always
//! requires an explicit choice in the resident application's UI.
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, WPARAM},
        System::{
            DataExchange::COPYDATASTRUCT,
            Threading::{
                OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MB_ICONWARNING,
            MessageBoxW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA,
        },
    },
    core::{PWSTR, w},
};

const ACTION: usize = 0x4D434C31;
const MAX_BYTES: usize = 256 * 1024;
const BATCH_DELAY: Duration = Duration::from_millis(450);

pub fn arguments(args: impl IntoIterator<Item = OsString>) -> Option<Vec<PathBuf>> {
    let mut args = args.into_iter().skip(1);
    if args.next()? != "--send-to" {
        return None;
    }
    Some(
        args.map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect(),
    )
}

fn encode(paths: &[PathBuf]) -> Vec<u16> {
    paths
        .iter()
        .flat_map(|p| p.as_os_str().encode_wide().chain([0]))
        .collect()
}

fn decode(data: &[u16]) -> Option<Vec<PathBuf>> {
    let parts = data.strip_suffix(&[0])?;
    let mut paths = Vec::new();
    for item in parts.split(|c| *c == 0) {
        let path = PathBuf::from(OsString::from_wide(item));
        if !path.is_absolute() || paths.len() >= 4096 {
            return None;
        }
        paths.push(path);
    }
    Some(paths)
}

pub(crate) fn window_process(hwnd: HWND) -> Option<(u32, PathBuf)> {
    let mut pid = 0;
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: the HWND is resolved by Windows and the query receives a writable
    // buffer of len UTF-16 units. The process handle is owned only in this scope.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        result.ok()?;
    }
    let actual = PathBuf::from(OsString::from_wide(&buf[..len as usize]));
    Some((pid, actual))
}

fn same_binary(hwnd: HWND, exe: &Path) -> Option<u32> {
    let (pid, actual) = window_process(hwnd)?;
    (actual == exe).then_some(pid)
}

/// Wait for a cold-started instance to create its tray window before forwarding.
pub fn forward(paths: &[PathBuf]) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let data = encode(paths);
    let bytes = std::mem::size_of_val(data.as_slice());
    if bytes == 0 || bytes > MAX_BYTES {
        return false;
    }
    let packet = COPYDATASTRUCT {
        dwData: ACTION,
        cbData: bytes as u32,
        lpData: data.as_ptr().cast_mut().cast(),
    };
    for _ in 0..80 {
        // SAFETY: WM_COPYDATA is synchronous. Windows marshals the buffer and
        // the packet, which are both alive until SendMessageTimeoutW returns.
        unsafe {
            if let Ok(hwnd) = FindWindowW(w!("MclTrayHost"), w!("MclTrayHost")) {
                let Some(pid) = same_binary(hwnd, &exe) else {
                    return false;
                };
                let _ = AllowSetForegroundWindow(pid);
                let mut ack = 0;
                let result = SendMessageTimeoutW(
                    hwnd,
                    WM_COPYDATA,
                    WPARAM(0),
                    LPARAM(std::ptr::from_ref(&packet) as isize),
                    SMTO_ABORTIFHUNG,
                    3000,
                    Some(&mut ack),
                );
                return result.0 != 0 && ack == ACTION;
            }
        }
        std::thread::sleep(Duration::from_millis(75));
    }
    false
}

pub fn unavailable() {
    // SAFETY: both null-terminated literals are valid for the duration of the dialog.
    unsafe {
        MessageBoxW(
            None,
            w!("无法将所选文件交给多设备版。请退出其他版本的 MiConnectLite，再从资源管理器重试。"),
            w!("发送到手机"),
            MB_ICONWARNING,
        );
    }
}

/// # Safety
/// Only call with the lParam of a system-marshalled WM_COPYDATA message.
pub unsafe fn receive(param: LPARAM) -> isize {
    // SAFETY: the OS guarantees this structure for the duration of the message.
    let Some(packet) = (unsafe { (param.0 as *const COPYDATASTRUCT).as_ref() }) else {
        return 0;
    };
    let len = packet.cbData as usize;
    if packet.dwData != ACTION
        || !(2..=MAX_BYTES).contains(&len)
        || !len.is_multiple_of(2)
        || packet.lpData.is_null()
        || !packet.lpData.cast::<u16>().is_aligned()
    {
        return 0;
    }
    // SAFETY: read only the marshalled bytes and copy all paths before returning.
    let data = unsafe { std::slice::from_raw_parts(packet.lpData.cast::<u16>(), len / 2) };
    if let Some(paths) = decode(data)
        && enqueue(paths)
    {
        return ACTION as isize;
    }
    0
}

// Explorer may launch one process per file for a classic shell verb. Gather a
// short burst into one selection. The SendTo shortcut passes one argument list.
#[derive(Default)]
struct Inbox {
    paths: Vec<PathBuf>,
    last: Option<Instant>,
    working: bool,
    ready: Option<Vec<PathBuf>>,
}
static INBOX: Mutex<Inbox> = Mutex::new(Inbox {
    paths: Vec::new(),
    last: None,
    working: false,
    ready: None,
});

pub fn enqueue(paths: Vec<PathBuf>) -> bool {
    let Ok(mut inbox) = INBOX.lock() else {
        return false;
    };
    if paths.is_empty() || inbox.paths.len() + paths.len() > 4096 {
        return false;
    }
    inbox.ready = None;
    inbox.paths.extend(paths);
    inbox.last = Some(Instant::now());
    if !inbox.working {
        inbox.working = true;
        if std::thread::Builder::new()
            .name("explorer-files".into())
            .spawn(prepare)
            .is_err()
        {
            *inbox = Inbox::default();
            return false;
        }
    }
    true
}

fn prepare() {
    loop {
        let Ok(mut inbox) = INBOX.lock() else { return };
        let delay = BATCH_DELAY.saturating_sub(inbox.last.map_or(BATCH_DELAY, |t| t.elapsed()));
        if !delay.is_zero() {
            drop(inbox);
            std::thread::sleep(delay);
            continue;
        }
        let paths = std::mem::take(&mut inbox.paths);
        drop(inbox);
        let files = mc_daemon::native_send::expand_send_paths(&paths);
        let Ok(mut inbox) = INBOX.lock() else { return };
        if inbox.paths.is_empty() {
            inbox.ready = Some(files);
            inbox.working = false;
            return;
        }
        // A newer selection supersedes an older, still-expanding folder.
    }
}

pub fn take_ready() -> Option<Vec<PathBuf>> {
    INBOX.lock().ok()?.ready.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_preserves_spaces_unicode_and_multiple_paths() {
        let a = r"C:\照片 1\中文 & A.jpg";
        let b = r"D:\工作\📱.txt";
        let files = arguments(["mcl", "--send-to", a, b].map(OsString::from)).unwrap();
        assert_eq!(files, [PathBuf::from(a), PathBuf::from(b)]);
        assert_eq!(decode(&encode(&files)).unwrap(), files);
        assert!(arguments(["mcl", "--screenshot", a].map(OsString::from)).is_none());
        assert!(decode(&encode(&["relative.txt".into()])).is_none());
        assert!(decode(&[1, 2]).is_none());
        assert!(decode(&[0]).is_none());
    }
}
