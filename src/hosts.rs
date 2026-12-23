//! The Windows hosts file, for `.test` domains.
//!
//! ServeForge only ever changes its own block:
//!
//! ```text
//! # BEGIN ServeForge (managed block; edit sites in ServeForge instead)
//! 127.0.0.1  shop.test
//! ::1        shop.test
//! # END ServeForge
//! ```
//!
//! Windows protects the hosts file, so the change is made by a second copy of
//! ServeForge started with administrator rights (`--hosts-apply <file>`). It
//! reads a list of names prepared by the first copy, checks every name, makes
//! a backup, and rewrites only the block. `*.localhost` names need none of this.

use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# BEGIN ServeForge (managed block; edit sites in ServeForge instead)";
pub const END: &str = "# END ServeForge";

pub fn system_hosts_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("System32")
        .join("drivers")
        .join("etc")
        .join("hosts")
}

/// Is this a name ServeForge may write into the hosts file?
pub fn valid_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty()
        && n.len() <= 253
        && n.ends_with(".test")
        && n
            .split('.')
            .all(|l| !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !l.starts_with('-') && !l.ends_with('-'))
}

/// The names currently in ServeForge's block.
pub fn managed_names(text: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t == BEGIN {
            inside = true;
        } else if t == END {
            inside = false;
        } else if inside && is_own_entry(t) {
            if let Some(name) = t.split_whitespace().nth(1) {
                if !out.iter().any(|n: &String| n == name) {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

/// Is this exactly a line `merge` writes (`127.0.0.1  name.test` / `::1        name.test`)?
fn is_own_entry(line: &str) -> bool {
    let t = line.trim_end_matches(['\r', '\n']);
    let name = t.strip_prefix("127.0.0.1  ").or_else(|| t.strip_prefix("::1        "));
    name.map(valid_name).unwrap_or(false)
}

/// The hosts text with ServeForge's block replaced (or removed when `names` is empty).
/// Everything outside the block is kept byte for byte; the line ending style is kept.
pub fn merge(existing: &str, names: &[String]) -> String {
    let crlf = existing.contains("\r\n") || existing.is_empty();
    let nl = if crlf { "\r\n" } else { "\n" };
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim() != BEGIN {
            kept.push(line);
            i += 1;
            continue;
        }
        match lines[i + 1..].iter().position(|l| l.trim() == END) {
            // A whole block: drop it, markers included.
            Some(n) => i += n + 2,
            // A block whose end marker was deleted by hand: drop the marker
            // and only the lines ServeForge itself writes; never the rest of
            // the file.
            None => {
                i += 1;
                while i < lines.len() && is_own_entry(lines[i]) {
                    i += 1;
                }
            }
        }
    }
    let mut out: String = kept.concat();
    let mut clean: Vec<&String> = names.iter().filter(|n| valid_name(n)).collect();
    clean.sort();
    clean.dedup();
    if clean.is_empty() {
        return out;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(BEGIN);
    out.push_str(nl);
    for n in &clean {
        out.push_str(&format!("127.0.0.1  {n}{nl}"));
        out.push_str(&format!("::1        {n}{nl}"));
    }
    out.push_str(END);
    out.push_str(nl);
    out
}

/// The text of a hosts file, one character per byte: the file may hold text
/// in any encoding, and what ServeForge does not own goes back unchanged. A
/// missing file is empty; one that cannot be read is an error.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    match std::fs::read(path) {
        Ok(b) => Ok(b.iter().map(|b| *b as char).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// The bytes of a text from [`read_text`].
fn to_bytes(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect()
}

/// Applies a list of names (one per line, prepared in `staged`) to `hosts`.
/// This runs elevated; it trusts nothing in the staged file.
pub fn apply(staged: &Path, hosts: &Path) -> Result<(), String> {
    let list = std::fs::read_to_string(staged).map_err(|e| format!("Could not read {}: {e}", staged.display()))?;
    if list.len() > 512 * 1024 {
        return Err("The list of names is too long.".into());
    }
    let names: Vec<String> = list.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    if let Some(bad) = names.iter().find(|n| !valid_name(n)) {
        return Err(format!("Refusing the name \"{bad}\": only .test names are written."));
    }
    let text = read_text(hosts).map_err(|e| format!("Could not read the hosts file, so it was not changed: {e}"))?;
    let new = merge(&text, &names);
    if new == text {
        return Ok(());
    }
    let backup = hosts.with_file_name("hosts.serveforge-backup");
    std::fs::write(&backup, to_bytes(&text)).map_err(|e| format!("Could not back up the hosts file: {e}"))?;
    std::fs::write(hosts, to_bytes(&new)).map_err(|e| format!("Could not write the hosts file: {e}"))
}

/// Writes the names to a staging file and runs the elevated helper. Returns
/// Ok(false) when nothing had to change (no prompt shown).
pub fn sync_system(tmp: &Path, names: &[String]) -> Result<bool, String> {
    let hosts = system_hosts_path();
    let current = read_text(&hosts).map_err(|e| format!("Could not read the hosts file: {e}"))?;
    if merge(&current, names) == current {
        return Ok(false);
    }
    std::fs::create_dir_all(tmp).map_err(|e| e.to_string())?;
    let staged = tmp.join("hosts-names.txt");
    std::fs::write(&staged, names.join("\r\n")).map_err(|e| e.to_string())?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let code = crate::sys::run_elevated_and_wait(
        &exe.to_string_lossy(),
        &format!("--hosts-apply \"{}\"", staged.display()),
        60_000,
    )?;
    let _ = std::fs::remove_file(&staged);
    if code != 0 {
        return Err(format!("The hosts file could not be changed (code {code})."));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        assert!(valid_name("shop.test"));
        assert!(valid_name("api.shop.test"));
        assert!(!valid_name("shop.com"));
        assert!(!valid_name("Shop.test"));
        assert!(!valid_name("-a.test"));
        assert!(!valid_name("a b.test"));
        assert!(!valid_name("evil.test\r\n1.2.3.4 bank.com"));
    }

    #[test]
    fn merge_keeps_user_lines_and_replaces_block() {
        let original = "# Copyright\r\n127.0.0.1 my.own\r\n";
        let a = merge(original, &["shop.test".into(), "blog.test".into(), "bad.com".into()]);
        assert!(a.starts_with(original));
        assert!(a.contains("127.0.0.1  blog.test\r\n::1        blog.test\r\n"));
        assert!(!a.contains("bad.com"));
        assert_eq!(managed_names(&a), vec!["blog.test".to_string(), "shop.test".to_string()]);
        // Again with fewer names: one block, the old names gone.
        let b = merge(&a, &["shop.test".into()]);
        assert_eq!(b.matches(BEGIN).count(), 1);
        assert!(!b.contains("blog.test"));
        // No names: the block disappears, the user's lines stay exactly.
        assert_eq!(merge(&b, &[]), original);
        // LF files stay LF.
        let lf = merge("127.0.0.1 x\n", &["a.test".into()]);
        assert!(!lf.contains('\r'));
    }

    #[test]
    fn block_without_end_marker_never_eats_the_rest_of_the_file() {
        // The user deleted "# END ServeForge" by hand; their own lines below
        // the block must survive the next sync.
        let broken = format!(
            "127.0.0.1 before\r\n{BEGIN}\r\n127.0.0.1  shop.test\r\n::1        shop.test\r\n10.0.0.5 nas.home\r\n127.0.0.1 after\r\n"
        );
        let out = merge(&broken, &["blog.test".into()]);
        assert!(out.contains("127.0.0.1 before\r\n"));
        assert!(out.contains("10.0.0.5 nas.home\r\n"));
        assert!(out.contains("127.0.0.1 after\r\n"));
        assert!(!out.contains("shop.test"));
        assert_eq!(out.matches(BEGIN).count(), 1);
        assert_eq!(managed_names(&out), vec!["blog.test".to_string()]);
        // Removing everything keeps the user's lines too.
        let none = merge(&broken, &[]);
        assert_eq!(none, "127.0.0.1 before\r\n10.0.0.5 nas.home\r\n127.0.0.1 after\r\n");
    }

    #[test]
    fn apply_on_a_copy() {
        let d = std::env::temp_dir().join(format!("sf-hosts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let hosts = d.join("hosts");
        std::fs::write(&hosts, "127.0.0.1 keep.me\r\n").unwrap();
        let staged = d.join("names.txt");
        std::fs::write(&staged, "shop.test\r\nblog.test\r\n").unwrap();
        apply(&staged, &hosts).unwrap();
        let t = std::fs::read_to_string(&hosts).unwrap();
        assert!(t.contains("keep.me") && t.contains("shop.test"));
        assert!(d.join("hosts.serveforge-backup").exists());
        std::fs::write(&staged, "shop.test\r\nbank.com\r\n").unwrap();
        assert!(apply(&staged, &hosts).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
