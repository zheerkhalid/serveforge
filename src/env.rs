//! The stack's command-line environment: which folders go on `PATH` so that
//! `php`, `composer`, `node`, `npm`, `mysql`, `psql`, `wp` and `redis-cli`
//! work in a terminal, plus the variables that keep caches inside the stack
//! folder (nothing large ends up on C:).
//!
//! Used for terminals opened from ServeForge and for the helper programs that
//! create sites (Composer, wp-cli). Nothing here changes the user's own
//! environment or the registry.

use crate::paths::Layout;
use crate::settings::Settings;
use std::path::{Path, PathBuf};

/// Components that put programs on the stack's PATH, in PATH order, with the
/// sub-folder that holds their programs.
pub const ON_PATH: &[(&str, &str, &str)] = &[
    ("php", "PHP", ""),
    ("composer", "Composer", ""),
    ("node", "Node.js", ""),
    ("wp-cli", "WP-CLI", ""),
    ("mariadb", "MariaDB", "bin"),
    ("mysql", "MySQL", "bin"),
    ("postgresql", "PostgreSQL", "bin"),
    ("redis", "Redis", ""),
    ("nginx", "nginx", ""),
    ("apache", "Apache", "bin"),
];

/// One component on the stack's PATH.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub version: String,
    pub dir: PathBuf,
    /// The commands it provides in a terminal.
    pub commands: &'static str,
}

pub fn commands_of(id: &str) -> &'static str {
    match id {
        "php" => "php",
        "composer" => "composer",
        "node" => "node, npm, npx",
        "wp-cli" => "wp",
        "mariadb" => "mariadb, mysql, mariadb-dump",
        "mysql" => "mysql, mysqldump",
        "postgresql" => "psql, pg_dump",
        "redis" => "redis-cli",
        "nginx" => "nginx",
        "apache" => "httpd",
        _ => "",
    }
}

/// The active versions of the components that go on PATH.
pub fn path_entries(layout: &Layout, settings: &Settings) -> Vec<PathEntry> {
    let mut out = Vec::new();
    for (id, label, sub) in ON_PATH {
        if let Some((version, dir)) = crate::stack::active(layout, settings, id) {
            let dir = if sub.is_empty() { dir } else { dir.join(sub) };
            out.push(PathEntry { id, label, version, dir, commands: commands_of(id) });
        }
    }
    out
}

/// The folders the stack puts in front of PATH: the active versions of php,
/// composer, node, wp-cli, the database `bin` folders, redis, nginx and
/// apache `bin`, then the shims (`composer.cmd`, `wp.cmd`).
pub fn stack_path(layout: &Layout, settings: &Settings) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = path_entries(layout, settings).into_iter().map(|e| e.dir).collect();
    v.push(layout.shims());
    v
}

/// The default PHP's ini folder (`etc\php\<version>\`), which PHPRC points at.
pub fn php_ini_dir(layout: &Layout, version: &str) -> PathBuf {
    layout.etc().join("php").join(version)
}

/// Where Composer keeps its home and cache.
pub fn composer_home(layout: &Layout) -> PathBuf {
    layout.data().join("composer")
}

/// Joins PATH parts, dropping empty ones and later duplicates (case-insensitive).
pub fn join_path(first: &[PathBuf], rest: &str) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        let t = s.trim().trim_end_matches(['\\', '/']).to_lowercase();
        if t.is_empty() || seen.contains(&t) {
            return;
        }
        seen.push(t);
        out.push(s.trim().to_string());
    };
    for p in first {
        push(p.to_string_lossy().to_string());
    }
    for p in rest.split(';') {
        push(p.to_string());
    }
    out.join(";")
}

/// The environment for terminals and helper programs: PATH (stack first, then
/// the existing PATH), PHPRC, Composer's home and cache, npm's and wp-cli's
/// caches, all inside the stack folder. Also writes the shims if needed.
pub fn command_env(layout: &Layout, settings: &Settings) -> Vec<(String, String)> {
    command_env_with(layout, settings, None, &std::env::var("PATH").unwrap_or_default())
}

/// Like [`command_env`], with a chosen PHP version first on PATH (a site's own
/// PHP) and an explicit existing PATH (for tests).
pub fn command_env_with(layout: &Layout, settings: &Settings, php: Option<(&str, &Path)>, old_path: &str) -> Vec<(String, String)> {
    let _ = ensure_shims(layout, settings);
    let mut dirs = Vec::new();
    if let Some((_, dir)) = php {
        dirs.push(dir.to_path_buf());
    }
    dirs.extend(stack_path(layout, settings));
    let mut env = vec![("PATH".to_string(), join_path(&dirs, old_path))];
    let php_version = php.map(|(v, _)| v.to_string()).or_else(|| crate::stack::active(layout, settings, "php").map(|a| a.0));
    if let Some(v) = php_version {
        let ini_dir = php_ini_dir(layout, &v);
        // PHP reads PHPRC through the ANSI code page: an ASCII form if needed.
        let ini_dir = crate::stack::php_ascii_dir(&ini_dir, &format!("php-{v}-ini")).unwrap_or(ini_dir);
        let mut dir = ini_dir.to_string_lossy().to_string();
        if !dir.ends_with('\\') {
            dir.push('\\');
        }
        env.push(("PHPRC".into(), dir));
    }
    let data = layout.data();
    let composer = composer_home(layout);
    env.push(("COMPOSER_HOME".into(), composer.to_string_lossy().to_string()));
    env.push(("COMPOSER_CACHE_DIR".into(), composer.join("cache").to_string_lossy().to_string()));
    env.push(("npm_config_cache".into(), data.join("npm-cache").to_string_lossy().to_string()));
    env.push(("WP_CLI_CACHE_DIR".into(), data.join("wp-cli").join("cache").to_string_lossy().to_string()));
    env.push(("SERVEFORGE_ROOT".into(), layout.root.to_string_lossy().to_string()));
    env
}

/// The text of a shim that runs a PHP archive (`.phar`) of the active version
/// of a component with the PHP that is first on PATH.
pub fn phar_shim(label: &str, id: &str, version: Option<&str>, phar: &str) -> String {
    match version {
        Some(v) => format!(
            "@echo off\r\nrem Written by ServeForge: runs {label} {v} with the PHP that is first on PATH.\r\nphp \"%~dp0..\\{id}\\{v}\\{phar}\" %*\r\n"
        ),
        None => format!(
            "@echo off\r\nrem Written by ServeForge.\r\necho {label} is not installed. Install it on the Components page of ServeForge. 1>&2\r\nexit /b 1\r\n"
        ),
    }
}

/// Writes `composer.cmd` and `wp.cmd` into the shims folder when they are
/// missing or point at a version that is no longer the active one.
pub fn ensure_shims(layout: &Layout, settings: &Settings) -> Result<(), String> {
    let dir = layout.shims();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    for (file, id, label, phar) in
        [("composer.cmd", "composer", "Composer", "composer.phar"), ("wp.cmd", "wp-cli", "WP-CLI", "wp-cli.phar")]
    {
        let version = crate::stack::active(layout, settings, id).map(|a| a.0);
        let text = phar_shim(label, id, version.as_deref(), phar);
        let path = dir.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// A batch file that sets the stack's environment, for terminals that do not
/// inherit it (Windows Terminal may reuse a window that was started earlier).
pub fn env_script(env: &[(String, String)], banner: &str) -> String {
    let mut s = String::from("@echo off\r\nrem Written by ServeForge each time a terminal is opened.\r\n");
    // This file is UTF-8, but cmd reads a batch file in the console's code
    // page: with a stack folder named in Kurdish or Arabic, PATH would point
    // nowhere (and another PHP on PATH would answer). Read it as UTF-8, then
    // give the console its own code page back at the end.
    s += "for /f \"tokens=2 delims=:\" %%a in ('chcp') do set /a \"_sfcp=%%a\" >nul\r\nchcp 65001 >nul\r\n";
    for (k, v) in env {
        // Inside a batch file a literal percent sign is written twice.
        s += &format!("set \"{k}={}\"\r\n", v.replace('%', "%%"));
    }
    for line in banner.lines() {
        if line.trim().is_empty() {
            s += "echo.\r\n";
        } else {
            s += &format!("echo {}\r\n", escape_echo(line));
        }
    }
    s += "if defined _sfcp chcp %_sfcp% >nul\r\nset \"_sfcp=\"\r\n";
    s
}

fn escape_echo(line: &str) -> String {
    let mut out = String::new();
    for c in line.chars() {
        match c {
            '^' | '&' | '|' | '<' | '>' => {
                out.push('^');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out
}

/// The short text shown when a stack terminal opens.
pub fn banner(layout: &Layout, settings: &Settings) -> String {
    let entries = path_entries(layout, settings);
    let mut s = String::from("ServeForge terminal: the stack's programs are on PATH.\n");
    if entries.is_empty() {
        s += "No components are installed yet (Components page).\n";
    } else {
        let list: Vec<String> = entries.iter().map(|e| format!("{} {}", e.label, e.version)).collect();
        s += &list.join(", ");
        s.push('\n');
    }
    s
}

// --------------------------------------------------------------------------------------
// Terminals
// --------------------------------------------------------------------------------------

/// The terminals ServeForge can open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    Cmd,
    PowerShell,
    WindowsTerminal,
}

impl Terminal {
    pub fn label(self) -> &'static str {
        match self {
            Terminal::Cmd => "Command Prompt",
            Terminal::PowerShell => "PowerShell",
            Terminal::WindowsTerminal => "Windows Terminal",
        }
    }
}

/// `wt.exe` when Windows Terminal is installed (on PATH or as an app alias).
pub fn find_windows_terminal() -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Microsoft").join("WindowsApps"));
    }
    // App execution aliases are reparse points: look at the link itself.
    dirs.into_iter().map(|d| d.join("wt.exe")).find(|p| std::fs::symlink_metadata(p).is_ok())
}

/// Finds a program on PATH (`code.cmd`, `code.exe`...).
pub fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for d in std::env::split_paths(&path) {
        for n in names {
            let p = d.join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Opens a terminal in `dir` with the stack's environment. `php` puts a
/// site's own PHP first; `run` is a command typed for the user (e.g. `npm start`).
pub fn open_terminal(
    layout: &Layout,
    settings: &Settings,
    term: Terminal,
    dir: &Path,
    php: Option<(&str, &Path)>,
    run: Option<&str>,
) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let env = command_env_with(layout, settings, php, &std::env::var("PATH").unwrap_or_default());
    let mut text = banner(layout, settings);
    if let Some((v, _)) = php {
        text += &format!("This folder uses PHP {v}.\n");
    }
    let title = format!("ServeForge - {}", dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let mut script = format!("@title {}\r\n", escape_echo(&title));
    script += &env_script(&env, &text);
    let tmp = layout.tmp();
    std::fs::create_dir_all(&tmp).map_err(|e| format!("Could not create {}: {e}", tmp.display()))?;
    let script_path = tmp.join("terminal-env.cmd");
    std::fs::write(&script_path, script).map_err(|e| format!("Could not write {}: {e}", script_path.display()))?;
    let dir = if dir.is_dir() { dir.to_path_buf() } else { layout.www.clone() };
    let run = run.map(|r| r.trim()).filter(|r| !r.is_empty() && !r.contains(['\r', '\n']));
    let cmd_line = match run {
        Some(r) => format!("/K \"call \"{}\" & {r}\"", script_path.display()),
        None => format!("/K \"call \"{}\"\"", script_path.display()),
    };
    let spawned = match term {
        Terminal::Cmd => {
            let mut c = std::process::Command::new("cmd.exe");
            c.raw_arg(&cmd_line).current_dir(&dir).creation_flags(CREATE_NEW_CONSOLE);
            for (k, v) in &env {
                c.env(k, v);
            }
            c.spawn()
        }
        Terminal::PowerShell => {
            let quote = |s: &str| s.replace('\'', "''");
            let mut cmd = String::new();
            for l in text.lines().filter(|l| !l.trim().is_empty()) {
                cmd += &format!("Write-Host '{}'; ", quote(l));
            }
            cmd += &format!("$Host.UI.RawUI.WindowTitle = '{}'", quote(&title));
            if let Some(r) = run {
                cmd += &format!("; {r}");
            }
            let mut c = std::process::Command::new("powershell.exe");
            c.args(["-NoLogo", "-NoExit", "-Command", &cmd]).current_dir(&dir).creation_flags(CREATE_NEW_CONSOLE);
            for (k, v) in &env {
                c.env(k, v);
            }
            c.spawn()
        }
        Terminal::WindowsTerminal => {
            let wt = find_windows_terminal().ok_or("Windows Terminal is not installed.")?;
            // A running Windows Terminal may open the tab without this
            // environment, so the tab runs the script that sets it.
            let mut c = std::process::Command::new(wt);
            c.raw_arg(format!("-d \"{}\" cmd.exe {cmd_line}", dir.display()));
            for (k, v) in &env {
                c.env(k, v);
            }
            c.spawn()
        }
    };
    spawned.map(|_| ()).map_err(|e| format!("Could not open {}: {e}", term.label()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_install(layout: &Layout, id: &str, ver: &str) {
        let d = layout.component_version(id, ver);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(crate::installer::MARKER), "{}").unwrap();
    }

    fn setup(name: &str) -> (PathBuf, Layout) {
        let root = std::env::temp_dir().join(format!("sf-env-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::new(&root, root.join("www"));
        (root, layout)
    }

    #[test]
    fn path_has_stack_first_and_no_duplicates() {
        let (root, layout) = setup("path");
        fake_install(&layout, "php", "8.4.1");
        fake_install(&layout, "php", "8.3.9");
        fake_install(&layout, "mariadb", "11.8.1");
        fake_install(&layout, "node", "24.1.0");
        let mut s = Settings::default();
        s.active.insert("php".into(), "8.3.9".into());
        let dirs = stack_path(&layout, &s);
        assert_eq!(dirs[0], layout.component_version("php", "8.3.9"));
        assert!(dirs.contains(&layout.component_version("mariadb", "11.8.1").join("bin")));
        assert!(dirs.contains(&layout.component_version("node", "24.1.0")));
        assert_eq!(dirs.last(), Some(&layout.shims()));

        let old = format!("C:\\Windows\\system32;{};C:\\Windows", layout.shims().display());
        let env = command_env_with(&layout, &s, None, &old);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap();
        let path = get("PATH");
        assert!(path.starts_with(&layout.component_version("php", "8.3.9").to_string_lossy().to_string()));
        assert!(path.ends_with("C:\\Windows\\system32;C:\\Windows"));
        // The shims folder appears once even though the old PATH had it too.
        assert_eq!(path.matches(&layout.shims().to_string_lossy().to_string()).count(), 1);
        assert!(get("PHPRC").ends_with("etc\\php\\8.3.9\\"));
        assert!(get("COMPOSER_HOME").starts_with(&layout.data().to_string_lossy().to_string()));
        assert!(get("COMPOSER_CACHE_DIR").starts_with(&layout.data().to_string_lossy().to_string()));
        assert!(get("npm_config_cache").starts_with(&layout.data().to_string_lossy().to_string()));

        // A site's own PHP goes in front of the default one.
        let p83 = layout.component_version("php", "8.4.1");
        let env = command_env_with(&layout, &s, Some(("8.4.1", &p83)), "");
        let path = env.iter().find(|(n, _)| n == "PATH").unwrap().1.clone();
        assert!(path.starts_with(&p83.to_string_lossy().to_string()));
        assert!(env.iter().any(|(k, v)| k == "PHPRC" && v.ends_with("8.4.1\\")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shims_follow_the_active_version() {
        let (root, layout) = setup("shims");
        let s = Settings::default();
        ensure_shims(&layout, &s).unwrap();
        let composer = std::fs::read_to_string(layout.shims().join("composer.cmd")).unwrap();
        assert!(composer.contains("not installed"));
        fake_install(&layout, "composer", "2.11.3");
        fake_install(&layout, "wp-cli", "3.0.1");
        ensure_shims(&layout, &s).unwrap();
        let composer = std::fs::read_to_string(layout.shims().join("composer.cmd")).unwrap();
        assert!(composer.contains("php \"%~dp0..\\composer\\2.11.3\\composer.phar\" %*"));
        let wp = std::fs::read_to_string(layout.shims().join("wp.cmd")).unwrap();
        assert!(wp.contains("wp-cli\\3.0.1\\wp-cli.phar"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_script_escapes() {
        let env = vec![("PATH".to_string(), "C:\\a;%SystemRoot%".to_string())];
        let s = env_script(&env, "PHP 8.4 & Node\n\nend");
        assert!(s.contains("set \"PATH=C:\\a;%%SystemRoot%%\""));
        assert!(s.contains("echo PHP 8.4 ^& Node"));
        assert!(s.contains("echo.\r\n"));
        // Read as UTF-8 (non-ASCII stack folders), then the old code page back.
        assert!(s.contains("chcp 65001 >nul\r\n"));
        assert!(s.find("chcp 65001").unwrap() < s.find("set \"PATH=").unwrap());
        assert!(s.trim_end().ends_with("set \"_sfcp=\""));
        assert_eq!(join_path(&[PathBuf::from("C:\\x\\")], "c:\\X;;D:\\y"), "C:\\x\\;D:\\y");
    }

    #[test]
    fn env_script_reaches_kurdish_folders_in_an_oem_console() {
        use std::os::windows::process::CommandExt;
        let base = std::env::temp_dir().join(format!("sf-env-پڕۆژە {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("sfmarker.cmd"), "@echo marker-found\r\n").unwrap();
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let env = vec![("PATH".to_string(), format!("{};{sysroot}\\System32", bin.display()))];
        let script = base.join("env.cmd");
        std::fs::write(&script, env_script(&env, "ready")).unwrap();
        // A new console uses the OEM code page (437 here), not UTF-8.
        let line = format!("/d /c \"chcp 437 >nul & call \"{}\" & sfmarker & chcp\"", script.display());
        let out = std::process::Command::new("cmd.exe").raw_arg(&line).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let _ = std::fs::remove_dir_all(&base);
        assert!(text.contains("marker-found"), "{text}");
        assert!(text.contains("437"), "the code page is given back: {text}");
    }

    /// Runs the stack's commands through the terminal script of a real test
    /// stack. Run by hand with SERVEFORGE_HOME set:
    /// `cargo test --lib live_terminal_env -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_terminal_env() {
        let app = PathBuf::from(std::env::var("SERVEFORGE_HOME").expect("SERVEFORGE_HOME"));
        let settings = Settings::load(&app);
        let layout = Layout::from_settings(&settings, &app);
        let env = command_env(&layout, &settings);
        let script = layout.tmp().join("terminal-env-test.cmd");
        std::fs::write(&script, env_script(&env, &banner(&layout, &settings))).unwrap();
        let line = format!(
            "/c \"call \"{}\" & where php composer node npm wp mariadb & php -r \"echo php_ini_loaded_file(), PHP_EOL;\" & composer --version & composer config --global cache-dir & node -v & wp --version & mariadb --version\"",
            script.display()
        );
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("cmd.exe").raw_arg(&line).current_dir(&layout.www).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        println!("{text}");
        let _ = std::fs::remove_file(&script);
        let path = &env.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert!(path.starts_with(&layout.root.to_string_lossy().to_string()));
        assert!(text.contains("2.11.3"));
        assert!(text.contains(&layout.data().to_string_lossy().to_string()));
    }
}
