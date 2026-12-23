//! Small helpers: local time stamps and text formatting.

/// Local time as `YYYYMMDD-HHMMSS` (file names of backups).
pub fn stamp_now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// Local time as `YYYY-MM-DD HH:MM` for display.
pub fn local_now_text() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

/// "3 s", "5 min", "2 h 10 min", "4 days".
pub fn fmt_duration(secs: i64) -> String {
    let s = secs.max(0);
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else if s < 86_400 {
        let m = (s % 3600) / 60;
        if m == 0 {
            format!("{} h", s / 3600)
        } else {
            format!("{} h {m} min", s / 3600)
        }
    } else {
        let d = s / 86_400;
        format!("{d} day{}", if d == 1 { "" } else { "s" })
    }
}

/// Replaces a file in one step: after a crash or a power cut the file holds
/// either the old or the new content, never half of it.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.tmp", crate::sys::random_token(8)));
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Damaged files found since the window last asked, for a message.
static DAMAGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Messages about damaged files that were set aside (each one once).
pub fn take_damaged() -> Vec<String> {
    DAMAGED.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default()
}

/// Keeps a file that cannot be understood as `<name>.damaged`, because the
/// next save replaces the original.
pub fn keep_damaged(path: &std::path::Path, bytes: &[u8]) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let keep = path.with_file_name(format!("{name}.damaged"));
    if std::fs::read(&keep).is_ok_and(|b| b == bytes) {
        return;
    }
    if write_atomic(&keep, bytes).is_ok() {
        if let Ok(mut g) = DAMAGED.lock() {
            g.push(format!("{} is damaged and is not used. A copy was kept as {}.", path.display(), keep.display()));
        }
    }
}

/// Held while a file is read, changed and written, so that the window and the
/// command line (two programs) cannot undo each other's changes.
pub struct FileLock(#[allow(dead_code)] std::fs::File);

/// Waits until no other program or thread changes `path`. The lock is a file
/// next to it that Windows removes when the lock ends, even after a crash.
pub fn lock_file(path: &std::path::Path) -> Result<FileLock, String> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let fail = |e: std::io::Error| format!("Could not change {}: {e}", path.display());
    std::fs::create_dir_all(dir).map_err(fail)?;
    let lock = dir.join(format!(".{name}.lock"));
    let start = std::time::Instant::now();
    loop {
        let waited = start.elapsed();
        match std::fs::OpenOptions::new().write(true).create(true).truncate(false).share_mode(0).custom_flags(DELETE_ON_CLOSE).open(&lock) {
            Ok(f) => return Ok(FileLock(f)),
            // In use (32), or just being removed by the last holder (5, 303).
            Err(e) => match e.raw_os_error() {
                Some(32) if waited.as_secs() < 5 => {}
                Some(32) => return Err(format!("Another ServeForge is changing {name} right now. Nothing was changed; try again.")),
                Some(5 | 303) if waited.as_millis() < 1000 => {}
                _ => return Err(fail(e)),
            },
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Reads a JSON file. A missing file gives the default; a damaged one too,
/// but it is kept as `<name>.damaged` first.
pub fn load_json<T: serde::de::DeserializeOwned + Default>(path: &std::path::Path) -> T {
    read_json(path).ok().flatten().unwrap_or_default()
}

/// Like [`load_json`], but tells apart: `None` when the file is missing or
/// damaged, an error when it is there and cannot be read now.
pub fn read_json<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<Option<T>, String> {
    let mut tries = 0;
    let bytes = loop {
        match std::fs::read(path) {
            Ok(b) => break b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            // Another program (a virus scanner, a backup) holds it for a moment.
            Err(_) if tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        }
    };
    // Notepad may have added a byte order mark.
    match serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)) {
        Ok(v) => Ok(Some(v)),
        Err(_) => {
            keep_damaged(path, &bytes);
            Ok(None)
        }
    }
}

/// Three-way merge of two versions of the same data: what `ours` changed since
/// `base` wins, everything else comes from `theirs`. Works field by field.
pub fn merge<T: serde::Serialize + serde::de::DeserializeOwned + Clone>(base: &T, ours: &T, theirs: &T) -> T {
    use serde_json::Value;
    fn walk(base: Option<&Value>, ours: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
        if ours == base {
            return theirs.cloned();
        }
        if let (Some(Value::Object(o)), Some(Value::Object(t))) = (ours, theirs) {
            let empty = serde_json::Map::new();
            let b = base.and_then(Value::as_object).unwrap_or(&empty);
            let keys: std::collections::BTreeSet<&String> = o.keys().chain(t.keys()).collect();
            return Some(Value::Object(
                keys.into_iter().filter_map(|k| Some((k.clone(), walk(b.get(k), o.get(k), t.get(k))?))).collect(),
            ));
        }
        ours.cloned()
    }
    let json = |v: &T| serde_json::to_value(v).ok();
    walk(json(base).as_ref(), json(ours).as_ref(), json(theirs).as_ref())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(|| ours.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_both_sides() {
        let j = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let base = j(r#"{"a":1,"b":{"x":1,"y":1},"gone":1,"l":[1]}"#);
        let ours = j(r#"{"a":2,"b":{"x":2,"y":1},"l":[1],"new":5}"#);
        let theirs = j(r#"{"a":3,"b":{"x":1,"y":9},"gone":1,"l":[1,2]}"#);
        // Changed on both sides: ours is the later one.
        assert_eq!(merge(&base, &ours, &theirs), j(r#"{"a":2,"b":{"x":2,"y":9},"l":[1,2],"new":5}"#));
        assert_eq!(merge(&base, &base, &theirs), theirs);
        assert_eq!(merge(&base, &ours, &base), ours);
    }

    #[test]
    fn a_lock_lets_one_in_at_a_time() {
        let d = std::env::temp_dir().join(format!("sf-lock-{}", crate::sys::random_token(8)));
        let f = d.join("a.json");
        let held = lock_file(&f).unwrap();
        let t = {
            let f = f.clone();
            std::thread::spawn(move || lock_file(&f).map(drop))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!t.is_finished());
        drop(held);
        t.join().unwrap().unwrap();
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "the lock leaves nothing behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn damaged_files_are_kept_and_byte_order_marks_are_fine() {
        let d = std::env::temp_dir().join(format!("sf-util-{}", crate::sys::random_token(8)));
        let f = d.join("a.json");
        assert_eq!(load_json::<Vec<u32>>(&f), Vec::<u32>::new());
        write_atomic(&f, b"\xEF\xBB\xBF[1, 2]").unwrap();
        assert_eq!(load_json::<Vec<u32>>(&f), vec![1, 2]);
        write_atomic(&f, b"[1, 2").unwrap();
        assert_eq!(load_json::<Vec<u32>>(&f), Vec::<u32>::new());
        write_atomic(&f, b"[]").unwrap();
        assert_eq!(std::fs::read(d.join("a.json.damaged")).unwrap(), b"[1, 2");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "no temporary files are left");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn durations_and_stamps() {
        assert_eq!(fmt_duration(5), "5 s");
        assert_eq!(fmt_duration(300), "5 min");
        assert_eq!(fmt_duration(7800), "2 h 10 min");
        assert_eq!(fmt_duration(86_400 * 2), "2 days");
        let s = stamp_now();
        assert_eq!(s.len(), 15);
        assert_eq!(&s[8..9], "-");
    }
}
