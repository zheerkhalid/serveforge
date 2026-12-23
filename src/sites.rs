//! Sites: every folder in the projects folder is a site with its own local
//! domain (`name.localhost` or `name.test`). Per-site choices (PHP version,
//! web server, document root, HTTPS, network sharing, proxy to a Node app)
//! are kept in `sites.json`; folders without an entry use the defaults.

use crate::settings::{DomainMode, WebServer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteOptions {
    /// "8.3" (newest installed 8.3.x) or a full version; empty = the default PHP.
    pub php: String,
    /// None = the default web server.
    pub server: Option<WebServer>,
    /// The document root relative to the site folder ("public"); empty = detect.
    pub docroot: String,
    pub https: bool,
    /// Shared on the local network at this port (None = this PC only).
    pub share_port: Option<u16>,
    /// Pass every request to a local app on this port (Node, Python...).
    pub proxy_port: Option<u16>,
    /// Extra host names.
    pub aliases: Vec<String>,
    /// What it was created as ("laravel", "wordpress"...), for display.
    pub kind: String,
    /// The command that runs the app for proxy sites (e.g. "npm start").
    pub app_command: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// The folder name, lower-cased and made DNS-safe.
    pub name: String,
    pub folder: PathBuf,
    pub options: SiteOptions,
}

impl Site {
    pub fn domain(&self, mode: DomainMode) -> String {
        format!("{}.{}", self.name, mode.tld())
    }

    /// The folder the web server serves.
    pub fn document_root(&self) -> PathBuf {
        let d = self.options.docroot.trim().trim_matches(['/', '\\']);
        if !d.is_empty() {
            if let Some(rel) = crate::packages::safe_relative(d) {
                return self.folder.join(rel);
            }
        }
        detect_docroot(&self.folder)
    }

    pub fn server(&self, default: WebServer) -> WebServer {
        self.options.server.unwrap_or(default)
    }

    pub fn url(&self, mode: DomainMode, http_port: u16, https_port: u16) -> String {
        if self.options.https {
            port_url("https", &self.domain(mode), https_port, 443)
        } else {
            port_url("http", &self.domain(mode), http_port, 80)
        }
    }
}

pub fn port_url(scheme: &str, host: &str, port: u16, default: u16) -> String {
    if port == default {
        format!("{scheme}://{host}/")
    } else {
        format!("{scheme}://{host}:{port}/")
    }
}

/// `public` (Laravel, Symfony), `web` (older Symfony, Craft), or the folder itself.
pub fn detect_docroot(folder: &Path) -> PathBuf {
    for sub in ["public", "web", "public_html", "htdocs"] {
        let d = folder.join(sub);
        if d.join("index.php").exists() || d.join("index.html").exists() {
            return d;
        }
    }
    folder.to_path_buf()
}

/// Turns a folder name into a host label: lower case, letters, digits and
/// hyphens, 1-63 characters, no leading or trailing hyphen.
pub fn host_label(folder_name: &str) -> Option<String> {
    let mut s = String::new();
    for c in folder_name.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if (c == '-' || c == '_' || c == ' ' || c == '.') && !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-').to_string();
    if !s.is_empty() && s.len() <= 63 {
        return Some(s);
    }
    // A name in Kurdish, Arabic or another script has no ASCII letters at
    // all: it becomes an internationalised label (`xn--...`), which browsers
    // show in its own letters. Such folders were skipped before.
    if s.is_empty() {
        let mut u = String::new();
        for c in folder_name.trim().chars().flat_map(char::to_lowercase) {
            if c.is_alphanumeric() {
                u.push(c);
            } else if (c == '-' || c == '_' || c == ' ' || c == '.') && !u.is_empty() && !u.ends_with('-') {
                u.push('-');
            }
        }
        let u = u.trim_matches('-');
        if !u.is_empty() && !u.is_ascii() {
            let label = format!("xn--{}", punycode(u)?);
            return (label.len() <= 63).then_some(label);
        }
    }
    None
}

/// Punycode (RFC 3492) of a label, without the `xn--` prefix.
fn punycode(input: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    let adapt = |mut delta: u32, points: u32, first: bool| -> u32 {
        delta = if first { delta / 700 } else { delta / 2 };
        delta += delta / points;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (BASE - TMIN + 1) * delta / (delta + 38)
    };
    let digit = |d: u32| -> char {
        if d < 26 {
            (b'a' + d as u8) as char
        } else {
            (b'0' + (d - 26) as u8) as char
        }
    };
    let cps: Vec<u32> = input.chars().map(|c| c as u32).collect();
    let mut out: String = input.chars().filter(|c| c.is_ascii()).collect();
    let basic = out.len() as u32;
    let mut h = basic;
    if basic > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    while (h as usize) < cps.len() {
        let m = *cps.iter().filter(|&&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in &cps {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias { TMIN } else if k >= bias + TMAX { TMAX } else { k - bias };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == basic);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

/// Is this another host name both web servers accept: labels of letters,
/// digits and hyphens, and `*` only as the whole first label? One name they
/// refuse would keep every site from starting.
pub fn valid_alias(name: &str) -> bool {
    let rest = name.strip_prefix("*.").unwrap_or(name);
    rest.len() <= 253
        && rest.split('.').all(|l| {
            !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !l.starts_with('-') && !l.ends_with('-')
        })
}

/// Is this a name a user may type for a new site?
pub fn valid_new_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Type a name.".into());
    }
    if name.len() > 63 {
        return Err("Use at most 63 characters.".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err("Use lower-case letters, digits and hyphens only.".into());
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("The name cannot start or end with a hyphen.".into());
    }
    if ["localhost", "phpmyadmin", "adminer", "mail", "www"].contains(&name) {
        return Err(format!("\"{name}\" is reserved."));
    }
    Ok(())
}

/// The per-site settings file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteStore {
    pub sites: BTreeMap<String, SiteOptions>,
}

impl SiteStore {
    pub fn load(path: &Path) -> SiteStore {
        crate::util::load_json(path)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::util::write_atomic(path, json.as_bytes())
            .map_err(|e| format!("Could not save the site settings: {e}"))
    }

    /// Reads the file, applies `change` and saves, while no other ServeForge
    /// (the window, the command line) can do the same. An error saves nothing.
    pub fn update<R>(path: &Path, change: impl FnOnce(&mut SiteStore) -> Result<R, String>) -> Result<R, String> {
        let _lock = crate::util::lock_file(path)?;
        let mut store: SiteStore = crate::util::read_json(path)?.unwrap_or_default();
        let r = change(&mut store)?;
        store.save(path)?;
        Ok(r)
    }

    /// Saves what changed in one site's choices since `base`, and keeps the
    /// choices that were changed elsewhere meanwhile.
    pub fn merge_site(&mut self, name: &str, base: &SiteOptions, ours: &SiteOptions) {
        let now = self.sites.get(name).cloned().unwrap_or_default();
        self.sites.insert(name.to_string(), crate::util::merge(base, ours, &now));
    }

    /// Every folder in `www` as a site, sorted by name.
    pub fn discover(&self, www: &Path) -> Vec<Site> {
        let mut out: Vec<Site> = Vec::new();
        let Ok(rd) = std::fs::read_dir(www) else {
            return out;
        };
        for e in rd.flatten() {
            // Also a link or junction to a project that lives elsewhere.
            if !e.path().is_dir() {
                continue;
            }
            let fname = e.file_name().to_string_lossy().to_string();
            if fname.starts_with('.') {
                continue;
            }
            let Some(name) = host_label(&fname) else { continue };
            if out.iter().any(|s| s.name == name) {
                continue;
            }
            out.push(Site {
                options: self.sites.get(&name).cloned().unwrap_or_default(),
                name,
                folder: e.path(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(host_label("My Shop"), Some("my-shop".into()));
        assert_eq!(host_label("blog_v2"), Some("blog-v2".into()));
        assert_eq!(host_label("---"), None);
        assert_eq!(host_label("café"), Some("caf".into()));
        // RFC 3492 sample strings.
        assert_eq!(punycode("ليهمابتكلموشعربي؟").as_deref(), Some("egbpdaj6bu4bxfgehfvwxn"));
        assert_eq!(punycode("bücher").as_deref(), Some("bcher-kva"));
        // Kurdish and Arabic folder names get an internationalised label
        // instead of being skipped.
        let k = host_label("کتێب").unwrap();
        assert!(k.starts_with("xn--") && k.is_ascii(), "{k}");
        assert_eq!(host_label("کتێب خانە"), Some(format!("xn--{}", punycode("کتێب-خانە").unwrap())));
        assert!(host_label("متجر").unwrap().starts_with("xn--"));
        assert_eq!(host_label("؟؟"), None);
        assert!(valid_new_name("shop-2").is_ok());
        assert!(valid_new_name("Shop").is_err());
        assert!(valid_new_name("-x").is_err());
        assert!(valid_new_name("localhost").is_err());
    }

    #[test]
    fn discovery_and_docroot() {
        let d = std::env::temp_dir().join(format!("sf-sites-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Shop/public")).unwrap();
        std::fs::write(d.join("Shop/public/index.php"), "<?php").unwrap();
        std::fs::create_dir_all(d.join("blog")).unwrap();
        std::fs::create_dir_all(d.join(".hidden")).unwrap();
        std::fs::write(d.join("file.txt"), "x").unwrap();
        let mut store = SiteStore::default();
        store.sites.insert(
            "blog".into(),
            SiteOptions {
                php: "7.4".into(),
                https: true,
                ..Default::default()
            },
        );
        let sites = store.discover(&d);
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].name, "blog");
        assert_eq!(sites[0].options.php, "7.4");
        assert_eq!(sites[1].name, "shop");
        assert_eq!(sites[1].document_root(), d.join("Shop").join("public"));
        assert_eq!(sites[0].document_root(), d.join("blog"));
        assert_eq!(sites[0].domain(DomainMode::Test), "blog.test");
        assert_eq!(sites[0].url(DomainMode::Localhost, 80, 18443), "https://blog.localhost:18443/");
        assert_eq!(sites[1].url(DomainMode::Localhost, 80, 443), "http://shop.localhost/");
        // A docroot that tries to escape the site folder is ignored.
        let mut s = sites[1].clone();
        s.options.docroot = "../../Windows".into();
        assert_eq!(s.document_root(), d.join("Shop").join("public"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
