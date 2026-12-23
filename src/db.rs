//! Database management through the engines' own command-line clients:
//! databases, users, passwords, import / export with progress, backups and a
//! small table browser. Passwords never appear on a command line (MariaDB /
//! MySQL get a temporary options file, PostgreSQL an environment variable of
//! the child process only).

use crate::paths::Layout;
use crate::services::{self, run_tool_with, TempFile};
use crate::settings::Settings;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    MariaDb,
    MySql,
    Postgres,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::MariaDb => "MariaDB",
            Engine::MySql => "MySQL",
            Engine::Postgres => "PostgreSQL",
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Engine::MariaDb => "mariadb",
            Engine::MySql => "mysql",
            Engine::Postgres => "postgres",
        }
    }
    pub fn component(self) -> &'static str {
        match self {
            Engine::MariaDb => "mariadb",
            Engine::MySql => "mysql",
            Engine::Postgres => "postgresql",
        }
    }
    pub fn system_databases(self) -> &'static [&'static str] {
        match self {
            Engine::Postgres => &["postgres", "template0", "template1"],
            _ => &["information_schema", "mysql", "performance_schema", "sys"],
        }
    }
}

/// How to reach one database server.
#[derive(Clone, Debug)]
pub struct Conn {
    pub engine: Engine,
    /// The component's `bin` folder.
    pub bin: PathBuf,
    pub port: u16,
    pub password: String,
    pub tmp: PathBuf,
}

impl Conn {
    pub fn new(layout: &Layout, settings: &Settings, engine: Engine) -> Option<Conn> {
        let (_, dir) = crate::stack::active(layout, settings, engine.component())?;
        Some(Conn {
            engine,
            bin: dir.join("bin"),
            port: match engine {
                Engine::MariaDb => settings.ports.mysql,
                Engine::MySql => services::mysql_port(settings),
                Engine::Postgres => settings.ports.postgres,
            },
            password: match engine {
                Engine::Postgres => settings.postgres_password(),
                _ => settings.db_password(),
            },
            tmp: layout.tmp(),
        })
    }

    fn tool(&self, names: &[&str]) -> PathBuf {
        for n in names {
            let p = self.bin.join(n);
            if p.exists() {
                return p;
            }
        }
        self.bin.join(names[0])
    }

    fn client(&self) -> PathBuf {
        match self.engine {
            Engine::Postgres => self.tool(&["psql.exe"]),
            _ => self.tool(&["mariadb.exe", "mysql.exe"]),
        }
    }

    fn dump_tool(&self) -> PathBuf {
        match self.engine {
            Engine::Postgres => self.tool(&["pg_dump.exe"]),
            _ => self.tool(&["mariadb-dump.exe", "mysqldump.exe"]),
        }
    }

    /// Credentials for the child: (leading args, env, temp file to delete).
    fn auth(&self) -> (Vec<String>, Vec<(String, String)>, Option<TempFile>) {
        match self.engine {
            Engine::Postgres => (
                vec!["-h".into(), "127.0.0.1".into(), "-p".into(), self.port.to_string(), "-U".into(), "postgres".into()],
                vec![("PGPASSWORD".into(), self.password.clone()), ("PGCLIENTENCODING".into(), "UTF8".into())],
                None,
            ),
            _ => {
                let f = self.tmp.join(format!("client-{}.cnf", crate::sys::random_token(10)));
                let _ = std::fs::create_dir_all(&self.tmp);
                let content = format!(
                    "[client]\nuser=root\npassword=\"{}\"\nhost=127.0.0.1\nport={}\ndefault-character-set=utf8mb4\n",
                    self.password.replace('\\', "\\\\").replace('"', "\\\""),
                    self.port
                );
                let _ = std::fs::write(&f, content);
                (vec![format!("--defaults-extra-file={}", f.display())], vec![], Some(TempFile(f)))
            }
        }
    }

    /// Runs SQL and returns the result table.
    pub fn query(&self, db: Option<&str>, sql: &str) -> Result<Table, String> {
        let (mut args, env, _tmp) = self.auth();
        // The clients read their arguments in the ANSI code page, which loses
        // Kurdish, Arabic and other text, and other programs can read command
        // lines (new passwords are in the SQL): it goes through a UTF-8 file.
        let f = self.tmp.join(format!("query-{}.sql", crate::sys::random_token(10)));
        let _ = std::fs::create_dir_all(&self.tmp);
        let sql_file = TempFile(f.clone());
        std::fs::write(&f, sql).map_err(|e| format!("Could not write a temporary file: {e}"))?;
        let mut input = None;
        match self.engine {
            Engine::Postgres => {
                args.extend([
                    "-d".into(),
                    db.unwrap_or("postgres").to_string(),
                    "-X".into(),
                    "-q".into(),
                    "-A".into(),
                    "-F".into(),
                    "\u{1f}".into(),
                    "-R".into(),
                    "\u{1e}".into(),
                    "-P".into(),
                    "footer=off".into(),
                    "-P".into(),
                    "null=\u{1}".into(),
                    "-v".into(),
                    "ON_ERROR_STOP=1".into(),
                    "-f".into(),
                    f.to_string_lossy().to_string(),
                ]);
            }
            _ => {
                args.extend(["--batch".into(), "--column-names".into()]);
                if let Some(d) = db {
                    args.push(format!("--database={d}"));
                }
                input = Some(f.as_path());
            }
        }
        let (ok, out) = run_tool_with(&self.client(), &args, &self.bin, &env, Duration::from_secs(120), input)?;
        drop(sql_file);
        if !ok {
            return Err(clean_error(&without_echo(&out, &f)));
        }
        Ok(match self.engine {
            Engine::Postgres => parse_pg(&out),
            _ => parse_mysql_batch(&out),
        })
    }

    pub fn exec(&self, db: Option<&str>, sql: &str) -> Result<(), String> {
        self.query(db, sql).map(|_| ())
    }

    pub fn databases(&self) -> Result<Vec<(String, u64)>, String> {
        let sql = match self.engine {
            Engine::Postgres => "SELECT datname, pg_database_size(datname) FROM pg_database WHERE NOT datistemplate ORDER BY 1",
            _ => "SELECT s.schema_name, COALESCE(SUM(t.data_length + t.index_length), 0) FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema = s.schema_name GROUP BY s.schema_name ORDER BY 1",
        };
        let t = self.query(None, sql)?;
        Ok(t.rows
            .into_iter()
            .filter_map(|r| {
                let name = r.first()?.clone()?;
                let size = r.get(1).cloned().flatten().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                Some((name, size as u64))
            })
            .collect())
    }

    pub fn create_database(&self, name: &str) -> Result<(), String> {
        valid_new_identifier(name)?;
        match self.engine {
            Engine::Postgres => self.exec(None, &format!("CREATE DATABASE {} ENCODING 'UTF8'", pg_ident(name))),
            _ => self.exec(None, &format!("CREATE DATABASE {} CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci", my_ident(name))),
        }
    }

    pub fn drop_database(&self, name: &str) -> Result<(), String> {
        valid_identifier(name)?;
        if self.engine.system_databases().contains(&name) {
            return Err(format!("{name} is a system database and is not deleted."));
        }
        match self.engine {
            Engine::Postgres => self.exec(None, &format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", pg_ident(name))),
            _ => self.exec(None, &format!("DROP DATABASE IF EXISTS {}", my_ident(name))),
        }
    }

    pub fn users(&self) -> Result<Vec<String>, String> {
        let sql = match self.engine {
            Engine::Postgres => "SELECT rolname FROM pg_roles WHERE rolcanlogin ORDER BY 1",
            _ => "SELECT CONCAT(user, '@', host) FROM mysql.user WHERE host <> '' ORDER BY 1",
        };
        Ok(self.query(None, sql)?.rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect())
    }

    /// Creates a login with full rights on one database (or on all when `db` is empty).
    pub fn create_user(&self, name: &str, password: &str, db: &str) -> Result<(), String> {
        valid_new_identifier(name)?;
        if !db.is_empty() {
            valid_identifier(db)?;
        }
        match self.engine {
            Engine::Postgres => {
                self.exec(None, &format!("CREATE ROLE {} LOGIN PASSWORD {}", pg_ident(name), pg_str(password)))?;
                if !db.is_empty() {
                    self.exec(None, &format!("ALTER DATABASE {} OWNER TO {}", pg_ident(db), pg_ident(name)))?;
                }
                Ok(())
            }
            _ => {
                let on = if db.is_empty() { "*.*".to_string() } else { format!("{}.*", my_ident(db)) };
                for host in ["localhost", "127.0.0.1"] {
                    self.exec(None, &format!("CREATE USER IF NOT EXISTS {}@{} IDENTIFIED BY {}", my_str(name), my_str(host), my_str(password)))?;
                    self.exec(None, &format!("GRANT ALL PRIVILEGES ON {on} TO {}@{}", my_str(name), my_str(host)))?;
                }
                self.exec(None, "FLUSH PRIVILEGES")
            }
        }
    }

    pub fn drop_user(&self, user: &str) -> Result<(), String> {
        match self.engine {
            Engine::Postgres => {
                valid_identifier(user)?;
                if user == "postgres" {
                    return Err("The postgres account is needed by ServeForge.".into());
                }
                self.exec(None, &format!("DROP ROLE IF EXISTS {}", pg_ident(user)))
            }
            _ => {
                let (name, host) = user.split_once('@').unwrap_or((user, "localhost"));
                if name == "root" || name.starts_with("mariadb.") || name.starts_with("mysql.") {
                    return Err(format!("{name} is a system account and is not deleted."));
                }
                self.exec(None, &format!("DROP USER IF EXISTS {}@{}", my_str(name), my_str(host)))
            }
        }
    }

    /// Changes the administrator password (root / postgres). The caller stores the new one.
    pub fn set_admin_password(&self, new: &str) -> Result<(), String> {
        match self.engine {
            Engine::Postgres => self.exec(None, &format!("ALTER ROLE postgres PASSWORD {}", pg_str(new))),
            _ => {
                // One statement for every local root account: after the first
                // change a new connection would need the new password.
                let hosts = self.query(None, "SELECT host FROM mysql.user WHERE user = 'root'")?;
                let sql: Vec<String> = hosts
                    .rows
                    .into_iter()
                    .filter_map(|r| r.into_iter().next().flatten())
                    .filter(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "::1"))
                    .map(|h| format!("ALTER USER 'root'@{} IDENTIFIED BY {}", my_str(&h), my_str(new)))
                    .collect();
                if sql.is_empty() {
                    return Err("The root account was not found.".into());
                }
                self.exec(None, &sql.join("; "))
            }
        }
    }

    pub fn tables(&self, db: &str) -> Result<Vec<(String, u64)>, String> {
        valid_identifier(db)?;
        let sql = match self.engine {
            Engine::Postgres => "SELECT schemaname || '.' || relname, n_live_tup FROM pg_stat_user_tables ORDER BY 1".to_string(),
            _ => format!("SELECT table_name, COALESCE(table_rows, 0) FROM information_schema.tables WHERE table_schema = {} ORDER BY 1", my_str(db)),
        };
        let t = self.query(Some(db), &sql)?;
        Ok(t.rows
            .into_iter()
            .filter_map(|r| {
                let n = r.first()?.clone()?;
                let c = r.get(1).cloned().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
                Some((n, c))
            })
            .collect())
    }

    /// The first rows of a table (for the built-in browser).
    pub fn rows(&self, db: &str, table: &str, limit: u32, offset: u32) -> Result<Table, String> {
        let t = match self.engine {
            Engine::Postgres => table.splitn(2, '.').map(pg_ident).collect::<Vec<_>>().join("."),
            _ => my_ident(table),
        };
        self.query(Some(db), &format!("SELECT * FROM {t} LIMIT {limit} OFFSET {offset}"))
    }
}

/// A query result. `None` = SQL NULL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

/// Parses `mysql --batch` output (tab separated, backslash escapes, NULL).
pub fn parse_mysql_batch(out: &str) -> Table {
    let unescape = |s: &str| -> Option<String> {
        if s == "NULL" {
            return None;
        }
        let mut r = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some('n') => r.push('\n'),
                    Some('t') => r.push('\t'),
                    Some('0') => r.push('\0'),
                    Some('\\') => r.push('\\'),
                    Some(o) => {
                        r.push('\\');
                        r.push(o)
                    }
                    None => r.push('\\'),
                }
            } else {
                r.push(c);
            }
        }
        Some(r)
    };
    // Messages of the client itself come before the column names; a row may
    // start with the same words.
    let mut lines = out.lines().skip_while(|l| l.starts_with("Warning: ") || l.starts_with("mysql: ") || l.starts_with("mariadb: "));
    let Some(head) = lines.next() else {
        return Table::default();
    };
    Table {
        columns: head.split('\t').map(|s| s.to_string()).collect(),
        rows: lines.map(|l| l.split('\t').map(unescape).collect()).collect(),
    }
}

/// Parses psql's unaligned output with unit / record separators.
pub fn parse_pg(out: &str) -> Table {
    let mut recs = out.trim_end_matches(['\n', '\r']).split('\u{1e}').filter(|r| !r.is_empty());
    let Some(head) = recs.next() else {
        return Table::default();
    };
    let cell = |s: &str| if s == "\u{1}" { None } else { Some(s.to_string()) };
    Table {
        columns: head.trim_start_matches(['\n', '\r']).split('\u{1f}').map(|s| s.to_string()).collect(),
        rows: recs.map(|r| r.trim_start_matches(['\n', '\r']).split('\u{1f}').map(cell).collect()).collect(),
    }
}

/// Drops what the clients add when the SQL comes from a file: MariaDB and
/// MySQL repeat the statement (it may hold a password) between two lines of
/// hyphens, psql names the file.
fn without_echo(out: &str, file: &Path) -> String {
    let mut text = out.replace("\r\n", "\n");
    const RULE: &str = "--------------\n";
    while let Some(a) = text.find(RULE) {
        let Some(b) = text[a + RULE.len()..].find(RULE) else { break };
        text.replace_range(a..a + 2 * RULE.len() + b, "");
    }
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    text.lines()
        .map(|l| match l.strip_prefix("psql:").and_then(|r| r.split_once(name.as_str())) {
            // `:1: ERROR: ...`
            Some((_, rest)) if !name.is_empty() => rest.splitn(3, ':').nth(2).unwrap_or(rest).trim_start(),
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn clean_error(out: &str) -> String {
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| !l.contains("Using a password on the command line") && !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        "The database server did not answer. Is it running?".into()
    } else {
        lines.join("\n")
    }
}

/// Database and user names ServeForge accepts: letters, digits, _ $ -.
pub fn valid_identifier(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 63 {
        return Err("Use 1 to 63 characters.".into());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || "_$-".contains(c)) {
        return Err("Use letters, digits, _ and - only.".into());
    }
    Ok(())
}

/// Names of new databases and users: the tools would take one that starts
/// with a hyphen for an option.
fn valid_new_identifier(name: &str) -> Result<(), String> {
    if name.starts_with('-') {
        return Err("A name cannot start with a hyphen.".into());
    }
    valid_identifier(name)
}

pub fn my_ident(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}
pub fn my_str(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}
pub fn pg_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
pub fn pg_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// --------------------------------------------------------------------------------------
// Import and export with progress
// --------------------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct Transfer {
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
    pub result: Arc<Mutex<Option<Result<String, String>>>>,
}

impl Transfer {
    pub fn fraction(&self) -> Option<f32> {
        let t = self.total.load(Ordering::Relaxed);
        (t > 0).then(|| (self.done.load(Ordering::Relaxed) as f32 / t as f32).min(1.0))
    }
    pub fn finished(&self) -> Option<Result<String, String>> {
        self.result.lock().ok().and_then(|r| r.clone())
    }
    fn finish(&self, r: Result<String, String>) {
        if let Ok(mut g) = self.result.lock() {
            *g = Some(r);
        }
    }
}

struct Counting<R> {
    inner: R,
    done: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}
impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("Cancelled."));
        }
        let n = self.inner.read(buf)?;
        self.done.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Imports a `.sql` or `.sql.gz` file into a database (created if missing).
pub fn import(conn: &Conn, db: &str, file: &Path) -> Transfer {
    let t = Transfer::default();
    let (c, db, file, tt) = (conn.clone(), db.to_string(), file.to_path_buf(), t.clone());
    std::thread::spawn(move || tt.finish(import_blocking(&c, &db, &file, &tt)));
    t
}

pub fn import_blocking(conn: &Conn, db: &str, file: &Path, t: &Transfer) -> Result<String, String> {
    valid_identifier(db)?;
    let size = std::fs::metadata(file).map_err(|e| format!("Could not open {}: {e}", file.display()))?.len();
    t.total.store(size, Ordering::Relaxed);
    if !conn.databases()?.iter().any(|(n, _)| n == db) {
        conn.create_database(db)?;
    }
    let raw = std::fs::File::open(file).map_err(|e| e.to_string())?;
    let counted = Counting { inner: raw, done: t.done.clone(), cancel: t.cancel.clone() };
    let gz = file.to_string_lossy().to_lowercase().ends_with(".gz");
    let mut reader: Box<dyn Read> = if gz { Box::new(flate2::read::GzDecoder::new(counted)) } else { Box::new(counted) };
    let (mut args, env, _tmp) = conn.auth();
    match conn.engine {
        Engine::Postgres => args.extend(["-d".into(), db.to_string(), "-X".into(), "-q".into(), "-v".into(), "ON_ERROR_STOP=1".into()]),
        _ => args.extend([format!("--database={db}"), "--max-allowed-packet=1G".into()]),
    }
    let mut cmd = crate::sys::hidden_command(conn.client());
    cmd.args(&args).current_dir(&conn.bin).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    for (k, v) in &env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start the import: {e}"))?;
    let mut stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let copy = {
        let mut stdin = child.stdin.take().ok_or("No input to the import.")?;
        std::io::copy(&mut reader, &mut stdin)
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = err_thread.join().unwrap_or_default();
    if let Err(e) = copy {
        if t.cancel.load(Ordering::Relaxed) {
            return Err("Import cancelled; the database may be partly imported.".into());
        }
        if status.success() {
            return Err(format!("Could not read the file: {e}"));
        }
    }
    if !status.success() {
        return Err(format!("The import stopped with an error:\n{}", clean_error(&err)));
    }
    Ok(format!("Imported {} into {db}.", file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()))
}

/// Exports a database to `.sql` or `.sql.gz` (by the file name).
pub fn export(conn: &Conn, db: &str, file: &Path, size_hint: u64) -> Transfer {
    let t = Transfer::default();
    t.total.store(size_hint, Ordering::Relaxed);
    let (c, db, file, tt) = (conn.clone(), db.to_string(), file.to_path_buf(), t.clone());
    std::thread::spawn(move || tt.finish(export_blocking(&c, &db, &file, &tt)));
    t
}

pub fn export_blocking(conn: &Conn, db: &str, file: &Path, t: &Transfer) -> Result<String, String> {
    valid_identifier(db)?;
    let (mut args, env, _tmp) = conn.auth();
    match conn.engine {
        Engine::Postgres => args.extend(["-d".into(), db.to_string(), "--no-owner".into(), "--encoding=UTF8".into()]),
        _ => args.extend([
            "--single-transaction".into(),
            "--routines".into(),
            "--triggers".into(),
            "--events".into(),
            "--hex-blob".into(),
            "--default-character-set=utf8mb4".into(),
            db.to_string(),
        ]),
    }
    if let Some(p) = file.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let part = file.with_extension("part");
    let out = std::fs::File::create(&part).map_err(|e| format!("Could not write {}: {e}", part.display()))?;
    let _part = TempFile(part.clone());
    let mut cmd = crate::sys::hidden_command(conn.dump_tool());
    cmd.args(&args).current_dir(&conn.bin).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in &env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start the export: {e}"))?;
    let mut stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let gz = file.to_string_lossy().to_lowercase().ends_with(".gz");
    let mut stdout = child.stdout.take().ok_or("No output from the export.")?;
    let mut reader = Counting { inner: &mut stdout, done: t.done.clone(), cancel: t.cancel.clone() };
    let written = write_dump(&mut reader, out, gz);
    if written.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = err_thread.join().unwrap_or_default();
    if t.cancel.load(Ordering::Relaxed) {
        return Err("Export cancelled.".into());
    }
    if let Err(e) = written {
        return Err(format!("Could not write {}: {e}", file.display()));
    }
    if !status.success() {
        return Err(format!("The export failed:\n{}", clean_error(&err)));
    }
    std::fs::rename(&part, file).map_err(|e| e.to_string())?;
    Ok(format!("Exported {db} to {}.", file.display()))
}

/// Copies a dump to a file, packed or not, until it is safely on the disk.
fn write_dump(from: &mut dyn Read, out: std::fs::File, gz: bool) -> std::io::Result<()> {
    let out = std::io::BufWriter::new(out);
    let out = if gz {
        let mut w = flate2::write::GzEncoder::new(out, flate2::Compression::default());
        std::io::copy(from, &mut w)?;
        w.finish()?
    } else {
        let mut w = out;
        std::io::copy(from, &mut w)?;
        w
    };
    out.into_inner().map_err(|e| e.into_error())?.sync_all()
}

// --------------------------------------------------------------------------------------
// Backups
// --------------------------------------------------------------------------------------

pub fn backup_dir(layout: &Layout, engine: Engine) -> PathBuf {
    layout.backups().join(engine.id())
}

/// Backs up every user database of a server; keeps the newest `keep` per
/// database. One that fails does not stop the others: the files made come
/// back with what went wrong.
pub fn backup_all(layout: &Layout, conn: &Conn, keep: u32, stamp: &str) -> Result<(Vec<PathBuf>, Vec<String>), String> {
    let dir = backup_dir(layout, conn.engine);
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for (db, _) in conn.databases()? {
        if conn.engine.system_databases().contains(&db.as_str()) {
            continue;
        }
        let f = dir.join(format!("{db}-{stamp}.sql.gz"));
        match valid_new_identifier(&db).and_then(|_| export_blocking(conn, &db, &f, &Transfer::default())) {
            Ok(_) => {
                made.push(f);
                prune(&dir, &db, keep);
            }
            Err(e) => failed.push(format!("{db}: {e}")),
        }
    }
    Ok((made, failed))
}

/// Deletes the oldest backups of one database beyond `keep`.
pub fn prune(dir: &Path, db: &str, keep: u32) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| {
                    let n = n.to_string_lossy();
                    // `shop-20260101-000000.sql.gz`, not `shop-2-2026...`.
                    crate::ui::pages::databases::parse_backup_name(&n).is_some_and(|(d, _)| d == db)
                })
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    while files.len() > keep as usize {
        let _ = std::fs::remove_file(files.remove(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_batch_parsing() {
        let t = parse_mysql_batch("id\tname\tnote\n1\tA\\tB\tNULL\n2\tline\\nbreak\tx\\\\y\n");
        assert_eq!(t.columns, vec!["id", "name", "note"]);
        assert_eq!(t.rows[0], vec![Some("1".into()), Some("A\tB".into()), None]);
        assert_eq!(t.rows[1][1].as_deref(), Some("line\nbreak"));
        assert_eq!(t.rows[1][2].as_deref(), Some("x\\y"));
        assert_eq!(parse_mysql_batch(""), Table::default());
    }

    #[test]
    fn rows_that_look_like_client_messages_are_kept() {
        let t = parse_mysql_batch("mysql: [Warning] Using a password\nWarning: old name\ntext\nWarning: hot\nmysql: a row\n");
        assert_eq!(t.columns, vec!["text"]);
        assert_eq!(t.rows.len(), 2);
    }

    #[test]
    fn packed_dumps_are_whole_and_write_errors_are_reported() {
        let d = std::env::temp_dir().join(format!("sf-dump-{}", crate::sys::random_token(8)));
        std::fs::create_dir_all(&d).unwrap();
        let text = "INSERT INTO t VALUES (1);\n".repeat(5000);
        for gz in [true, false] {
            let f = d.join("x");
            write_dump(&mut text.as_bytes(), std::fs::File::create(&f).unwrap(), gz).unwrap();
            let mut back = String::new();
            let file = std::fs::File::open(&f).unwrap();
            let _ = if gz { flate2::read::GzDecoder::new(file).read_to_string(&mut back) } else { { file }.read_to_string(&mut back) };
            assert!(back == text, "gz={gz}");
            // A file that cannot be written: even a tiny dump that fits into
            // the buffers must not count as saved.
            let read_only = std::fs::File::open(&f).unwrap();
            assert!(write_dump(&mut &b"x"[..], read_only, gz).is_err(), "gz={gz}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn errors_do_not_repeat_the_statement() {
        let f = Path::new("D:\\sf\\tmp\\query-Qb9.sql");
        let m = "--------------\r\nALTER USER x IDENTIFIED BY 'secret'\r\n--------------\r\nERROR 1054 (42S22) at line 1: no\r\n";
        assert_eq!(clean_error(&without_echo(m, f)), "ERROR 1054 (42S22) at line 1: no");
        let p = "psql:D:/sf/tmp/query-Qb9.sql:1: ERROR:  column \"nope\" does not exist\nLINE 1: SELECT nope\n";
        assert_eq!(clean_error(&without_echo(p, f)), "ERROR:  column \"nope\" does not exist\nLINE 1: SELECT nope");
    }

    #[test]
    fn pg_parsing() {
        let out = "datname\u{1f}size\u{1e}shop\u{1f}8000\u{1e}empty\u{1f}\u{1}\n";
        let t = parse_pg(out);
        assert_eq!(t.columns, vec!["datname", "size"]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[1][1], None);
    }

    #[test]
    fn quoting_and_names() {
        assert_eq!(my_ident("a`b"), "`a``b`");
        assert_eq!(my_str("it's\\"), "'it''s\\\\'");
        assert_eq!(pg_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(pg_str("o'k"), "'o''k'");
        assert!(valid_identifier("shop_db-2").is_ok());
        assert!(valid_identifier("shop; DROP").is_err());
        assert!(valid_identifier("").is_err());
        assert!(valid_new_identifier("-shop").is_err() && valid_new_identifier("shop-2").is_ok());
    }

    #[test]
    fn pruning_keeps_newest() {
        let d = std::env::temp_dir().join(format!("sf-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for s in ["20260101-000000", "20260102-000000", "20260103-000000"] {
            std::fs::write(d.join(format!("shop-{s}.sql.gz")), "x").unwrap();
        }
        std::fs::write(d.join("shop-old-20250101-000000.sql.gz"), "x").unwrap();
        std::fs::write(d.join("shop-2-20250101-000000.sql.gz"), "x").unwrap();
        // Any name may be in there.
        std::fs::write(d.join("داتابەیسی پڕۆژە.sql.gz"), "x").unwrap();
        prune(&d, "shop", 2);
        assert!(!d.join("shop-20260101-000000.sql.gz").exists());
        assert!(d.join("shop-20260103-000000.sql.gz").exists());
        assert!(d.join("shop-old-20250101-000000.sql.gz").exists(), "another database's backups stay");
        assert!(d.join("shop-2-20250101-000000.sql.gz").exists(), "also when its name goes on with a digit");
        let _ = std::fs::remove_dir_all(&d);
    }
}
