//! Invented data for the demo mode and screenshots: no network, no disk.

use super::queue::{Direction, Queue, State};
use super::sites::Site;
use super::{Entry, Protocol};

pub fn sites() -> Vec<Site> {
    let mk = |id: &str, name: &str, group: &str, protocol: Protocol, host: &str, port: u16, user: &str, remote: &str| Site {
        id: id.into(),
        name: name.into(),
        group: group.into(),
        protocol,
        host: host.into(),
        port,
        user: user.into(),
        // A non-empty marker so the demo never asks for a password.
        password: "demo".into(),
        remote_dir: remote.into(),
        local_dir: "C:\\Users\\Alex\\Sites\\shop".into(),
        ..Site::default()
    };
    vec![
        mk("demo-1", "Staging – shop", "Clients", Protocol::FtpsExplicit, "staging.shop.example", 21, "deploy", "/var/www/shop"),
        mk("demo-2", "Client backup (SFTP)", "Clients", Protocol::Sftp, "backup.example.net", 2222, "alex", "/home/alex/backups"),
        mk("demo-3", "Old hosting", "", Protocol::Ftp, "ftp.oldhost.example", 21, "web123", "/htdocs"),
        mk("demo-4", "Local test server", "Local", Protocol::Ftp, "127.0.0.1", 2121, "tester", "/"),
    ]
}

const DAY: i64 = 86_400;

fn base() -> i64 {
    // A fixed date (2026-11-20) so screenshots do not change.
    super::listing::unix_time(2026, 11, 20, 10, 0, 0)
}

fn e(name: &str, is_dir: bool, size: u64, days_ago: i64) -> Entry {
    Entry {
        name: name.into(),
        is_dir,
        is_link: false,
        size,
        mtime: Some(base() - days_ago * DAY + (size as i64 % 5000)),
        perms: if is_dir { "rwxr-xr-x".into() } else { "rw-r--r--".into() },
    }
}

pub fn remote_listing(path: &str) -> Vec<Entry> {
    if path.ends_with("/assets") {
        return vec![
            e("css", true, 0, 3),
            e("js", true, 0, 3),
            e("logo.svg", false, 4_812, 40),
            e("hero.webp", false, 284_113, 12),
        ];
    }
    vec![
        e("assets", true, 0, 3),
        e("config", true, 0, 60),
        e("vendor", true, 0, 9),
        e("وێنەکان", true, 0, 2),
        e(".htaccess", false, 1_204, 120),
        e("composer.json", false, 2_388, 9),
        e("index.php", false, 6_391, 1),
        e("checkout.php", false, 18_442, 2),
        e("robots.txt", false, 68, 300),
        e("sitemap.xml", false, 48_220, 5),
    ]
}

pub fn local_listing(path: &str) -> Vec<Entry> {
    if path.is_empty() {
        return ["C:\\", "D:\\"]
            .iter()
            .map(|d| e(d, true, 0, 0))
            .collect();
    }
    vec![
        e("assets", true, 0, 0),
        e("config", true, 0, 60),
        e("vendor", true, 0, 9),
        e(".htaccess", false, 1_204, 120),
        e("composer.json", false, 2_388, 9),
        e("index.php", false, 6_544, 0),
        e("checkout.php", false, 18_442, 2),
        e("README.md", false, 3_120, 30),
        e("sitemap.xml", false, 51_002, 0),
    ]
}

/// A queue with a couple of transfers in progress (for tab 1).
pub fn queue(tab: u64) -> Queue {
    let mut q = Queue::default();
    let root = "C:\\Users\\Alex\\Sites\\shop";
    let items = [
        (Direction::Upload, "index.php", 6_544, 6_544, State::Done, 0.0),
        (Direction::Upload, "sitemap.xml", 51_002, 51_002, State::Done, 0.0),
        (Direction::Upload, "assets\\hero-2x.webp", 2_841_130, 1_706_000, State::Running, 1_240_000.0),
        (Direction::Download, "backup-2026-11-19.sql.gz", 48_331_904, 12_402_112, State::Running, 3_480_000.0),
        (Direction::Upload, "assets\\app.js", 412_880, 0, State::Queued, 0.0),
        (Direction::Upload, "vendor\\autoload.php", 771, 0, State::Queued, 0.0),
    ];
    for (dir, name, size, done, state, speed) in items {
        let remote = format!("/var/www/shop/{}", name.replace('\\', "/"));
        let id = q.add(tab, dir, format!("{root}\\{name}").into(), remote, false, size);
        if let Some(j) = q.get_mut(id) {
            j.done = done;
            j.state = state;
            j.speed = speed;
        }
    }
    q
}
