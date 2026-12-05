//! The component catalog: which versions of which components can be
//! installed, from where, with which SHA-256 and under which licence.
//!
//! A copy is built into the program (`res/catalog.json`). "Check for catalog
//! updates" downloads a newer one from the ServeForge repository; it is kept in
//! `<app dir>\catalog.json` and used when its `revision` is newer.

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const BUILTIN: &str = include_str!("../res/catalog.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Web,
    Php,
    Database,
    Cache,
    Tool,
    Runtime,
    App,
    Data,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Web => "Web servers",
            Kind::Php => "PHP",
            Kind::Database => "Databases",
            Kind::Cache => "Caches",
            Kind::Tool => "Developer tools",
            Kind::Runtime => "Runtimes",
            Kind::App => "Database tools",
            Kind::Data => "Data files",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Zip,
    /// A single file (a .phar, a .php, a .dll, a .pem) copied as `file_name`.
    File,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub version: String,
    pub url: String,
    /// Lower-case hex SHA-256 of the downloaded file.
    pub sha256: String,
    /// Size in bytes (0 = unknown); shown before downloading.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub format: Format,
    /// The folder inside the archive whose content becomes the install folder.
    /// `None` = if the archive has one top-level folder, that one; otherwise everything.
    #[serde(default)]
    pub strip: Option<String>,
    /// For `Format::File`: the name the file gets in the install folder.
    #[serde(default)]
    pub file_name: Option<String>,
    /// Where the hash comes from: "published" (by the project) or "computed"
    /// (by the ServeForge maintainers from the official download).
    #[serde(default)]
    pub hash_source: String,
    #[serde(default)]
    pub notes: String,
    /// Marks the version suggested for new installs.
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub homepage: String,
    /// SPDX identifier or short licence name.
    pub license: String,
    pub license_url: String,
    #[serde(default)]
    pub license_note: String,
    pub versions: Vec<Version>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    pub schema: u32,
    /// Date-like revision; a downloaded catalog wins when this sorts later.
    pub revision: String,
    pub components: Vec<Component>,
}

impl Catalog {
    pub fn parse(text: &str) -> Result<Catalog, String> {
        let c: Catalog =
            serde_json::from_str(text).map_err(|e| format!("The catalog is not valid: {e}"))?;
        c.validate()?;
        Ok(c)
    }

    pub fn builtin() -> Catalog {
        Catalog::parse(BUILTIN).expect("built-in catalog")
    }

    /// The built-in catalog, or the downloaded one in `app_dir` if it is newer
    /// and passes [`Catalog::check_update`].
    pub fn load(app_dir: &Path) -> Catalog {
        let builtin = Catalog::builtin();
        match std::fs::read_to_string(app_dir.join("catalog.json"))
            .ok()
            .and_then(|t| Catalog::parse(&t).ok())
        {
            Some(c) if c.schema == builtin.schema && c.revision > builtin.revision && c.check_update(&builtin).is_ok() => c,
            _ => builtin,
        }
    }

    /// Where the built-in catalog downloads from: `https://host/` for most
    /// sources, `https://github.com/owner/repo/` for GitHub releases.
    pub fn allowed_sources(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .components
            .iter()
            .flat_map(|c| c.versions.iter())
            .filter_map(|ver| source_prefix(&ver.url))
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// A downloaded catalog may add versions, but only from the sources the
    /// built-in catalog already uses, and it may never change the address or
    /// the SHA-256 of a version the program ships with. So a changed catalog
    /// alone can never point an existing install at another binary, nor send
    /// downloads to a new server.
    pub fn check_update(&self, builtin: &Catalog) -> Result<(), String> {
        let allowed = builtin.allowed_sources();
        for c in &self.components {
            for v in &c.versions {
                let ok = source_prefix(&v.url).map(|p| allowed.contains(&p)).unwrap_or(false);
                if !ok {
                    return Err(format!(
                        "{} {} would be downloaded from {}, which is not one of the official sources this version of ServeForge knows.",
                        c.id, v.version, v.url
                    ));
                }
                if let Some(b) = builtin.version(&c.id, &v.version) {
                    if !b.url.eq_ignore_ascii_case(&v.url) || !b.sha256.eq_ignore_ascii_case(&v.sha256) {
                        return Err(format!(
                            "The catalog changes the download or the SHA-256 of {} {}; it was refused.",
                            c.id, v.version
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Checks what can be checked without the network: ids, hashes, URLs.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != 1 {
            return Err(format!("Catalog schema {} is not supported.", self.schema));
        }
        let mut ids = std::collections::HashSet::new();
        for c in &self.components {
            if !ids.insert(c.id.as_str()) {
                return Err(format!("Component {} is listed twice.", c.id));
            }
            if c.id.is_empty()
                || !c
                    .id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '.')
            {
                return Err(format!("Component id \"{}\" is not allowed.", c.id));
            }
            for v in &c.versions {
                if v.sha256.len() != 64 || !v.sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
                    return Err(format!("{} {} has no valid SHA-256.", c.id, v.version));
                }
                if !v.url.starts_with("https://") {
                    return Err(format!("{} {} must be downloaded over HTTPS.", c.id, v.version));
                }
                if v.version.is_empty()
                    || v.version.contains(['/', '\\', ':'])
                    || v.version.contains("..")
                {
                    return Err(format!("{} has a bad version name.", c.id));
                }
                if v.format == Format::File {
                    let name = v.file_name.as_deref().unwrap_or("");
                    if name.is_empty() || name.contains(['/', '\\', ':']) || name.contains("..") {
                        return Err(format!("{} {} needs a plain file name.", c.id, v.version));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.id == id)
    }

    pub fn version(&self, id: &str, version: &str) -> Option<&Version> {
        self.get(id)?.versions.iter().find(|v| v.version == version)
    }

    /// The recommended version of a component (or the first listed).
    pub fn recommended(&self, id: &str) -> Option<&Version> {
        let c = self.get(id)?;
        c.versions
            .iter()
            .find(|v| v.recommended)
            .or_else(|| c.versions.first())
    }
}

/// The source part of a download address: `https://host/`, or
/// `https://github.com/owner/repo/` for GitHub. Lower-case; `None` for
/// anything that is not a plain HTTPS address (user info, ports, odd hosts).
pub fn source_prefix(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
        return None;
    }
    if host == "github.com" {
        let mut parts = path.split('/');
        let owner = parts.next().filter(|s| !s.is_empty())?;
        let repo = parts.next().filter(|s| !s.is_empty())?;
        return Some(format!("https://github.com/{}/{}/", owner.to_ascii_lowercase(), repo.to_ascii_lowercase()));
    }
    Some(format!("https://{host}/"))
}

/// Compares dotted version strings numerically ("8.10.0" > "8.9.2").
pub fn cmp_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |s: &str| -> Vec<u64> {
        s.split(['.', '-', '_'])
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    };
    parts(a).cmp(&parts(b))
}

/// "8.3.14" -> "8.3".
pub fn major_minor(v: &str) -> String {
    v.split('.').take(2).collect::<Vec<_>>().join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_is_valid() {
        let c = Catalog::builtin();
        assert!(c.get("php").is_some());
        assert!(c.get("apache").is_some());
        for comp in &c.components {
            assert!(!comp.versions.is_empty(), "{} has versions", comp.id);
            assert!(!comp.license.is_empty());
        }
    }

    #[test]
    fn version_order() {
        use std::cmp::Ordering::*;
        assert_eq!(cmp_versions("8.10.0", "8.9.2"), Greater);
        assert_eq!(cmp_versions("7.4.33", "8.0.0"), Less);
        assert_eq!(cmp_versions("2.4.62", "2.4.62"), Equal);
        assert_eq!(major_minor("8.3.14"), "8.3");
    }

    #[test]
    fn validation_rejects_bad_entries() {
        let bad = r#"{"schema":1,"revision":"x","components":[{"id":"a","name":"A","kind":"tool",
          "license":"MIT","license_url":"https://x","versions":[{"version":"1","url":"http://x","sha256":"00"}]}]}"#;
        assert!(Catalog::parse(bad).is_err());
        let traversal = r#"{"schema":1,"revision":"x","components":[{"id":"a","name":"A","kind":"tool",
          "license":"MIT","license_url":"https://x","versions":[{"version":"../1","url":"https://x",
          "sha256":"0000000000000000000000000000000000000000000000000000000000000000"}]}]}"#;
        assert!(Catalog::parse(traversal).is_err());
    }

    #[test]
    fn source_prefixes() {
        assert_eq!(source_prefix("https://windows.php.net/downloads/x.zip").as_deref(), Some("https://windows.php.net/"));
        assert_eq!(
            source_prefix("https://github.com/vrana/adminer/releases/download/v1/a.php").as_deref(),
            Some("https://github.com/vrana/adminer/")
        );
        assert_eq!(source_prefix("https://github.com/evil"), None);
        assert_eq!(source_prefix("https://user@windows.php.net/x"), None);
        assert_eq!(source_prefix("https://windows.php.net:8443/x"), None);
        assert_eq!(source_prefix("http://windows.php.net/x"), None);
    }

    #[test]
    fn catalog_updates_cannot_redirect_or_rehash_shipped_versions() {
        let builtin = Catalog::builtin();
        // The built-in catalog passes its own check.
        builtin.check_update(&builtin).unwrap();
        // A new version from a known source is fine.
        let mut c = builtin.clone();
        let php = c.components.iter_mut().find(|c| c.id == "php").unwrap();
        let mut v = php.versions[0].clone();
        v.version = "99.0.0".into();
        v.url = "https://windows.php.net/downloads/releases/php-99.0.0-Win32-vs17-x64.zip".into();
        php.versions.push(v.clone());
        c.check_update(&builtin).unwrap();
        // A new version from an unknown host is refused.
        let mut bad = c.clone();
        bad.components.iter_mut().find(|c| c.id == "php").unwrap().versions.last_mut().unwrap().url =
            "https://evil.example/php.zip".into();
        assert!(bad.check_update(&builtin).is_err());
        // Another GitHub repository is refused too.
        let mut bad = c.clone();
        bad.components.iter_mut().find(|c| c.id == "php").unwrap().versions.last_mut().unwrap().url =
            "https://github.com/someone/else/releases/download/v1/php.zip".into();
        assert!(bad.check_update(&builtin).is_err());
        // Changing the hash of a shipped version is refused.
        let mut bad = builtin.clone();
        bad.components[0].versions[0].sha256 = "1".repeat(64);
        assert!(bad.check_update(&builtin).is_err());
        // And such a file on disk is ignored by load().
        let d = std::env::temp_dir().join(format!("sf-cat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        bad.revision = "9999-01-01".into();
        std::fs::write(d.join("catalog.json"), serde_json::to_string(&bad).unwrap()).unwrap();
        assert_eq!(Catalog::load(&d).revision, builtin.revision);
        let mut good = c.clone();
        good.revision = "9999-01-01".into();
        std::fs::write(d.join("catalog.json"), serde_json::to_string(&good).unwrap()).unwrap();
        assert_eq!(Catalog::load(&d).revision, "9999-01-01");
        let _ = std::fs::remove_dir_all(&d);
    }
}
