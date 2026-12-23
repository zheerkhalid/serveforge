//! Thin wrappers over Windows: strings, DPAPI, elevation, opening things,
//! processes (alive, path, memory, CPU, end) and who listens on a port.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL, HWND};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// `CREATE_NO_WINDOW`: child console programs get no window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// `CREATE_NEW_PROCESS_GROUP`.
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// `DETACHED_PROCESS`.
pub const DETACHED_PROCESS: u32 = 0x0000_0008;

/// A command that runs without flashing a console window.
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = std::process::Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

// --------------------------------------------------------------------------------------
// Paths for programs that only understand the ANSI code page.
// --------------------------------------------------------------------------------------

/// The 8.3 short form of an existing path, if Windows keeps one.
pub fn short_path(path: &Path) -> Option<PathBuf> {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let w = wide(&path.to_string_lossy());
    // SAFETY: a NUL-terminated input and an output buffer of the stated size.
    unsafe {
        let n = GetShortPathNameW(PCWSTR(w.as_ptr()), None);
        if n == 0 {
            return None;
        }
        let mut buf = vec![0u16; n as usize + 1];
        let m = GetShortPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf));
        (m > 0 && (m as usize) < buf.len()).then(|| PathBuf::from(from_wide(&buf)))
    }
}

/// A form of `dir` (an existing folder) made only of ASCII characters, for
/// programs that open files with the ANSI code page: PHP loads its extensions
/// that way, so `extension_dir` under a folder named in Kurdish or Arabic
/// fails. Tries the folder itself, its 8.3 short name, then a directory
/// junction named `name` inside `links` (an ASCII folder the caller owns).
pub fn ascii_dir(dir: &Path, links: &Path, name: &str) -> Option<PathBuf> {
    let ascii = |p: &Path| p.to_string_lossy().is_ascii();
    if ascii(dir) {
        return Some(dir.to_path_buf());
    }
    if let Some(s) = short_path(dir).filter(|s| ascii(s)) {
        return Some(s);
    }
    if !ascii(links) || !dir.is_dir() {
        return None;
    }
    let link = links.join(name);
    if std::fs::read_link(&link).map(|t| t == dir).unwrap_or(false) && link.is_dir() {
        return Some(link);
    }
    // A stale junction (or leftover) of our own: remove the link only, never
    // what it points to (remove_dir on a junction removes just the junction).
    if link.exists() || std::fs::symlink_metadata(&link).is_ok() {
        std::fs::remove_dir(&link).ok()?;
    }
    std::fs::create_dir_all(links).ok()?;
    let ok = hidden_command("cmd.exe")
        .arg("/d")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    (ok && link.is_dir()).then_some(link)
}

// --------------------------------------------------------------------------------------
// DPAPI: secrets are encrypted for the current Windows user.
// --------------------------------------------------------------------------------------

/// Encrypts bytes so that only the current Windows user on this PC can read them.
pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input points to `data`, which outlives the call; the output
    // buffer is allocated by Windows and freed with LocalFree.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("Windows could not protect the data: {e}"))?;
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut c_void));
        Ok(out)
    }
}

/// Decrypts bytes made by [`protect`] for the same Windows user.
pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("Windows could not unlock the data: {e}"))?;
        let out = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData as *mut c_void));
        Ok(out)
    }
}

/// A secret as stored in settings files: DPAPI-encrypted, then base64.
pub fn seal(secret: &str) -> Result<String, String> {
    use base64::Engine;
    if secret.is_empty() {
        return Ok(String::new());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(protect(secret.as_bytes())?))
}

/// The reverse of [`seal`]. An empty string stays empty.
pub fn unseal(sealed: &str) -> Result<String, String> {
    use base64::Engine;
    if sealed.is_empty() {
        return Ok(String::new());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(sealed.trim())
        .map_err(|_| "The stored secret is damaged.".to_string())?;
    String::from_utf8(unprotect(&bytes)?).map_err(|_| "The stored secret is damaged.".into())
}

/// Random bytes from the operating system.
pub fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    let _ = getrandom::getrandom(&mut v);
    v
}

/// A random string of letters and digits.
pub fn random_token(n: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789";
    random_bytes(n)
        .into_iter()
        .map(|b| ALPHABET[b as usize % ALPHABET.len()] as char)
        .collect()
}

// --------------------------------------------------------------------------------------
// Elevation and the shell
// --------------------------------------------------------------------------------------

/// Is this process running with administrator rights?
pub fn is_elevated() -> bool {
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

fn shell_execute(verb: &str, file: &str, params: &str) -> Result<(), usize> {
    let (v, f, p) = (wide(verb), wide(file), wide(params));
    let r = unsafe {
        ShellExecuteW(
            HWND::default(),
            PCWSTR(v.as_ptr()),
            PCWSTR(f.as_ptr()),
            if params.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(p.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = r.0 as usize;
    if code > 32 {
        Ok(())
    } else {
        Err(code)
    }
}

/// Opens a web address or a file with its default program.
pub fn open_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("There is nothing to open.".into());
    }
    shell_execute("open", url, "")
        .map_err(|code| format!("Windows could not open \"{url}\" (code {code})."))
}

/// Opens a folder in File Explorer.
pub fn open_folder(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("The folder {} does not exist yet.", path.display()));
    }
    shell_execute("open", &path.to_string_lossy(), "")
        .map_err(|code| format!("Windows could not open the folder (code {code})."))
}

/// Opens a file in Notepad (or the program the user picked in the settings).
pub fn open_in_editor(editor: &str, path: &Path) -> Result<(), String> {
    let editor = if editor.trim().is_empty() {
        "notepad.exe"
    } else {
        editor.trim()
    };
    std::process::Command::new(editor)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start the editor \"{editor}\": {e}"))
}

/// Starts a program elevated (UAC prompt), waits for it and returns its exit code.
pub fn run_elevated_and_wait(exe: &str, params: &str, timeout_ms: u32) -> Result<u32, String> {
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let (verb, file, args) = (wide("runas"), wide(exe), wide(params));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code().0 as u32 == 0x8007_04C7 {
                "The administrator prompt was declined.".to_string()
            } else {
                format!("Could not start the administrator helper: {e}")
            }
        })?;
        if info.hProcess.is_invalid() {
            return Err("Could not start the administrator helper.".into());
        }
        WaitForSingleObject(info.hProcess, timeout_ms);
        let mut code = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        if ok && code == 259 {
            Err("The administrator helper did not finish in time.".into())
        } else if ok {
            Ok(code)
        } else {
            Err("Could not read the result of the administrator helper.".into())
        }
    }
}

/// Lets a windowed program print to the console it was started from.
pub fn attach_console() {
    use windows::core::w;
    use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    unsafe {
        let missing = |which| match GetStdHandle(which) {
            Ok(h) => h.is_invalid() || h.0.is_null(),
            Err(_) => true,
        };
        let (need_out, need_err) = (missing(STD_OUTPUT_HANDLE), missing(STD_ERROR_HANDLE));
        if !need_out && !need_err {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        if let Ok(con) = CreateFileW(
            w!("CONOUT$"),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        ) {
            if need_out {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, con);
            }
            if need_err {
                let _ = SetStdHandle(STD_ERROR_HANDLE, con);
            }
        }
    }
}

// --------------------------------------------------------------------------------------
// Processes
// --------------------------------------------------------------------------------------

/// Long-running services must not inherit ServeForge's own console or pipe
/// handles: a pipe would stay open until the service ends (a piped
/// `ServeForge.exe start | more` would never finish).
pub fn stop_std_handle_inheritance() {
    use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, HANDLE_FLAGS};
    use windows::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(h) = GetStdHandle(which) {
                if !h.is_invalid() && !h.0.is_null() {
                    let _ = SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
                }
            }
        }
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn open_process(pid: u32, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    use windows::Win32::System::Threading::OpenProcess;
    if pid == 0 {
        return None;
    }
    unsafe { OpenProcess(access, false, pid).ok().map(OwnedHandle) }
}

/// Is the process still running?
pub fn process_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let Some(h) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
        return false;
    };
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(h.0, &mut code).is_ok() && code == 259 }
}

/// The full path of a process's program file.
pub fn process_path(pid: u32) -> Option<PathBuf> {
    use windows::core::PWSTR;
    use windows::Win32::System::Threading::{
        QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// Memory (working set, bytes) and total CPU time (100 ns units) of a process.
pub fn process_usage(pid: u32) -> Option<(u64, u64)> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION};
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut mem = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe {
        GetProcessMemoryInfo(h.0, &mut mem, mem.cb).ok()?;
        GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u).ok()?;
    }
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Some((mem.WorkingSetSize as u64, ft(k) + ft(u)))
}

/// When a process started (100 ns units since 1601).
pub fn process_started(pid: u32) -> Option<u64> {
    use windows::Win32::System::Threading::{GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION};
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u).ok()? };
    Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
}

/// A process from the system snapshot.
#[derive(Clone, Debug)]
pub struct ProcEntry {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
}

/// Every running process (PID, parent PID, file name).
pub fn process_list() -> Vec<ProcEntry> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let snap = OwnedHandle(snap);
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap.0, &mut e).is_ok() {
            loop {
                out.push(ProcEntry {
                    pid: e.th32ProcessID,
                    parent: e.th32ParentProcessID,
                    name: from_wide(&e.szExeFile),
                });
                if Process32NextW(snap.0, &mut e).is_err() {
                    break;
                }
            }
        }
    }
    out
}

/// The PIDs of a process's descendants (children first-level and deeper).
/// Windows gives numbers of ended processes to new ones, so a program whose
/// long gone parent had this number looks like a child; a real child is
/// never older than its parent.
pub fn descendants(pid: u32, list: &[ProcEntry]) -> Vec<u32> {
    descendants_with(pid, list, &|parent, child| match (process_started(parent), process_started(child)) {
        (Some(p), Some(c)) => c >= p,
        _ => false,
    })
}

fn descendants_with(pid: u32, list: &[ProcEntry], real: &dyn Fn(u32, u32) -> bool) -> Vec<u32> {
    let mut out = Vec::new();
    let mut frontier = vec![pid];
    while let Some(p) = frontier.pop() {
        for e in list {
            if e.parent == p && e.pid != pid && !out.contains(&e.pid) && e.pid != 0 && real(p, e.pid) {
                out.push(e.pid);
                frontier.push(e.pid);
            }
        }
    }
    out
}

/// Ends one process. Callers only pass PIDs that ServeForge started itself.
pub fn terminate(pid: u32) -> Result<(), String> {
    use windows::Win32::System::Threading::{TerminateProcess, PROCESS_TERMINATE};
    if pid == 0 || pid == std::process::id() {
        return Err("Refusing to end this process.".into());
    }
    let h = open_process(pid, PROCESS_TERMINATE)
        .ok_or_else(|| format!("Could not open process {pid}."))?;
    unsafe { TerminateProcess(h.0, 1) }.map_err(|e| format!("Could not end process {pid}: {e}"))
}

/// Ends a process and everything it started (e.g. Apache's worker child).
pub fn terminate_tree(pid: u32) {
    let list = process_list();
    let kids = descendants(pid, &list);
    let _ = terminate(pid);
    for k in kids {
        let _ = terminate(k);
    }
}

/// Signals a named Windows event (Apache listens for `ap<PID>_shutdown` and `ap<PID>_restart`).
pub fn signal_event(name: &str) -> bool {
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    let n = wide(name);
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(n.as_ptr())) {
            Ok(h) => {
                let h = OwnedHandle(h);
                SetEvent(h.0).is_ok()
            }
            Err(_) => false,
        }
    }
}

// --------------------------------------------------------------------------------------
// Ports
// --------------------------------------------------------------------------------------

/// Who listens on a TCP port: (PID, local address).
pub fn tcp_listeners() -> Vec<(u16, u32, std::net::IpAddr)> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    let mut out = Vec::new();
    for family in [AF_INET.0 as u32, AF_INET6.0 as u32] {
        let mut size = 0u32;
        unsafe {
            let _ = GetExtendedTcpTable(None, &mut size, false, family, TCP_TABLE_OWNER_PID_LISTENER, 0);
        }
        if size == 0 {
            continue;
        }
        let mut buf = vec![0u8; size as usize + 1024];
        let mut size2 = buf.len() as u32;
        let r = unsafe {
            GetExtendedTcpTable(
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut size2,
                false,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if r != 0 {
            continue;
        }
        unsafe {
            if family == AF_INET.0 as u32 {
                let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
                for r in rows {
                    let port = u16::from_be(r.dwLocalPort as u16);
                    let ip = Ipv4Addr::from(u32::from_be(r.dwLocalAddr));
                    out.push((port, r.dwOwningPid, IpAddr::V4(ip)));
                }
            } else {
                let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
                let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
                for r in rows {
                    let port = u16::from_be(r.dwLocalPort as u16);
                    let ip = Ipv6Addr::from(r.ucLocalAddr);
                    out.push((port, r.dwOwningPid, IpAddr::V6(ip)));
                }
            }
        }
    }
    out
}

/// Which program listens on this TCP port, if any: (PID, program name).
pub fn port_owner(port: u16) -> Option<(u32, String)> {
    let pid = tcp_listeners().into_iter().find(|(p, _, _)| *p == port)?.1;
    let name = process_path(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .or_else(|| {
            process_list()
                .into_iter()
                .find(|e| e.pid == pid)
                .map(|e| e.name)
        })
        .unwrap_or_else(|| if pid == 4 { "System".into() } else { format!("PID {pid}") });
    Some((pid, name))
}

/// Can we bind this port on 127.0.0.1 right now? (A cheap free-port test.)
pub fn port_free(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
        && std::net::TcpListener::bind(("0.0.0.0", port)).is_ok()
}

/// The first free port from `from` upwards, skipping `avoid`.
pub fn next_free_port(from: u16, avoid: &[u16]) -> Option<u16> {
    (from.max(1024)..=65000).find(|p| !avoid.contains(p) && port_free(*p))
}

/// The IPv4 addresses of this PC's network adapters (for "share on the network").
pub fn lan_addresses() -> Vec<std::net::Ipv4Addr> {
    // Connecting a UDP socket sends nothing but picks the outgoing address.
    let mut out = Vec::new();
    if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if s.connect("192.0.2.1:9").is_ok() {
            if let Ok(std::net::SocketAddr::V4(a)) = s.local_addr() {
                if !a.ip().is_unspecified() && !a.ip().is_loopback() {
                    out.push(*a.ip());
                }
            }
        }
    }
    out
}

/// Is the Microsoft Visual C++ 2015-2022 runtime (x64) installed? Apache, PHP
/// and several databases need it.
pub fn vc_runtime_installed() -> bool {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    for key in [
        "SOFTWARE\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64",
        "SOFTWARE\\WOW6432Node\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64",
    ] {
        if let Ok(k) = hklm.open_subkey(key) {
            if k.get_value::<u32, _>("Installed").unwrap_or(0) == 1 {
                return true;
            }
        }
    }
    // Fall back to the DLL itself.
    let sys = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("System32");
    sys.join("vcruntime140.dll").exists() && sys.join("vcruntime140_1.dll").exists()
}

/// Unix time in seconds.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip() {
        let sealed = seal("s3cret pässword").unwrap();
        assert!(!sealed.contains("s3cret"));
        assert_eq!(unseal(&sealed).unwrap(), "s3cret pässword");
        assert_eq!(seal("").unwrap(), "");
        assert_eq!(unseal("").unwrap(), "");
        assert!(unseal("not base64 !!").is_err());
    }

    #[test]
    fn tree_walk() {
        let l = vec![
            ProcEntry { pid: 10, parent: 1, name: "a".into() },
            ProcEntry { pid: 11, parent: 10, name: "b".into() },
            ProcEntry { pid: 12, parent: 11, name: "c".into() },
            ProcEntry { pid: 13, parent: 2, name: "d".into() },
        ];
        let mut d = descendants_with(10, &l, &|_, _| true);
        d.sort();
        assert_eq!(d, vec![11, 12]);
        // 11 is older than 10: it only has the number of its long gone parent.
        assert!(descendants_with(10, &l, &|_, child| child != 11).is_empty());
    }

    #[test]
    fn real_children_are_found_and_older_programs_are_not() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "20", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (me, kid) = (std::process::id(), child.id());
        assert!(descendants(me, &process_list()).contains(&kid));
        // The same two processes the other way round.
        let fake = [ProcEntry { pid: me, parent: kid, name: "x".into() }];
        assert!(descendants(kid, &fake).is_empty());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn own_listener_is_found() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (pid, _) = port_owner(port).expect("owner");
        assert_eq!(pid, std::process::id());
        assert!(!port_free(port));
        assert!(process_alive(std::process::id()));
        assert!(process_path(std::process::id()).is_some());
        assert!(process_usage(std::process::id()).is_some());
    }

    #[test]
    fn ascii_dir_for_kurdish_folder_names() {
        let base = std::env::temp_dir().join(format!("sf-ascii-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("پڕۆژەی تاقی").join("ext");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("php_mysqli.dll"), "x").unwrap();
        let links = base.join("links");
        // ASCII stays as it is.
        let plain = base.join("links");
        assert_eq!(ascii_dir(&plain, &links, "x").as_deref(), Some(plain.as_path()));
        // Kurdish: an ASCII path that reaches the same files (8.3 name or junction).
        let a = ascii_dir(&real, &links, "php-8.4-test").expect("an ASCII path");
        assert!(a.to_string_lossy().is_ascii(), "{}", a.display());
        assert_eq!(std::fs::read(a.join("php_mysqli.dll")).unwrap(), b"x");
        // Asked again: the same answer, the target untouched.
        assert_eq!(ascii_dir(&real, &links, "php-8.4-test"), Some(a.clone()));
        // A junction can be forced (whatever the volume's 8.3 setting) and
        // removing it leaves the real folder alone.
        let link = links.join("forced");
        std::fs::create_dir_all(&links).unwrap();
        assert!(hidden_command("cmd.exe").args(["/d", "/c", "mklink", "/J"]).arg(&link).arg(&real).status().unwrap().success());
        std::fs::remove_dir(&link).unwrap();
        assert!(real.join("php_mysqli.dll").exists());
        if let Ok(t) = std::fs::read_link(links.join("php-8.4-test")) {
            assert_eq!(t, real);
            std::fs::remove_dir(links.join("php-8.4-test")).unwrap();
        }
        assert!(real.join("php_mysqli.dll").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tokens() {
        let t = random_token(24);
        assert_eq!(t.len(), 24);
        assert_ne!(t, random_token(24));
    }
}
