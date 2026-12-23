//! The command line: `ServeForge.exe start all`, `status`, `install php 8.4.28`...
//! and the internal entry points (mail catcher process, elevated hosts helper).

use crate::catalog::Catalog;
use crate::packages;
use crate::paths::Layout;
use crate::services::{self, Ctx, Service, State};
use crate::settings::{self, Settings};
use crate::stack::{self, Plan, Secrets};
use crate::ui::Options;
use std::path::PathBuf;

pub const USAGE: &str = "ServeForge: a local web development stack for Windows

  ServeForge.exe                         open the window
  ServeForge.exe start [all|web|apache|nginx|php|mariadb|mysql|postgres|redis|mail ...]
  ServeForge.exe stop  [all|...]         stop services ServeForge started
  ServeForge.exe restart [all|...]
  ServeForge.exe reload                  reload the web server configuration
  ServeForge.exe status [--json]         services, versions, ports and PIDs
  ServeForge.exe sites                   the sites and their addresses
  ServeForge.exe new <name> [--type php|static|laravel|wordpress|symfony|codeigniter|node]
        [--php 8.3] [--https|--http] [--apache|--nginx]
                                         create a site (Composer, WordPress, database...)
  ServeForge.exe config                  write the configuration files again
  ServeForge.exe components              what can be installed, and what is
  ServeForge.exe install <id> [version] [--from <file>]
                                         download (or take the file), check SHA-256, unpack
  ServeForge.exe uninstall <id> <version>
  ServeForge.exe use <id> <version>      make a version the active one (php = default PHP)
  ServeForge.exe set-port <http|https|mysql|postgres|redis|smtp|mail-web|php-base|internal> <n>
  ServeForge.exe paths                   where everything lives
  ServeForge.exe site <name> [php <ver>|default] [server apache|nginx|default] [https on|off]
  ServeForge.exe db <mariadb|mysql|postgres> list | create <db> | drop <db> | users
        | adduser <name> <password> [db] | password <new> | query [db] <sql>
        | import <db> <file.sql[.gz]> | export <db> <file.sql[.gz]> | backup
  ServeForge.exe --demo                  the window with invented data; nothing is read or changed
  ServeForge.exe --screenshot <png> [--view <name>] [--light]
  ServeForge.exe --selftest              checks the parts that need no downloads
  ServeForge.exe --help | --version

  --home <folder>  use another ServeForge folder (settings and, by default, the stack)

From cmd.exe use `start /wait ServeForge.exe status` so that the prompt waits.";

#[derive(Debug)]
pub enum Command {
    Gui(Options),
    Help,
    Version,
    Start(Vec<String>),
    Stop(Vec<String>),
    Restart(Vec<String>),
    Reload,
    Status { json: bool },
    Sites,
    Config,
    Components,
    Install { id: String, version: Option<String>, from: Option<PathBuf> },
    Uninstall { id: String, version: String },
    Use { id: String, version: String },
    SetPort { name: String, port: u16 },
    Paths,
    Db(Vec<String>),
    /// `site <name> [php <ver>|default] [server apache|nginx|default] [https on|off]`
    Site(Vec<String>),
    New { name: String, kind: String, php: String, https: Option<bool>, server: Option<settings::WebServer> },
    Selftest,
    /// Used by the uninstaller: removes the "start when I sign in" entry if it is ours.
    RemoveLoginEntry,
    RunMail { dir: PathBuf, smtp: u16, web: u16, keep: u32 },
    HostsApply(PathBuf),
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut args: Vec<String> = args.to_vec();
    // --home applies to everything: it sets SERVEFORGE_HOME for this process.
    if let Some(i) = args.iter().position(|a| a == "--home") {
        let dir = args.get(i + 1).cloned().ok_or("--home needs a folder.")?;
        std::env::set_var("SERVEFORGE_HOME", dir);
        args.drain(i..i + 2);
    }
    let Some(first) = args.first().map(|s| s.as_str()) else {
        return Ok(Command::Gui(Options::default()));
    };
    let rest: Vec<String> = args[1..].to_vec();
    let need = |n: usize| -> Result<(), String> {
        if rest.len() < n {
            Err(format!("{first} needs more arguments.\n\n{USAGE}"))
        } else {
            Ok(())
        }
    };
    Ok(match first {
        "--help" | "-h" | "/?" | "help" => Command::Help,
        "--version" | "version" => Command::Version,
        "start" => Command::Start(rest),
        "stop" => Command::Stop(rest),
        "restart" => Command::Restart(rest),
        "reload" => Command::Reload,
        "status" => Command::Status { json: rest.iter().any(|a| a == "--json") },
        "sites" => Command::Sites,
        "new" => {
            need(1)?;
            let (mut kind, mut php, mut https, mut server) = ("php".to_string(), String::new(), None, None);
            let mut i = 1;
            while i < rest.len() {
                let value = || rest.get(i + 1).cloned().ok_or(format!("{} needs a value.", rest[i]));
                match rest[i].as_str() {
                    "--type" => {
                        kind = value()?;
                        i += 2;
                    }
                    "--php" => {
                        php = value()?;
                        i += 2;
                    }
                    "--https" => {
                        https = Some(true);
                        i += 1;
                    }
                    "--http" => {
                        https = Some(false);
                        i += 1;
                    }
                    "--apache" => {
                        server = Some(settings::WebServer::Apache);
                        i += 1;
                    }
                    "--nginx" => {
                        server = Some(settings::WebServer::Nginx);
                        i += 1;
                    }
                    o => return Err(format!("Unknown option {o}.\n\n{USAGE}")),
                }
            }
            Command::New { name: rest[0].clone(), kind, php, https, server }
        }
        "site" => {
            need(1)?;
            Command::Site(rest)
        }
        "config" => Command::Config,
        "components" => Command::Components,
        "paths" => Command::Paths,
        "db" => {
            need(2)?;
            Command::Db(rest)
        }
        "install" => {
            need(1)?;
            let mut version = None;
            let mut from = None;
            let mut i = 1;
            while i < rest.len() {
                if rest[i] == "--from" {
                    from = rest.get(i + 1).map(PathBuf::from);
                    i += 2;
                } else {
                    version = Some(rest[i].clone());
                    i += 1;
                }
            }
            Command::Install { id: rest[0].clone(), version, from }
        }
        "uninstall" => {
            need(2)?;
            Command::Uninstall { id: rest[0].clone(), version: rest[1].clone() }
        }
        "use" => {
            need(2)?;
            Command::Use { id: rest[0].clone(), version: rest[1].clone() }
        }
        "set-port" => {
            need(2)?;
            let port = rest[1].parse().map_err(|_| format!("\"{}\" is not a port number.", rest[1]))?;
            Command::SetPort { name: rest[0].clone(), port }
        }
        "--selftest" => Command::Selftest,
        "--remove-login-entry" => Command::RemoveLoginEntry,
        "--run-mail" => {
            let mut dir = None;
            let (mut smtp, mut web, mut keep) = (1025u16, 8025u16, 2000u32);
            let mut i = 0;
            while i < rest.len() {
                let v = rest.get(i + 1).cloned().unwrap_or_default();
                match rest[i].as_str() {
                    "--dir" => dir = Some(PathBuf::from(v)),
                    "--smtp-port" => smtp = v.parse().map_err(|_| "Bad --smtp-port.")?,
                    "--web-port" => web = v.parse().map_err(|_| "Bad --web-port.")?,
                    "--keep" => keep = v.parse().map_err(|_| "Bad --keep.")?,
                    o => return Err(format!("Unknown option {o}.")),
                }
                i += 2;
            }
            Command::RunMail { dir: dir.ok_or("--run-mail needs --dir.")?, smtp, web, keep }
        }
        "--hosts-apply" => {
            need(1)?;
            Command::HostsApply(PathBuf::from(&rest[0]))
        }
        _ => {
            let mut o = Options::default();
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                let mut value = || -> Result<String, String> {
                    i += 1;
                    args.get(i).cloned().ok_or_else(|| format!("{a} needs a value.\n\n{USAGE}"))
                };
                match a {
                    "--demo" => o.demo = true,
                    "--light" => o.light = true,
                    "--screenshot" => o.screenshot = Some(PathBuf::from(value()?)),
                    "--view" => o.view = Some(value()?),
                    "--autostart" => o.autostart = true,
                    _ => return Err(format!("Unknown command or option {a}.\n\n{USAGE}")),
                }
                i += 1;
            }
            Command::Gui(o)
        }
    })
}

/// Commands that print something want the parent console.
pub fn wants_console(c: &Command) -> bool {
    !matches!(c, Command::RunMail { .. } | Command::HostsApply(_))
}

struct Env {
    app_dir: PathBuf,
    settings: Settings,
    layout: Layout,
}

fn env() -> Env {
    let app_dir = settings::app_dir();
    let settings = Settings::load(&app_dir);
    let layout = Layout::from_settings(&settings, &app_dir);
    Env { app_dir, settings, layout }
}

fn own_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ServeForge.exe"))
}

/// Expands `all`, group names and service ids into services, in start order.
pub fn select<'a>(all: &'a [Service], names: &[String], autostart: &[String]) -> Result<Vec<&'a Service>, String> {
    if names.is_empty() || names.iter().any(|n| n == "all") {
        let groups = if autostart.is_empty() { vec!["web".to_string()] } else { autostart.to_vec() };
        return Ok(services::in_groups(all, &groups));
    }
    let mut out: Vec<&Service> = Vec::new();
    for n in names {
        let found: Vec<&Service> = all
            .iter()
            .filter(|s| s.id == *n || s.group == n || (n == "php" && matches!(s.kind, services::Kind::Php(_))) || (n == "postgresql" && s.id == "postgres"))
            .collect();
        if found.is_empty() {
            return Err(format!("\"{n}\" is not a service here. Installed: {}", all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", ")));
        }
        for f in found {
            if !out.iter().any(|o| o.id == f.id) {
                out.push(f);
            }
        }
    }
    // Keep the global start order.
    out.sort_by_key(|s| all.iter().position(|a| a.id == s.id));
    Ok(out)
}

pub fn run(c: Command) -> i32 {
    match run_inner(c) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn run_inner(c: Command) -> Result<i32, String> {
    match c {
        Command::Help => {
            println!("{USAGE}");
            Ok(0)
        }
        Command::Version => {
            println!("ServeForge {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Command::Gui(_) => Ok(2),
        Command::RunMail { dir, smtp, web, keep } => Ok(crate::mail::run_daemon(&dir, smtp, web, keep)),
        Command::HostsApply(staged) => match crate::hosts::apply(&staged, &crate::hosts::system_hosts_path()) {
            Ok(()) => Ok(0),
            Err(e) => {
                eprintln!("{e}");
                Ok(1)
            }
        },
        Command::Selftest => Ok(crate::selftest::run()),
        Command::RemoveLoginEntry => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut key = crate::startup::RegistryRunKey;
            if crate::startup::is_enabled(&key, &exe) {
                crate::startup::set_enabled(&mut key, &exe, false)?;
            }
            Ok(0)
        }
        Command::Db(args) => db_command(&args),
        Command::Paths => {
            let e = env();
            println!("ServeForge folder: {}", e.app_dir.display());
            println!("Stack folder:      {}", e.layout.root.display());
            println!("Projects:          {}", e.layout.www.display());
            println!("Logs:              {}", e.layout.logs().display());
            println!("Configuration:     {}", e.layout.etc().display());
            Ok(0)
        }
        Command::SetPort { name, port } => {
            let e = env();
            let mut ports = e.settings.ports.clone();
            let p = &mut ports;
            let slot = match name.as_str() {
                "http" => &mut p.http,
                "https" => &mut p.https,
                "mysql" | "mariadb" => &mut p.mysql,
                "postgres" | "postgresql" => &mut p.postgres,
                "redis" => &mut p.redis,
                "smtp" => &mut p.smtp,
                "mail-web" => &mut p.mail_web,
                "php-base" => &mut p.php_base,
                "internal" => &mut p.http_internal,
                "share-base" => &mut p.share_base,
                "ftp" => &mut p.ftp_server,
                _ => return Err(format!("Unknown port name {name}.")),
            };
            *slot = port;
            Settings::update(&e.app_dir, |s| s.ports = crate::util::merge(&e.settings.ports, &ports, &s.ports))?;
            println!("{name} port set to {port}. Restart the services to use it.");
            Ok(0)
        }
        Command::Use { id, version } => {
            let e = env();
            if !packages::is_installed(&e.layout, &id, &version) {
                return Err(format!("{id} {version} is not installed."));
            }
            Settings::update(&e.app_dir, |s| {
                s.active.insert(id.clone(), version.clone());
            })?;
            println!("{id} {version} is now the active version.");
            Ok(0)
        }
        Command::Components => {
            let e = env();
            let cat = Catalog::load(&e.app_dir);
            for comp in &cat.components {
                let inst = packages::installed_versions(&e.layout, &comp.id);
                println!("{:<12} {:<28} {}", comp.id, comp.name, comp.license);
                for v in &comp.versions {
                    let mark = if inst.contains(&v.version) { "installed" } else { "" };
                    let rec = if v.recommended { "*" } else { " " };
                    println!("    {rec}{:<16} {:>9}  {mark}", v.version, crate::paths::fmt_bytes(v.size));
                }
            }
            Ok(0)
        }
        Command::Install { id, version, from } => {
            let e = env();
            e.layout.ensure().map_err(|err| err.to_string())?;
            let cat = Catalog::load(&e.app_dir);
            let comp = cat.get(&id).ok_or_else(|| format!("{id} is not in the catalog."))?;
            let ver = match &version {
                Some(v) => cat.version(&id, v).ok_or_else(|| format!("{id} {v} is not in the catalog."))?,
                None => cat.recommended(&id).ok_or("No version listed.")?,
            };
            if let Some(f) = from {
                // The file is copied into the download cache; its hash is still checked.
                let dest = e.layout.downloads().join(packages::download_name(comp, ver));
                std::fs::copy(&f, &dest).map_err(|err| format!("Could not copy {}: {err}", f.display()))?;
            }
            println!("Installing {} {} ...", comp.name, ver.version);
            let job = packages::Job::default();
            let dir = packages::install(&e.layout, comp, ver, &job)?;
            println!("Installed to {} (SHA-256 verified).", dir.display());
            Ok(0)
        }
        Command::Uninstall { id, version } => {
            let e = env();
            packages::uninstall(&e.layout, &id, &version)?;
            println!("Removed {id} {version}.");
            Ok(0)
        }
        Command::Config => {
            let e = env();
            let plan = Plan::build(&e.layout, &e.settings);
            let rep = stack::write_configs(&plan, &Secrets::load(&e.layout, &e.settings));
            for p in &rep.written {
                println!("written  {}", p.display());
            }
            for p in &rep.kept {
                println!("kept (edited by you)  {}", p.display());
            }
            for err in &rep.errors {
                eprintln!("error  {err}");
            }
            Ok(if rep.errors.is_empty() { 0 } else { 1 })
        }
        Command::Site(args) => site_command(&args),
        Command::New { name, kind, php, https, server } => {
            let e = env();
            e.layout.ensure().map_err(|err| err.to_string())?;
            let kind = crate::scaffold::Kind::from_id(&kind)
                .ok_or_else(|| format!("Unknown type {kind}. Use php, static, laravel, wordpress, symfony, codeigniter or node."))?;
            let opts = crate::scaffold::Options {
                php,
                server: server.filter(|s| *s != e.settings.web_server),
                https: https.unwrap_or(e.settings.https_default),
                cancel: Default::default(),
            };
            let site = crate::scaffold::create(&e.layout, &e.settings, &name, kind, &opts, |line| println!("  {line}"))?;
            let plan = Plan::build(&e.layout, &e.settings);
            let secrets = Secrets::load(&e.layout, &e.settings);
            for err in stack::write_configs(&plan, &secrets).errors {
                eprintln!("{err}");
            }
            let ctx = Ctx { plan: &plan, secrets: &secrets, own_exe: own_exe() };
            for s in services::services(&plan, &ctx.own_exe).iter().filter(|s| matches!(s.kind, services::Kind::Web { .. })) {
                if services::state(&e.layout, &s.id).is_running() {
                    if let Err(err) = services::reload(&ctx, s) {
                        eprintln!("{err}");
                    }
                }
            }
            let p = &e.settings.ports;
            println!("{} is ready: {}", site.name, site.url(e.settings.domain_mode, p.http, p.https));
            println!("Folder: {}", site.folder.display());
            Ok(0)
        }
        Command::Sites => {
            let e = env();
            let plan = Plan::build(&e.layout, &e.settings);
            let p = &e.settings.ports;
            for s in &plan.sites {
                let php = s.php.as_ref().and_then(|n| plan.pool(n)).map(|p| p.version.clone()).unwrap_or_else(|| "-".into());
                println!("{:<24} {:<8} PHP {:<8} {}", s.domain, s.server.label(), php, s.site.url(e.settings.domain_mode, p.http, p.https));
            }
            if plan.sites.is_empty() {
                println!("No sites yet: make a folder in {}", e.layout.www.display());
            }
            Ok(0)
        }
        Command::Status { json } => {
            let e = env();
            let plan = Plan::build(&e.layout, &e.settings);
            let all = services::services(&plan, &own_exe());
            let mut rows = Vec::new();
            for s in &all {
                let st = services::state(&e.layout, &s.id);
                let ports: Vec<String> = s.ports.iter().map(|p| p.to_string()).collect();
                rows.push(serde_json::json!({
                    "id": s.id, "name": s.label, "version": s.version,
                    "running": st.is_running(), "pids": st.pids(), "ports": s.ports,
                }));
                if !json {
                    let state = match &st {
                        State::Stopped => "stopped".to_string(),
                        State::Running { pids, .. } => format!("running  PID {}", join(pids)),
                        State::Degraded { pids, .. } => format!("partly running  PID {}", join(pids)),
                    };
                    println!("{:<22} {:<12} ports {:<18} {state}", s.label, s.version, ports.join(","));
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&rows).unwrap_or_default());
            }
            Ok(0)
        }
        Command::Reload => {
            let e = env();
            let plan = Plan::build(&e.layout, &e.settings);
            let secrets = Secrets::load(&e.layout, &e.settings);
            stack::write_configs(&plan, &secrets);
            let ctx = Ctx { plan: &plan, secrets: &secrets, own_exe: own_exe() };
            let all = services::services(&plan, &ctx.own_exe);
            for s in all.iter().filter(|s| matches!(s.kind, services::Kind::Web { .. })) {
                match services::reload(&ctx, s) {
                    Ok(true) => println!("{} reloaded.", s.label),
                    Ok(false) => println!("{} is not running.", s.label),
                    Err(err) => eprintln!("{err}"),
                }
            }
            Ok(0)
        }
        cmd @ (Command::Start(_) | Command::Stop(_) | Command::Restart(_)) => {
            let e = env();
            let plan = Plan::build(&e.layout, &e.settings);
            let secrets = Secrets::load(&e.layout, &e.settings);
            let ctx = Ctx { plan: &plan, secrets: &secrets, own_exe: own_exe() };
            let all = services::services(&plan, &ctx.own_exe);
            let (names, stop, start) = match &cmd {
                Command::Start(n) => (n.clone(), false, true),
                Command::Stop(n) => (n.clone(), true, false),
                Command::Restart(n) => (n.clone(), true, true),
                _ => unreachable!(),
            };
            let stop_names = if stop && (names.is_empty() || names.iter().any(|n| n == "all")) {
                // "stop all" stops everything ServeForge started, not only the autostart list.
                all.iter().map(|s| s.id.clone()).collect()
            } else {
                names.clone()
            };
            let mut code = 0;
            if stop {
                let list = select(&all, &stop_names, &e.settings.autostart)?;
                for (id, r) in services::stop_many(&ctx, &list) {
                    match r {
                        Ok(()) => println!("{id}: stopped"),
                        Err(err) => {
                            code = 1;
                            eprintln!("{id}: {err}");
                        }
                    }
                }
            }
            if start {
                let list = select(&all, &names, &e.settings.autostart)?;
                // Web servers need their PHP pools: add them.
                let mut list = list;
                if list.iter().any(|s| matches!(s.kind, services::Kind::Web { .. })) {
                    for s in &all {
                        if (matches!(s.kind, services::Kind::Php(_)) || matches!(s.kind, services::Kind::Web { .. })) && !list.iter().any(|l| l.id == s.id) {
                            list.push(s);
                        }
                    }
                    list.sort_by_key(|s| all.iter().position(|a| a.id == s.id));
                }
                let rep = stack::write_configs(&plan, &secrets);
                for k in &rep.kept {
                    println!("note: {} was edited by you and is used as it is.", k.display());
                }
                for err in &rep.errors {
                    eprintln!("{err}");
                }
                for (id, r) in services::start_many(&ctx, &list) {
                    match r {
                        Ok(pids) => println!("{id}: running (PID {})", join(&pids)),
                        Err(err) => {
                            code = 1;
                            eprintln!("{id}: {err}");
                        }
                    }
                }
            }
            Ok(code)
        }
    }
}

fn site_command(args: &[String]) -> Result<i32, String> {
    use crate::settings::WebServer;
    use crate::sites::SiteStore;
    let e = env();
    let name = &args[0];
    let store_path = e.layout.sites_file();
    let store = SiteStore::load(&store_path);
    let sites = store.discover(&e.layout.www);
    let site = sites.iter().find(|s| &s.name == name).ok_or(format!("There is no site called {name}. Sites are the folders in {}.", e.layout.www.display()))?;
    let mut opts = site.options.clone();
    let mut i = 1;
    while i < args.len() {
        let value = args.get(i + 1).ok_or(format!("{} needs a value.", args[i]))?;
        match args[i].as_str() {
            "php" => opts.php = if value == "default" { String::new() } else { value.clone() },
            "server" => {
                opts.server = match value.as_str() {
                    "apache" => Some(WebServer::Apache),
                    "nginx" => Some(WebServer::Nginx),
                    "default" => None,
                    o => return Err(format!("Unknown web server {o}.")),
                }
            }
            "https" => {
                opts.https = match value.as_str() {
                    "on" => true,
                    "off" => false,
                    o => return Err(format!("https takes on or off, not {o}.")),
                };
                if opts.https {
                    let ssl = e.layout.ssl();
                    crate::certs::ensure_ca(&ssl)?;
                    crate::certs::issue_site(&ssl, name)?;
                }
            }
            o => return Err(format!("Unknown site option {o}.\n\n{USAGE}")),
        }
        i += 2;
    }
    SiteStore::update(&store_path, |store| {
        store.merge_site(name, &site.options, &opts);
        Ok(())
    })?;
    let plan = Plan::build(&e.layout, &e.settings);
    let secrets = crate::stack::Secrets::load(&e.layout, &e.settings);
    let rep = crate::stack::write_configs(&plan, &secrets);
    for err in &rep.errors {
        eprintln!("{err}");
    }
    if let Some(s) = plan.sites.iter().find(|s| &s.site.name == name) {
        let php = s.php.as_ref().and_then(|n| plan.pool(n)).map(|p| p.version.clone()).unwrap_or_else(|| "-".into());
        println!("{}: {} with PHP {php}{}", s.domain, s.server.label(), if s.https { ", HTTPS" } else { "" });
    }
    println!("Saved. Run \"ServeForge.exe restart web\" (new PHP versions or HTTPS) or \"reload\" to apply.");
    Ok(0)
}

fn db_command(args: &[String]) -> Result<i32, String> {
    use crate::db::{self, Conn, Engine};
    let e = env();
    let engine = match args[0].as_str() {
        "mariadb" => Engine::MariaDb,
        "mysql" => Engine::MySql,
        "postgres" | "postgresql" | "pg" => Engine::Postgres,
        o => return Err(format!("Unknown database engine {o}.")),
    };
    let conn = Conn::new(&e.layout, &e.settings, engine).ok_or(format!("{} is not installed.", engine.label()))?;
    let arg = |i: usize| args.get(i).cloned().ok_or(format!("Missing argument.\n\n{USAGE}"));
    match args[1].as_str() {
        "list" => {
            for (name, size) in conn.databases()? {
                println!("{name:<32} {}", crate::paths::fmt_bytes(size));
            }
        }
        "create" => {
            conn.create_database(&arg(2)?)?;
            println!("Created {}.", arg(2)?);
        }
        "drop" => {
            conn.drop_database(&arg(2)?)?;
            println!("Deleted {}.", arg(2)?);
        }
        "users" => {
            for u in conn.users()? {
                println!("{u}");
            }
        }
        "adduser" => {
            conn.create_user(&arg(2)?, &arg(3)?, args.get(4).map(|s| s.as_str()).unwrap_or(""))?;
            println!("Created the user {}.", arg(2)?);
        }
        "password" => {
            let new = arg(2)?;
            conn.set_admin_password(&new)?;
            let sealed = crate::sys::seal(&new)?;
            let settings = Settings::update(&e.app_dir, |s| s.set_sealed_password(engine, sealed))?;
            // phpMyAdmin and Adminer sign in with the new one.
            let secrets = crate::stack::Secrets::load(&e.layout, &settings);
            for err in crate::stack::write_configs(&Plan::build(&e.layout, &settings), &secrets).errors {
                eprintln!("{err}");
            }
            println!("The password was changed and saved (encrypted for this Windows user).");
        }
        "query" => {
            let (database, sql) = if args.len() >= 4 { (Some(args[2].as_str()), args[3].clone()) } else { (None, arg(2)?) };
            let t = conn.query(database, &sql)?;
            println!("{}", t.columns.join("\t"));
            for r in t.rows {
                println!("{}", r.into_iter().map(|c| c.unwrap_or_else(|| "NULL".into())).collect::<Vec<_>>().join("\t"));
            }
        }
        "import" => {
            let t = db::Transfer::default();
            println!("{}", db::import_blocking(&conn, &arg(2)?, std::path::Path::new(&arg(3)?), &t)?);
        }
        "export" => {
            let t = db::Transfer::default();
            println!("{}", db::export_blocking(&conn, &arg(2)?, std::path::Path::new(&arg(3)?), &t)?);
        }
        "backup" => {
            let stamp = crate::util::stamp_now();
            let (made, failed) = db::backup_all(&e.layout, &conn, e.settings.backups.keep, &stamp)?;
            for f in made {
                println!("{}", f.display());
            }
            if !failed.is_empty() {
                return Err(format!("Not backed up:\n{}", failed.join("\n")));
            }
        }
        o => return Err(format!("Unknown db command {o}.\n\n{USAGE}")),
    }
    Ok(0)
}

fn join(p: &[u32]) -> String {
    p.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parsing() {
        assert!(matches!(parse(&[]).unwrap(), Command::Gui(_)));
        assert!(matches!(parse(&s(&["--demo"])).unwrap(), Command::Gui(o) if o.demo));
        assert!(matches!(parse(&s(&["start", "all"])).unwrap(), Command::Start(v) if v == ["all"]));
        assert!(matches!(parse(&s(&["status", "--json"])).unwrap(), Command::Status { json: true }));
        assert!(matches!(parse(&s(&["install", "php", "8.4.28", "--from", "x.zip"])).unwrap(),
            Command::Install { id, version: Some(v), from: Some(_) } if id == "php" && v == "8.4.28"));
        assert!(matches!(parse(&s(&["set-port", "http", "18080"])).unwrap(), Command::SetPort { port: 18080, .. }));
        assert!(parse(&s(&["set-port", "http", "x"])).is_err());
        assert!(matches!(parse(&s(&["--run-mail", "--dir", "D:\\m", "--smtp-port", "11025", "--web-port", "18025", "--keep", "10"])).unwrap(),
            Command::RunMail { smtp: 11025, web: 18025, keep: 10, .. }));
        assert!(parse(&s(&["--bogus"])).is_err());
    }
}
