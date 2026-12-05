//! Starting, stopping and watching the services of the stack.
//!
//! Services run as ordinary background processes of the current user, with
//! their output in `logs\`. What ServeForge started is recorded in
//! `run\<id>.json` (PIDs and program path), so the window, the command line
//! and a restarted ServeForge all see the same state. A recorded PID is only
//! trusted (and only ever ended) when that process still runs the recorded
//! program from the stack folder: ServeForge never ends processes it did not
//! start.

use crate::paths::{fwd, Layout};
use crate::settings::{Settings, WebServer};
use crate::stack::{self, Plan, PhpPool};
use crate::sys;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Web { server: WebServer, secondary: bool },
    Php(PhpPool),
    MariaDb,
    MySql,
    Postgres,
    Redis,
    Mail,
}

/// A service the stack can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub version: String,
    /// The component folder (empty for the mail catcher).
    pub dir: PathBuf,
    /// The program that runs (used to recognise our own processes).
    pub exe: PathBuf,
    pub ports: Vec<u16>,
    /// The group "Start all" and the autostart list use: web, mariadb, mysql, postgres, redis, mail.
    pub group: &'static str,
}

/// What was started, written to `run\<id>.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub pids: Vec<u32>,
    pub exe: String,
    pub started: i64,
    pub ports: Vec<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    Running { pids: Vec<u32>, since: i64 },
    /// Some recorded processes are gone (e.g. one php-cgi worker died).
    Degraded { pids: Vec<u32>, since: i64 },
}

impl State {
    pub fn is_running(&self) -> bool {
        !matches!(self, State::Stopped)
    }
    pub fn pids(&self) -> &[u32] {
        match self {
            State::Stopped => &[],
            State::Running { pids, .. } | State::Degraded { pids, .. } => pids,
        }
    }
}

/// The MySQL port: one above MariaDB's, so that both can run.
pub fn mysql_port(s: &Settings) -> u16 {
    s.ports.mysql.saturating_add(1)
}

fn find_exe(dir: &Path, candidates: &[&str]) -> PathBuf {
    for c in candidates {
        let p = dir.join(c);
        if p.exists() {
            return p;
        }
    }
    dir.join(candidates[0])
}

/// Everything the plan can run, in start order.
pub fn services(plan: &Plan, own_exe: &Path) -> Vec<Service> {
    let s = &plan.settings;
    let mut out = Vec::new();
    let secondary = plan.needs_secondary();
    for p in &plan.pools {
        out.push(Service {
            id: p.service_id(),
            label: format!("PHP {}", crate::catalog::major_minor(&p.version)),
            kind: Kind::Php(p.clone()),
            version: p.version.clone(),
            dir: p.dir.clone(),
            exe: p.cgi(),
            ports: p.ports.clone(),
            group: "web",
        });
    }
    let web = |server: WebServer, secondary: bool| -> Option<Service> {
        let (version, dir) = match server {
            WebServer::Apache => plan.apache.clone()?,
            WebServer::Nginx => plan.nginx.clone()?,
        };
        let exe = match server {
            WebServer::Apache => dir.join("bin").join("httpd.exe"),
            WebServer::Nginx => dir.join("nginx.exe"),
        };
        let ports = if secondary {
            vec![s.ports.http_internal]
        } else {
            let mut v = vec![s.ports.http];
            if plan.any_https() {
                v.push(s.ports.https);
            }
            for site in &plan.sites {
                if let (Some(p), true) = (site.site.options.share_port, site.server == server) {
                    v.push(p);
                }
            }
            v
        };
        Some(Service {
            id: server.id().to_string(),
            label: if secondary {
                format!("{} (for some sites)", server.label())
            } else {
                server.label().to_string()
            },
            kind: Kind::Web { server, secondary },
            version,
            dir,
            exe,
            ports,
            group: "web",
        })
    };
    let other = match plan.primary {
        WebServer::Apache => WebServer::Nginx,
        WebServer::Nginx => WebServer::Apache,
    };
    if secondary {
        out.extend(web(other, true));
    }
    out.extend(web(plan.primary, false));
    let layout = &plan.layout;
    if let Some((v, dir)) = stack::active(layout, s, "mariadb") {
        let bin = dir.join("bin");
        out.push(Service {
            id: "mariadb".into(),
            label: "MariaDB".into(),
            exe: find_exe(&bin, &["mariadbd.exe", "mysqld.exe"]),
            kind: Kind::MariaDb,
            version: v,
            dir,
            ports: vec![s.ports.mysql],
            group: "mariadb",
        });
    }
    if let Some((v, dir)) = stack::active(layout, s, "mysql") {
        out.push(Service {
            id: "mysql".into(),
            label: "MySQL".into(),
            exe: dir.join("bin").join("mysqld.exe"),
            kind: Kind::MySql,
            version: v,
            dir,
            ports: vec![mysql_port(s)],
            group: "mysql",
        });
    }
    if let Some((v, dir)) = stack::active(layout, s, "postgresql") {
        out.push(Service {
            id: "postgres".into(),
            label: "PostgreSQL".into(),
            exe: dir.join("bin").join("postgres.exe"),
            kind: Kind::Postgres,
            version: v,
            dir,
            ports: vec![s.ports.postgres],
            group: "postgres",
        });
    }
    if let Some((v, dir)) = stack::active(layout, s, "redis") {
        out.push(Service {
            id: "redis".into(),
            label: "Redis".into(),
            exe: dir.join("redis-server.exe"),
            kind: Kind::Redis,
            version: v,
            dir,
            ports: vec![s.ports.redis],
            group: "redis",
        });
    }
    out.push(Service {
        id: "mail".into(),
        label: "Mail catcher".into(),
        kind: Kind::Mail,
        version: env!("CARGO_PKG_VERSION").into(),
        dir: PathBuf::new(),
        exe: own_exe.to_path_buf(),
        ports: vec![s.ports.smtp, s.ports.mail_web],
        group: "mail",
    });
    out
}

/// Data folder of a database engine for a version (data is kept per major version).
pub fn data_dir(layout: &Layout, kind: &Kind, version: &str) -> PathBuf {
    let mm = crate::catalog::major_minor(version);
    match kind {
        Kind::MariaDb => layout.data().join(format!("mariadb-{mm}")),
        Kind::MySql => layout.data().join(format!("mysql-{mm}")),
        Kind::Postgres => layout
            .data()
            .join(format!("postgres-{}", version.split('.').next().unwrap_or("0"))),
        Kind::Redis => layout.data().join("redis"),
        _ => layout.data(),
    }
}

pub fn record_path(layout: &Layout, id: &str) -> PathBuf {
    layout.run().join(format!("{id}.json"))
}

pub fn load_record(layout: &Layout, id: &str) -> Option<Record> {
    std::fs::read_to_string(record_path(layout, id))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
}

fn save_record(layout: &Layout, id: &str, r: &Record) {
    let _ = std::fs::create_dir_all(layout.run());
    let _ = std::fs::write(record_path(layout, id), serde_json::to_string_pretty(r).unwrap_or_default());
}

fn clear_record(layout: &Layout, id: &str) {
    let _ = std::fs::remove_file(record_path(layout, id));
}

/// Is this PID still the program we started? (Path compare, case-insensitive.)
pub fn is_ours(pid: u32, exe: &str) -> bool {
    match sys::process_path(pid) {
        Some(p) => p.to_string_lossy().eq_ignore_ascii_case(exe),
        None => false,
    }
}

/// The state of a service from its record.
pub fn state(layout: &Layout, id: &str) -> State {
    let Some(rec) = load_record(layout, id) else {
        return State::Stopped;
    };
    let alive: Vec<u32> = rec
        .pids
        .iter()
        .copied()
        .filter(|p| sys::process_alive(*p) && is_ours(*p, &rec.exe))
        .collect();
    if alive.is_empty() {
        State::Stopped
    } else if alive.len() < rec.pids.len() {
        State::Degraded { pids: alive, since: rec.started }
    } else {
        State::Running { pids: alive, since: rec.started }
    }
}

pub fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// The last lines of a log file (for error messages).
pub fn tail(path: &Path, lines: usize) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(16 * 1024);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Why a start failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// Another program holds a port: (port, pid, program).
    PortBusy { port: u16, pid: u32, program: String },
    NotInstalled(String),
    Failed(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::PortBusy { port, pid, program } => write!(
                f,
                "Port {port} is already used by {program} (PID {pid}). Stop that program or use another port."
            ),
            StartError::NotInstalled(s) | StartError::Failed(s) => f.write_str(s),
        }
    }
}

/// Context for starting things.
pub struct Ctx<'a> {
    pub plan: &'a Plan,
    pub secrets: &'a stack::Secrets,
    pub own_exe: PathBuf,
}

fn out_log(layout: &Layout, id: &str) -> PathBuf {
    layout.logs().join(format!("{id}.log"))
}

fn spawn(
    layout: &Layout,
    id: &str,
    exe: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
) -> Result<u32, String> {
    use std::os::windows::process::CommandExt;
    let log = out_log(layout, id);
    let _ = std::fs::create_dir_all(layout.logs());
    let open = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| format!("Could not open {}: {e}", log.display()))
    };
    let run = |breakaway: bool| -> Result<std::process::Child, String> {
        let mut c = std::process::Command::new(exe);
        c.args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(open()?)
            .stderr(open()?);
        for (k, v) in env {
            c.env(k, v);
        }
        // CREATE_BREAKAWAY_FROM_JOB keeps services running if ServeForge was
        // started inside a job (some terminals) that is closed later.
        let mut flags = sys::CREATE_NO_WINDOW | sys::CREATE_NEW_PROCESS_GROUP;
        if breakaway {
            flags |= 0x0100_0000;
        }
        c.creation_flags(flags);
        c.spawn().map_err(|e| format!("Could not start {}: {e}", exe.display()))
    };
    sys::stop_std_handle_inheritance();
    let child = run(true).or_else(|_| run(false))?;
    Ok(child.id())
}

fn path_with(dir: &Path) -> String {
    let old = std::env::var("PATH").unwrap_or_default();
    format!("{};{old}", dir.display())
}

/// Runs a helper program to the end and returns its output (stdout + stderr).
pub fn run_tool(exe: &Path, args: &[String], cwd: &Path, env: &[(String, String)], timeout: Duration) -> Result<(bool, String), String> {
    // Output goes to a file, not a pipe: tools such as pg_ctl start servers that
    // inherit their output handles, and a pipe would then never reach its end.
    let out_file = std::env::temp_dir().join(format!("serveforge-tool-{}-{}.txt", std::process::id(), sys::random_token(8)));
    let f = std::fs::File::create(&out_file).map_err(|e| format!("Could not create a temporary file: {e}"))?;
    let f2 = f.try_clone().map_err(|e| e.to_string())?;
    let mut c = sys::hidden_command(exe);
    c.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(f).stderr(f2);
    for (k, v) in env {
        c.env(k, v);
    }
    sys::stop_std_handle_inheritance();
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            let _ = std::fs::remove_file(&out_file);
            return Err(format!("Could not run {}: {e}", exe.display()));
        }
    };
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = std::fs::remove_file(&out_file);
            return Err(format!("{} did not finish in time.", exe.display()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut out = String::new();
    if let Ok(mut f) = std::fs::File::open(&out_file) {
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        out = String::from_utf8_lossy(&buf).to_string();
    }
    let _ = std::fs::remove_file(&out_file);
    Ok((status.success(), out))
}

fn check_ports(layout: &Layout, svc: &Service) -> Result<(), StartError> {
    for &port in &svc.ports {
        if sys::port_free(port) {
            continue;
        }
        let (pid, program) = sys::port_owner(port).unwrap_or((0, "an unknown program".into()));
        // Our own earlier instance of this service is fine (adopted, not started twice).
        if let Some(rec) = load_record(layout, &svc.id) {
            if rec.pids.contains(&pid) || is_ours(pid, &rec.exe) {
                continue;
            }
        }
        // A leftover of the stack's own programs (not any other program): end it.
        if stack_owner(layout, port) == Some(pid) && pid != std::process::id() {
            sys::terminate_tree(pid);
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(5) && !sys::port_free(port) {
                std::thread::sleep(Duration::from_millis(100));
            }
            if sys::port_free(port) {
                continue;
            }
        }
        return Err(StartError::PortBusy { port, pid, program });
    }
    Ok(())
}

/// Starts one service and waits until it answers on its ports.
pub fn start(ctx: &Ctx, svc: &Service) -> Result<Vec<u32>, StartError> {
    let layout = &ctx.plan.layout;
    if let State::Running { pids, .. } = state(layout, &svc.id) {
        return Ok(pids);
    }
    if !svc.exe.exists() {
        return Err(StartError::NotInstalled(format!(
            "{} is not installed ({} is missing). Install it on the Components page.",
            svc.label,
            svc.exe.display()
        )));
    }
    check_ports(layout, svc)?;
    let fail = |m: String| StartError::Failed(m);
    let mut pids = Vec::new();
    // Set when a newer MariaDB took over the data of an older one.
    let mut upgraded = false;
    match &svc.kind {
        Kind::Php(pool) => {
            let ini = pool.ini(layout);
            if !ini.exists() {
                return Err(fail(format!("{} has no php.ini yet ({}).", svc.label, ini.display())));
            }
            // PHP opens its php.ini through the ANSI code page: an ASCII path.
            let ini = stack::php_ini_for_php(&ini, &pool.version);
            for &port in &pool.ports {
                let args = vec!["-b".into(), format!("127.0.0.1:{port}"), "-c".into(), ini.to_string_lossy().to_string()];
                let env = vec![
                    ("PHP_FCGI_MAX_REQUESTS".to_string(), "0".to_string()),
                    ("PATH".to_string(), path_with(&pool.dir)),
                    ("PHPRC".to_string(), ini.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()),
                ];
                pids.push(spawn(layout, &svc.id, &svc.exe, &args, &pool.dir, &env).map_err(fail)?);
            }
        }
        Kind::Web { server: WebServer::Apache, .. } => {
            let conf = stack::apache_conf_path(layout);
            let conf_s = conf.to_string_lossy().to_string();
            // A configuration test first gives a readable error instead of a silent exit.
            let (ok, out) = run_tool(&svc.exe, &["-t".into(), "-f".into(), conf_s.clone()], &svc.dir, &[], Duration::from_secs(20))
                .map_err(fail)?;
            if !ok {
                return Err(fail(format!("Apache's configuration has an error:\n{}", out.trim())));
            }
            pids.push(spawn(layout, &svc.id, &svc.exe, &["-f".into(), conf_s], &svc.dir, &[]).map_err(fail)?);
        }
        Kind::Web { server: WebServer::Nginx, .. } => {
            let conf = stack::nginx_conf_path(layout).to_string_lossy().to_string();
            let prefix = format!("{}/", fwd(&layout.tmp().join("nginx")));
            let (ok, out) = run_tool(&svc.exe, &["-t".into(), "-p".into(), prefix.clone(), "-c".into(), conf.clone()], &svc.dir, &[], Duration::from_secs(20))
                .map_err(fail)?;
            if !ok {
                return Err(fail(format!("nginx's configuration has an error:\n{}", out.trim())));
            }
            pids.push(spawn(layout, &svc.id, &svc.exe, &["-p".into(), prefix, "-c".into(), conf], &svc.dir, &[]).map_err(fail)?);
        }
        Kind::MariaDb | Kind::MySql => {
            let engine = if svc.kind == Kind::MariaDb { "mariadb" } else { "mysql" };
            let data = data_dir(layout, &svc.kind, &svc.version);
            let ini = layout.etc().join(engine).join("my.ini");
            let mut plan = ctx.plan.clone();
            if svc.kind == Kind::MySql {
                plan.settings.ports.mysql = mysql_port(&ctx.plan.settings);
            }
            let mut reg = crate::generated::Registry::open(&layout.etc());
            let _ = reg.write(&ini, &stack::mysql_ini(&plan, engine, &svc.dir, &data));
            let _ = reg.save();
            if !data.join("mysql").exists() {
                match previous_data_dir(layout, &svc.kind, &svc.version) {
                    // A newer version: start from a copy of the older version's
                    // data (the original stays as it was, so switching back works).
                    Some(old) => {
                        copy_dir(&old, &data).map_err(|e| {
                            let _ = std::fs::remove_dir_all(&data);
                            fail(format!("Could not copy the databases of {} to {}: {e}", old.display(), data.display()))
                        })?;
                        upgraded = true;
                    }
                    None => init_mysql(svc, &ini, &data, &ctx.secrets.db_password).map_err(fail)?,
                }
            }
            let args = vec![format!("--defaults-file={}", ini.display())];
            pids.push(spawn(layout, &svc.id, &svc.exe, &args, &svc.dir, &[]).map_err(fail)?);
        }
        Kind::Postgres => {
            let data = data_dir(layout, &svc.kind, &svc.version);
            if !data.join("PG_VERSION").exists() {
                init_postgres(svc, &data, &ctx.secrets.pg_password, layout).map_err(fail)?;
            }
            let pid = start_postgres(layout, svc, &data, ctx.plan.settings.ports.postgres).map_err(fail)?;
            pids.push(pid);
        }
        Kind::Redis => {
            let conf = layout.etc().join("redis").join("redis.conf");
            let _ = std::fs::create_dir_all(layout.data().join("redis"));
            pids.push(spawn(layout, &svc.id, &svc.exe, &[conf.to_string_lossy().to_string()], &svc.dir, &[]).map_err(fail)?);
        }
        Kind::Mail => {
            let s = &ctx.plan.settings;
            let args = vec![
                "--run-mail".into(),
                "--dir".into(),
                layout.mail().to_string_lossy().to_string(),
                "--smtp-port".into(),
                s.ports.smtp.to_string(),
                "--web-port".into(),
                s.ports.mail_web.to_string(),
                "--keep".into(),
                s.mail_keep.to_string(),
            ];
            let cwd = layout.root.clone();
            pids.push(spawn(layout, &svc.id, &svc.exe, &args, &cwd, &[]).map_err(fail)?);
        }
    }
    let rec = Record {
        pids: pids.clone(),
        exe: svc.exe.to_string_lossy().to_string(),
        started: sys::now_unix(),
        ports: svc.ports.clone(),
    };
    save_record(layout, &svc.id, &rec);
    // Wait until every port answers, or the process dies.
    let limit = match svc.kind {
        Kind::MariaDb | Kind::MySql | Kind::Postgres => Duration::from_secs(60),
        _ => Duration::from_secs(20),
    };
    let t0 = Instant::now();
    loop {
        if svc.ports.iter().all(|p| port_open(*p)) {
            if upgraded && svc.kind == Kind::MariaDb {
                // MariaDB needs its system tables brought up to date; MySQL 8
                // does that by itself when it starts.
                let bin = svc.dir.join("bin");
                let tool = find_exe(&bin, &["mariadb-upgrade.exe", "mysql_upgrade.exe"]);
                let port = svc.ports.first().copied().unwrap_or(3306);
                let (args, _tmp) = mysql_client_args(&ctx.plan.settings, layout, port, &ctx.secrets.db_password);
                let _ = run_tool(&tool, &args, &bin, &[], Duration::from_secs(600));
            }
            return Ok(pids);
        }
        let alive = pids.iter().any(|p| sys::process_alive(*p));
        if !alive || t0.elapsed() > limit {
            for p in &pids {
                if is_ours(*p, &rec.exe) {
                    sys::terminate_tree(*p);
                }
            }
            clear_record(layout, &svc.id);
            let mut msg = format!("{} did not start", svc.label);
            if alive {
                msg += &format!(" within {} seconds", limit.as_secs());
            }
            msg += ".";
            let mut logs = vec![out_log(layout, &svc.id)];
            match svc.kind {
                Kind::Web { server: WebServer::Apache, .. } => logs.insert(0, layout.logs().join("apache-error.log")),
                Kind::Web { server: WebServer::Nginx, .. } => logs.insert(0, layout.logs().join("nginx-error.log")),
                Kind::MariaDb => logs.insert(0, layout.logs().join("mariadb-error.log")),
                Kind::MySql => logs.insert(0, layout.logs().join("mysql-error.log")),
                _ => {}
            }
            for l in logs {
                let t = tail(&l, 12);
                if !t.is_empty() {
                    msg += &format!("\n\nLast lines of {}:\n{t}", l.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                    break;
                }
            }
            return Err(StartError::Failed(msg));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn init_mysql(svc: &Service, ini: &Path, data: &Path, password: &str) -> Result<(), String> {
    let bin = svc.dir.join("bin");
    if svc.kind == Kind::MariaDb {
        let tool = find_exe(&bin, &["mariadb-install-db.exe", "mysql_install_db.exe"]);
        let mut args = vec![format!("--datadir={}", data.display())];
        if !password.is_empty() {
            args.push(format!("--password={password}"));
        }
        let (ok, out) = run_tool(&tool, &args, &bin, &[], Duration::from_secs(180))?;
        if !ok || !data.join("mysql").exists() {
            return Err(format!("Could not create the MariaDB data folder:\n{}", out.trim()));
        }
        // The installer leaves its own my.ini in the data folder; ours is used instead.
        Ok(())
    } else {
        let args = vec![
            format!("--defaults-file={}", ini.display()),
            "--initialize-insecure".into(),
            "--console".into(),
        ];
        let (ok, out) = run_tool(&svc.exe, &args, &bin, &[], Duration::from_secs(300))?;
        if !ok {
            return Err(format!("Could not create the MySQL data folder:\n{}", out.trim()));
        }
        Ok(())
    }
}

fn init_postgres(svc: &Service, data: &Path, password: &str, layout: &Layout) -> Result<(), String> {
    let bin = svc.dir.join("bin");
    let mut args = vec![
        "-D".into(),
        data.to_string_lossy().to_string(),
        "-U".into(),
        "postgres".into(),
        "-E".into(),
        "UTF8".into(),
        "--no-locale".into(),
    ];
    let pwfile = layout.tmp().join(format!("pg-init-{}.txt", std::process::id()));
    if password.is_empty() {
        args.extend(["-A".into(), "trust".into()]);
    } else {
        std::fs::write(&pwfile, password).map_err(|e| e.to_string())?;
        args.extend([
            "--auth-host=scram-sha-256".into(),
            "--auth-local=scram-sha-256".into(),
            format!("--pwfile={}", pwfile.display()),
        ]);
    }
    let r = run_tool(&bin.join("initdb.exe"), &args, &bin, &[], Duration::from_secs(300));
    let _ = std::fs::remove_file(&pwfile);
    let (ok, out) = r?;
    if !ok {
        return Err(format!("Could not create the PostgreSQL data folder:\n{}", out.trim()));
    }
    Ok(())
}

/// pg_ctl starts the server with a restricted token (PostgreSQL refuses to run
/// with administrator rights) and returns once it accepts connections.
fn start_postgres(layout: &Layout, svc: &Service, data: &Path, port: u16) -> Result<u32, String> {
    let bin = svc.dir.join("bin");
    let log = out_log(layout, &svc.id);
    let args = vec![
        "start".into(),
        "-D".into(),
        data.to_string_lossy().to_string(),
        "-l".into(),
        log.to_string_lossy().to_string(),
        "-w".into(),
        "-t".into(),
        "60".into(),
        "-o".into(),
        format!("-p {port} -c listen_addresses=127.0.0.1"),
    ];
    let (ok, out) = run_tool(&bin.join("pg_ctl.exe"), &args, &bin, &[], Duration::from_secs(90))?;
    if !ok {
        let t = tail(&log, 12);
        return Err(format!("PostgreSQL did not start:\n{}\n{t}", out.trim()));
    }
    let pid = std::fs::read_to_string(data.join("postmaster.pid"))
        .ok()
        .and_then(|t| t.lines().next().and_then(|l| l.trim().parse::<u32>().ok()))
        .ok_or("PostgreSQL started but its PID file is missing.")?;
    Ok(pid)
}

/// Stops a service: politely first, then by ending its processes.
pub fn stop(ctx: &Ctx, svc: &Service) -> Result<(), String> {
    let r = stop_recorded(ctx, svc);
    // Workers that lost their record (for example after a failed start) but are
    // the stack's own programs and still hold this service's ports.
    let layout = &ctx.plan.layout;
    let mut swept = false;
    for port in &svc.ports {
        if let Some(pid) = stack_owner(layout, *port) {
            if pid != std::process::id() && !matches!(svc.kind, Kind::Mail) {
                sys::terminate_tree(pid);
                swept = true;
            }
        }
    }
    if swept {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) && svc.ports.iter().any(|p| stack_owner(layout, *p).is_some()) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    r
}

fn stop_recorded(ctx: &Ctx, svc: &Service) -> Result<(), String> {
    let layout = &ctx.plan.layout;
    let Some(rec) = load_record(layout, &svc.id) else {
        return Ok(());
    };
    let ours: Vec<u32> = rec.pids.iter().copied().filter(|p| sys::process_alive(*p) && is_ours(*p, &rec.exe)).collect();
    if ours.is_empty() {
        clear_record(layout, &svc.id);
        return Ok(());
    }
    let polite = match &svc.kind {
        Kind::Web { server: WebServer::Apache, .. } => {
            ours.iter().all(|p| sys::signal_event(&format!("ap{p}_shutdown")))
        }
        Kind::Web { server: WebServer::Nginx, .. } => {
            let conf = stack::nginx_conf_path(layout).to_string_lossy().to_string();
            let prefix = format!("{}/", fwd(&layout.tmp().join("nginx")));
            run_tool(&svc.exe, &["-s".into(), "quit".into(), "-p".into(), prefix, "-c".into(), conf], &svc.dir, &[], Duration::from_secs(10))
                .map(|r| r.0)
                .unwrap_or(false)
        }
        Kind::Postgres => {
            let data = data_dir(layout, &svc.kind, &svc.version);
            let bin = svc.dir.join("bin");
            run_tool(&bin.join("pg_ctl.exe"), &["stop".into(), "-D".into(), data.to_string_lossy().to_string(), "-m".into(), "fast".into(), "-w".into(), "-t".into(), "90".into()], &bin, &[], Duration::from_secs(100))
                .map(|r| r.0)
                .unwrap_or(false)
        }
        Kind::MariaDb | Kind::MySql => mysql_admin(ctx, svc, &["shutdown".into()]).is_ok(),
        _ => false,
    };
    let wait = polite_wait(&svc.kind, polite);
    let t0 = Instant::now();
    while t0.elapsed() < wait && ours.iter().any(|p| sys::process_alive(*p)) {
        std::thread::sleep(Duration::from_millis(150));
    }
    for p in &ours {
        if sys::process_alive(*p) && is_ours(*p, &rec.exe) {
            sys::terminate_tree(*p);
        }
    }
    // Ending a process is asynchronous: wait until the ports are really free.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8)
        && (ours.iter().any(|p| sys::process_alive(*p)) || svc.ports.iter().any(|p| port_open(*p) && owned_by_stack(layout, *p)))
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    clear_record(layout, &svc.id);
    Ok(())
}

/// How long a service that accepted a polite stop may take before its
/// processes are ended. Databases get long: ending them while they flush
/// would leave tables to repair (MyISAM/Aria) or force crash recovery.
fn polite_wait(kind: &Kind, polite: bool) -> Duration {
    match (polite, kind) {
        (false, _) => Duration::ZERO,
        (true, Kind::MariaDb | Kind::MySql | Kind::Postgres) => Duration::from_secs(120),
        (true, _) => Duration::from_secs(20),
    }
}

/// The data folder of the newest older version of the same engine
/// (`mariadb-10.11` for MariaDB 11.4), if it holds databases. MariaDB and
/// MySQL read the data of older versions and upgrade it; a downgrade is
/// never offered.
pub fn previous_data_dir(layout: &Layout, kind: &Kind, version: &str) -> Option<PathBuf> {
    let prefix = match kind {
        Kind::MariaDb => "mariadb-",
        Kind::MySql => "mysql-",
        _ => return None,
    };
    let current = crate::catalog::major_minor(version);
    std::fs::read_dir(layout.data())
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let v = name.strip_prefix(prefix)?.to_string();
            let older = crate::catalog::cmp_versions(&v, &current) == std::cmp::Ordering::Less;
            (older && e.path().join("mysql").is_dir()).then(|| (v, e.path()))
        })
        .max_by(|a, b| crate::catalog::cmp_versions(&a.0, &b.0))
        .map(|(_, p)| p)
}

/// Copies a folder tree (the target must not exist yet).
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// Is the program listening on this port one of the stack's own binaries
/// (`<root>\bin\...`)? Such a process was started by ServeForge earlier and
/// lost its record (for example after a crash of ServeForge itself).
fn owned_by_stack(layout: &Layout, port: u16) -> bool {
    stack_owner(layout, port).is_some()
}

fn stack_owner(layout: &Layout, port: u16) -> Option<u32> {
    let (pid, _) = sys::port_owner(port)?;
    let path = sys::process_path(pid)?;
    let bin = layout.bin();
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    lower(&path).starts_with(&lower(&bin)).then_some(pid)
}

/// Reloads the configuration without dropping connections (web servers only).
pub fn reload(ctx: &Ctx, svc: &Service) -> Result<bool, String> {
    let layout = &ctx.plan.layout;
    let State::Running { pids, .. } = state(layout, &svc.id) else {
        return Ok(false);
    };
    match &svc.kind {
        Kind::Web { server: WebServer::Apache, .. } => {
            let conf = stack::apache_conf_path(layout).to_string_lossy().to_string();
            let (ok, out) = run_tool(&svc.exe, &["-t".into(), "-f".into(), conf], &svc.dir, &[], Duration::from_secs(20))?;
            if !ok {
                return Err(format!("Apache's configuration has an error:\n{}", out.trim()));
            }
            Ok(pids.iter().all(|p| sys::signal_event(&format!("ap{p}_restart"))))
        }
        Kind::Web { server: WebServer::Nginx, .. } => {
            let conf = stack::nginx_conf_path(layout).to_string_lossy().to_string();
            let prefix = format!("{}/", fwd(&layout.tmp().join("nginx")));
            let (ok, out) = run_tool(&svc.exe, &["-s".into(), "reload".into(), "-p".into(), prefix, "-c".into(), conf], &svc.dir, &[], Duration::from_secs(20))?;
            if !ok {
                return Err(format!("nginx could not reload:\n{}", out.trim()));
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The MariaDB / MySQL command-line client or admin tool with our credentials,
/// passed in a temporary options file (never on the command line).
pub fn mysql_client_args(ctx_settings: &Settings, layout: &Layout, port: u16, password: &str) -> (Vec<String>, TempFile) {
    let f = layout.tmp().join(format!("client-{}-{}.cnf", std::process::id(), sys::random_token(6)));
    let content = format!(
        "[client]\nuser=root\npassword=\"{}\"\nhost=127.0.0.1\nport={port}\n",
        password.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let _ = std::fs::create_dir_all(layout.tmp());
    let _ = std::fs::write(&f, content);
    let _ = ctx_settings;
    (vec![format!("--defaults-extra-file={}", f.display())], TempFile(f))
}

/// Deletes a file when dropped.
pub struct TempFile(pub PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn mysql_admin(ctx: &Ctx, svc: &Service, cmd: &[String]) -> Result<String, String> {
    let bin = svc.dir.join("bin");
    let tool = find_exe(&bin, &["mariadb-admin.exe", "mysqladmin.exe"]);
    let port = svc.ports.first().copied().unwrap_or(3306);
    let (mut args, _tmp) = mysql_client_args(&ctx.plan.settings, &ctx.plan.layout, port, &ctx.secrets.db_password);
    args.extend(cmd.iter().cloned());
    let (ok, out) = run_tool(&tool, &args, &bin, &[], Duration::from_secs(30))?;
    if ok {
        Ok(out)
    } else {
        Err(out)
    }
}

/// Memory (bytes) and CPU time (100 ns) of a service's processes and their children.
pub fn usage(pids: &[u32]) -> (u64, u64) {
    let list = sys::process_list();
    let mut all: Vec<u32> = pids.to_vec();
    for p in pids {
        all.extend(sys::descendants(*p, &list));
    }
    all.sort_unstable();
    all.dedup();
    all.iter().filter_map(|p| sys::process_usage(*p)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
}

/// Log files that belong to a service (for "View logs").
pub fn log_files(layout: &Layout, svc: &Service) -> Vec<PathBuf> {
    let l = layout.logs();
    let mut v = vec![out_log(layout, &svc.id)];
    match &svc.kind {
        Kind::Web { server: WebServer::Apache, .. } => {
            v.insert(0, l.join("apache-error.log"));
            v.push(l.join("apache-access.log"));
        }
        Kind::Web { server: WebServer::Nginx, .. } => {
            v.insert(0, l.join("nginx-error.log"));
            v.push(l.join("nginx-access.log"));
        }
        Kind::Php(p) => v.insert(0, l.join(format!("php-{}-error.log", p.version))),
        Kind::MariaDb => v.insert(0, l.join("mariadb-error.log")),
        Kind::MySql => v.insert(0, l.join("mysql-error.log")),
        _ => {}
    }
    v
}

/// The configuration file of a service the user may edit.
pub fn config_file(layout: &Layout, svc: &Service) -> Option<PathBuf> {
    Some(match &svc.kind {
        Kind::Web { server: WebServer::Apache, .. } => stack::apache_conf_path(layout),
        Kind::Web { server: WebServer::Nginx, .. } => stack::nginx_conf_path(layout),
        Kind::Php(p) => p.ini(layout),
        Kind::MariaDb => layout.etc().join("mariadb").join("my.ini"),
        Kind::MySql => layout.etc().join("mysql").join("my.ini"),
        Kind::Postgres => {
            data_dir(layout, &svc.kind, &svc.version).join("postgresql.conf")
        }
        Kind::Redis => layout.etc().join("redis").join("redis.conf"),
        Kind::Mail => return None,
    })
}

/// Services of the given groups ("web", "mariadb"...), in start order.
pub fn in_groups<'a>(all: &'a [Service], groups: &[String]) -> Vec<&'a Service> {
    all.iter().filter(|s| groups.iter().any(|g| g == s.group)).collect()
}

/// Starts several services in order; returns per-service results.
pub fn start_many(ctx: &Ctx, list: &[&Service]) -> Vec<(String, Result<Vec<u32>, StartError>)> {
    list.iter().map(|s| (s.id.clone(), start(ctx, s))).collect()
}

/// Set once Windows ends the session: nothing may be started (or restarted
/// after a "crash") any more.
pub static SESSION_ENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn session_ending() -> bool {
    SESSION_ENDING.load(std::sync::atomic::Ordering::SeqCst)
}

/// Is this a database engine (data on disk that must be shut down cleanly)?
pub fn is_database(kind: &Kind) -> bool {
    matches!(kind, Kind::MariaDb | Kind::MySql | Kind::Postgres)
}

/// Windows is ending the session (sign-out, restart, shut down). Services
/// keep running after ServeForge's window closes, and Windows would end the
/// database servers abruptly with the session; stop the ones ServeForge
/// started cleanly first. Returns the ids that were stopped.
pub fn stop_databases_for_session_end(plan: &Plan, own_exe: &Path) -> Vec<String> {
    SESSION_ENDING.store(true, std::sync::atomic::Ordering::SeqCst);
    let secrets = stack::Secrets::load(&plan.layout, &plan.settings);
    let ctx = Ctx { plan, secrets: &secrets, own_exe: own_exe.to_path_buf() };
    let all = services(plan, own_exe);
    let running: Vec<&Service> = all
        .iter()
        .filter(|s| is_database(&s.kind) && state(&plan.layout, &s.id).is_running())
        .collect();
    stop_many(&ctx, &running).into_iter().map(|(id, _)| id).collect()
}

/// Stops several services, web servers first and PHP last.
pub fn stop_many(ctx: &Ctx, list: &[&Service]) -> Vec<(String, Result<(), String>)> {
    let mut v: Vec<&&Service> = list.iter().collect();
    v.sort_by_key(|s| match s.kind {
        Kind::Web { .. } => 0,
        Kind::Php(_) => 2,
        _ => 1,
    });
    v.iter().map(|s| (s.id.clone(), stop(ctx, s))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_end_touches_nothing_that_is_not_running() {
        let d = std::env::temp_dir().join(format!("sf-svc-end-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let layout = Layout::new(&d, d.join("www"));
        layout.ensure().unwrap();
        // A record that points at a process that is not ours is never stopped.
        let me = std::process::id();
        save_record(&layout, "mariadb", &Record { pids: vec![me], exe: "C:\\other\\mariadbd.exe".into(), started: 1, ports: vec![] });
        let plan = Plan::build(&layout, &Settings::default());
        let stopped = stop_databases_for_session_end(&plan, Path::new("C:\\x\\ServeForge.exe"));
        assert!(stopped.is_empty());
        assert!(sys::process_alive(me));
        assert!(is_database(&Kind::Postgres) && !is_database(&Kind::Redis));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn newer_mariadb_takes_over_the_newest_older_data() {
        let d = std::env::temp_dir().join(format!("sf-svc-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let layout = Layout::new(&d, d.join("www"));
        layout.ensure().unwrap();
        for v in ["10.6", "10.11", "11.8"] {
            std::fs::create_dir_all(layout.data().join(format!("mariadb-{v}")).join("mysql")).unwrap();
        }
        // An empty folder (never initialised) does not count.
        std::fs::create_dir_all(layout.data().join("mariadb-11.2")).unwrap();
        std::fs::write(layout.data().join("mariadb-10.11").join("mysql").join("user.frm"), "x").unwrap();
        let p = previous_data_dir(&layout, &Kind::MariaDb, "11.4.5").unwrap();
        assert_eq!(p, layout.data().join("mariadb-10.11"));
        // Never a newer one (no downgrades), never another engine.
        assert_eq!(previous_data_dir(&layout, &Kind::MariaDb, "10.6.20"), None);
        assert_eq!(previous_data_dir(&layout, &Kind::MySql, "8.4.3"), None);
        assert_eq!(previous_data_dir(&layout, &Kind::Postgres, "17.2"), None);
        let to = layout.data().join("mariadb-11.4");
        copy_dir(&p, &to).unwrap();
        assert_eq!(std::fs::read(to.join("mysql").join("user.frm")).unwrap(), b"x");
        assert!(p.join("mysql").join("user.frm").exists(), "the original stays");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn databases_get_time_to_shut_down() {
        assert!(polite_wait(&Kind::MariaDb, true) >= Duration::from_secs(60));
        assert!(polite_wait(&Kind::Postgres, true) >= Duration::from_secs(60));
        assert_eq!(polite_wait(&Kind::MariaDb, false), Duration::ZERO);
        assert_eq!(polite_wait(&Kind::Redis, true), Duration::from_secs(20));
    }

    #[test]
    fn records_are_only_trusted_for_our_program() {
        let d = std::env::temp_dir().join(format!("sf-svc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let layout = Layout::new(&d, d.join("www"));
        layout.ensure().unwrap();
        assert_eq!(state(&layout, "x"), State::Stopped);
        // Our own test process, recorded with the right program: running.
        let me = std::process::id();
        let exe = sys::process_path(me).unwrap().to_string_lossy().to_string();
        save_record(&layout, "x", &Record { pids: vec![me], exe: exe.clone(), started: 1, ports: vec![] });
        assert!(state(&layout, "x").is_running());
        // The same PID recorded with another program: not ours, never touched.
        save_record(&layout, "y", &Record { pids: vec![me], exe: "C:\\other\\httpd.exe".into(), started: 1, ports: vec![] });
        assert_eq!(state(&layout, "y"), State::Stopped);
        // A dead PID: stopped.
        save_record(&layout, "z", &Record { pids: vec![0xFFFF_FFF0], exe, started: 1, ports: vec![] });
        assert_eq!(state(&layout, "z"), State::Stopped);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn port_busy_is_reported_with_owner() {
        let d = std::env::temp_dir().join(format!("sf-svc2-{}", std::process::id()));
        let layout = Layout::new(&d, d.join("www"));
        layout.ensure().unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let svc = Service {
            id: "redis".into(),
            label: "Redis".into(),
            kind: Kind::Redis,
            version: "5".into(),
            dir: d.clone(),
            exe: d.join("redis-server.exe"),
            ports: vec![port],
            group: "redis",
        };
        match check_ports(&layout, &svc) {
            Err(StartError::PortBusy { port: p, pid, .. }) => {
                assert_eq!(p, port);
                assert_eq!(pid, std::process::id());
            }
            other => panic!("expected busy, got {other:?}"),
        }
        let msg = StartError::PortBusy { port: 80, pid: 4, program: "System".into() }.to_string();
        assert!(msg.contains("Port 80") && msg.contains("System"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tail_reads_last_lines() {
        let f = std::env::temp_dir().join(format!("sf-tail-{}.log", std::process::id()));
        std::fs::write(&f, "a\nb\n\nc\nd\n").unwrap();
        assert_eq!(tail(&f, 2), "c\nd");
        let _ = std::fs::remove_file(&f);
    }
}
