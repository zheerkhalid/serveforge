//! User settings, stored as JSON in the ServeForge folder (`serveforge.json`).
//!
//! Where that folder is: `SERVEFORGE_HOME` if set (tests), the `data` folder
//! next to the program when a file named `portable` sits beside it, otherwise
//! `%LOCALAPPDATA%\ServeForge`. The stack itself (components, sites, data)
//! lives in [`Settings::root`], which defaults to the same folder and can be
//! moved, for example to `D:\ServeForge`.

use crate::db::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    Dark,
    Light,
    System,
}

/// Which web server answers on the HTTP and HTTPS ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
pub enum WebServer {
    Apache,
    Nginx,
}

impl WebServer {
    pub fn label(self) -> &'static str {
        match self {
            WebServer::Apache => "Apache",
            WebServer::Nginx => "nginx",
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            WebServer::Apache => "apache",
            WebServer::Nginx => "nginx",
        }
    }
}

/// How site names are formed and resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DomainMode {
    /// `name.localhost`: browsers resolve it to this PC by themselves. No administrator rights.
    Localhost,
    /// `name.test`: needs entries in the Windows hosts file (administrator prompt).
    Test,
}

impl DomainMode {
    pub fn tld(self) -> &'static str {
        match self {
            DomainMode::Localhost => "localhost",
            DomainMode::Test => "test",
        }
    }
}

/// The TCP ports the stack uses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ports {
    pub http: u16,
    pub https: u16,
    /// The second web server, when some sites use the other one (only on 127.0.0.1).
    pub http_internal: u16,
    pub mysql: u16,
    pub postgres: u16,
    pub redis: u16,
    pub smtp: u16,
    pub mail_web: u16,
    /// PHP FastCGI pools start here; each version gets its own block of ports.
    pub php_base: u16,
    /// Shared sites on the local network get ports from here up.
    pub share_base: u16,
    pub ftp_server: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Ports {
            http: 80,
            https: 443,
            http_internal: 8089,
            mysql: 3306,
            postgres: 5432,
            redis: 6379,
            smtp: 1025,
            mail_web: 8025,
            php_base: 9100,
            share_base: 8100,
            ftp_server: 2121,
        }
    }
}

/// When a database backup runs by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupSchedule {
    pub enabled: bool,
    /// Hours between backups (1-168).
    pub every_hours: u32,
    /// Backups kept per database (oldest are deleted).
    pub keep: u32,
    /// Unix time of the last run.
    pub last_run: i64,
}

impl Default for BackupSchedule {
    fn default() -> Self {
        BackupSchedule {
            enabled: false,
            every_hours: 24,
            keep: 7,
            last_run: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// The stack folder: components, sites, databases, logs. Empty = the ServeForge folder.
    pub root: String,
    /// The projects folder. Empty = `<root>\www`.
    pub www: String,
    pub ports: Ports,
    /// Web server on the HTTP/HTTPS ports.
    pub web_server: WebServer,
    pub domain_mode: DomainMode,
    /// Active versions: component id -> version ("php" is the default PHP).
    pub active: BTreeMap<String, String>,
    /// Services started with "Start all" and at login (by service id: apache, nginx,
    /// mariadb, mysql, postgres, redis, mail).
    pub autostart: Vec<String>,
    /// Start ServeForge when you sign in to Windows (per user).
    pub start_on_login: bool,
    /// Start the chosen services when ServeForge starts.
    pub start_services_on_launch: bool,
    /// Start in the notification area instead of a window when started at login.
    pub start_minimized: bool,
    pub tray_icon: bool,
    pub close_to_tray: bool,
    /// Stop the services when ServeForge exits.
    pub stop_on_exit: bool,
    /// Restart a service that stopped by itself (up to 3 times in 2 minutes).
    pub restart_crashed: bool,
    /// Web servers listen on all network adapters, not only this PC.
    pub lan_access: bool,
    /// php-cgi processes per PHP version.
    pub php_workers: u32,
    /// MariaDB root password, DPAPI-sealed (empty = no password). Up to 1.2.0 it was MySQL's too.
    pub db_root_password: String,
    /// MySQL root password, sealed. None only in files of 1.2.0 and older: then it is the one above.
    pub mysql_root_password: Option<String>,
    /// PostgreSQL `postgres` password, DPAPI-sealed (empty = trust on 127.0.0.1).
    pub pg_password: String,
    /// phpMyAdmin and Adminer log in by themselves.
    pub db_auto_login: bool,
    pub backups: BackupSchedule,
    /// The program used by "Edit" buttons (empty = Notepad).
    pub editor: String,
    /// Keep at most this many caught mails (oldest are removed).
    pub mail_keep: u32,
    /// Download catalog updates from the ServeForge repository when asked.
    pub catalog_url: String,
    /// Shown once: the welcome / first-run guide.
    pub welcomed: bool,
    /// HTTPS for new sites.
    pub https_default: bool,
    /// The local certificate authority was trusted by the user (we never do it silently).
    pub ca_trusted: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::Dark,
            root: String::new(),
            www: String::new(),
            ports: Ports::default(),
            web_server: WebServer::Apache,
            domain_mode: DomainMode::Localhost,
            active: BTreeMap::new(),
            autostart: vec!["web".into(), "mariadb".into(), "mail".into()],
            start_on_login: false,
            start_services_on_launch: false,
            start_minimized: true,
            tray_icon: true,
            close_to_tray: true,
            stop_on_exit: false,
            restart_crashed: true,
            lan_access: false,
            php_workers: 4,
            db_root_password: String::new(),
            mysql_root_password: None,
            pg_password: String::new(),
            db_auto_login: true,
            backups: BackupSchedule::default(),
            editor: String::new(),
            mail_keep: 2000,
            catalog_url:
                "https://raw.githubusercontent.com/zheerkhalid/serveforge/main/res/catalog.json"
                    .into(),
            welcomed: false,
            https_default: false,
            ca_trusted: false,
        }
    }
}

/// The ServeForge folder (settings, and by default the whole stack).
pub fn app_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SERVEFORGE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(dir) = portable_dir() {
        return dir;
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ServeForge")
}

/// `<exe folder>\data` when a file named `portable` is next to the program.
pub fn portable_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    dir.join("portable").exists().then(|| dir.join("data"))
}

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        Settings::read(dir).ok().flatten().unwrap_or_else(|| {
            let mut s = Settings::default();
            s.sanitize();
            s
        })
    }

    pub fn file(dir: &Path) -> PathBuf {
        dir.join("serveforge.json")
    }

    /// The saved settings; None when there are none (or they are damaged).
    pub fn read(dir: &Path) -> Result<Option<Settings>, String> {
        let s: Option<Settings> = crate::util::read_json(&Settings::file(dir))?;
        Ok(s.map(|mut s| {
            s.sanitize();
            s
        }))
    }

    /// Replaces the whole file. To change something, use [`Settings::update`].
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let _lock = crate::util::lock_file(&Settings::file(dir))?;
        self.write(dir)
    }

    fn write(&self, dir: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::util::write_atomic(&Settings::file(dir), json.as_bytes()).map_err(|e| format!("Could not save settings: {e}"))
    }

    /// Brings hand-edited values back into range.
    pub fn sanitize(&mut self) {
        self.mysql_root_password.get_or_insert_with(|| self.db_root_password.clone());
        self.php_workers = self.php_workers.clamp(1, 16);
        self.backups.every_hours = self.backups.every_hours.clamp(1, 168);
        self.backups.keep = self.backups.keep.clamp(1, 100);
        self.mail_keep = self.mail_keep.clamp(50, 100_000);
        self.autostart.sort();
        self.autostart.dedup();
        let d = Ports::default();
        let p = &mut self.ports;
        for (port, default) in [
            (&mut p.http, d.http),
            (&mut p.https, d.https),
            (&mut p.http_internal, d.http_internal),
            (&mut p.mysql, d.mysql),
            (&mut p.postgres, d.postgres),
            (&mut p.redis, d.redis),
            (&mut p.smtp, d.smtp),
            (&mut p.mail_web, d.mail_web),
            (&mut p.php_base, d.php_base),
            (&mut p.share_base, d.share_base),
            (&mut p.ftp_server, d.ftp_server),
        ] {
            if *port == 0 {
                *port = default;
            }
        }
    }

    /// The stack folder.
    pub fn root_dir(&self, app_dir: &Path) -> PathBuf {
        if self.root.trim().is_empty() {
            app_dir.to_path_buf()
        } else {
            PathBuf::from(self.root.trim())
        }
    }

    /// The projects folder.
    pub fn www_dir(&self, app_dir: &Path) -> PathBuf {
        if self.www.trim().is_empty() {
            self.root_dir(app_dir).join("www")
        } else {
            PathBuf::from(self.www.trim())
        }
    }

    pub fn active_version(&self, id: &str) -> Option<&str> {
        self.active.get(id).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }

    /// The stored administrator password of a database server, still sealed.
    pub fn sealed_password(&self, engine: Engine) -> &str {
        match engine {
            Engine::Postgres => &self.pg_password,
            Engine::MariaDb => &self.db_root_password,
            Engine::MySql => self.mysql_root_password.as_ref().unwrap_or(&self.db_root_password),
        }
    }

    pub fn set_sealed_password(&mut self, engine: Engine, sealed: String) {
        // From here on the two are separate.
        self.mysql_root_password.get_or_insert_with(|| self.db_root_password.clone());
        match engine {
            Engine::Postgres => self.pg_password = sealed,
            Engine::MariaDb => self.db_root_password = sealed,
            Engine::MySql => self.mysql_root_password = Some(sealed),
        }
    }

    /// The administrator password of a database server (decrypted).
    pub fn password(&self, engine: Engine) -> String {
        crate::sys::unseal(self.sealed_password(engine)).unwrap_or_default()
    }

    /// Changes the saved settings: reads them as they are now, applies only
    /// `change` and saves, while no other ServeForge can do the same.
    pub fn update(dir: &Path, change: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
        let _lock = crate::util::lock_file(&Settings::file(dir))?;
        let mut s = Settings::read(dir)?.unwrap_or_default();
        s.sanitize();
        change(&mut s);
        s.sanitize();
        s.write(dir)?;
        Ok(s)
    }

    /// Saves what this program changed since `base` (the settings as it last
    /// read or saved them) and keeps everything another program changed.
    pub fn save_changes(&self, base: &Settings, dir: &Path) -> Result<Settings, String> {
        let _lock = crate::util::lock_file(&Settings::file(dir))?;
        let mut s = match Settings::read(dir)? {
            Some(disk) => crate::util::merge(base, self, &disk),
            // Deleted or damaged: ours are the only ones left.
            None => self.clone(),
        };
        s.sanitize();
        s.write(dir)?;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = std::env::temp_dir().join(format!("sf-settings-{}", std::process::id()));
        let mut s = Settings::default();
        s.ports.http = 18080;
        s.active.insert("php".into(), "8.3.14".into());
        s.save(&dir).unwrap();
        let back = Settings::load(&dir);
        assert_eq!(back.ports.http, 18080);
        assert_eq!(back.active_version("php"), Some("8.3.14"));
        assert_eq!(back.root_dir(&dir), dir);
        assert_eq!(back.www_dir(&dir), dir.join("www"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_from_two_programs_at_once_are_all_kept() {
        let dir = std::env::temp_dir().join(format!("sf-settings2-{}", crate::sys::random_token(8)));
        Settings::default().save(&dir).unwrap();
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        Settings::update(&dir, |s| {
                            s.active.insert(format!("c{w}-{i}"), "1".into());
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|w| w.join().unwrap());
        assert_eq!(Settings::load(&dir).active.len(), 40);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mariadb_and_mysql_have_their_own_password() {
        let dir = std::env::temp_dir().join(format!("sf-settings3-{}", crate::sys::random_token(8)));
        std::fs::create_dir_all(&dir).unwrap();
        // The file of an earlier version has one password for both.
        let old = serde_json::json!({ "db_root_password": crate::sys::seal("shared").unwrap() });
        std::fs::write(dir.join("serveforge.json"), old.to_string()).unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.password(Engine::MariaDb), s.password(Engine::MySql)), ("shared".into(), "shared".into()));

        // Changing one leaves the other alone, also after saving and loading.
        let s = Settings::update(&dir, |s| s.set_sealed_password(Engine::MySql, crate::sys::seal("only mysql").unwrap())).unwrap();
        assert_eq!((s.password(Engine::MariaDb), s.password(Engine::MySql)), ("shared".into(), "only mysql".into()));
        Settings::update(&dir, |s| s.set_sealed_password(Engine::MariaDb, crate::sys::seal("only mariadb").unwrap())).unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.password(Engine::MariaDb), s.password(Engine::MySql)), ("only mariadb".into(), "only mysql".into()));

        // "No password" is a choice too, not a reason to take the other one's.
        Settings::update(&dir, |s| s.set_sealed_password(Engine::MySql, String::new())).unwrap();
        let s = Settings::load(&dir);
        assert_eq!((s.password(Engine::MariaDb), s.password(Engine::MySql)), ("only mariadb".into(), String::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_json_keeps_defaults() {
        let s: Settings = serde_json::from_str(r#"{"ports":{"http":8080}}"#).unwrap();
        assert_eq!(s.ports.http, 8080);
        assert_eq!(s.ports.https, 443);
        assert_eq!(s.web_server, WebServer::Apache);
    }
}
