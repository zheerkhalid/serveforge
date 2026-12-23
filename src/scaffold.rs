//! Quick-create: a new site from a starter (blank PHP, static HTML, Laravel,
//! WordPress, Symfony, CodeIgniter 4 or a Node.js app), ready to open.
//!
//! [`create`] is blocking (it may run Composer or download WordPress); call it
//! on a thread. It makes the folder in `www`, writes the files, creates a
//! database when MariaDB (or MySQL) is running, records the site's choices in
//! `sites.json`, and removes the folder again if anything fails, but only a
//! folder this call created.

use crate::certs;
use crate::db::{Conn, Engine};
use crate::paths::Layout;
use crate::settings::{Settings, WebServer};
use crate::sites::{self, Site, SiteOptions, SiteStore};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What a new site starts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Php,
    Static,
    Laravel,
    WordPress,
    Symfony,
    CodeIgniter,
    Node,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Php, Kind::Static, Kind::Laravel, Kind::WordPress, Kind::Symfony, Kind::CodeIgniter, Kind::Node];

    /// The value kept in `sites.json`.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Php => "php",
            Kind::Static => "static",
            Kind::Laravel => "laravel",
            Kind::WordPress => "wordpress",
            Kind::Symfony => "symfony",
            Kind::CodeIgniter => "codeigniter",
            Kind::Node => "node",
        }
    }

    pub fn from_id(id: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.id() == id.trim().to_ascii_lowercase())
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Php => "Blank PHP",
            Kind::Static => "Static HTML",
            Kind::Laravel => "Laravel",
            Kind::WordPress => "WordPress",
            Kind::Symfony => "Symfony",
            Kind::CodeIgniter => "CodeIgniter 4",
            Kind::Node => "Node.js app",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Kind::Php => "An empty folder with a small index.php. Start from scratch.",
            Kind::Static => "Plain HTML, CSS and JavaScript. No PHP runs.",
            Kind::Laravel => "The latest Laravel through Composer, with its database and mail settings filled in.",
            Kind::WordPress => "The latest WordPress, with wp-config.php and a database ready for the installer.",
            Kind::Symfony => "The Symfony skeleton through Composer: a minimal app to add packages to.",
            Kind::CodeIgniter => "The CodeIgniter 4 app starter through Composer, set to development mode.",
            Kind::Node => "A tiny Node.js server with no dependencies. The web server passes requests to it.",
        }
    }

    /// Components that must be installed before this kind can be created.
    pub fn needs(self) -> &'static [&'static str] {
        match self {
            Kind::Laravel | Kind::Symfony | Kind::CodeIgniter => &["php", "composer"],
            Kind::Node => &["node"],
            Kind::Php | Kind::Static | Kind::WordPress => &[],
        }
    }

    /// The document root inside the site folder.
    pub fn docroot(self) -> &'static str {
        match self {
            Kind::Laravel | Kind::Symfony | Kind::CodeIgniter => "public",
            _ => "",
        }
    }

    pub fn uses_php(self) -> bool {
        !matches!(self, Kind::Static | Kind::Node)
    }

    pub fn uses_database(self) -> bool {
        matches!(self, Kind::Laravel | Kind::WordPress | Kind::Symfony | Kind::CodeIgniter)
    }
}

/// A display name for a site's recorded kind ("" = a folder made by hand).
pub fn kind_label(id: &str) -> &'static str {
    match Kind::from_id(id) {
        Some(Kind::Php) => "PHP",
        Some(k) => k.label(),
        None => "PHP",
    }
}

/// A component's display name for messages.
pub fn component_label(id: &str) -> &'static str {
    match id {
        "php" => "PHP",
        "composer" => "Composer",
        "node" => "Node.js",
        "wp-cli" => "WP-CLI",
        "mariadb" => "MariaDB",
        _ => "a component",
    }
}

/// A shared "stop now" switch for a running quick-create.
#[derive(Clone, Debug, Default)]
pub struct Cancel(pub std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl PartialEq for Cancel {
    fn eq(&self, other: &Cancel) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Cancel {}

const CANCELLED: &str = "Cancelled. Nothing was left behind in the projects folder.";

/// The choices made in the "New site" dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// "" = the default PHP; otherwise "8.3" or a full version.
    pub php: String,
    /// None = the default web server.
    pub server: Option<WebServer>,
    pub https: bool,
    /// Set from the dialog's Cancel button; stops Composer / WP-CLI / downloads.
    pub cancel: Cancel,
}

/// Required components of `kind` that are not installed.
pub fn missing(layout: &Layout, settings: &Settings, kind: Kind) -> Vec<&'static str> {
    kind.needs().iter().copied().filter(|id| crate::stack::active(layout, settings, id).is_none()).collect()
}

/// The sentence shown when components are missing.
pub fn missing_message(kind: Kind, missing: &[&str]) -> String {
    let names: Vec<&str> = missing.iter().map(|m| component_label(m)).collect();
    let list = match names.len() {
        0 => return String::new(),
        1 => names[0].to_string(),
        n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
    };
    let them = if names.len() == 1 { "it" } else { "them" };
    format!("{} needs {list}. Install {them} on the Components page.", kind.label())
}

/// Checks the name for a new site: valid, and no folder or site uses it yet.
pub fn check_name(layout: &Layout, name: &str) -> Result<(), String> {
    sites::valid_new_name(name)?;
    if layout.www.join(name).exists() {
        return Err(format!("A folder named \"{name}\" is already in the projects folder."));
    }
    let store = SiteStore::load(&layout.sites_file());
    if store.discover(&layout.www).iter().any(|s| s.name == name) {
        return Err(format!("A site named \"{name}\" already exists."));
    }
    Ok(())
}

/// The database name used for a site ("my-shop" -> "my_shop").
pub fn database_name(site: &str) -> String {
    site.replace('-', "_")
}

/// Removes the folder on drop unless disarmed: only folders this call made.
struct Cleanup {
    path: PathBuf,
    armed: bool,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // A cancelled tool may still hold files for a moment: try a few times.
        for _ in 0..20 {
            if !self.armed || !self.path.exists() || std::fs::remove_dir_all(&self.path).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}

/// Creates a site. Blocking; run it on a thread. `progress` gets one line per
/// step (and the output of Composer / wp-cli as it comes).
pub fn create(
    layout: &Layout,
    settings: &Settings,
    name: &str,
    kind: Kind,
    opts: &Options,
    progress: impl Fn(String),
) -> Result<Site, String> {
    check_name(layout, name)?;
    let miss = missing(layout, settings, kind);
    if !miss.is_empty() {
        return Err(missing_message(kind, &miss));
    }
    std::fs::create_dir_all(&layout.www).map_err(|e| format!("Could not create the projects folder: {e}"))?;
    let folder = layout.www.join(name);
    let mut guard = Cleanup { path: folder.clone(), armed: true };

    let mut options = SiteOptions {
        php: if kind.uses_php() { opts.php.trim().to_string() } else { String::new() },
        server: opts.server,
        docroot: kind.docroot().to_string(),
        https: opts.https,
        kind: kind.id().to_string(),
        ..Default::default()
    };
    let site_for_url = Site { name: name.to_string(), folder: folder.clone(), options: options.clone() };
    let url = site_for_url.url(settings.domain_mode, settings.ports.http, settings.ports.https);
    let mut ctx = Ctx::new(layout, settings, &opts.php, &progress);
    ctx.cancel = opts.cancel.clone();

    match kind {
        Kind::Php => {
            progress("Writing index.php".into());
            write_new(&folder.join("index.php"), &fill_page(PHP_INDEX_BODY, name, &folder))?;
            // A database of its own when MariaDB / MySQL runs, with the
            // settings in db.php (index.php shows whether it connects).
            let db = database_name(name);
            if let Some(c) = ctx.database() {
                if ctx.create_database(&db).is_some() {
                    progress("Writing db.php (the database settings)".into());
                    write_new(&folder.join("db.php"), &db_php(&db, c.port, &c.password))?;
                }
            } else {
                progress(format!("No database server is running, so no database was made. Start MariaDB and create \"{db}\" on the Databases page."));
            }
        }
        Kind::Static => {
            progress("Writing index.html".into());
            write_new(&folder.join("index.html"), &fill_page(STATIC_INDEX_BODY, name, &folder))?;
        }
        Kind::Node => {
            let avoid = used_ports(layout, settings);
            let port = crate::sys::next_free_port(3000, &avoid).ok_or("No free port was found for the app.")?;
            progress(format!("Writing package.json and server.js (port {port})"));
            std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
            let vars = [("NAME", name.to_string()), ("PORT", port.to_string())];
            write_new(&folder.join("package.json"), &crate::stack::fill(NODE_PACKAGE, &vars))?;
            write_new(&folder.join("server.js"), &crate::stack::fill(NODE_SERVER, &vars))?;
            options.proxy_port = Some(port);
            options.app_command = "node server.js".into();
        }
        Kind::Laravel => {
            ctx.composer_create("laravel/laravel", name)?;
            laravel_setup(&ctx, &folder, name, &url)?;
        }
        Kind::Symfony => {
            ctx.composer_create("symfony/skeleton", name)?;
            symfony_setup(&ctx, &folder, name)?;
        }
        Kind::CodeIgniter => {
            ctx.composer_create("codeigniter4/appstarter", name)?;
            codeigniter_setup(&ctx, &folder, name, &url)?;
        }
        Kind::WordPress => {
            wordpress_download(&ctx, &folder)?;
            wordpress_setup(&ctx, &folder, name)?;
        }
    }
    if opts.cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    if !folder.is_dir() {
        return Err("The site folder was not created.".into());
    }

    if opts.https {
        progress("Making the HTTPS certificate".into());
        if let Err(e) = certs::issue_site(&layout.ssl(), name) {
            progress(format!("The HTTPS certificate could not be made ({e}). The site works over HTTP."));
        }
    }
    progress("Saving the site settings".into());
    let mut store = SiteStore::load(&layout.sites_file());
    store.sites.insert(name.to_string(), options.clone());
    store.save(&layout.sites_file())?;
    guard.armed = false;
    progress(format!("Done: {url}"));
    Ok(Site { name: name.to_string(), folder, options })
}

/// Ports the stack or other sites already use (so a Node app does not take one).
fn used_ports(layout: &Layout, settings: &Settings) -> Vec<u16> {
    let mut v = reserved_ports(settings);
    let store = SiteStore::load(&layout.sites_file());
    for o in store.sites.values() {
        v.extend(o.proxy_port);
        v.extend(o.share_port);
    }
    v
}

/// Ports the stack itself uses, including the whole block of PHP pool ports
/// (one block of 8 per PHP version from 7.0 to 11.0), whether running or not.
pub fn reserved_ports(settings: &Settings) -> Vec<u16> {
    let p = &settings.ports;
    let mut v =
        vec![p.http, p.https, p.http_internal, p.mysql, p.mysql.saturating_add(1), p.postgres, p.redis, p.smtp, p.mail_web, p.ftp_server];
    v.extend((0..41u16 * 8).map(|i| p.php_base.saturating_add(i)));
    v
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("Could not create {}: {e}", d.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn fill_page(template: &str, name: &str, folder: &Path) -> String {
    crate::stack::fill(
        template,
        &[("STYLE", PAGE_STYLE.to_string()), ("NAME", html_escape(name)), ("FOLDER", html_escape(&folder.to_string_lossy()))],
    )
}

// --------------------------------------------------------------------------------------
// Running PHP tools
// --------------------------------------------------------------------------------------

/// What the PHP-based steps need: the PHP to use, the environment and the database.
struct Ctx<'a> {
    layout: &'a Layout,
    settings: &'a Settings,
    php: Option<(String, PathBuf)>,
    env: Vec<(String, String)>,
    progress: &'a dyn Fn(String),
    cancel: Cancel,
}

impl<'a> Ctx<'a> {
    fn new(layout: &'a Layout, settings: &'a Settings, php_spec: &str, progress: &'a dyn Fn(String)) -> Ctx<'a> {
        let installed = crate::packages::installed_versions(layout, "php");
        let php = crate::stack::resolve_php(&installed, settings.active_version("php"), php_spec).map(|v| {
            let dir = layout.component_version("php", &v);
            (v, dir)
        });
        let mut env = crate::env::command_env_with(
            layout,
            settings,
            php.as_ref().map(|(v, d)| (v.as_str(), d.as_path())),
            &std::env::var("PATH").unwrap_or_default(),
        );
        env.push(("COMPOSER_NO_INTERACTION".into(), "1".into()));
        Ctx { layout, settings, php, env, progress, cancel: Cancel::default() }
    }

    fn say(&self, s: impl Into<String>) {
        (self.progress)(s.into());
    }

    fn php_exe(&self) -> Result<PathBuf, String> {
        let (v, dir) = self.php.as_ref().ok_or("PHP is not installed. Install it on the Components page.")?;
        ensure_php_ini(self.layout, self.settings, v, dir);
        Ok(dir.join("php.exe"))
    }

    /// Runs `php <args>` in `cwd`, streaming the output to the progress lines.
    fn php(&self, args: &[String], cwd: &Path, timeout: Duration) -> Result<String, String> {
        let exe = self.php_exe()?;
        let (ok, out) = run_streaming(&exe, args, cwd, &self.env, timeout, Some(&self.cancel), &|l| (self.progress)(l))?;
        if ok {
            Ok(out)
        } else {
            Err(last_lines(&out, 6))
        }
    }

    fn composer_create(&self, package: &str, name: &str) -> Result<(), String> {
        let (_, dir) = crate::stack::active(self.layout, self.settings, "composer").ok_or("Composer is not installed.")?;
        let phar = dir.join("composer.phar");
        self.say(format!("Downloading {package} with Composer (this can take a few minutes)"));
        let args: Vec<String> = vec![
            phar.to_string_lossy().to_string(),
            "create-project".into(),
            package.into(),
            name.into(),
            "--prefer-dist".into(),
            "--no-interaction".into(),
            "--no-progress".into(),
            "--no-ansi".into(),
        ];
        self.php(&args, &self.layout.www, Duration::from_secs(30 * 60))
            .map(|_| ())
            .map_err(|e| format!("Composer could not create the project:\n{e}"))
    }

    /// A connection to the running MariaDB (or MySQL) that ServeForge started.
    fn database(&self) -> Option<Conn> {
        for engine in [Engine::MariaDb, Engine::MySql] {
            if crate::services::state(self.layout, engine.id()).is_running() {
                if let Some(c) = Conn::new(self.layout, self.settings, engine) {
                    return Some(c);
                }
            }
        }
        None
    }

    /// Creates the site's database when a database server is running.
    fn create_database(&self, db: &str) -> Option<Conn> {
        let Some(conn) = self.database() else {
            self.say(format!("MariaDB is not running, so no database was made. Start it, then create \"{db}\" on the Databases page."));
            return None;
        };
        let exists = conn.databases().map(|l| l.iter().any(|(n, _)| n == db)).unwrap_or(false);
        if exists {
            self.say(format!("Using the existing database \"{db}\""));
            return Some(conn);
        }
        self.say(format!("Creating the database \"{db}\" in {}", conn.engine.label()));
        match conn.create_database(db) {
            Ok(()) => Some(conn),
            Err(e) => {
                self.say(format!("The database could not be created: {e}"));
                None
            }
        }
    }
}

/// The PHP command line reads `etc\php\<version>\php.ini` (PHPRC). Writes it
/// when it does not exist yet, so that Composer has openssl, zip and the rest.
fn ensure_php_ini(layout: &Layout, settings: &Settings, version: &str, dir: &Path) {
    let ini_dir = crate::env::php_ini_dir(layout, version);
    let path = ini_dir.join("php.ini");
    if path.exists() {
        return;
    }
    let plan = crate::stack::Plan::build(layout, settings);
    let pool = crate::stack::PhpPool { version: version.to_string(), dir: dir.to_path_buf(), ports: Vec::new() };
    let base = std::fs::read_to_string(dir.join("php.ini-development")).unwrap_or_default();
    let opts = crate::stack::PhpConfig::load(layout).options(version);
    let ini = crate::stack::php_ini(&plan, &pool, &opts, &base);
    let mut reg = crate::generated::Registry::edit(&layout.etc());
    if reg.write(&path, &ini).is_ok() {
        let _ = reg.save();
    }
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end()).filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// Runs a program to the end, passing each output line to `line` as it comes.
/// Returns (success, all output).
pub fn run_streaming(
    exe: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
    cancel: Option<&Cancel>,
    line: &dyn Fn(String),
) -> Result<(bool, String), String> {
    let mut c = crate::sys::hidden_command(exe);
    c.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    crate::sys::stop_std_handle_inheritance();
    let mut child = c.spawn().map_err(|e| format!("Could not run {}: {e}", exe.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(err, tx.clone()));
    }
    drop(tx);
    let start = Instant::now();
    let mut all = String::new();
    let mut status = None;
    let mut ended_at: Option<Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(l) => {
                all.push_str(&l);
                all.push('\n');
                if !l.trim().is_empty() {
                    line(l);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if status.is_none() {
                    status = Some(child.wait().map_err(|e| e.to_string())?);
                }
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if status.is_none() {
            status = child.try_wait().map_err(|e| e.to_string())?;
            if status.is_some() {
                ended_at = Some(Instant::now());
            }
        }
        // A grandchild may keep the pipes open after the program ended: give
        // the readers a moment, then stop waiting for them.
        if let Some(t) = ended_at {
            if t.elapsed() > Duration::from_secs(3) || readers.iter().all(|r| r.is_finished()) {
                break;
            }
        } else if start.elapsed() > timeout {
            crate::sys::terminate_tree(child.id());
            let _ = child.kill();
            return Err(format!("{} did not finish in time.", exe.file_name().unwrap_or_default().to_string_lossy()));
        } else if cancel.map(|c| c.is_cancelled()).unwrap_or(false) {
            // Composer starts git, unzip and PHP children: end the whole tree we started.
            crate::sys::terminate_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(CANCELLED.into());
        }
    }
    while let Ok(l) = rx.try_recv() {
        all.push_str(&l);
        all.push('\n');
    }
    let ok = status.map(|s| s.success()).unwrap_or(false);
    Ok((ok, all))
}

fn spawn_reader(r: impl Read + Send + 'static, tx: mpsc::Sender<String>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    // Progress bars redraw with \r: keep the last state of the line.
                    let text = text.trim_end_matches(['\n', '\r']);
                    let text = text.rsplit('\r').next().unwrap_or("");
                    if tx.send(text.to_string()).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

// --------------------------------------------------------------------------------------
// .env files
// --------------------------------------------------------------------------------------

/// Sets `key` in an env-style text. A line `KEY=...` or a commented `# KEY=...`
/// is replaced (the first one); otherwise the line is added at the end.
/// `assign` is how the key and value are joined ("=" or " = ").
pub fn set_env_value(text: &str, key: &str, value: &str, assign: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let mut done = false;
    for l in text.lines() {
        if !done {
            let t = l.trim_start().trim_start_matches('#').trim_start();
            if let Some(rest) = t.strip_prefix(key) {
                if rest.trim_start().starts_with('=') {
                    out.push(format!("{key}{assign}{value}"));
                    done = true;
                    continue;
                }
            }
        }
        out.push(l.to_string());
    }
    if !done {
        if out.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
            out.push(String::new());
        }
        out.push(format!("{key}{assign}{value}"));
    }
    let mut s = out.join(nl);
    s.push_str(nl);
    s
}

/// A value for a Laravel-style `.env` file, quoted when it needs to be.
pub fn dotenv_value(v: &str) -> String {
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || "._-:/@".contains(c)) {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

fn edit_file(path: &Path, f: impl FnOnce(String) -> String) -> Result<(), String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    std::fs::write(path, f(text)).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

fn laravel_setup(ctx: &Ctx, folder: &Path, name: &str, url: &str) -> Result<(), String> {
    let env_file = folder.join(".env");
    if !env_file.exists() {
        let _ = std::fs::copy(folder.join(".env.example"), &env_file);
    }
    let db = database_name(name);
    let conn = ctx.create_database(&db);
    let s = ctx.settings;
    ctx.say("Writing .env (address, database and mail)".to_string());
    edit_file(&env_file, |mut t| {
        t = set_env_value(&t, "APP_URL", &dotenv_value(url.trim_end_matches('/')), "=");
        if let Some(c) = &conn {
            for (k, v) in [
                ("DB_CONNECTION", if c.engine == Engine::MariaDb { "mariadb" } else { "mysql" }.to_string()),
                ("DB_HOST", "127.0.0.1".to_string()),
                ("DB_PORT", c.port.to_string()),
                ("DB_DATABASE", db.clone()),
                ("DB_USERNAME", "root".to_string()),
                ("DB_PASSWORD", c.password.clone()),
            ] {
                t = set_env_value(&t, k, &dotenv_value(&v), "=");
            }
        }
        for (k, v) in [("MAIL_MAILER", "smtp".to_string()), ("MAIL_HOST", "127.0.0.1".to_string()), ("MAIL_PORT", s.ports.smtp.to_string())]
        {
            t = set_env_value(&t, k, &v, "=");
        }
        t
    })?;
    let key_missing = std::fs::read_to_string(&env_file)
        .map(|t| !t.lines().any(|l| l.trim().strip_prefix("APP_KEY=").map(|v| !v.trim().is_empty()).unwrap_or(false)))
        .unwrap_or(true);
    let artisan = |args: &[&str]| -> Result<String, String> {
        let mut a = vec!["artisan".to_string()];
        a.extend(args.iter().map(|s| s.to_string()));
        ctx.php(&a, folder, Duration::from_secs(10 * 60))
    };
    if key_missing {
        ctx.say("Generating the application key".to_string());
        artisan(&["key:generate", "--no-ansi", "--no-interaction"])?;
    }
    if conn.is_some() {
        // Laravel keeps sessions, cache and jobs in the database: make the tables.
        ctx.say("Creating the tables (php artisan migrate)".to_string());
        if let Err(e) = artisan(&["migrate", "--force", "--no-ansi", "--no-interaction"]) {
            ctx.say(format!("The migrations did not run: {e}. Run \"php artisan migrate\" in a terminal."));
        }
    }
    Ok(())
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn symfony_setup(ctx: &Ctx, folder: &Path, name: &str) -> Result<(), String> {
    let db = database_name(name);
    let conn = ctx.create_database(&db);
    ctx.say("Writing .env.local (database and mail)".to_string());
    let mut t = String::from("# Written by ServeForge for this PC only (not committed).\n");
    if let Some(c) = &conn {
        let version = crate::stack::active(ctx.layout, ctx.settings, c.engine.component()).map(|a| a.0).unwrap_or_default();
        let server = if c.engine == Engine::MariaDb { format!("mariadb-{version}") } else { version };
        t += &format!(
            "DATABASE_URL=\"mysql://root:{}@127.0.0.1:{}/{db}?serverVersion={server}&charset=utf8mb4\"\n",
            url_encode(&c.password),
            c.port
        );
    }
    t += &format!("MAILER_DSN=smtp://127.0.0.1:{}\n", ctx.settings.ports.smtp);
    write_new(&folder.join(".env.local"), &t)
}

fn codeigniter_setup(ctx: &Ctx, folder: &Path, name: &str, url: &str) -> Result<(), String> {
    let env_file = folder.join(".env");
    if !env_file.exists() {
        let _ = std::fs::copy(folder.join("env"), &env_file);
    }
    let db = database_name(name);
    let conn = ctx.create_database(&db);
    let s = ctx.settings;
    ctx.say("Writing .env (development mode, address, database and mail)".to_string());
    let q = |v: &str| format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'"));
    edit_file(&env_file, |mut t| {
        t = set_env_value(&t, "CI_ENVIRONMENT", "development", " = ");
        t = set_env_value(&t, "app.baseURL", &q(url), " = ");
        if let Some(c) = &conn {
            for (k, v) in [
                ("database.default.hostname", "127.0.0.1".to_string()),
                ("database.default.database", db.clone()),
                ("database.default.username", "root".to_string()),
                ("database.default.password", q(&c.password)),
                ("database.default.DBDriver", "MySQLi".to_string()),
                ("database.default.port", c.port.to_string()),
            ] {
                t = set_env_value(&t, k, &v, " = ");
            }
        }
        for (k, v) in [
            ("email.protocol", "smtp".to_string()),
            ("email.SMTPHost", "127.0.0.1".to_string()),
            ("email.SMTPPort", s.ports.smtp.to_string()),
        ] {
            t = set_env_value(&t, k, &v, " = ");
        }
        t
    })
}

// --------------------------------------------------------------------------------------
// WordPress
// --------------------------------------------------------------------------------------

const WP_ZIP: &str = "https://wordpress.org/latest.zip";
const WP_SHA1: &str = "https://wordpress.org/latest.zip.sha1";

fn wordpress_download(ctx: &Ctx, folder: &Path) -> Result<(), String> {
    let wp = crate::stack::active(ctx.layout, ctx.settings, "wp-cli");
    if let (Some((_, wp_dir)), Some(_)) = (wp, ctx.php.as_ref()) {
        ctx.say("Downloading WordPress with WP-CLI".to_string());
        let args = vec![
            wp_dir.join("wp-cli.phar").to_string_lossy().to_string(),
            "core".into(),
            "download".into(),
            format!("--path={}", folder.display()),
            "--no-color".into(),
        ];
        match ctx.php(&args, &ctx.layout.www, Duration::from_secs(15 * 60)) {
            Ok(_) if folder.join("wp-config-sample.php").exists() => return Ok(()),
            Ok(_) => ctx.say("WP-CLI did not finish the download; trying wordpress.org directly".to_string()),
            Err(e) => {
                ctx.say(format!("WP-CLI could not download WordPress ({}); trying wordpress.org directly", e.lines().last().unwrap_or("")))
            }
        }
        if folder.exists() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
    let dl = ctx.layout.downloads();
    std::fs::create_dir_all(&dl).map_err(|e| e.to_string())?;
    let zip = dl.join("wordpress-latest.zip");
    let mut verified = false;
    for _ in 0..2 {
        ctx.say("Fetching the published SHA-1 of the latest WordPress".to_string());
        let expected = http_text(WP_SHA1)?;
        let expected = expected.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if expected.len() != 40 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("wordpress.org did not return a valid SHA-1 for the download.".into());
        }
        ctx.say(format!("Downloading {WP_ZIP}"));
        http_download(WP_ZIP, &zip, &ctx.cancel, &|l| ctx.say(l))?;
        ctx.say("Checking the SHA-1".to_string());
        let got = sha1_file(&zip).map_err(|e| e.to_string())?;
        if got == expected {
            verified = true;
            break;
        }
        // A new release may have come out between the two requests.
        let _ = std::fs::remove_file(&zip);
    }
    if !verified {
        return Err("The WordPress download does not match its published SHA-1, so it was not used.".into());
    }
    ctx.say("Unpacking WordPress".to_string());
    let job = crate::packages::Job::default();
    let r = crate::packages::unzip(&zip, folder, Some("wordpress"), &job);
    let _ = std::fs::remove_file(&zip);
    r
}

fn agent() -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("ServeForge/", env!("CARGO_PKG_VERSION")))
        .https_only(true);
    if let Ok(tls) = native_tls::TlsConnector::new() {
        b = b.tls_connector(std::sync::Arc::new(tls));
    }
    b.build()
}

fn http_text(url: &str) -> Result<String, String> {
    agent()
        .get(url)
        .call()
        .map_err(|e| format!("Could not reach {url}: {e}"))?
        .into_string()
        .map_err(|e| format!("Could not read {url}: {e}"))
}

fn http_download(url: &str, dest: &Path, cancel: &Cancel, say: &dyn Fn(String)) -> Result<(), String> {
    let resp = agent().get(url).call().map_err(|e| format!("Could not download {url}: {e}"))?;
    let total: u64 = resp.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut r = resp.into_reader();
    let mut f = std::fs::File::create(dest).map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
    let mut buf = vec![0u8; 1 << 16];
    let (mut done, mut next) = (0u64, 0.25f64);
    loop {
        if cancel.is_cancelled() {
            drop(f);
            let _ = std::fs::remove_file(dest);
            return Err(CANCELLED.into());
        }
        let n = r.read(&mut buf).map_err(|e| format!("The download stopped: {e}"))?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        if total > 0 && done as f64 / total as f64 >= next {
            say(format!("Downloaded {} of {}", crate::paths::fmt_bytes(done), crate::paths::fmt_bytes(total)));
            next += 0.25;
        }
    }
    f.flush().map_err(|e| e.to_string())
}

/// `db.php` of a blank PHP site: its database settings, for `require`.
pub fn db_php(db: &str, port: u16, password: &str) -> String {
    format!(
        "<?php
// The database of this site, made by ServeForge. Use it like this:
//   $db = require __DIR__ . '/db.php';
//   $pdo = new PDO($db['dsn'], $db['user'], $db['password']);
return [
    'dsn' => 'mysql:host=127.0.0.1;port={port};dbname={db};charset=utf8mb4',
    'user' => 'root',
    'password' => '{}',
];
",
        php_str(password)
    )
}

/// A string safe inside single quotes in PHP.
fn php_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

/// `wp-config.php` from WordPress's own sample: database settings and fresh salts.
pub fn wp_config(sample: &str, db: &str, password: &str, host: &str) -> String {
    let mut t = sample
        .replace("'database_name_here'", &format!("'{}'", php_str(db)))
        .replace("'username_here'", "'root'")
        .replace("'password_here'", &format!("'{}'", php_str(password)))
        .replace("'localhost'", &format!("'{}'", php_str(host)));
    while let Some(i) = t.find("'put your unique phrase here'") {
        let salt = crate::sys::random_token(64);
        t.replace_range(i..i + "'put your unique phrase here'".len(), &format!("'{salt}'"));
    }
    t
}

fn wordpress_setup(ctx: &Ctx, folder: &Path, name: &str) -> Result<(), String> {
    let db = database_name(name);
    let conn = ctx.create_database(&db);
    let (port, password) = match &conn {
        Some(c) => (c.port, c.password.clone()),
        None => (ctx.settings.ports.mysql, ctx.settings.db_password()),
    };
    ctx.say("Writing wp-config.php with fresh security keys".to_string());
    let sample = std::fs::read_to_string(folder.join("wp-config-sample.php"))
        .map_err(|_| "wp-config-sample.php is missing from the WordPress download.".to_string())?;
    write_new(&folder.join("wp-config.php"), &wp_config(&sample, &db, &password, &format!("127.0.0.1:{port}")))
}

// --------------------------------------------------------------------------------------
// SHA-1 (only to check WordPress against the checksum wordpress.org publishes)
// --------------------------------------------------------------------------------------

/// SHA-1 of bytes, as lower-case hex.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut s = Sha1::new();
    s.update(data);
    s.finish()
}

fn sha1_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut s = Sha1::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        s.update(&buf[..n]);
    }
    Ok(s.finish())
}

struct Sha1 {
    h: [u32; 5],
    buf: Vec<u8>,
    len: u64,
}

impl Sha1 {
    fn new() -> Sha1 {
        Sha1 { h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0], buf: Vec::with_capacity(64), len: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.buf.is_empty() {
            let take = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == 64 {
                let block: [u8; 64] = self.buf[..].try_into().unwrap_or([0; 64]);
                self.block(&block);
                self.buf.clear();
            }
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap_or([0; 64]);
            self.block(&block);
            data = &data[64..];
        }
        self.buf.extend_from_slice(data);
    }

    fn block(&mut self, b: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut bb, mut c, mut d, mut e] = self.h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((bb & c) | (!bb & d), 0x5A827999),
                20..=39 => (bb ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((bb & c) | (bb & d) | (c & d), 0x8F1BBCDC),
                _ => (bb ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = bb.rotate_left(30);
            bb = a;
            a = t;
        }
        for (h, v) in self.h.iter_mut().zip([a, bb, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }

    fn finish(mut self) -> String {
        let bits = self.len.wrapping_mul(8);
        let mut pad = vec![0x80u8];
        while (self.buf.len() + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        let len = self.len;
        self.update(&pad);
        self.len = len;
        self.h.iter().map(|v| format!("{v:08x}")).collect()
    }
}

// --------------------------------------------------------------------------------------
// Removing a site
// --------------------------------------------------------------------------------------

/// Forgets a site's choices and its generated web server files (they are
/// written fresh with the defaults). With `recycle`, the folder goes to the
/// Recycle Bin, which removes the site; its certificate is deleted too.
pub fn remove_site(layout: &Layout, site: &Site, recycle: bool) -> Result<(), String> {
    if recycle {
        // The folder first: if Windows refuses (a file is open), nothing else changes.
        recycle_path(&site.folder)?;
    }
    let mut store = SiteStore::load(&layout.sites_file());
    if store.sites.remove(&site.name).is_some() {
        store.save(&layout.sites_file())?;
    }
    let mut reg = crate::generated::Registry::edit(&layout.etc());
    for server in ["apache", "nginx"] {
        let p = layout.etc().join(server).join("sites").join(format!("{}.conf", site.name));
        let _ = reg.reset(&p);
    }
    let _ = reg.save();
    drop(reg);
    if recycle {
        for ext in ["crt", "key"] {
            let _ = std::fs::remove_file(layout.ssl().join("sites").join(format!("{}.{ext}", site.name)));
        }
    }
    Ok(())
}

/// Moves a file or folder to the Recycle Bin (never a permanent delete).
pub fn recycle_path(path: &Path) -> Result<(), String> {
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE,
        SHFILEOPSTRUCTW,
    };
    let Ok(md) = std::fs::symlink_metadata(path) else { return Ok(()) };
    if md.file_type().is_symlink() {
        // A link to a project elsewhere: only the link goes, never the project.
        return std::fs::remove_dir(path)
            .or_else(|_| std::fs::remove_file(path))
            .map_err(|e| format!("Could not remove the link {}: {e}", path.display()));
    }
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut text = full.to_string_lossy().to_string();
    // SHFileOperation does not understand the \\?\ prefix canonicalize adds.
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        text = format!(r"\\{rest}");
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        text = rest.to_string();
    }
    // A double-NUL-terminated list of one path.
    let mut from: Vec<u16> = text.encode_utf16().collect();
    from.push(0);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        // Without FOF_WANTNUKEWARNING a folder that does not fit into the
        // Recycle Bin (or on a drive without one) would be deleted for good.
        fFlags: (FOF_WANTNUKEWARNING.0 | FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    // SAFETY: `from` is a valid double-NUL-terminated wide string that outlives the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(format!(
            "Windows could not move {} to the Recycle Bin (code {r}). Close programs that use files in it and try again.",
            path.display()
        ));
    }
    if path.exists() {
        return Err(format!("{} is still there; Windows did not move it.", path.display()));
    }
    Ok(())
}

// --------------------------------------------------------------------------------------
// Templates
// --------------------------------------------------------------------------------------

const PAGE_STYLE: &str = r#"  <style>
    :root { color-scheme: light dark; --bg: #f3f6f8; --card: #fff; --text: #141f29; --muted: #566572; --accent: #0f766e; --border: #d9e1e7; }
    @media (prefers-color-scheme: dark) { :root { --bg: #0f1418; --card: #161d23; --text: #e8eef2; --muted: #9aa8b3; --accent: #2dd4bf; --border: #26313a; } }
    * { box-sizing: border-box; }
    body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--text);
           font: 16px/1.6 "Segoe UI", system-ui, -apple-system, sans-serif; }
    main { width: min(560px, calc(100% - 32px)); background: var(--card); border: 1px solid var(--border); border-radius: 16px; padding: 36px 40px; }
    .tag { display: inline-block; margin: 0 0 14px; padding: 2px 10px; border-radius: 999px; font-size: 13px; font-weight: 600;
           color: var(--accent); background: color-mix(in srgb, var(--accent) 14%, transparent); }
    h1 { margin: 0 0 8px; font-size: 30px; font-weight: 600; letter-spacing: -0.01em; }
    p { margin: 0 0 10px; color: var(--muted); }
    code { font: 14px Consolas, "Cascadia Mono", monospace; color: var(--text); word-break: break-all; }
    .meta { margin-top: 22px; padding-top: 14px; border-top: 1px solid var(--border); font-size: 14px; }
  </style>
"#;

const PHP_INDEX_BODY: &str = r#"<?php
// A starting point written by ServeForge. Replace it with your own code.
$software = $_SERVER['SERVER_SOFTWARE'] ?? 'web server';
?>
<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>@NAME@</title>
@STYLE@</head>
<body>
  <main>
    <p class="tag">PHP site</p>
    <h1>@NAME@</h1>
    <p>Your site is ready. Edit <code>index.php</code> to start building.</p>
    <p><code>@FOLDER@</code></p>
<?php if (is_file(__DIR__ . '/db.php')): $db = require __DIR__ . '/db.php';
  try { new PDO($db['dsn'], $db['user'], $db['password']); $connected = true; } catch (Throwable $e) { $connected = false; }
  preg_match('/dbname=([^;]+)/', $db['dsn'], $m); ?>
    <p>Database <code><?= htmlspecialchars($m[1] ?? '') ?></code>: <?= $connected ? 'connected' : 'not reachable (is MariaDB running?)' ?>. Its settings are in <code>db.php</code>.</p>
<?php endif; ?>
    <p class="meta">PHP <?= htmlspecialchars(PHP_VERSION) ?> on <?= htmlspecialchars($software) ?> &middot; served by ServeForge</p>
  </main>
</body>
</html>
"#;

const STATIC_INDEX_BODY: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>@NAME@</title>
@STYLE@</head>
<body>
  <main>
    <p class="tag">Static site</p>
    <h1>@NAME@</h1>
    <p>Your site is ready. Edit <code>index.html</code> and add your CSS, JavaScript and images next to it.</p>
    <p><code>@FOLDER@</code></p>
    <p class="meta">Plain files, served by ServeForge</p>
  </main>
</body>
</html>
"#;

const NODE_PACKAGE: &str = r#"{
  "name": "@NAME@",
  "version": "1.0.0",
  "private": true,
  "description": "A Node.js app made by ServeForge",
  "main": "server.js",
  "scripts": {
    "start": "node server.js",
    "dev": "node --watch server.js"
  }
}
"#;

const NODE_SERVER: &str = r#"// A tiny web server with no dependencies, written by ServeForge.
// ServeForge's web server passes the site's address to this port; start it
// with "npm start" (or "npm run dev" to restart on every change).
const http = require('node:http');

const port = Number(process.env.PORT) || @PORT@;

const page = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>@NAME@</title>
<style>
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: #0f1418; color: #e8eef2;
         font: 16px/1.6 "Segoe UI", system-ui, sans-serif; }
  main { width: min(560px, calc(100% - 32px)); background: #161d23; border: 1px solid #26313a; border-radius: 16px; padding: 36px 40px; }
  h1 { margin: 0 0 8px; font-weight: 600; } p { color: #9aa8b3; margin: 0 0 10px; } code { color: #2dd4bf; }
</style></head>
<body><main><h1>@NAME@</h1><p>Your Node.js app is running. Edit <code>server.js</code> to change this page.</p>
<p>Node ${process.version} on port ${port}</p></main></body>
</html>`;

http
  .createServer((req, res) => {
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    res.end(page);
  })
  .listen(port, '127.0.0.1', () => {
    console.log(`@NAME@ is running on http://127.0.0.1:${port}/`);
  });
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (PathBuf, Layout) {
        let root = std::env::temp_dir().join(format!("sf-scaffold-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let layout = Layout::new(&root, root.join("www"));
        (root, layout)
    }

    #[test]
    fn kinds_round_trip() {
        for k in Kind::ALL {
            assert_eq!(Kind::from_id(k.id()), Some(k));
            assert!(!k.description().is_empty());
        }
        assert_eq!(kind_label(""), "PHP");
        assert_eq!(kind_label("wordpress"), "WordPress");
        assert_eq!(Kind::Laravel.docroot(), "public");
    }

    #[test]
    fn names_are_checked() {
        let (root, layout) = setup("names");
        std::fs::create_dir_all(layout.www.join("Shop")).unwrap();
        assert!(check_name(&layout, "blog").is_ok());
        assert!(check_name(&layout, "Blog").is_err());
        assert!(check_name(&layout, "").is_err());
        assert!(check_name(&layout, "localhost").is_err());
        // "Shop" is the site "shop" already.
        assert!(check_name(&layout, "shop").is_err());
        assert_eq!(database_name("my-shop"), "my_shop");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_components_are_named() {
        let (root, layout) = setup("missing");
        let s = Settings::default();
        assert_eq!(missing(&layout, &s, Kind::Laravel), vec!["php", "composer"]);
        assert_eq!(
            missing_message(Kind::Laravel, &["php", "composer"]),
            "Laravel needs PHP and Composer. Install them on the Components page."
        );
        assert_eq!(missing_message(Kind::Node, &["node"]), "Node.js app needs Node.js. Install it on the Components page.");
        assert!(missing(&layout, &s, Kind::Static).is_empty());
        let err = create(&layout, &s, "app", Kind::Laravel, &Options::default(), |_| {}).unwrap_err();
        assert!(err.contains("Composer"));
        // Nothing was left behind.
        assert!(!layout.www.join("app").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn local_kinds_write_files_and_the_store() {
        let (root, layout) = setup("local");
        let s = Settings::default();
        let lines = std::cell::RefCell::new(Vec::new());
        let site =
            create(&layout, &s, "hello", Kind::Php, &Options { php: "8.4".into(), ..Default::default() }, |l| lines.borrow_mut().push(l))
                .unwrap();
        let index = std::fs::read_to_string(layout.www.join("hello/index.php")).unwrap();
        assert!(index.contains("<h1>hello</h1>") && index.contains("PHP_VERSION"));
        assert!(!index.contains("@STYLE@") && !index.contains("@NAME@"));
        assert_eq!(site.options.kind, "php");
        assert!(lines.borrow().iter().any(|l| l.starts_with("Done")));

        create(&layout, &s, "docs", Kind::Static, &Options::default(), |_| {}).unwrap();
        assert!(layout.www.join("docs/index.html").exists());

        assert!(create(&layout, &s, "app", Kind::Node, &Options::default(), |_| {}).unwrap_err().contains("Node.js"));
        let node_dir = layout.component_version("node", "24.1.0");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(node_dir.join(crate::packages::MARKER), "{}").unwrap();
        let node = create(&layout, &s, "app", Kind::Node, &Options::default(), |_| {}).unwrap();
        let port = node.options.proxy_port.unwrap();
        assert!(port >= 3000);
        assert_eq!(node.options.app_command, "node server.js");
        let server = std::fs::read_to_string(layout.www.join("app/server.js")).unwrap();
        assert!(server.contains(&format!("|| {port};")));
        let pkg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(layout.www.join("app/package.json")).unwrap()).unwrap();
        assert_eq!(pkg["name"], "app");

        let store = SiteStore::load(&layout.sites_file());
        assert_eq!(store.sites["hello"].php, "8.4");
        assert_eq!(store.sites["docs"].kind, "static");
        assert_eq!(store.sites["app"].proxy_port, Some(port));
        // A second site with the same name is refused and the first one is kept.
        assert!(create(&layout, &s, "hello", Kind::Static, &Options::default(), |_| {}).is_err());
        assert!(layout.www.join("hello/index.php").exists());

        // Removing forgets the choices; the folder stays unless recycled.
        remove_site(&layout, &site, false).unwrap();
        assert!(!SiteStore::load(&layout.sites_file()).sites.contains_key("hello"));
        assert!(layout.www.join("hello").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_files() {
        let t = "APP_NAME=Laravel\nAPP_URL=http://localhost\n\n# DB_HOST=127.0.0.1\n# DB_PORT=3306\n";
        let t = set_env_value(t, "APP_URL", "https://shop.localhost", "=");
        let t = set_env_value(&t, "DB_PORT", "3307", "=");
        let t = set_env_value(&t, "MAIL_PORT", "1025", "=");
        assert!(t.contains("APP_URL=https://shop.localhost\n"));
        assert!(t.contains("\nDB_PORT=3307\n"));
        assert!(t.contains("# DB_HOST=127.0.0.1"));
        assert!(t.ends_with("\nMAIL_PORT=1025\n"));
        // DB_HOST must not match DB_HOSTNAME.
        let t2 = set_env_value("DB_HOSTNAME=x\n", "DB_HOST", "y", "=");
        assert_eq!(t2, "DB_HOSTNAME=x\n\nDB_HOST=y\n");
        let ci = set_env_value("# CI_ENVIRONMENT = production\r\n", "CI_ENVIRONMENT", "development", " = ");
        assert_eq!(ci, "CI_ENVIRONMENT = development\r\n");
        assert_eq!(dotenv_value("root"), "root");
        assert_eq!(dotenv_value(""), "''");
        assert_eq!(dotenv_value("a b'c"), "'a b\\'c'");
        assert_eq!(url_encode("p@ss word"), "p%40ss%20word");
    }

    #[test]
    fn wordpress_config_from_sample() {
        let sample = "define( 'DB_NAME', 'database_name_here' );\ndefine( 'DB_USER', 'username_here' );\ndefine( 'DB_PASSWORD', 'password_here' );\ndefine( 'DB_HOST', 'localhost' );\ndefine( 'AUTH_KEY', 'put your unique phrase here' );\ndefine( 'NONCE_SALT', 'put your unique phrase here' );\n";
        let c = wp_config(sample, "blog", "it's", "127.0.0.1:3306");
        assert!(c.contains("'DB_NAME', 'blog'"));
        assert!(c.contains("'DB_USER', 'root'"));
        assert!(c.contains("'DB_PASSWORD', 'it\\'s'"));
        assert!(c.contains("'DB_HOST', '127.0.0.1:3306'"));
        assert!(!c.contains("put your unique phrase here"));
        let salts: Vec<&str> =
            c.lines().filter(|l| l.contains("_KEY") || l.contains("_SALT")).filter_map(|l| l.split('\'').nth(3)).collect();
        assert_eq!(salts.len(), 2);
        assert_eq!(salts[0].len(), 64);
        assert_ne!(salts[0], salts[1]);
    }

    #[test]
    fn sha1_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        let million = vec![b'a'; 1_000_000];
        assert_eq!(sha1_hex(&million), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
        // Fed in uneven pieces.
        let mut s = Sha1::new();
        for chunk in million.chunks(997) {
            s.update(chunk);
        }
        assert_eq!(s.finish(), "34aa973cd4c4daa4f61eeb2bdbad27316534016f");
    }

    #[test]
    fn streaming_runner_collects_lines() {
        let lines = std::cell::RefCell::new(Vec::new());
        let (ok, out) = run_streaming(
            Path::new("cmd.exe"),
            &["/c".into(), "echo one& echo two 1>&2& exit /b 3".into()],
            &std::env::temp_dir(),
            &[],
            Duration::from_secs(20),
            None,
            &|l| lines.borrow_mut().push(l),
        )
        .unwrap();
        assert!(!ok);
        assert!(out.contains("one") && out.contains("two"));
        assert_eq!(lines.borrow().len(), 2);
    }

    #[test]
    fn cancel_ends_a_running_tool_and_its_children() {
        // cmd starts ping (a child, like Composer starts git): both must end.
        let cancel = Cancel::default();
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            c2.cancel();
        });
        let t0 = Instant::now();
        let r = run_streaming(
            Path::new("cmd.exe"),
            &["/c".into(), "echo started& ping -n 60 127.0.0.1 >nul".into()],
            &std::env::temp_dir(),
            &[],
            Duration::from_secs(120),
            Some(&cancel),
            &|_| {},
        );
        t.join().unwrap();
        assert_eq!(r.unwrap_err(), CANCELLED);
        assert!(t0.elapsed() < Duration::from_secs(15), "cancel took {:?}", t0.elapsed());
    }

    #[test]
    fn blank_php_database_settings() {
        let t = db_php("my_shop", 13306, "it's");
        assert!(t.contains("'dsn' => 'mysql:host=127.0.0.1;port=13306;dbname=my_shop;charset=utf8mb4'"));
        assert!(t.contains(r"'password' => 'it\'s'"), "{t}");
        assert!(PHP_INDEX_BODY.contains("is_file(__DIR__ . '/db.php')"));
    }

    #[test]
    fn cancelled_create_leaves_nothing() {
        let (d, layout) = setup("cancel");
        let s = Settings::default();
        let opts = Options::default();
        opts.cancel.cancel();
        let r = create(&layout, &s, "hello", Kind::Static, &opts, |_| {});
        assert!(r.is_err());
        assert!(!layout.www.join("hello").exists());
        assert!(SiteStore::load(&layout.sites_file()).sites.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Moves a small folder inside the test stack to the Recycle Bin. Run by
    /// hand with SERVEFORGE_HOME set (it leaves one small item in the bin).
    #[test]
    #[ignore]
    fn live_recycle() {
        let home = PathBuf::from(std::env::var("SERVEFORGE_HOME").expect("SERVEFORGE_HOME"));
        let dir = home.join("tmp").join("sf-recycle-test");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a.txt"), "x").unwrap();
        recycle_path(&dir).unwrap();
        assert!(!dir.exists());
        // A missing path is not an error.
        recycle_path(&dir).unwrap();
    }

    /// A real create against a test stack (downloads, Composer, the database).
    /// Run by hand: set SERVEFORGE_HOME to a test folder, SF_LIVE_KIND and
    /// SF_LIVE_NAME, then `cargo test --lib live_create -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_create() {
        let home = std::env::var("SERVEFORGE_HOME").expect("SERVEFORGE_HOME");
        let kind = Kind::from_id(&std::env::var("SF_LIVE_KIND").expect("SF_LIVE_KIND")).expect("kind");
        let name = std::env::var("SF_LIVE_NAME").expect("SF_LIVE_NAME");
        let app = PathBuf::from(home);
        let settings = Settings::load(&app);
        let layout = Layout::from_settings(&settings, &app);
        let opts = Options { https: std::env::var("SF_LIVE_HTTPS").is_ok(), ..Default::default() };
        let site = create(&layout, &settings, &name, kind, &opts, |l| println!("  | {l}")).unwrap();
        println!("created {} in {}", site.name, site.folder.display());
    }
}
