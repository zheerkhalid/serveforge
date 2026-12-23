//! Installing components: download (resumable) into `downloads\`, check the
//! SHA-256 against the catalog, unpack into `bin\<id>\<version>\`.
//!
//! Nothing is unpacked before the hash matches. Archives are unpacked into a
//! staging folder next to the target and renamed into place at the end, so a
//! half-installed component never looks installed. Entries that would escape
//! the target folder (`..`, absolute paths) are refused.

use crate::catalog::{Catalog, Component, Format, Version};
use crate::paths::Layout;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Component as PathComponent, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// The marker written into an install folder once everything is in place.
pub const MARKER: &str = ".serveforge-installed.json";

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Stage {
    #[default]
    Waiting,
    Downloading,
    Verifying,
    Unpacking,
    Done,
    Failed(String),
    Cancelled,
}

/// Progress of one install, shared with the user interface.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Default)]
pub struct Job {
    pub progress: Arc<Mutex<Progress>>,
    pub cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn get(&self) -> Progress {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }
    fn set(&self, f: impl FnOnce(&mut Progress)) {
        if let Ok(mut p) = self.progress.lock() {
            f(&mut p);
        }
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn is_finished(&self) -> bool {
        matches!(
            self.get().stage,
            Stage::Done | Stage::Failed(_) | Stage::Cancelled
        )
    }
}

/// What an install folder records about itself.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Installed {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub url: String,
    pub installed_at: i64,
}

/// Is this version installed (fully)?
pub fn is_installed(layout: &Layout, id: &str, version: &str) -> bool {
    layout.component_version(id, version).join(MARKER).exists()
}

/// Installed versions of a component, newest first.
pub fn installed_versions(layout: &Layout, id: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(layout.component(id))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.path().join(MARKER).exists())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    v.sort_by(|a, b| crate::catalog::cmp_versions(b, a));
    v
}

/// Lower-case hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file name a download is cached under.
pub fn download_name(c: &Component, v: &Version) -> String {
    let tail = v.url.rsplit('/').next().unwrap_or("download");
    let tail: String = tail
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ".-_".contains(ch) { ch } else { '_' })
        .collect();
    format!("{}-{}-{}", c.id, v.version, tail)
}

fn gone(url: &str) -> String {
    format!("The publisher no longer offers this version ({url}). Choose \"Check for updates\" on the Components page to get the newer versions.")
}

fn agent() -> ureq::Agent {
    let tls = native_tls::TlsConnector::new().ok().map(Arc::new);
    let mut b = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(20))
        .timeout_read(std::time::Duration::from_secs(60))
        .user_agent(concat!("ServeForge/", env!("CARGO_PKG_VERSION")))
        // Redirects may only lead to other HTTPS addresses.
        .https_only(true);
    if let Some(tls) = tls {
        b = b.tls_connector(tls);
    }
    b.build()
}

/// Where a file went that is no longer at `url`: PHP moves every release to
/// `archives` when the next one is out. The SHA-256 stays the same.
fn moved_to(url: &str) -> Option<String> {
    let name = url.strip_prefix("https://windows.php.net/downloads/releases/")?;
    (!name.contains('/')).then(|| format!("https://windows.php.net/downloads/releases/archives/{name}"))
}

/// Downloads `url` to `dest`, resuming a `.part` file when the server allows it.
pub fn download(url: &str, dest: &Path, job: &Job) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let part = dest.with_extension("part");
    let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let agent = agent();
    let mut req = agent.get(url);
    if have > 0 {
        req = req.set("Range", &format!("bytes={have}-"));
    }
    let answer = req.call();
    if let (Err(ureq::Error::Status(404, _)), Some(moved)) = (&answer, moved_to(url)) {
        return download(&moved, dest, job);
    }
    let resp = match answer {
        // The part file already holds everything (or more): start again.
        Err(ureq::Error::Status(416, _)) if have > 0 => {
            let _ = std::fs::remove_file(&part);
            agent.get(url).call()
        }
        r => r,
    }
    .map_err(|e| match e {
        ureq::Error::Status(404 | 410, _) => gone(url),
        ureq::Error::Status(code, _) => format!("The server answered {code} for {url}."),
        other => format!("Could not download {url}: {other}"),
    })?;
    // Some publishers answer with a web page instead of an error.
    if resp.content_type() == "text/html" {
        return Err(gone(url));
    }
    let resumed = resp.status() == 206;
    let len: u64 = resp
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let start = if resumed { have } else { 0 };
    job.set(|p| {
        p.stage = Stage::Downloading;
        p.done = start;
        p.total = if len > 0 { start + len } else { 0 };
    });
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(resumed)
        .truncate(!resumed)
        .open(&part)
        .map_err(|e| format!("Could not write {}: {e}", part.display()))?;
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 1 << 16];
    let mut done = start;
    loop {
        if job.cancelled() {
            return Err("Cancelled.".into());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("The download was interrupted: {e}. Try again to resume."))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("Could not write the download: {e}"))?;
        done += n as u64;
        job.set(|p| p.done = done);
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&part, dest).map_err(|e| format!("Could not finish the download: {e}"))
}

/// Makes a zip entry name safe: relative, no `..`, no drive letters.
pub fn safe_relative(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            PathComponent::Normal(s) => out.push(s),
            PathComponent::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The top-level folder to strip: the explicit one, or the single top-level
/// folder of the archive, or none.
fn strip_prefix(names: &[String], explicit: Option<&str>) -> Option<String> {
    if let Some(e) = explicit {
        return (!e.is_empty()).then(|| e.trim_matches('/').to_string());
    }
    let mut tops = std::collections::BTreeSet::new();
    let mut has_root_file = false;
    for n in names {
        let n = n.replace('\\', "/");
        match n.split_once('/') {
            Some((top, _)) => {
                tops.insert(top.to_string());
            }
            None => has_root_file = true,
        }
    }
    (tops.len() == 1 && !has_root_file).then(|| tops.into_iter().next().unwrap_or_default())
}

/// Unpacks a zip into `target` (which must not exist yet).
pub fn unzip(archive: &Path, target: &Path, strip: Option<&str>, job: &Job) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| format!("Could not open the archive: {e}"))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("The archive is damaged: {e}"))?;
    let names: Vec<String> = (0..zip.len())
        .filter_map(|i| zip.by_index_raw(i).ok().and_then(|e| e.name().ok().map(|n| n.into_owned())))
        .collect();
    let prefix = strip_prefix(&names, strip);
    let total = zip.len() as u64;
    job.set(|p| {
        p.stage = Stage::Unpacking;
        p.done = 0;
        p.total = total;
    });
    for i in 0..zip.len() {
        if job.cancelled() {
            return Err("Cancelled.".into());
        }
        let mut entry = zip.by_index(i).map_err(|e| format!("The archive is damaged: {e}"))?;
        let name = entry.name().map_err(|e| format!("The archive is damaged: {e}"))?.replace('\\', "/");
        let rel = match &prefix {
            Some(pre) => match name.strip_prefix(&format!("{pre}/")) {
                Some(rest) => rest.to_string(),
                None => continue,
            },
            None => name.clone(),
        };
        if rel.is_empty() {
            continue;
        }
        let Some(rel) = safe_relative(&rel) else {
            return Err(format!("The archive contains an unsafe path: {name}"));
        };
        let out = target.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut w = std::fs::File::create(&out)
                .map_err(|e| format!("Could not write {}: {e}", out.display()))?;
            std::io::copy(&mut entry, &mut w).map_err(|e| format!("Could not unpack {name}: {e}"))?;
        }
        job.set(|p| p.done = i as u64 + 1);
    }
    Ok(())
}

/// Downloads, verifies and unpacks one version. Blocking; run it on a thread.
pub fn install(layout: &Layout, comp: &Component, ver: &Version, job: &Job) -> Result<PathBuf, String> {
    let result = install_inner(layout, comp, ver, job);
    match &result {
        Ok(_) => job.set(|p| p.stage = Stage::Done),
        Err(_) if job.cancelled() => job.set(|p| p.stage = Stage::Cancelled),
        Err(e) => {
            let e = e.clone();
            job.set(|p| p.stage = Stage::Failed(e));
        }
    }
    result
}

fn install_inner(layout: &Layout, comp: &Component, ver: &Version, job: &Job) -> Result<PathBuf, String> {
    let target = layout.component_version(&comp.id, &ver.version);
    if target.join(MARKER).exists() {
        return Ok(target);
    }
    let cached = layout.downloads().join(download_name(comp, ver));
    let mut need_download = true;
    if cached.exists() {
        job.set(|p| p.stage = Stage::Verifying);
        if sha256_file(&cached).map(|h| h.eq_ignore_ascii_case(&ver.sha256)).unwrap_or(false) {
            need_download = false;
        } else {
            let _ = std::fs::remove_file(&cached);
        }
    }
    if need_download {
        download(&ver.url, &cached, job)?;
        job.set(|p| p.stage = Stage::Verifying);
        let got = sha256_file(&cached).map_err(|e| format!("Could not check the download: {e}"))?;
        if !got.eq_ignore_ascii_case(&ver.sha256) {
            let _ = std::fs::remove_file(&cached);
            return Err(format!(
                "The download of {} {} does not match its SHA-256 and was deleted.\nExpected {}\nGot      {}",
                comp.name, ver.version, ver.sha256, got
            ));
        }
    }
    let staging = target.with_file_name(format!(".{}.staging", ver.version));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create {}: {e}", staging.display()))?;
    let unpacked = match ver.format {
        Format::Zip => unzip(&cached, &staging, ver.strip.as_deref(), job),
        Format::File => {
            let name = ver.file_name.clone().unwrap_or_else(|| "download".into());
            std::fs::copy(&cached, staging.join(name)).map(|_| ()).map_err(|e| e.to_string())
        }
    };
    if let Err(e) = unpacked {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    let marker = Installed {
        id: comp.id.clone(),
        version: ver.version.clone(),
        sha256: ver.sha256.clone(),
        url: ver.url.clone(),
        installed_at: crate::sys::now_unix(),
    };
    std::fs::write(
        staging.join(MARKER),
        serde_json::to_string_pretty(&marker).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&target);
    std::fs::rename(&staging, &target).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("Could not move the component into place: {e}")
    })?;
    Ok(target)
}

/// Removes an installed version (the caller makes sure it is not running).
pub fn uninstall(layout: &Layout, id: &str, version: &str) -> Result<(), String> {
    let dir = layout.component_version(id, version);
    if !dir.starts_with(layout.bin()) || version.is_empty() || version.contains("..") {
        return Err("Refusing to remove a folder outside the components folder.".into());
    }
    let in_use = |e: std::io::Error| format!("Could not remove {}: {e}. Is a program still using it?", dir.display());
    // Move it aside first: Windows refuses that while a program in it runs,
    // and then the version stays complete and installed.
    let aside = dir.with_file_name(format!(".{version}.removing"));
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::rename(&dir, &aside).map_err(in_use)?;
    let _ = std::fs::remove_file(aside.join(MARKER));
    std::fs::remove_dir_all(&aside).map_err(in_use)
}

/// Starts an install on a background thread.
pub fn spawn_install(layout: Layout, catalog: &Catalog, id: &str, version: &str) -> Result<Job, String> {
    let comp = catalog.get(id).ok_or_else(|| format!("{id} is not in the catalog."))?.clone();
    let ver = comp
        .versions
        .iter()
        .find(|v| v.version == version)
        .ok_or_else(|| format!("{id} {version} is not in the catalog."))?
        .clone();
    let job = Job::default();
    let j = job.clone();
    std::thread::Builder::new()
        .name(format!("install-{id}"))
        .spawn(move || {
            let _ = install(&layout, &comp, &ver, &j);
        })
        .map_err(|e| e.to_string())?;
    Ok(job)
}

/// Downloads a newer catalog and keeps it when it is valid and newer.
pub fn update_catalog(app_dir: &Path, url: &str, current: &Catalog) -> Result<Option<Catalog>, String> {
    let text = agent()
        .get(url)
        .call()
        .map_err(|e| format!("Could not download the catalog: {e}"))?
        .into_string()
        .map_err(|e| format!("Could not read the catalog: {e}"))?;
    let c = Catalog::parse(&text)?;
    if c.schema != current.schema || c.revision <= current.revision {
        return Ok(None);
    }
    c.check_update(&Catalog::builtin())?;
    std::fs::create_dir_all(app_dir).map_err(|e| e.to_string())?;
    std::fs::write(app_dir.join("catalog.json"), text).map_err(|e| e.to_string())?;
    Ok(Some(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn php_releases_are_found_in_the_archive_later() {
        let v = "https://windows.php.net/downloads/releases/php-8.4.29-nts-Win32-vs17-x64.zip";
        let a = "https://windows.php.net/downloads/releases/archives/php-8.4.29-nts-Win32-vs17-x64.zip";
        assert_eq!(moved_to(v).as_deref(), Some(a));
        assert_eq!(moved_to(a), None, "only once");
        assert_eq!(moved_to("https://nginx.org/download/nginx-1.30.8.zip"), None);
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sf-inst-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default();
        for (n, d) in entries {
            if n.ends_with('/') {
                z.add_directory(*n, o).unwrap();
            } else {
                z.start_file(*n, o).unwrap();
                z.write_all(d).unwrap();
            }
        }
        z.finish().unwrap();
    }

    #[test]
    fn safe_paths() {
        assert_eq!(safe_relative("a/b.txt"), Some(PathBuf::from("a/b.txt")));
        assert_eq!(safe_relative("../x"), None);
        assert_eq!(safe_relative("/etc/x"), None);
        assert_eq!(safe_relative("C:\\x"), None);
        assert_eq!(safe_relative("./a"), Some(PathBuf::from("a")));
    }

    #[test]
    fn strip_detection() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(strip_prefix(&n(&["php/", "php/a.exe"]), None), Some("php".into()));
        assert_eq!(strip_prefix(&n(&["a.exe", "ext/x.dll"]), None), None);
        assert_eq!(strip_prefix(&n(&["Apache24/bin/httpd.exe", "readme.txt"]), Some("Apache24")), Some("Apache24".into()));
        assert_eq!(strip_prefix(&n(&["a/x", "b/y"]), None), None);
    }

    #[test]
    fn unzip_strips_and_refuses_traversal() {
        let d = temp("unzip");
        let z = d.join("a.zip");
        make_zip(&z, &[("Top/", b""), ("Top/bin/x.txt", b"hello"), ("readme.txt", b"r")]);
        let out = d.join("out");
        std::fs::create_dir_all(&out).unwrap();
        unzip(&z, &out, Some("Top"), &Job::default()).unwrap();
        assert_eq!(std::fs::read(out.join("bin/x.txt")).unwrap(), b"hello");
        assert!(!out.join("readme.txt").exists());

        let bad = d.join("bad.zip");
        make_zip(&bad, &[("../evil.txt", b"x")]);
        let out2 = d.join("out2");
        std::fs::create_dir_all(&out2).unwrap();
        assert!(unzip(&bad, &out2, Some(""), &Job::default()).is_err());
        assert!(!d.join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn install_from_cache_verifies_hash() {
        let d = temp("install");
        let layout = Layout::new(d.join("root"), d.join("root/www"));
        layout.ensure().unwrap();
        let zip_path = d.join("pkg.zip");
        make_zip(&zip_path, &[("pkg-1.0/", b""), ("pkg-1.0/tool.exe", b"MZ")]);
        let sha = sha256_file(&zip_path).unwrap();
        let comp = Component {
            id: "pkg".into(),
            name: "Pkg".into(),
            kind: crate::catalog::Kind::Tool,
            description: String::new(),
            homepage: String::new(),
            license: "MIT".into(),
            license_url: "https://example.invalid".into(),
            license_note: String::new(),
            versions: vec![],
        };
        let mut ver = Version {
            version: "1.0".into(),
            url: "https://example.invalid/pkg.zip".into(),
            sha256: sha.clone(),
            size: 0,
            format: Format::Zip,
            strip: None,
            file_name: None,
            hash_source: "computed".into(),
            notes: String::new(),
            recommended: true,
        };
        // A cached, matching download is used without the network.
        std::fs::copy(&zip_path, layout.downloads().join(download_name(&comp, &ver))).unwrap();
        let job = Job::default();
        let target = install(&layout, &comp, &ver, &job).unwrap();
        assert!(target.join("tool.exe").exists());
        assert!(is_installed(&layout, "pkg", "1.0"));
        assert_eq!(installed_versions(&layout, "pkg"), vec!["1.0".to_string()]);
        assert_eq!(job.get().stage, Stage::Done);
        uninstall(&layout, "pkg", "1.0").unwrap();
        assert!(!is_installed(&layout, "pkg", "1.0"));

        // A cached file with the wrong hash is thrown away (and the network
        // download of an invalid host then fails): nothing gets installed.
        ver.version = "2.0".into();
        ver.sha256 = "0".repeat(64);
        let cached = layout.downloads().join(download_name(&comp, &ver));
        std::fs::copy(&zip_path, &cached).unwrap();
        let job = Job::default();
        assert!(install(&layout, &comp, &ver, &job).is_err());
        assert!(!cached.exists());
        assert!(!is_installed(&layout, "pkg", "2.0"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
