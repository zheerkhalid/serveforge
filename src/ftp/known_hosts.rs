//! Trusted SSH host keys and pinned FTPS certificates, in
//! `<app_dir>\ftp\known_hosts.json`: `host:port` -> kind, key type and the
//! SHA-256 fingerprint written like OpenSSH (`SHA256:` + unpadded base64).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What was fingerprinted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyKind {
    /// An SSH host key (SFTP).
    Ssh,
    /// A TLS certificate the system does not trust (FTPS).
    Tls,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownKey {
    pub kind: KeyKind,
    /// `ssh-ed25519`, `ssh-rsa`... or `X.509 certificate`.
    pub key_type: String,
    pub fingerprint: String,
    /// When it was remembered (Unix seconds).
    #[serde(default)]
    pub added: i64,
}

/// The result of looking up a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Known,
    Unknown,
    Changed(KnownKey),
}

/// A question for the user: trust this key / certificate?
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustRequest {
    pub host: String,
    pub port: u16,
    pub kind: KeyKind,
    pub key_type: String,
    pub fingerprint: String,
    /// Set when a different key was remembered for this server: possible attack.
    pub previous: Option<KnownKey>,
    /// Why the certificate was not trusted by Windows (FTPS only).
    pub reason: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct KnownHosts {
    #[serde(skip)]
    path: Option<PathBuf>,
    #[serde(default)]
    pub hosts: BTreeMap<String, KnownKey>,
}

/// `SHA256:` + base64 without padding of the SHA-256 of `data`.
pub fn fingerprint(data: &[u8]) -> String {
    use base64::Engine;
    let digest = Sha256::digest(data);
    format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    )
}

fn key_of(host: &str, port: u16) -> String {
    format!("{}:{port}", host.trim().to_ascii_lowercase())
}

impl KnownHosts {
    pub fn file(app_dir: &Path) -> PathBuf {
        super::ftp_dir(app_dir).join("known_hosts.json")
    }

    /// Loads the store; a missing or damaged file gives an empty store.
    pub fn load(path: &Path) -> KnownHosts {
        let mut k: KnownHosts = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        k.path = Some(path.to_path_buf());
        k
    }

    /// A store that is never written (demo, tests).
    pub fn in_memory() -> KnownHosts {
        KnownHosts::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        super::sites::write_atomic(path, &json)
    }

    pub fn check(&self, host: &str, port: u16, kind: KeyKind, fingerprint: &str) -> Check {
        match self.hosts.get(&key_of(host, port)) {
            None => Check::Unknown,
            Some(k) if k.kind == kind && k.fingerprint == fingerprint => Check::Known,
            Some(k) => Check::Changed(k.clone()),
        }
    }

    pub fn get(&self, host: &str, port: u16) -> Option<&KnownKey> {
        self.hosts.get(&key_of(host, port))
    }

    /// Remembers (or replaces) the key for `host:port`.
    pub fn remember(&mut self, host: &str, port: u16, kind: KeyKind, key_type: &str, fingerprint: &str) {
        self.hosts.insert(
            key_of(host, port),
            KnownKey {
                kind,
                key_type: key_type.to_string(),
                fingerprint: fingerprint.to_string(),
                added: crate::sys::now_unix(),
            },
        );
    }

    pub fn forget(&mut self, host: &str, port: u16) -> bool {
        self.hosts.remove(&key_of(host, port)).is_some()
    }
}

/// What a connection may accept: the remembered keys plus a fingerprint the
/// user accepted for this session only ("Trust once").
#[derive(Clone, Debug, Default)]
pub struct Trust {
    pub known: KnownHosts,
    pub once: Option<String>,
}

impl Trust {
    /// Ok when the key is remembered or was accepted for this session.
    #[allow(clippy::result_large_err)]
    pub fn verify(
        &self,
        host: &str,
        port: u16,
        kind: KeyKind,
        key_type: &str,
        fingerprint: &str,
    ) -> Result<(), TrustRequest> {
        if self.once.as_deref() == Some(fingerprint) {
            return Ok(());
        }
        let previous = match self.known.check(host, port, kind, fingerprint) {
            Check::Known => return Ok(()),
            Check::Unknown => None,
            Check::Changed(old) => Some(old),
        };
        Err(TrustRequest {
            host: host.to_string(),
            port,
            kind,
            key_type: key_type.to_string(),
            fingerprint: fingerprint.to_string(),
            previous,
            reason: String::new(),
        })
    }

    /// The fingerprint a TLS connection must present when Windows does not
    /// trust it: the session's accepted one, else the remembered pin.
    pub fn tls_pin(&self, host: &str, port: u16) -> Option<String> {
        if let Some(f) = &self.once {
            return Some(f.clone());
        }
        self.known
            .get(host, port)
            .filter(|k| k.kind == KeyKind::Tls)
            .map(|k| k.fingerprint.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_format() {
        // Known vector: SHA-256 of "abc".
        assert_eq!(
            fingerprint(b"abc"),
            "SHA256:ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0"
        );
    }

    #[test]
    fn first_same_changed() {
        let dir = super::super::test_dir("kh");
        let path = dir.join("known_hosts.json");
        let mut k = KnownHosts::load(&path);
        assert_eq!(k.check("Example.test", 22, KeyKind::Ssh, "SHA256:a"), Check::Unknown);
        k.remember("Example.test", 22, KeyKind::Ssh, "ssh-ed25519", "SHA256:a");
        k.save().unwrap();
        let k = KnownHosts::load(&path);
        assert_eq!(k.check("example.test", 22, KeyKind::Ssh, "SHA256:a"), Check::Known);
        // Another port is another server.
        assert_eq!(k.check("example.test", 2222, KeyKind::Ssh, "SHA256:a"), Check::Unknown);
        match k.check("example.test", 22, KeyKind::Ssh, "SHA256:b") {
            Check::Changed(old) => assert_eq!(old.fingerprint, "SHA256:a"),
            other => panic!("{other:?}"),
        }

        let mut t = Trust { known: k, once: None };
        assert!(t.verify("example.test", 22, KeyKind::Ssh, "ssh-ed25519", "SHA256:a").is_ok());
        let req = t.verify("example.test", 22, KeyKind::Ssh, "ssh-rsa", "SHA256:b").unwrap_err();
        assert!(req.previous.is_some());
        let req = t.verify("new.test", 22, KeyKind::Ssh, "ssh-rsa", "SHA256:c").unwrap_err();
        assert!(req.previous.is_none());
        t.once = Some("SHA256:b".into());
        assert!(t.verify("example.test", 22, KeyKind::Ssh, "ssh-rsa", "SHA256:b").is_ok());
        assert_eq!(t.tls_pin("example.test", 22).as_deref(), Some("SHA256:b"));
        t.once = None;
        // An SSH key is not a TLS pin.
        assert_eq!(t.tls_pin("example.test", 22), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
