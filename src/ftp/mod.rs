//! The FTP / FTPS / SFTP client and a small local FTP server for testing.
//!
//! * [`client`]: one trait ([`client::Remote`]) over the three protocols,
//!   with [`ftp`] (plain FTP, explicit and implicit FTPS) and [`sftp`] (SSH).
//! * [`known_hosts`]: SSH host keys and pinned FTPS certificates.
//! * [`sites`]: the site manager store; passwords are sealed with DPAPI.
//! * [`session`]: one browsing worker thread per open tab.
//! * [`queue`]: the transfer queue and its workers (a separate connection).
//! * [`server`]: a local FTP server serving one folder.
//! * [`listing`]: LIST (UNIX, Windows/IIS) and MLSD parsing.
//! * [`demo`]: invented sites, listings and transfers for the demo mode.

pub mod client;
pub mod demo;
#[allow(clippy::module_inception)]
pub mod ftp;
pub mod known_hosts;
pub mod listing;
#[cfg(test)]
mod live_tests;
pub mod queue;
pub mod server;
pub mod session;
pub mod sftp;
pub mod sites;
pub mod sshkey;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The protocols the client speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    #[default]
    Ftp,
    /// FTP, then `AUTH TLS` on the same connection.
    FtpsExplicit,
    /// TLS from the first byte (usually port 990).
    FtpsImplicit,
    Sftp,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [
        Protocol::Ftp,
        Protocol::FtpsExplicit,
        Protocol::FtpsImplicit,
        Protocol::Sftp,
    ];

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp | Protocol::FtpsExplicit => 21,
            Protocol::FtpsImplicit => 990,
            Protocol::Sftp => 22,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP",
            Protocol::FtpsExplicit => "FTPS",
            Protocol::FtpsImplicit => "FTPS implicit",
            Protocol::Sftp => "SFTP",
        }
    }

    /// Whether passwords and files travel encrypted.
    pub fn encrypted(self) -> bool {
        self != Protocol::Ftp
    }

    /// Whether the passive / active choice applies.
    pub fn is_ftp(self) -> bool {
        self != Protocol::Sftp
    }

    pub fn index(self) -> usize {
        Protocol::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }
}

/// One entry of a folder listing, local or remote.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    /// Modification time, Unix seconds (UTC).
    pub mtime: Option<i64>,
    /// `rwxr-xr-x` style permissions when the server reports them.
    pub perms: String,
}

/// The ServeForge FTP folder: `<app_dir>\ftp`.
pub fn ftp_dir(app_dir: &Path) -> PathBuf {
    app_dir.join("ftp")
}

/// Joins a remote folder and a name with exactly one `/`.
pub fn rjoin(dir: &str, name: &str) -> String {
    if name.starts_with('/') {
        return name.to_string();
    }
    if dir.is_empty() {
        return name.to_string();
    }
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The parent of a remote path (`/a/b` -> `/a`, `/a` -> `/`, `/` -> `/`).
pub fn rparent(path: &str) -> String {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(0) | None => {
            if path.starts_with('/') {
                "/".into()
            } else {
                ".".into()
            }
        }
        Some(i) => t[..i].to_string(),
    }
}

/// The last component of a remote path.
pub fn rname(path: &str) -> &str {
    let t = path.trim_end_matches('/');
    match t.rfind('/') {
        Some(i) => &t[i + 1..],
        None => t,
    }
}

/// The name a remote file gets on this PC. Servers allow names Windows does
/// not (`a:b`, `x?`), and a hostile one could send `..\\..\\x` to write
/// outside the chosen folder.
pub fn local_name(name: &str) -> String {
    let mut s: String =
        name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let keep = s.trim_end_matches([' ', '.']).len();
    if keep < s.len() {
        let n = s[keep..].chars().count();
        s.truncate(keep);
        s.extend(std::iter::repeat_n('_', n));
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device || s.is_empty() {
        s.insert(0, '_');
    }
    s
}

/// Lists a local folder. Hidden and system entries are kept; `.`/`..` are not.
pub fn list_local(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let Ok(ft) = e.file_type() else { continue };
        let md = e.metadata().ok();
        let is_link = ft.is_symlink();
        let is_dir = if is_link {
            std::fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false)
        } else {
            ft.is_dir()
        };
        out.push(Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            is_dir,
            is_link,
            size: if is_dir { 0 } else { md.as_ref().map(|m| m.len()).unwrap_or(0) },
            mtime: md.as_ref().and_then(|m| m.modified().ok()).map(system_to_unix),
            perms: String::new(),
        });
    }
    Ok(out)
}

pub fn system_to_unix(t: std::time::SystemTime) -> i64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// The drive roots that exist (`C:\`, `D:\`...).
pub fn drives() -> Vec<PathBuf> {
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i as u8) as char)))
        .collect()
}

/// "2024-05-01 14:03" in local time.
pub fn fmt_time(unix: i64) -> String {
    let local = to_local(unix);
    let (y, m, d) = listing::civil_from_days(local.div_euclid(86_400));
    let secs = local.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60
    )
}

/// Shifts Unix seconds by the local time zone offset (including daylight saving).
fn to_local(unix: i64) -> i64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    let ticks = (unix + 11_644_473_600).max(0) as u64 * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local = FILETIME::default();
    if unsafe { FileTimeToLocalFileTime(&ft, &mut local) }.is_err() {
        return unix;
    }
    let lt = ((local.dwHighDateTime as u64) << 32) | local.dwLowDateTime as u64;
    (lt / 10_000_000) as i64 - 11_644_473_600
}

/// Speed and time helpers for the transfer queue.
pub fn fmt_duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// A name that does not exist yet: `name (1).ext`, `name (2).ext`...
pub fn free_name(name: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000 {
        let candidate = format!("{stem} ({n}){ext}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{stem} ({}){ext}", crate::sys::random_token(6))
}

/// How a file in one pane compares with the file of the same name in the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Diff {
    /// Not on the other side.
    Only,
    /// Modified later than the other side's copy.
    Newer,
    /// Modified earlier.
    Older,
    /// Same time (or unknown), different size.
    Size,
}

/// Compares the files of `this` with `other` (folders are ignored). Times
/// within `slack` seconds count as equal: FTP listings are often rounded to
/// the minute and may be in another time zone.
pub fn compare_listings(this: &[Entry], other: &[Entry], slack: i64) -> std::collections::HashMap<String, Diff> {
    let theirs: std::collections::HashMap<&str, &Entry> =
        other.iter().filter(|e| !e.is_dir).map(|e| (e.name.as_str(), e)).collect();
    let mut out = std::collections::HashMap::new();
    for e in this.iter().filter(|e| !e.is_dir) {
        let d = match theirs.get(e.name.as_str()) {
            None => Some(Diff::Only),
            Some(o) => match (e.mtime, o.mtime) {
                (Some(a), Some(b)) if a > b + slack => Some(Diff::Newer),
                (Some(a), Some(b)) if a + slack < b => Some(Diff::Older),
                _ if e.size != o.size => Some(Diff::Size),
                _ => None,
            },
        };
        if let Some(d) = d {
            out.insert(e.name.clone(), d);
        }
    }
    out
}

/// One thing to transfer for "Upload / Download newer" with subfolders: a
/// file that is missing or newer on the other side, or a whole folder that is
/// missing there (the queue then transfers its content).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncItem {
    pub local: PathBuf,
    pub remote: String,
    pub is_dir: bool,
    pub size: u64,
}

/// What a recursive compare found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    pub items: Vec<SyncItem>,
    /// Folders compared (both sides listed).
    pub folders: usize,
    /// The depth or entry limit was reached; deeper content was not compared.
    pub truncated: bool,
}

/// Folders deeper than this below the start are not compared.
pub const SYNC_MAX_DEPTH: usize = 16;
/// At most this many entries (both sides together) are looked at.
pub const SYNC_MAX_ENTRIES: usize = 50_000;

/// Compares `local_root` and `remote_root` with all their subfolders and
/// lists what "upload newer" (`upload`) or "download newer" would transfer.
/// Linked folders are not followed. `cancel` stops it between folders.
pub fn plan_sync(
    remote: &mut dyn client::Remote,
    local_root: &Path,
    remote_root: &str,
    upload: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> client::Result<SyncPlan> {
    plan_sync_limited(remote, local_root, remote_root, upload, cancel, SYNC_MAX_DEPTH, SYNC_MAX_ENTRIES)
}

fn plan_sync_limited(
    remote: &mut dyn client::Remote,
    local_root: &Path,
    remote_root: &str,
    upload: bool,
    cancel: &std::sync::atomic::AtomicBool,
    max_depth: usize,
    max_entries: usize,
) -> client::Result<SyncPlan> {
    use std::sync::atomic::Ordering;
    let mut plan = SyncPlan::default();
    let mut seen = 0usize;
    let mut stack = vec![(local_root.to_path_buf(), remote_root.to_string(), 0usize)];
    while let Some((ldir, rdir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err(client::Error::Aborted);
        }
        let local = list_local(&ldir)
            .map_err(|e| client::Error::Remote(format!("Could not read {}: {e}", ldir.display())))?;
        let remote_list = remote.list(&rdir)?;
        plan.folders += 1;
        seen += local.len() + remote_list.len();
        let (src, dst) = if upload { (&local, &remote_list) } else { (&remote_list, &local) };
        let marks = compare_listings(src, dst, 120);
        let mut names: Vec<&Entry> = src.iter().collect();
        names.sort_by(|a, b| a.name.cmp(&b.name));
        for e in names {
            let (lpath, rpath) = (ldir.join(local_name(&e.name)), rjoin(&rdir, &e.name));
            if e.is_dir {
                match dst.iter().find(|d| d.name == e.name) {
                    None => plan.items.push(SyncItem { local: lpath, remote: rpath, is_dir: true, size: 0 }),
                    Some(d) if d.is_dir && !e.is_link && !d.is_link => {
                        if depth + 1 > max_depth {
                            plan.truncated = true;
                        } else {
                            stack.push((lpath, rpath, depth + 1));
                        }
                    }
                    // A file on the other side with a folder's name, or a link: left alone.
                    Some(_) => {}
                }
            } else if matches!(marks.get(&e.name), Some(Diff::Only | Diff::Newer))
                && !dst.iter().any(|d| d.is_dir && d.name == e.name)
            {
                plan.items.push(SyncItem { local: lpath, remote: rpath, is_dir: false, size: e.size });
            }
        }
        if seen > max_entries {
            plan.truncated |= !stack.is_empty();
            break;
        }
    }
    Ok(plan)
}

/// A fresh scratch folder for tests: under `SF_TEST_TMP` when set, else the temp folder.
#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> PathBuf {
    let base = std::env::var_os("SF_TEST_TMP")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("sf-ftp-{tag}-{}", crate::sys::random_token(8)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_at(path: &Path, data: &[u8], unix: i64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix as u64);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn remote_names_stay_inside_the_chosen_folder() {
        for ok in ["index.php", "وێنە ١.jpg", ".htaccess", "a b.txt", "console.log"] {
            assert_eq!(local_name(ok), ok);
        }
        assert_eq!(local_name(".."), "__");
        assert_eq!(local_name("..\\..\\x.exe"), ".._.._x.exe");
        assert_eq!(local_name("C:\\x"), "C__x");
        assert_eq!(local_name("a?.txt. "), "a_.txt__");
        assert_eq!(local_name("nul.txt"), "_nul.txt");
        assert_eq!(local_name("COM1"), "_COM1");
        for bad in ["..", "/etc/x", "..\\y", "D:\\z", "a:b", ""] {
            let p = Path::new("D:\\dl").join(local_name(bad));
            assert_eq!(p.parent(), Some(Path::new("D:\\dl")), "{bad}");
        }
    }

    #[test]
    fn recursive_sync_plan_against_local_server() {
        use std::sync::atomic::AtomicBool;
        let base = test_dir("sync");
        let (local, served) = (base.join("local"), base.join("served"));
        let (old, new) = (1_700_000_000, 1_700_100_000);
        // Same on both sides.
        write_at(&local.join("same.txt"), b"x", old);
        write_at(&served.join("same.txt"), b"x", old);
        // Newer here, deeper down; older here; only here; a whole folder only here.
        write_at(&local.join("a/b/c/deep.php"), b"new", new);
        write_at(&served.join("a/b/c/deep.php"), b"old", old);
        write_at(&local.join("a/older.css"), b"o", old);
        write_at(&served.join("a/older.css"), b"n", new);
        write_at(&local.join("a/b/only here.js"), b"1", new);
        write_at(&local.join("new folder/x.txt"), b"1", new);
        write_at(&served.join("only there/y.txt"), b"1", new);
        // A file here where the other side has a folder: left alone.
        write_at(&local.join("clash"), b"1", new);
        std::fs::create_dir_all(served.join("clash")).unwrap();

        let mut server = server::FtpServer::start(server::ServerConfig {
            root: served.clone(),
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
        })
        .unwrap();
        let p = client::ConnectParams {
            protocol: Protocol::Ftp,
            host: "127.0.0.1".into(),
            port: server.addr().port(),
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            passive: true,
            timeout_secs: 10,
            ..client::ConnectParams::default()
        };
        let mut c = client::connect(&p, &known_hosts::Trust::default()).unwrap();
        let no = AtomicBool::new(false);

        let up = plan_sync(c.as_mut(), &local, "/", true, &no).unwrap();
        let got: Vec<(String, bool)> = up.items.iter().map(|i| (i.remote.clone(), i.is_dir)).collect();
        let mut want = vec![
            ("/a/b/c/deep.php".to_string(), false),
            ("/a/b/only here.js".to_string(), false),
            ("/new folder".to_string(), true),
        ];
        let mut got_sorted = got.clone();
        got_sorted.sort();
        want.sort();
        assert_eq!(got_sorted, want);
        assert!(!up.truncated);
        assert!(up.items.iter().any(|i| i.local == local.join("a").join("b").join("c").join("deep.php")));

        let down = plan_sync(c.as_mut(), &local, "/", false, &no).unwrap();
        let mut got: Vec<String> = down.items.iter().map(|i| i.remote.clone()).collect();
        got.sort();
        assert_eq!(got, vec!["/a/older.css".to_string(), "/only there".to_string()]);

        // Limits: depth 1 stops before a/b; the plan says it was cut short.
        let shallow = plan_sync_limited(c.as_mut(), &local, "/", true, &no, 1, SYNC_MAX_ENTRIES).unwrap();
        assert!(shallow.truncated);
        assert!(shallow.items.iter().all(|i| !i.remote.starts_with("/a/b/")));
        // Cancel.
        let stop = AtomicBool::new(true);
        assert!(matches!(plan_sync(c.as_mut(), &local, "/", true, &stop), Err(client::Error::Aborted)));
        c.close();
        server.stop();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn remote_paths() {
        assert_eq!(rjoin("/", "a"), "/a");
        assert_eq!(rjoin("/www", "a b.txt"), "/www/a b.txt");
        assert_eq!(rjoin("/www/", "x"), "/www/x");
        assert_eq!(rparent("/www/site"), "/www");
        assert_eq!(rparent("/www"), "/");
        assert_eq!(rparent("/"), "/");
        assert_eq!(rname("/www/site/"), "site");
        assert_eq!(rname("file"), "file");
    }

    #[test]
    fn free_names() {
        let taken = ["a.txt", "a (1).txt", "noext"];
        let exists = |n: &str| taken.contains(&n);
        assert_eq!(free_name("b.txt", exists), "b.txt");
        assert_eq!(free_name("a.txt", exists), "a (2).txt");
        assert_eq!(free_name("noext", exists), "noext (1)");
    }

    #[test]
    fn compare() {
        let f = |n: &str, size: u64, t: i64| Entry { name: n.into(), size, mtime: Some(t), ..Entry::default() };
        let local = vec![f("a", 1, 1000), f("b", 1, 5000), f("c", 2, 1000), f("d", 1, 1000), f("same", 3, 1000)];
        let remote = vec![f("b", 1, 1000), f("c", 3, 1030), f("d", 1, 9000), f("same", 3, 1050), f("r", 1, 1)];
        let m = compare_listings(&local, &remote, 120);
        assert_eq!(m.get("a"), Some(&Diff::Only));
        assert_eq!(m.get("b"), Some(&Diff::Newer));
        assert_eq!(m.get("c"), Some(&Diff::Size));
        assert_eq!(m.get("d"), Some(&Diff::Older));
        assert_eq!(m.get("same"), None);
        let back = compare_listings(&remote, &local, 120);
        assert_eq!(back.get("r"), Some(&Diff::Only));
        assert_eq!(back.get("d"), Some(&Diff::Newer));
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(65), "1:05");
        assert_eq!(fmt_duration(3725), "1:02:05");
    }

    #[test]
    fn local_listing_and_time() {
        let dir = test_dir("list");
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("f.txt"), b"12345").unwrap();
        let mut l = list_local(&dir).unwrap();
        l.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].name.as_str(), l[0].size, l[0].is_dir), ("f.txt", 5, false));
        assert!(l[1].is_dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(fmt_time(0).len(), 16);
        assert!(!drives().is_empty());
    }
}
