//! Start on login (per user, no administrator rights) and the optional
//! Windows-service registration of Apache, MariaDB and PostgreSQL.
//!
//! Both are offered, never forced. The system is reached through small
//! backends so that tests use fakes and never change this PC.

use std::path::Path;

pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const RUN_VALUE: &str = "ServeForge";

/// Where the "start on login" entry lives.
pub trait RunKey {
    fn get(&self) -> Option<String>;
    fn set(&mut self, command: &str) -> Result<(), String>;
    fn remove(&mut self) -> Result<(), String>;
}

/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ServeForge`.
pub struct RegistryRunKey;

impl RunKey for RegistryRunKey {
    fn get(&self) -> Option<String> {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        hkcu.open_subkey(RUN_KEY).ok()?.get_value::<String, _>(RUN_VALUE).ok()
    }
    fn set(&mut self, command: &str) -> Result<(), String> {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey(RUN_KEY)
            .map_err(|e| format!("Could not open the startup list: {e}"))?;
        key.set_value(RUN_VALUE, &command.to_string())
            .map_err(|e| format!("Could not add ServeForge to the startup list: {e}"))
    }
    fn remove(&mut self) -> Result<(), String> {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        match hkcu.open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_SET_VALUE) {
            Ok(k) => match k.delete_value(RUN_VALUE) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Could not remove ServeForge from the startup list: {e}")),
            },
            Err(_) => Ok(()),
        }
    }
}

/// An in-memory run key for tests and the demo.
#[derive(Default)]
pub struct FakeRunKey(pub Option<String>);

impl RunKey for FakeRunKey {
    fn get(&self) -> Option<String> {
        self.0.clone()
    }
    fn set(&mut self, command: &str) -> Result<(), String> {
        self.0 = Some(command.to_string());
        Ok(())
    }
    fn remove(&mut self) -> Result<(), String> {
        self.0 = None;
        Ok(())
    }
}

pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

pub fn is_enabled(key: &dyn RunKey, exe: &Path) -> bool {
    key.get()
        .map(|v| v.to_lowercase().contains(&exe.to_string_lossy().to_lowercase()))
        .unwrap_or(false)
}

pub fn set_enabled(key: &mut dyn RunKey, exe: &Path, on: bool) -> Result<(), String> {
    if on {
        key.set(&command_line(exe))
    } else {
        key.remove()
    }
}

// --------------------------------------------------------------------------------------
// Windows services (administrator)
// --------------------------------------------------------------------------------------

pub const SVC_APACHE: &str = "ServeForgeApache";
pub const SVC_MARIADB: &str = "ServeForgeMariaDB";
pub const SVC_POSTGRES: &str = "ServeForgePostgreSQL";

/// A quoted path for the elevated script. `"` cannot occur in Windows paths;
/// `%` must be doubled or cmd would expand it as a variable.
fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "").replace('%', "%%"))
}

/// The first lines of every elevated script: no echo, and UTF-8 so that paths
/// with Kurdish, Arabic or other non-ASCII letters reach the programs intact
/// (cmd reads a script in the console code page otherwise).
fn script_header() -> Vec<String> {
    vec!["@echo off".to_string(), "chcp 65001 >nul".into()]
}

/// The commands that register the chosen services with Windows. Apache,
/// MariaDB and PostgreSQL can run as services by themselves; nothing of
/// ServeForge's own runs as a service.
pub fn install_script(
    apache: Option<(&Path, &Path)>,
    mariadb: Option<(&Path, &Path)>,
    postgres: Option<(&Path, &Path, u16)>,
) -> Vec<String> {
    let mut v = script_header();
    v.push("setlocal".into());
    if let Some((httpd, conf)) = apache {
        v.push(format!("{} -k install -n {SVC_APACHE} -f {}", q(&httpd.to_string_lossy()), q(&conf.to_string_lossy())));
        v.push(format!("sc.exe config {SVC_APACHE} start= auto"));
    }
    if let Some((mariadbd, ini)) = mariadb {
        v.push(format!("{} --install {SVC_MARIADB} --defaults-file={}", q(&mariadbd.to_string_lossy()), q(&ini.to_string_lossy())));
    }
    if let Some((pg_ctl, data, port)) = postgres {
        v.push(format!("icacls {} /grant \"NT AUTHORITY\\NetworkService:(OI)(CI)M\" /T /Q", q(&data.to_string_lossy())));
        v.push(format!(
            "{} register -N {SVC_POSTGRES} -D {} -S auto -o \"-p {port} -c listen_addresses=127.0.0.1\"",
            q(&pg_ctl.to_string_lossy()),
            q(&data.to_string_lossy())
        ));
    }
    v
}

pub fn uninstall_script() -> Vec<String> {
    let mut v = script_header();
    v.extend([
        format!("sc.exe stop {SVC_APACHE} >nul 2>&1"),
        format!("sc.exe delete {SVC_APACHE} >nul 2>&1"),
        format!("sc.exe stop {SVC_MARIADB} >nul 2>&1"),
        format!("sc.exe delete {SVC_MARIADB} >nul 2>&1"),
        format!("sc.exe stop {SVC_POSTGRES} >nul 2>&1"),
        format!("sc.exe delete {SVC_POSTGRES} >nul 2>&1"),
        "exit /b 0".into(),
    ]);
    v
}

/// Writes a script and runs it with administrator rights (UAC prompt).
pub fn run_script_elevated(tmp: &Path, lines: &[String]) -> Result<(), String> {
    std::fs::create_dir_all(tmp).map_err(|e| e.to_string())?;
    let f = tmp.join(format!("serveforge-admin-{}.cmd", crate::sys::random_token(6)));
    std::fs::write(&f, lines.join("\r\n")).map_err(|e| e.to_string())?;
    // `/c ""path""`: cmd removes the outer pair of quotes, so a path with
    // spaces or characters such as & and ( stays one quoted argument.
    let r = crate::sys::run_elevated_and_wait("cmd.exe", &format!("/d /c \"\"{}\"\"", f.display()), 120_000);
    let _ = std::fs::remove_file(&f);
    match r? {
        0 => Ok(()),
        c => Err(format!("The administrator script ended with code {c}.")),
    }
}

/// Is a Windows service with this name installed, and is it running?
pub fn service_state(name: &str) -> Option<bool> {
    let out = crate::sys::hidden_command("sc.exe").args(["query", name]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || !text.contains("STATE") {
        return None;
    }
    Some(text.contains("RUNNING"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn run_key_with_fake_backend() {
        let exe = PathBuf::from("D:\\Apps\\ServeForge\\ServeForge.exe");
        let mut k = FakeRunKey::default();
        assert!(!is_enabled(&k, &exe));
        set_enabled(&mut k, &exe, true).unwrap();
        assert_eq!(k.0.as_deref(), Some("\"D:\\Apps\\ServeForge\\ServeForge.exe\" --autostart"));
        assert!(is_enabled(&k, &exe));
        assert!(!is_enabled(&k, &PathBuf::from("C:\\other.exe")));
        set_enabled(&mut k, &exe, false).unwrap();
        assert!(k.0.is_none());
    }

    #[test]
    fn service_scripts_dry_run() {
        let s = install_script(
            Some((Path::new("D:\\SF\\bin\\apache\\2.4\\bin\\httpd.exe"), Path::new("D:\\SF\\etc\\apache\\httpd.conf"))),
            Some((Path::new("D:\\SF\\bin\\mariadb\\11\\bin\\mariadbd.exe"), Path::new("D:\\SF\\etc\\mariadb\\my.ini"))),
            Some((Path::new("D:\\SF\\bin\\postgresql\\17\\bin\\pg_ctl.exe"), Path::new("D:\\SF\\data\\postgres-17"), 15432)),
        );
        let text = s.join("\n");
        assert!(text.contains("httpd.exe\" -k install -n ServeForgeApache -f \"D:\\SF\\etc\\apache\\httpd.conf\""));
        assert!(text.contains("--install ServeForgeMariaDB --defaults-file=\"D:\\SF\\etc\\mariadb\\my.ini\""));
        assert!(text.contains("register -N ServeForgePostgreSQL"));
        assert!(text.contains("-p 15432"));
        let u = uninstall_script().join("\n");
        assert!(u.contains("sc.exe delete ServeForgeApache"));
        // Only our own service names are ever deleted.
        assert!(u.lines().filter(|l| l.contains("delete")).all(|l| l.contains("ServeForge")));
        assert_eq!(s[1], "chcp 65001 >nul", "UTF-8 before any path");
    }

    #[test]
    fn service_script_paths_with_unicode_spaces_and_percent() {
        let s = install_script(
            Some((Path::new("D:\\پڕۆژە 100%\\bin\\httpd.exe"), Path::new("D:\\پڕۆژە 100%\\etc\\httpd.conf"))),
            None,
            None,
        );
        let text = s.join("\r\n");
        assert!(text.contains("\"D:\\پڕۆژە 100%%\\bin\\httpd.exe\" -k install"), "{text}");
        assert!(!text.contains("100%\\"), "a single % would be expanded by cmd");
        assert_eq!(s[1], "chcp 65001 >nul");
    }
}
