//! Thin Win32 helpers: registry, process list, shell, single-instance guard.

use crate::theme;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// NUL-terminated UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

// ---- registry (HKCU) --------------------------------------------------------------------------

fn reg_get(subkey: &str, name: &str, flags: u32) -> Option<Vec<u8>> {
    let subkey = wide(subkey);
    let name = wide(name);
    let mut size: u32 = 0;
    // SAFETY: all pointers are valid for the duration of the calls; the second call gets a buffer of the
    // size reported by the first.
    unsafe {
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            flags,
            null_mut(),
            null_mut(),
            &mut size,
        );
        if r != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            flags,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        );
        if r != ERROR_SUCCESS {
            return None;
        }
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn reg_string(subkey: &str, name: &str) -> Option<String> {
    let bytes = reg_get(subkey, name, RRF_RT_REG_SZ)?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    Some(from_wide(&units))
}

fn reg_dword(subkey: &str, name: &str) -> Option<u32> {
    let bytes = reg_get(subkey, name, RRF_RT_REG_DWORD)?;
    Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
}

/// `Steam` install folder from the registry (`HKCU\Software\Valve\Steam\SteamPath`).
pub fn steam_path_from_registry() -> Option<String> {
    let p = reg_string(r"Software\Valve\Steam", "SteamPath")?;
    let p = p.replace('/', "\\");
    (!p.trim().is_empty()).then_some(p)
}

// ---- run at login -----------------------------------------------------------------------------

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Steamy Injector";

pub fn run_at_login() -> bool {
    reg_string(RUN_KEY, RUN_VALUE).is_some()
}

pub fn set_run_at_login(enable: bool) {
    let key = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    // SAFETY: valid NUL-terminated buffers; sizes are in bytes as the API expects.
    unsafe {
        if enable {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            let data = wide(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            );
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

// ---- theme ------------------------------------------------------------------------------------

pub struct SystemTheme {
    pub dark: bool,
    pub accents: [String; 7],
}

pub fn system_theme() -> SystemTheme {
    let dark = reg_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    ) == Some(0);
    let accents = reg_get(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent",
        "AccentPalette",
        RRF_RT_REG_BINARY,
    )
    .and_then(|p| theme::accents_from_palette(&p))
    .unwrap_or_else(theme::default_accents);
    SystemTheme { dark, accents }
}

// ---- processes --------------------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
pub struct SteamProcs {
    /// Process id of `steam.exe`.
    pub steam: Option<u32>,
    /// At least one `steamwebhelper.exe` is running.
    pub webhelper: bool,
}

fn exe_eq(buf: &[u16], name: &[u8]) -> bool {
    buf.get(name.len()) == Some(&0)
        && buf
            .iter()
            .zip(name)
            .all(|(&w, b)| w <= 127 && (w as u8).eq_ignore_ascii_case(b))
}

pub fn steam_procs() -> SteamProcs {
    let mut out = SteamProcs::default();
    // SAFETY: standard ToolHelp snapshot walk; the entry struct is zeroed with dwSize set as required.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry) != 0;
        while ok {
            if exe_eq(&entry.szExeFile, b"steam.exe") {
                out.steam = Some(entry.th32ProcessID);
            } else if exe_eq(&entry.szExeFile, b"steamwebhelper.exe") {
                out.webhelper = true;
            }
            if out.steam.is_some() && out.webhelper {
                break;
            }
            ok = Process32NextW(snap, &mut entry) != 0;
        }
        CloseHandle(snap);
    }
    out
}

fn process_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: query-only handle, sized writable UTF-16 buffer, handle closed on both paths.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        (ok != 0).then(|| PathBuf::from(from_wide(&buf[..len as usize])))
    }
}

/// Check the server half of this exact loopback connection, including our
/// ephemeral port. A listener check alone would race with a port rebind.
fn peer_pid(stream: &TcpStream) -> Option<u32> {
    let server = stream.peer_addr().ok()?;
    let client = stream.local_addr().ok()?;
    if !server.ip().is_loopback() || !client.ip().is_loopback() {
        return None;
    }
    let family = if server.is_ipv4() { AF_INET } else { AF_INET6 };
    let mut words = vec![0u32; 4096];
    for _ in 0..3 {
        let mut size = (words.len() * 4) as u32;
        // SAFETY: DWORD-aligned storage, size supplied in bytes. Retry if the table grew.
        let code = unsafe {
            GetExtendedTcpTable(
                words.as_mut_ptr().cast(),
                &mut size,
                0,
                family.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if code == ERROR_INSUFFICIENT_BUFFER {
            words.resize((size as usize).div_ceil(4), 0);
            continue;
        }
        if code != ERROR_SUCCESS {
            return None;
        }
        let matches = |state: u32, local: u32, remote: u32| {
            state == MIB_TCP_STATE_ESTAB as u32
                && u16::from_be(local as u16) == server.port()
                && u16::from_be(remote as u16) == client.port()
        };
        // The table starts with a DWORD count followed by DWORD-aligned rows.
        // SAFETY: both repr(C) row types contain only integers. Bound the
        // row count by the backing slice before reinterpreting its contents.
        macro_rules! rows {
            ($row:ty) => {{
                let n = words[0] as usize;
                let data = words.get(1..1 + n * (size_of::<$row>() / 4))?;
                unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<$row>(), n) }
            }};
        }
        return match (server, client) {
            (SocketAddr::V4(s), SocketAddr::V4(c)) => rows!(MIB_TCPROW_OWNER_PID)
                .iter()
                .find(|r| {
                    matches(r.dwState, r.dwLocalPort, r.dwRemotePort)
                        && r.dwLocalAddr.to_ne_bytes() == s.ip().octets()
                        && r.dwRemoteAddr.to_ne_bytes() == c.ip().octets()
                })
                .map(|r| r.dwOwningPid),
            (SocketAddr::V6(s), SocketAddr::V6(c)) => rows!(MIB_TCP6ROW_OWNER_PID)
                .iter()
                .find(|r| {
                    matches(r.dwState, r.dwLocalPort, r.dwRemotePort)
                        && r.ucLocalAddr == s.ip().octets()
                        && r.ucRemoteAddr == c.ip().octets()
                })
                .map(|r| r.dwOwningPid),
            _ => None,
        };
    }
    None
}

pub fn is_steam_process(pid: u32, install: &std::path::Path) -> bool {
    process_path(pid).is_some_and(|path| {
        path.as_os_str()
            .eq_ignore_ascii_case(install.join("steam.exe").as_os_str())
    })
}

pub fn steam_peer(stream: &TcpStream, steam_pid: u32, install: &std::path::Path) -> bool {
    let Some(pid) = peer_pid(stream) else {
        return false;
    };
    if !is_steam_process(steam_pid, install) {
        return false;
    }
    if pid == steam_pid {
        return true;
    }
    let Some(helper) = process_path(pid) else {
        return false;
    };
    let bin = install.join("bin");
    helper
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("steamwebhelper.exe"))
        && helper
            .ancestors()
            .any(|p| p.as_os_str().eq_ignore_ascii_case(bin.as_os_str()))
}

/// True if another Steamy Injector instance already holds the named mutex. The handle is kept for the process lifetime.
pub fn already_running() -> bool {
    let name = wide("Local\\SteamyInjector.SingleInstance");
    // SAFETY: valid NUL-terminated name, no security attributes.
    unsafe {
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        !handle.is_null() && GetLastError() == ERROR_ALREADY_EXISTS
    }
}

// ---- shell ------------------------------------------------------------------------------------

pub fn choose_folder(owner: windows_sys::Win32::Foundation::HWND, title: &str) -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
        SHGetPathFromIDListEx,
    };
    let title = wide(title);
    let mut display = [0u16; 260];
    let mut path = vec![0u16; 32768];
    let info = BROWSEINFOW {
        hwndOwner: owner,
        pszDisplayName: display.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
        ..Default::default()
    };
    // SAFETY: the UI thread owns the dialog and buffers. Balance every successful
    // COM initialization and free the shell's item list even on conversion failure.
    unsafe {
        if CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return None;
        }
        let item = SHBrowseForFolderW(&info);
        let ok = !item.is_null()
            && SHGetPathFromIDListEx(item, path.as_mut_ptr(), path.len() as u32, 0) != 0;
        CoTaskMemFree(item.cast());
        CoUninitialize();
        ok.then(|| PathBuf::from(from_wide(&path)))
    }
}

/// Opens a file or folder with its default handler.
pub fn open(path: &str) {
    let verb = wide("open");
    let path = wide(path);
    // SAFETY: valid NUL-terminated strings; null parent window / parameters / directory.
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Parse the user's extra arguments with Windows quoting rules. A dummy
/// executable keeps the special handling of argv[0] away from the first flag.
pub fn split_args(args: &str) -> Option<Vec<String>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    if args.contains('\0') {
        return None;
    }
    let cmd = wide(&format!("steam.exe {args}"));
    let mut count = 0;
    // SAFETY: cmd is NUL terminated. CommandLineToArgvW returns count
    // pointers to terminated strings in one allocation owned by LocalFree.
    unsafe {
        let argv = CommandLineToArgvW(cmd.as_ptr(), &mut count);
        if argv.is_null() {
            return None;
        }
        let mut out = Vec::new();
        for i in 1..count {
            let p = *argv.add(i as usize);
            let mut len = 0;
            while *p.add(len) != 0 {
                len += 1;
            }
            out.push(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
        }
        LocalFree(argv.cast());
        Some(out)
    }
}

/// `CREATE_NO_WINDOW` for helper processes such as PowerShell.
pub fn hide_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Command line of a process, via PowerShell/CIM (only used on the rare "port is closed" path).
pub fn process_command_line(pid: u32) -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: buffer size is supplied in UTF-16 units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    let exe = PathBuf::from(from_wide(&buf[..n])).join(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine"),
    ]);
    hide_window(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_server_on_both_loopback_families() {
        for addr in ["127.0.0.1:0", "[::1]:0"] {
            let listener = std::net::TcpListener::bind(addr).unwrap();
            let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (_peer, _) = listener.accept().unwrap();
            assert_eq!(peer_pid(&stream), Some(std::process::id()));
            assert!(!steam_peer(
                &stream,
                std::process::id(),
                std::path::Path::new("C:\\Steam")
            ));
        }
    }

    #[test]
    fn process_names_require_an_exact_match() {
        assert!(exe_eq(&wide("StEam.exe"), b"steam.exe"));
        assert!(!exe_eq(&wide("Steam.exe.bak"), b"steam.exe"));
        assert!(!exe_eq(&wide("steam"), b"steam.exe"));
    }
}
