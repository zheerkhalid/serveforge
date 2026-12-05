//! The folder of caught mails.
//!
//! Each mail is two files: `<id>.eml`, the raw message exactly as received
//! (with a `Received:` line on top), and `<id>.json`, a small sidecar with the
//! SMTP envelope, the read flag and the summary the list shows. Both are
//! written to a temporary name first and then renamed, the `.eml` before the
//! `.json`, so that a sidecar always means a complete message: the catcher
//! (a separate process) writes, and the window reads the same folder.
//!
//! Ids start with the arrival time in milliseconds, so sorting them sorts by
//! arrival. They only ever contain letters, digits and `-`.

use super::parse::{self, AttachmentInfo, Detail, Summary};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub struct Store {
    dir: PathBuf,
    /// Sidecars already read: id → (modified, length, summary).
    cache: Mutex<HashMap<String, (SystemTime, u64, Summary)>>,
}

/// Whether `id` can name a mail (and cannot escape the folder).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A new id: arrival time in milliseconds plus a random tail.
pub fn new_id() -> String {
    let ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{ms:013}-{}", crate::sys::random_token(8))
}

/// Writes `data` to `path` through a temporary file and a rename.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    // Another process may be reading the old file at this very moment.
    let mut last = None;
    for _ in 0..20 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn remove_retry(path: &Path) -> bool {
    for _ in 0..10 {
        match fs::remove_file(path) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => std::thread::sleep(Duration::from_millis(15)),
        }
    }
    false
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store {
            dir: dir.into(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn eml(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.eml"))
    }

    fn json(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Stores a received message. Returns its summary (with the new id).
    pub fn save(
        &self,
        envelope_from: &str,
        envelope_to: &[String],
        raw: &[u8],
    ) -> Result<Summary, String> {
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("Cannot create {}: {e}", self.dir.display()))?;
        let id = new_id();
        let mut summary = parse::parse(raw).summary;
        summary.envelope_from = envelope_from.to_string();
        summary.envelope_to = envelope_to.to_vec();
        summary.received = crate::sys::now_unix();
        summary.size = raw.len() as u64;
        summary.read = false;
        write_atomic(&self.eml(&id), raw).map_err(|e| format!("Cannot store the mail: {e}"))?;
        let json = serde_json::to_vec_pretty(&summary).map_err(|e| e.to_string())?;
        if let Err(e) = write_atomic(&self.json(&id), &json) {
            let _ = fs::remove_file(self.eml(&id));
            return Err(format!("Cannot store the mail: {e}"));
        }
        summary.id = id;
        Ok(summary)
    }

    /// All mails, newest first. Sidecars are read once and then cached by
    /// modification time, so calling this every few seconds is cheap.
    pub fn list(&self) -> Vec<Summary> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if !valid_id(id) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let len = meta.len();
            let summary = match cache.get(id) {
                Some((m, l, s)) if *m == modified && *l == len => s.clone(),
                _ => {
                    let Some(mut s) = fs::read(entry.path())
                        .ok()
                        .and_then(|b| serde_json::from_slice::<Summary>(&b).ok())
                    else {
                        continue;
                    };
                    s.id = id.to_string();
                    cache.insert(id.to_string(), (modified, len, s.clone()));
                    s
                }
            };
            seen.push(id.to_string());
            out.push(summary);
        }
        if cache.len() > seen.len() {
            let keep: std::collections::HashSet<&String> = seen.iter().collect();
            cache.retain(|k, _| keep.contains(k));
        }
        out.sort_by(|a, b| b.id.cmp(&a.id));
        out
    }

    /// Mails that match a search (see [`Summary::matches`]), newest first.
    pub fn search(&self, query: &str) -> Vec<Summary> {
        let mut all = self.list();
        all.retain(|s| s.matches(query));
        all
    }

    pub fn summary(&self, id: &str) -> Option<Summary> {
        if !valid_id(id) {
            return None;
        }
        let mut s: Summary = serde_json::from_slice(&fs::read(self.json(id)).ok()?).ok()?;
        s.id = id.to_string();
        Some(s)
    }

    /// The raw message.
    pub fn raw(&self, id: &str) -> Option<Vec<u8>> {
        if !valid_id(id) {
            return None;
        }
        fs::read(self.eml(id)).ok()
    }

    /// The whole message, parsed. The envelope and read flag come from the sidecar.
    pub fn get(&self, id: &str) -> Option<Detail> {
        let meta = self.summary(id)?;
        let raw = self.raw(id)?;
        let mut d = parse::parse(&raw);
        let parsed = std::mem::take(&mut d.summary);
        d.summary = Summary {
            snippet: parsed.snippet,
            ..meta
        };
        Some(d)
    }

    /// The HTML body with inline images embedded.
    pub fn html(&self, id: &str) -> Option<String> {
        parse::html_with_inline_images(&self.raw(id)?)
    }

    /// One attachment: its description and decoded bytes.
    pub fn attachment(&self, id: &str, index: usize) -> Option<(AttachmentInfo, Vec<u8>)> {
        let raw = self.raw(id)?;
        let info = parse::parse(&raw).attachments.into_iter().nth(index)?;
        let bytes = parse::attachment_bytes(&raw, index)?;
        Some((info, bytes))
    }

    pub fn delete(&self, id: &str) -> bool {
        if !valid_id(id) || !self.json(id).exists() {
            return false;
        }
        // Sidecar first: without it the mail is no longer listed.
        let ok = remove_retry(&self.json(id));
        remove_retry(&self.eml(id));
        ok
    }

    /// Deletes every mail (and stray temporary files). Returns how many mails.
    pub fn delete_all(&self) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut n = 0;
        let mut later = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(id) = name.strip_suffix(".json") {
                if valid_id(id) && remove_retry(&entry.path()) {
                    n += 1;
                }
            } else if name.ends_with(".eml") || name.ends_with(".tmp") {
                later.push(entry.path());
            }
        }
        for p in later {
            remove_retry(&p);
        }
        n
    }

    /// Sets the read flag. Returns false when the mail does not exist.
    pub fn mark_read(&self, id: &str, read: bool) -> bool {
        let Some(mut s) = self.summary(id) else {
            return false;
        };
        if s.read == read {
            return true;
        }
        s.read = read;
        s.id.clear();
        match serde_json::to_vec_pretty(&s) {
            Ok(json) => write_atomic(&self.json(id), &json).is_ok(),
            Err(_) => false,
        }
    }

    /// Keeps only the newest `keep` mails (0 keeps everything). Returns how
    /// many were removed.
    pub fn retain(&self, keep: usize) -> usize {
        if keep == 0 {
            return 0;
        }
        let all = self.list();
        let mut n = 0;
        for s in all.iter().skip(keep) {
            if self.delete(&s.id) {
                n += 1;
            }
        }
        n
    }

    pub fn unread_count(&self) -> usize {
        self.list().iter().filter(|s| !s.read).count()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh, empty folder under the temp directory, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            let p = std::env::temp_dir().join(format!(
                "serveforge-test-{tag}-{}",
                crate::sys::random_token(10)
            ));
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mail(subject: &str) -> Vec<u8> {
        format!(
            "From: App <app@example.test>\r\nTo: someone@example.com\r\nSubject: {subject}\r\n\r\nBody of {subject}\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn save_list_get_read_delete() {
        let tmp = TempDir::new("store");
        let store = Store::new(&tmp.0);
        assert!(store.list().is_empty());
        let a = store
            .save(
                "app@example.test",
                &["someone@example.com".into()],
                &mail("First"),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(3));
        let b = store
            .save("", &["x@example.com".into()], &mail("Second"))
            .unwrap();
        let list = store.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, b.id, "newest first");
        assert_eq!(list[1].subject, "First");
        assert_eq!(list[1].snippet, "Body of First");
        assert_eq!(store.unread_count(), 2);
        assert_eq!(store.search("second").len(), 1);

        let d = store.get(&a.id).unwrap();
        assert_eq!(
            d.summary.envelope_to,
            vec!["someone@example.com".to_string()]
        );
        assert_eq!(d.text.as_deref().map(str::trim), Some("Body of First"));
        assert!(store.mark_read(&a.id, true));
        assert_eq!(store.unread_count(), 1);
        assert!(store.list().iter().any(|s| s.id == a.id && s.read));

        assert!(store.raw("../secret").is_none());
        assert!(!store.delete("..\\x"));
        assert!(store.delete(&a.id));
        assert!(store.get(&a.id).is_none());
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.delete_all(), 1);
        assert!(store.list().is_empty());
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 0);
    }

    #[test]
    fn retention_keeps_newest() {
        let tmp = TempDir::new("retain");
        let store = Store::new(&tmp.0);
        for i in 0..5 {
            store
                .save(
                    "a@example.test",
                    &["b@example.test".into()],
                    &mail(&format!("M{i}")),
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(store.retain(3), 2);
        let subjects: Vec<String> = store.list().into_iter().map(|s| s.subject).collect();
        assert_eq!(subjects, vec!["M4", "M3", "M2"]);
        assert_eq!(store.retain(0), 0);
    }

    #[test]
    fn ids_are_safe() {
        assert!(valid_id(&new_id()));
        assert!(!valid_id(""));
        assert!(!valid_id("a/b"));
        assert!(!valid_id("a.b"));
        assert!(!valid_id(&"a".repeat(65)));
    }
}
