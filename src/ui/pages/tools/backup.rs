//! Backup and restore of ServeForge's own settings: `serveforge.json`, the
//! site list, the PHP choices and the configuration files the user edited.
//! Site files and databases are not part of it.
//!
//! Secrets inside `serveforge.json` stay sealed with DPAPI: they only open for
//! the same Windows user on the same PC. Generated files that hold passwords
//! in clear text (phpMyAdmin, Adminer) are never included.

use crate::generated::Registry;
use crate::paths::Layout;
use crate::settings::Settings;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Folders under `etc` whose edited files are kept. Others hold secrets or
/// are regenerated anyway.
const ETC_DIRS: &[&str] = &["apache", "nginx", "php", "redis"];
/// The largest file put into (or taken from) a backup.
const MAX_FILE: u64 = 4 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
}

/// What a backup file contains, shown before restoring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub created: String,
    pub version: String,
}

/// The files that go into a backup: (name in the zip, file on disk).
pub fn collect(app_dir: &Path, layout: &Layout) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let settings = app_dir.join("serveforge.json");
    if settings.is_file() {
        out.push(("serveforge.json".to_string(), settings));
    }
    let sites = layout.sites_file();
    if sites.is_file() {
        out.push(("stack/sites.json".to_string(), sites));
    }
    let etc = layout.etc();
    let php_json = crate::stack::PhpConfig::path(layout);
    if php_json.is_file() {
        out.push(("stack/etc/php/php.json".to_string(), php_json.clone()));
    }
    let reg = Registry::open(&etc);
    for dir in ETC_DIRS {
        let mut stack = vec![etc.join(dir)];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            let mut files: Vec<PathBuf> = Vec::new();
            for e in rd.flatten() {
                let p = e.path();
                match e.file_type() {
                    Ok(t) if t.is_dir() => stack.push(p),
                    Ok(t) if t.is_file() => files.push(p),
                    _ => {}
                }
            }
            files.sort();
            for p in files {
                if p == php_json || !wanted(&p) || !reg.is_user_edited(&p) {
                    continue;
                }
                if std::fs::metadata(&p).map(|m| m.len() > MAX_FILE).unwrap_or(true) {
                    continue;
                }
                if let Ok(rel) = p.strip_prefix(&etc) {
                    out.push((format!("stack/etc/{}", rel.to_string_lossy().replace('\\', "/")), p.clone()));
                }
            }
        }
    }
    out
}

/// Configuration files worth keeping (not temporary or binary files).
fn wanted(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !name.starts_with('.') && matches!(ext.as_str(), "conf" | "ini" | "json" | "cnf" | "inc")
}

/// Writes a backup zip. Returns the number of files in it.
pub fn write_backup(app_dir: &Path, layout: &Layout, dest: &Path) -> Result<usize, String> {
    let files = collect(app_dir, layout);
    if files.is_empty() {
        return Err("There is nothing to back up yet.".into());
    }
    let tmp = dest.with_extension("zip.part");
    let f = std::fs::File::create(&tmp).map_err(|e| format!("Could not create {}: {e}", dest.display()))?;
    let mut zip = zip::ZipWriter::new(f);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let manifest = serde_json::json!({
        "app": "ServeForge",
        "kind": "settings-backup",
        "version": env!("CARGO_PKG_VERSION"),
        "created": crate::util::local_now_text(),
        "files": files.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>(),
    });
    let result = (|| -> Result<(), String> {
        zip.start_file("manifest.json", opts).map_err(|e| e.to_string())?;
        zip.write_all(serde_json::to_string_pretty(&manifest).unwrap_or_default().as_bytes()).map_err(|e| e.to_string())?;
        for (name, path) in &files {
            let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
            zip.start_file(name.as_str(), opts).map_err(|e| e.to_string())?;
            zip.write_all(&bytes).map_err(|e| e.to_string())?;
        }
        zip.finish().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not write the backup: {e}"));
    }
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Could not save {}: {e}", dest.display())
    })?;
    Ok(files.len())
}

/// Where a zip entry goes, or None when it is not something a backup holds.
fn target(name: &str, app_dir: &Path, layout: &Layout) -> Option<PathBuf> {
    if name == "serveforge.json" {
        return Some(app_dir.join("serveforge.json"));
    }
    if name == "stack/sites.json" {
        return Some(layout.sites_file());
    }
    let rest = name.strip_prefix("stack/etc/")?;
    let top = rest.split('/').next()?;
    if !ETC_DIRS.contains(&top) {
        return None;
    }
    let rel = crate::installer::safe_relative(rest)?;
    let full = layout.etc().join(rel);
    wanted(&full).then_some(full)
}

/// Reads what a backup holds, without changing anything.
pub fn read_preview(path: &Path) -> Result<Preview, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|_| "This file is not a ServeForge backup (it is not a zip).".to_string())?;
    let mut manifest = serde_json::Value::Null;
    if let Ok(mut m) = zip.by_name("manifest.json") {
        let mut s = String::new();
        if m.read_to_string(&mut s).is_ok() {
            manifest = serde_json::from_str(&s).unwrap_or_default();
        }
    }
    if manifest["kind"] != "settings-backup" {
        return Err("This zip is not a ServeForge settings backup.".into());
    }
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let Ok(e) = zip.by_index_raw(i) else { continue };
        let Ok(name) = e.name().map(|n| n.into_owned()) else { continue };
        if name == "manifest.json" || e.is_dir() {
            continue;
        }
        entries.push(Entry { name, size: e.size() });
    }
    Ok(Preview {
        path: path.to_path_buf(),
        entries,
        created: manifest["created"].as_str().unwrap_or("").to_string(),
        version: manifest["version"].as_str().unwrap_or("").to_string(),
    })
}

/// Writes the files of a backup back. `serveforge.json` comes first, so that
/// the stack files go to the stack folder it names. Returns the files written.
pub fn restore(app_dir: &Path, path: &Path) -> Result<usize, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("The backup is damaged: {e}"))?;
    let mut read = |name: &str| -> Result<Option<Vec<u8>>, String> {
        let Ok(mut e) = zip.by_name(name) else { return Ok(None) };
        if e.size() > MAX_FILE {
            return Err(format!("{name} is too large for a settings file."));
        }
        let mut buf = Vec::new();
        e.read_to_end(&mut buf).map_err(|e| format!("The backup is damaged ({name}): {e}"))?;
        Ok(Some(buf))
    };
    let mut written = 0;
    if let Some(bytes) = read("serveforge.json")? {
        let text = String::from_utf8(bytes).map_err(|_| "serveforge.json in the backup is not text.".to_string())?;
        let s: Settings = serde_json::from_str(&text).map_err(|e| format!("serveforge.json in the backup is not valid: {e}"))?;
        // Written through Settings so that the file is always valid.
        s.save(app_dir)?;
        written += 1;
    }
    let settings = Settings::load(app_dir);
    let layout = Layout::from_settings(&settings, app_dir);
    let names: Vec<String> = zip.file_names().filter_map(|n| n.ok().map(|n| n.into_owned())).collect();
    for name in names {
        if name == "serveforge.json" || name == "manifest.json" {
            continue;
        }
        let Some(dest) = target(&name, app_dir, &layout) else { continue };
        let Ok(mut e) = zip.by_name(&name) else { continue };
        if e.is_dir() || e.size() > MAX_FILE {
            continue;
        }
        let mut buf = Vec::new();
        e.read_to_end(&mut buf).map_err(|err| format!("The backup is damaged ({name}): {err}"))?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|err| format!("Could not create {}: {err}", parent.display()))?;
        }
        std::fs::write(&dest, buf).map_err(|err| format!("Could not write {}: {err}", dest.display()))?;
        written += 1;
    }
    Ok(written)
}

/// A file name for a new backup: `serveforge-settings-2026-12-05.zip`.
pub fn default_name() -> String {
    let date: String = crate::util::local_now_text().chars().take(10).collect();
    format!("serveforge-settings-{date}.zip")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_round_trip_keeps_only_settings_and_edited_files() {
        let base = std::env::temp_dir().join(format!("sf-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let app = base.join("app");
        let mut s = Settings::default();
        s.ports.http = 38_080;
        s.save(&app).unwrap();
        let layout = Layout::from_settings(&s, &app);
        std::fs::create_dir_all(layout.etc().join("apache").join("custom")).unwrap();
        std::fs::create_dir_all(layout.etc().join("phpmyadmin")).unwrap();
        std::fs::write(layout.sites_file(), "{\"sites\":{}}").unwrap();
        crate::stack::PhpConfig::default().save(&layout).unwrap();
        // A generated file that was not edited, one that was, one of the user's own.
        let mut reg = Registry::open(&layout.etc());
        let generated = layout.etc().join("apache").join("httpd.conf");
        reg.write(&generated, "Listen 80\n").unwrap();
        let edited = layout.etc().join("nginx").join("nginx.conf");
        reg.write(&edited, "worker_processes 1;\n").unwrap();
        reg.save().unwrap();
        std::fs::write(&edited, "worker_processes 2;\n").unwrap();
        std::fs::write(layout.etc().join("apache").join("custom").join("mine.conf"), "# mine\n").unwrap();
        std::fs::write(layout.etc().join("phpmyadmin").join("config.inc.php"), "secret").unwrap();

        let names: Vec<String> = collect(&app, &layout).into_iter().map(|(n, _)| n).collect();
        assert!(names.contains(&"serveforge.json".to_string()));
        assert!(names.contains(&"stack/sites.json".to_string()));
        assert!(names.contains(&"stack/etc/php/php.json".to_string()));
        assert!(names.contains(&"stack/etc/nginx/nginx.conf".to_string()));
        assert!(names.contains(&"stack/etc/apache/custom/mine.conf".to_string()));
        assert!(!names.iter().any(|n| n.contains("httpd.conf") || n.contains("phpmyadmin")));

        let zip = base.join("backup.zip");
        let n = write_backup(&app, &layout, &zip).unwrap();
        assert_eq!(n, names.len());
        let preview = read_preview(&zip).unwrap();
        assert_eq!(preview.entries.len(), n);
        assert_eq!(preview.version, env!("CARGO_PKG_VERSION"));

        // Restore into a fresh folder.
        let app2 = base.join("app2");
        let written = restore(&app2, &zip).unwrap();
        assert_eq!(written, n);
        let back = Settings::load(&app2);
        assert_eq!(back.ports.http, 38_080);
        let layout2 = Layout::from_settings(&back, &app2);
        assert_eq!(std::fs::read_to_string(layout2.etc().join("nginx").join("nginx.conf")).unwrap(), "worker_processes 2;\n");
        assert!(layout2.sites_file().exists());

        // Something that is not a backup is refused.
        std::fs::write(base.join("x.zip"), "not a zip").unwrap();
        assert!(read_preview(&base.join("x.zip")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsafe_names_are_ignored() {
        let app = PathBuf::from("D:\\sf");
        let layout = Layout::new("D:\\sf", "D:\\sf\\www");
        assert!(target("stack/etc/../../evil.conf", &app, &layout).is_none());
        assert!(target("stack/etc/phpmyadmin/config.inc.php", &app, &layout).is_none());
        assert!(target("stack/etc/apache/sites/../../../x.conf", &app, &layout).is_none());
        assert!(target("other.txt", &app, &layout).is_none());
        assert_eq!(target("stack/etc/apache/httpd.conf", &app, &layout), Some(layout.etc().join("apache").join("httpd.conf")));
    }
}
