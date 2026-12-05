//! Where everything lives inside the stack folder.
//!
//! ```text
//! <root>\
//!   bin\<component>\<version>\   unpacked components (downloaded on demand)
//!   bin\shims\                   php.cmd, composer.cmd ... for the terminal
//!   www\                         projects (one folder = one site)
//!   etc\                         generated configuration (editable)
//!   data\<engine>-<major>\       database files
//!   logs\                        every log
//!   run\                         what ServeForge started (PID files)
//!   ssl\                         local certificate authority and site certificates
//!   mail\                        caught mails
//!   backups\                     database backups
//!   downloads\                   verified downloads (cache)
//!   tmp\                         temporary files, sessions, uploads
//! ```

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
    pub www: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>, www: impl Into<PathBuf>) -> Layout {
        Layout {
            root: root.into(),
            www: www.into(),
        }
    }

    pub fn from_settings(s: &crate::settings::Settings, app_dir: &Path) -> Layout {
        Layout::new(s.root_dir(app_dir), s.www_dir(app_dir))
    }

    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }
    pub fn component(&self, id: &str) -> PathBuf {
        self.bin().join(id)
    }
    pub fn component_version(&self, id: &str, version: &str) -> PathBuf {
        self.component(id).join(version)
    }
    pub fn shims(&self) -> PathBuf {
        self.bin().join("shims")
    }
    pub fn etc(&self) -> PathBuf {
        self.root.join("etc")
    }
    pub fn data(&self) -> PathBuf {
        self.root.join("data")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn run(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn ssl(&self) -> PathBuf {
        self.root.join("ssl")
    }
    pub fn mail(&self) -> PathBuf {
        self.root.join("mail")
    }
    pub fn backups(&self) -> PathBuf {
        self.root.join("backups")
    }
    pub fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }
    pub fn tmp(&self) -> PathBuf {
        self.root.join("tmp")
    }
    /// The site list (`sites.json`).
    pub fn sites_file(&self) -> PathBuf {
        self.root.join("sites.json")
    }

    /// Creates the folders that must exist before anything starts.
    pub fn ensure(&self) -> std::io::Result<()> {
        for d in [
            self.bin(),
            self.shims(),
            self.www.clone(),
            self.etc(),
            self.data(),
            self.logs(),
            self.run(),
            self.ssl(),
            self.mail(),
            self.backups(),
            self.downloads(),
            self.tmp(),
            self.tmp().join("sessions"),
            self.tmp().join("uploads"),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}

/// A path with forward slashes, as Apache, nginx and PHP like them on Windows.
pub fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Human-readable byte size.
pub fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Total size of a folder (best effort).
pub fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => {}
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_paths() {
        let l = Layout::new("D:\\SF", "D:\\SF\\www");
        assert_eq!(l.component_version("php", "8.3.14"), PathBuf::from("D:\\SF\\bin\\php\\8.3.14"));
        assert_eq!(fwd(&l.etc()), "D:/SF/etc");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(300 * 1024 * 1024), "300 MB");
    }
}
