//! The site manager: saved connections in `<app_dir>\ftp\sites.json`.
//!
//! Passwords and key passphrases are only ever stored sealed with DPAPI
//! ([`crate::sys::seal`]): the file is useless on another PC or account.

use super::client::ConnectParams;
use super::Protocol;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Site {
    pub id: String,
    pub name: String,
    /// Optional folder / group in the site list.
    pub group: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Sealed password (DPAPI + base64); empty when not remembered.
    pub password: String,
    pub remember_password: bool,
    /// SFTP: a private key file instead of (or with) the password.
    pub key_file: String,
    /// Sealed passphrase of the key file.
    pub passphrase: String,
    /// FTP: passive (default) or active data connections.
    pub passive: bool,
    pub remote_dir: String,
    pub local_dir: String,
    pub notes: String,
}

impl Default for Site {
    fn default() -> Self {
        Site {
            id: String::new(),
            name: String::new(),
            group: String::new(),
            protocol: Protocol::Ftp,
            host: String::new(),
            port: 21,
            user: String::new(),
            password: String::new(),
            remember_password: true,
            key_file: String::new(),
            passphrase: String::new(),
            passive: true,
            remote_dir: String::new(),
            local_dir: String::new(),
            notes: String::new(),
        }
    }
}

impl Site {
    pub fn new_id() -> String {
        crate::sys::random_token(12)
    }

    /// Stores the password sealed, or forgets it when "remember" is off.
    pub fn set_password(&mut self, plain: &str) -> Result<(), String> {
        self.password = if self.remember_password {
            crate::sys::seal(plain)?
        } else {
            String::new()
        };
        Ok(())
    }

    pub fn set_passphrase(&mut self, plain: &str) -> Result<(), String> {
        self.passphrase = if self.remember_password {
            crate::sys::seal(plain)?
        } else {
            String::new()
        };
        Ok(())
    }

    pub fn has_password(&self) -> bool {
        !self.password.is_empty()
    }

    pub fn password_plain(&self) -> Result<String, String> {
        crate::sys::unseal(&self.password)
    }

    pub fn passphrase_plain(&self) -> Result<String, String> {
        crate::sys::unseal(&self.passphrase)
    }

    /// `host:port` (the port only when it is not the protocol's default).
    pub fn address(&self) -> String {
        if self.port == self.protocol.default_port() {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn title(&self) -> String {
        if self.name.trim().is_empty() {
            self.host.clone()
        } else {
            self.name.clone()
        }
    }

    /// Connection parameters with the secrets unsealed (memory only).
    /// `password` overrides the stored one (asked for at connect time).
    pub fn params(&self, password: Option<&str>) -> Result<ConnectParams, String> {
        let password = match password {
            Some(p) => p.to_string(),
            None => self.password_plain()?,
        };
        Ok(ConnectParams {
            protocol: self.protocol,
            host: self.host.trim().to_string(),
            port: if self.port == 0 {
                self.protocol.default_port()
            } else {
                self.port
            },
            user: self.user.trim().to_string(),
            password,
            key_file: self.key_file.trim().to_string(),
            passphrase: self.passphrase_plain()?,
            passive: self.passive,
            timeout_secs: 20,
        })
    }

    /// Whether a password must be asked for before connecting.
    pub fn needs_password(&self) -> bool {
        !self.has_password()
            && !(self.protocol == Protocol::Sftp && !self.key_file.trim().is_empty())
            && !self.user.trim().eq_ignore_ascii_case("anonymous")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SiteStore {
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(default)]
    pub sites: Vec<Site>,
}

impl SiteStore {
    pub fn file(app_dir: &Path) -> PathBuf {
        super::ftp_dir(app_dir).join("sites.json")
    }

    pub fn load(path: &Path) -> Result<SiteStore, String> {
        let mut s = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice::<SiteStore>(&b)
                .map_err(|e| format!("The site list {} is damaged: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SiteStore::default(),
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        };
        s.path = Some(path.to_path_buf());
        for site in &mut s.sites {
            if site.id.is_empty() {
                site.id = Site::new_id();
            }
        }
        Ok(s)
    }

    /// Like [`SiteStore::load`], for the window: a list that cannot be read is
    /// kept as `sites.json.damaged` and an empty one takes its place, so that
    /// new sites are saved again.
    pub fn load_or_new(path: &Path) -> SiteStore {
        SiteStore::load(path).unwrap_or_else(|_| {
            if let Ok(b) = std::fs::read(path) {
                crate::util::keep_damaged(path, &b);
            }
            SiteStore { path: Some(path.to_path_buf()), sites: Vec::new() }
        })
    }

    /// A store that is never written (demo).
    pub fn in_memory(sites: Vec<Site>) -> SiteStore {
        SiteStore { path: None, sites }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, &json)
    }

    pub fn get(&self, id: &str) -> Option<&Site> {
        self.sites.iter().find(|s| s.id == id)
    }

    /// Adds or replaces (by id).
    pub fn upsert(&mut self, site: Site) {
        match self.sites.iter_mut().find(|s| s.id == site.id) {
            Some(s) => *s = site,
            None => self.sites.push(site),
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.sites.retain(|s| s.id != id);
    }

    /// A copy named "… (copy)" right after the original.
    pub fn duplicate(&mut self, id: &str) -> Option<String> {
        let i = self.sites.iter().position(|s| s.id == id)?;
        let mut copy = self.sites[i].clone();
        copy.id = Site::new_id();
        copy.name = format!("{} (copy)", copy.title());
        let new_id = copy.id.clone();
        self.sites.insert(i + 1, copy);
        Some(new_id)
    }
}

/// Writes through a temporary file and a rename, so a crash never leaves half a file.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    crate::util::write_atomic(path, data).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_sealed_on_disk() {
        let dir = super::super::test_dir("sites");
        let bad = dir.join("bad.json");
        std::fs::write(&bad, "{ \"sites\": [").unwrap();
        let mut fresh = SiteStore::load_or_new(&bad);
        assert!(fresh.sites.is_empty());
        fresh.upsert(Site { id: "x".into(), ..Site::default() });
        fresh.save().unwrap();
        assert_eq!(SiteStore::load(&bad).unwrap().sites.len(), 1);
        assert_eq!(std::fs::read(dir.join("bad.json.damaged")).unwrap(), b"{ \"sites\": [");
        let path = dir.join("sites.json");
        let mut store = SiteStore::load(&path).unwrap();
        let mut site = Site {
            id: Site::new_id(),
            name: "Staging".into(),
            protocol: Protocol::Sftp,
            host: "staging.example.test".into(),
            port: 22,
            user: "deploy".into(),
            ..Site::default()
        };
        site.set_password("Inv3nted-Secret-Pass").unwrap();
        site.set_passphrase("Inv3nted-Key-Phrase").unwrap();
        store.upsert(site.clone());
        store.save().unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("Inv3nted-Secret-Pass"));
        assert!(!raw.contains("Inv3nted-Key-Phrase"));
        assert!(raw.contains("staging.example.test"));

        let back = SiteStore::load(&path).unwrap();
        let s = back.get(&site.id).unwrap();
        assert_eq!(s.password_plain().unwrap(), "Inv3nted-Secret-Pass");
        let p = s.params(None).unwrap();
        assert_eq!(p.password, "Inv3nted-Secret-Pass");
        assert_eq!(p.passphrase, "Inv3nted-Key-Phrase");
        // Debug output never shows secrets.
        let dbg = format!("{p:?}");
        assert!(!dbg.contains("Inv3nted"));

        // Not remembered -> nothing stored.
        let mut s2 = s.clone();
        s2.remember_password = false;
        s2.set_password("Other-Inv3nted").unwrap();
        assert!(s2.password.is_empty());
        assert!(s2.needs_password());

        let mut back = back;
        let copy = back.duplicate(&site.id).unwrap();
        assert_eq!(back.sites.len(), 2);
        assert_eq!(back.get(&copy).unwrap().name, "Staging (copy)");
        back.remove(&site.id);
        assert_eq!(back.sites.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
