//! Invented data for `--demo` and screenshots. Nothing here touches the PC.

use super::control::Status;
use crate::paths::Layout;
use crate::services::Service;
use crate::settings::{Settings, WebServer};
use crate::sites::{Site, SiteOptions};
use crate::stack::{PhpPool, Plan};
use std::collections::HashMap;
use std::path::PathBuf;

pub const ROOT: &str = "C:\\Users\\Alex\\ServeForge";

pub fn layout() -> Layout {
    Layout::new(ROOT, format!("{ROOT}\\www"))
}

/// Installed component versions in the demo: (component id, version).
pub const INSTALLED: &[(&str, &str)] = &[
    ("apache", "2.4.71"),
    ("nginx", "1.30.8"),
    ("php", "8.4.28"),
    ("php", "8.3.37"),
    ("php", "7.4.33"),
    ("xdebug", "3.5.3-php8.4"),
    ("mariadb", "11.8.10"),
    ("postgresql", "18.7"),
    ("redis", "5.0.14.1"),
    ("phpmyadmin", "5.2.3"),
    ("adminer", "6.3.2"),
    ("node", "26.14.0"),
    ("composer", "2.11.3"),
    ("wp-cli", "3.0.1"),
    ("cacert", "2026-12-03"),
];

pub fn installed(id: &str) -> Vec<String> {
    INSTALLED.iter().filter(|(i, _)| *i == id).map(|(_, v)| v.to_string()).collect()
}

pub fn settings() -> Settings {
    let mut s = Settings::default();
    for (id, v) in INSTALLED {
        s.active.entry(id.to_string()).or_insert_with(|| v.to_string());
    }
    s.ca_trusted = true;
    s.https_default = true;
    s
}

fn site(name: &str, kind: &str, php: &str, server: Option<WebServer>, https: bool, proxy: Option<u16>) -> Site {
    Site {
        name: name.into(),
        folder: PathBuf::from(format!("{ROOT}\\www\\{name}")),
        options: SiteOptions {
            php: php.into(),
            server,
            docroot: if kind == "laravel" || kind == "symfony" { "public".into() } else { String::new() },
            https,
            share_port: None,
            proxy_port: proxy,
            aliases: Vec::new(),
            kind: kind.into(),
            app_command: if proxy.is_some() { "npm run dev".into() } else { String::new() },
        },
    }
}

pub fn sites() -> Vec<Site> {
    vec![
        site("shop", "laravel", "8.4", None, true, None),
        site("blog", "wordpress", "8.3", None, true, None),
        site("crm-legacy", "php", "7.4", None, false, None),
        site("docs", "static", "", Some(WebServer::Nginx), false, None),
        site("dashboard", "node", "", None, false, Some(5173)),
        site("api", "symfony", "8.4", Some(WebServer::Nginx), true, None),
    ]
}

pub fn plan() -> Plan {
    let layout = layout();
    let settings = settings();
    let mut plan = Plan::with_sites(&layout, &settings, sites());
    let pool = |v: &str| PhpPool {
        version: v.into(),
        dir: layout.component_version("php", v),
        ports: (0..4).map(|w| crate::stack::php_port(settings.ports.php_base, v, w)).collect(),
    };
    plan.pools = vec![pool("7.4.33"), pool("8.3.37"), pool("8.4.28")];
    plan.default_php = Some("php84".into());
    plan.apache = Some(("2.4.71".into(), layout.component_version("apache", "2.4.71")));
    plan.nginx = Some(("1.30.8".into(), layout.component_version("nginx", "1.30.8")));
    plan.phpmyadmin = Some(layout.component_version("phpmyadmin", "5.2.3"));
    plan.adminer = Some(layout.component_version("adminer", "6.3.2"));
    for s in &mut plan.sites {
        s.php = match s.site.options.php.as_str() {
            _ if s.site.options.proxy_port.is_some() => None,
            "7.4" => Some("php74".into()),
            "8.3" => Some("php83".into()),
            _ if s.site.options.kind == "static" => None,
            _ => Some("php84".into()),
        };
        s.https = s.site.options.https;
        if s.https {
            s.cert = Some((PathBuf::from("demo.crt"), PathBuf::from("demo.key")));
        }
    }
    plan
}

/// The service list: the plan's web services plus invented database services
/// (the real list finds databases on disk).
pub fn services(plan: &Plan, own_exe: &std::path::Path) -> Vec<Service> {
    use crate::services::Kind;
    let mut services = crate::services::services(plan, own_exe);
    let at = services.iter().position(|s| s.id == "mail").unwrap_or(services.len());
    let p = &plan.settings.ports;
    let extra = [
        ("mariadb", "MariaDB", Kind::MariaDb, "11.8.10", "mariadb", "bin\\mariadbd.exe", p.mysql, "mariadb"),
        ("postgres", "PostgreSQL", Kind::Postgres, "18.7", "postgresql", "bin\\postgres.exe", p.postgres, "postgres"),
        ("redis", "Redis", Kind::Redis, "5.0.14.1", "redis", "redis-server.exe", p.redis, "redis"),
    ];
    for (id, label, kind, ver, comp, exe, port, group) in extra.into_iter().rev() {
        let dir = plan.layout.component_version(comp, ver);
        services.insert(
            at,
            Service { id: id.into(), label: label.into(), kind, version: ver.into(), exe: dir.join(exe), dir, ports: vec![port], group },
        );
    }
    services
}

/// Running services with plausible numbers. Redis is left stopped.
pub fn statuses(services: &[Service]) -> HashMap<String, Status> {
    let now = crate::sys::now_unix();
    let mut out = HashMap::new();
    for (i, s) in services.iter().enumerate() {
        if s.id == "redis" {
            out.insert(s.id.clone(), Status::default());
            continue;
        }
        let (mem, cpu): (u64, f32) = match s.id.as_str() {
            "apache" => (38 << 20, 0.4),
            "nginx" => (9 << 20, 0.1),
            "mariadb" => (142 << 20, 0.8),
            "postgres" => (61 << 20, 0.2),
            "mail" => (6 << 20, 0.0),
            _ => (24 << 20, 0.1),
        };
        let pids: Vec<u32> = (0..s.ports.len().max(1) as u32).map(|k| 4120 + i as u32 * 97 + k * 13).collect();
        out.insert(
            s.id.clone(),
            Status {
                running: true,
                degraded: false,
                pids,
                since: now - 3 * 3600 - i as i64 * 420,
                memory: mem * s.ports.len().max(1) as u64 / if s.id.starts_with("php") { 2 } else { s.ports.len().max(1) as u64 },
                cpu,
                healthy: true,
            },
        );
    }
    out
}

/// Databases per engine for the Databases page: (name, size).
pub fn databases(engine: crate::db::Engine) -> Vec<(String, u64)> {
    match engine {
        crate::db::Engine::Postgres => vec![("api".into(), 9_600_000), ("analytics".into(), 48_300_000), ("postgres".into(), 7_900_000)],
        _ => vec![
            ("blog".into(), 18_400_000),
            ("crm_legacy".into(), 6_200_000),
            ("information_schema".into(), 212_000),
            ("mysql".into(), 4_300_000),
            ("performance_schema".into(), 0),
            ("shop".into(), 31_700_000),
            ("sys".into(), 32_000),
        ],
    }
}

pub fn tables(db: &str) -> Vec<(String, u64)> {
    match db {
        "shop" => vec![
            ("cache".into(), 3),
            ("customers".into(), 1_284),
            ("failed_jobs".into(), 0),
            ("jobs".into(), 12),
            ("migrations".into(), 27),
            ("order_items".into(), 9_431),
            ("orders".into(), 3_112),
            ("password_reset_tokens".into(), 2),
            ("products".into(), 486),
            ("sessions".into(), 41),
            ("users".into(), 9),
        ],
        "blog" => vec![("wp_comments".into(), 312), ("wp_options".into(), 241), ("wp_postmeta".into(), 4_120), ("wp_posts".into(), 830), ("wp_users".into(), 3)],
        _ => vec![("accounts".into(), 214), ("contacts".into(), 1_908), ("notes".into(), 5_331)],
    }
}

pub fn rows(table: &str) -> crate::db::Table {
    let s = |v: &str| Some(v.to_string());
    match table {
        "products" | "customers" | "orders" | "users" => crate::db::Table {
            columns: vec!["id".into(), "name".into(), "sku".into(), "price".into(), "stock".into(), "updated_at".into()],
            rows: vec![
                vec![s("1"), s("Ceramic tea cup"), s("TC-100"), s("12.50"), s("84"), s("2026-11-30 09:14:02")],
                vec![s("2"), s("Linen apron"), s("LA-220"), s("29.00"), s("17"), s("2026-11-29 18:40:51")],
                vec![s("3"), s("کتێبی چێشتلێنان"), s("BK-310"), s("18.75"), s("40"), s("2026-11-28 11:02:37")],
                vec![s("4"), s("Walnut cutting board"), s("WB-410"), s("45.00"), s("6"), s("2026-11-27 16:25:10")],
                vec![s("5"), s("Cast iron pan"), s("CP-500"), s("62.90"), s("11"), s("2026-11-26 08:51:44")],
                vec![s("6"), s("Olive oil 1 L"), s("OO-610"), s("15.40"), None, s("2026-11-25 13:33:29")],
                vec![s("7"), s("Spice set"), s("SS-700"), s("24.00"), s("52"), s("2026-11-24 10:12:05")],
            ],
        },
        _ => crate::db::Table {
            columns: vec!["id".into(), "value".into()],
            rows: vec![vec![s("1"), s("example")], vec![s("2"), s("sample")]],
        },
    }
}
