//! Parsing of FTP folder listings: MLSD (RFC 3659), UNIX `ls -l` style LIST
//! and the Windows / IIS (MS-DOS style) LIST format. Also the small calendar
//! helpers used for FTP dates (no time zone database needed).

use super::Entry;

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day number from [`days_from_civil`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn unix_time(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    days_from_civil(y, mo, d) * 86_400 + (h * 3600 + mi * 60 + s) as i64
}

/// `YYYYMMDDHHMMSS[.fff]` (MLSD `modify`, MDTM replies) to Unix seconds.
pub fn parse_ftp_timestamp(s: &str) -> Option<i64> {
    let s = s.trim();
    let digits = s.split('.').next()?;
    if digits.len() < 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |a: usize, b: usize| digits[a..b].parse::<u32>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(4, 6)?, n(6, 8)?, n(8, 10)?, n(10, 12)?, n(12, 14)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    Some(unix_time(y as i64, mo, d, h, mi, se.min(59)))
}

/// Unix seconds to `YYYYMMDDHHMMSS` (UTC).
pub fn format_ftp_timestamp(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        s / 3600,
        (s % 3600) / 60,
        s % 60
    )
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

fn month(s: &str) -> Option<u32> {
    let l = s.to_ascii_lowercase();
    MONTHS
        .iter()
        .position(|m| l.starts_with(m) && l.len() <= 4)
        .map(|i| i as u32 + 1)
}

/// The English month abbreviation (1-based).
pub fn month_name(m: u32) -> &'static str {
    const NAMES: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    NAMES[(m.clamp(1, 12) - 1) as usize]
}

/// One MLSD line: `fact=value;fact=value; name`. `cdir`/`pdir` entries give None.
pub fn parse_mlsd_line(line: &str) -> Option<Entry> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (facts, name) = line.split_once(' ')?;
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    let mut e = Entry {
        name: name.to_string(),
        ..Entry::default()
    };
    let mut typ = String::new();
    for fact in facts.split(';') {
        let Some((k, v)) = fact.split_once('=') else { continue };
        match k.to_ascii_lowercase().as_str() {
            "type" => typ = v.to_ascii_lowercase(),
            "size" | "sizd" => e.size = v.parse().unwrap_or(0),
            "modify" => e.mtime = parse_ftp_timestamp(v),
            "unix.mode" => e.perms = mode_to_perms(u32::from_str_radix(v.trim_start_matches('0'), 8).unwrap_or(0)),
            _ => {}
        }
    }
    match typ.as_str() {
        "cdir" | "pdir" => return None,
        "dir" => e.is_dir = true,
        t if t.starts_with("os.unix=symlink") || t.starts_with("os.unix=slink") => {
            e.is_link = true
        }
        _ => {}
    }
    if e.is_dir {
        e.size = 0;
    }
    Some(e)
}

/// `0o755` -> `rwxr-xr-x`.
pub fn mode_to_perms(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// Splits a line into whitespace separated tokens with their byte offsets.
fn tokens(line: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in line.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                out.push((s, &line[s..i]));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push((s, &line[s..]));
    }
    out
}

/// One LIST line in either UNIX or Windows format. `now` decides the year
/// of UNIX dates given as `Mon DD HH:MM`.
pub fn parse_list_line(line: &str, now: i64) -> Option<Entry> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() || line.starts_with("total ") {
        return None;
    }
    let first = line.as_bytes()[0];
    let e = if first.is_ascii_digit() {
        parse_windows(line)?
    } else {
        parse_unix(line, now)?
    };
    if e.name == "." || e.name == ".." || e.name.is_empty() {
        return None;
    }
    Some(e)
}

fn parse_unix(line: &str, now: i64) -> Option<Entry> {
    let toks = tokens(line);
    let perms = toks.first()?.1;
    let kind = perms.chars().next()?;
    if !"-dlbcpsD".contains(kind) || perms.len() < 10 {
        return None;
    }
    // Find "Mon DD time|year" with a number (the size) right before it.
    let mut found = None;
    for i in 2..toks.len().saturating_sub(3) {
        if let Some(m) = month(toks[i].1) {
            let day: Option<u32> = toks[i + 1].1.parse().ok().filter(|d| (1..=31).contains(d));
            let size: Option<u64> = toks[i - 1].1.parse().ok();
            if let (Some(day), Some(size)) = (day, size) {
                found = Some((i, m, day, size));
                break;
            }
        }
    }
    let (i, mo, day, size) = found?;
    let when = toks[i + 2].1;
    let name_start = toks.get(i + 3)?.0;
    let mut name = &line[name_start..];
    let mtime = if let Some((h, m)) = when.split_once(':') {
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        let (now_y, _, _) = civil_from_days(now.div_euclid(86_400));
        let mut t = unix_time(now_y, mo, day, h, m, 0);
        // A date more than a day in the future belongs to last year.
        if t > now + 86_400 {
            t = unix_time(now_y - 1, mo, day, h, m, 0);
        }
        Some(t)
    } else {
        when.parse::<i64>().ok().map(|y| unix_time(y, mo, day, 0, 0, 0))
    };
    let is_link = kind == 'l';
    if is_link {
        if let Some(idx) = name.find(" -> ") {
            name = &name[..idx];
        }
    }
    let is_dir = kind == 'd' || kind == 'D';
    Some(Entry {
        name: name.to_string(),
        is_dir,
        is_link,
        size: if is_dir { 0 } else { size },
        mtime,
        perms: perms[1..10].to_string(),
    })
}

/// `01-15-24  10:30AM       <DIR>          folder`
/// `01-15-2024  22:30           1234 file.txt`
fn parse_windows(line: &str) -> Option<Entry> {
    let toks = tokens(line);
    if toks.len() < 4 {
        return None;
    }
    let date: Vec<&str> = toks[0].1.split(['-', '/', '.']).collect();
    if date.len() != 3 {
        return None;
    }
    let (mo, d): (u32, u32) = (date[0].parse().ok()?, date[1].parse().ok()?);
    let mut y: i64 = date[2].parse().ok()?;
    if date[2].len() <= 2 {
        y += if y < 70 { 2000 } else { 1900 };
    }
    let t = toks[1].1.to_ascii_uppercase();
    let (clock, pm, am) = if let Some(c) = t.strip_suffix("PM") {
        (c, true, false)
    } else if let Some(c) = t.strip_suffix("AM") {
        (c, false, true)
    } else {
        (t.as_str(), false, false)
    };
    let (h, mi) = clock.split_once(':')?;
    let (mut h, mi): (u32, u32) = (h.parse().ok()?, mi.parse().ok()?);
    if pm && h < 12 {
        h += 12;
    }
    if am && h == 12 {
        h = 0;
    }
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 {
        return None;
    }
    let is_dir = toks[2].1.eq_ignore_ascii_case("<DIR>");
    let size = if is_dir { 0 } else { toks[2].1.replace(',', "").parse().ok()? };
    Some(Entry {
        name: line[toks[3].0..].to_string(),
        is_dir,
        is_link: false,
        size,
        mtime: Some(unix_time(y, mo, d, h, mi, 0)),
        perms: String::new(),
    })
}

/// A UNIX `ls -l` line for a listing (what the local server sends).
pub fn format_unix_line(e: &Entry, now: i64) -> String {
    let t = e.mtime.unwrap_or(0);
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let secs = t.rem_euclid(86_400);
    // Like ls: the time for recent files, the year for older ones.
    let when = if (now - t).abs() < 180 * 86_400 {
        format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{y:>5}")
    };
    format!(
        "{}{} 1 owner group {:>12} {} {:>2} {} {}",
        if e.is_dir { 'd' } else { '-' },
        if e.is_dir { "rwxr-xr-x" } else { "rw-r--r--" },
        e.size,
        month_name(m),
        d,
        when,
        e.name
    )
}

/// An MLSD / MLST fact line (without the leading space MLST adds).
pub fn format_mlsd_line(e: &Entry) -> String {
    let mut s = format!("type={};", if e.is_dir { "dir" } else { "file" });
    if !e.is_dir {
        s.push_str(&format!("size={};", e.size));
    }
    if let Some(t) = e.mtime {
        s.push_str(&format!("modify={};", format_ftp_timestamp(t)));
    }
    s.push_str(if e.is_dir { "perm=flcdmpe;" } else { "perm=adfrw;" });
    s.push(' ');
    s.push_str(&e.name);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2024-06-15 12:00:00 UTC
    const NOW: i64 = 1_718_452_800;

    #[test]
    fn calendar_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(unix_time(2024, 6, 15, 12, 0, 0), NOW);
        for z in [-1000, 0, 59, 60, 11_016, 19_888, 30_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(parse_ftp_timestamp("20240615120000"), Some(NOW));
        assert_eq!(parse_ftp_timestamp("20240615120000.123"), Some(NOW));
        assert_eq!(parse_ftp_timestamp("2024061512"), None);
        assert_eq!(format_ftp_timestamp(NOW), "20240615120000");
    }

    #[test]
    fn mlsd() {
        let e = parse_mlsd_line("type=file;size=1234;modify=20240615120000;perm=adfrw; read me.txt").unwrap();
        assert_eq!(e.name, "read me.txt");
        assert_eq!(e.size, 1234);
        assert_eq!(e.mtime, Some(NOW));
        assert!(!e.is_dir);
        let d = parse_mlsd_line("Type=dir;Modify=20240101000000;UNIX.mode=0755; public_html").unwrap();
        assert!(d.is_dir);
        assert_eq!(d.perms, "rwxr-xr-x");
        assert!(parse_mlsd_line("type=cdir;modify=20240101000000; .").is_none());
        assert!(parse_mlsd_line("type=pdir; ..").is_none());
        let k = parse_mlsd_line("type=file;size=5; وێنە کوردی.png").unwrap();
        assert_eq!(k.name, "وێنە کوردی.png");
        // Our own formatter parses back.
        let back = parse_mlsd_line(&format_mlsd_line(&e)).unwrap();
        assert_eq!(back, Entry { perms: String::new(), ..e });
    }

    #[test]
    fn unix_list() {
        let e = parse_list_line("-rw-r--r--    1 www-data www-data     4096 Mar  3 09:15 index.php", NOW).unwrap();
        assert_eq!((e.name.as_str(), e.size, e.is_dir), ("index.php", 4096, false));
        assert_eq!(e.mtime, Some(unix_time(2024, 3, 3, 9, 15, 0)));
        assert_eq!(e.perms, "rw-r--r--");
        // Future date without a year -> last year.
        let e = parse_list_line("-rw-r--r-- 1 u g 10 Dec 24 18:00 old.txt", NOW).unwrap();
        assert_eq!(e.mtime, Some(unix_time(2023, 12, 24, 18, 0, 0)));
        let d = parse_list_line("drwxr-xr-x  2 user group 4096 Jan 15  2019 my folder", NOW).unwrap();
        assert!(d.is_dir);
        assert_eq!(d.name, "my folder");
        assert_eq!(d.mtime, Some(unix_time(2019, 1, 15, 0, 0, 0)));
        let l = parse_list_line("lrwxrwxrwx 1 u g 11 Jan  1 2020 current -> releases/42", NOW).unwrap();
        assert!(l.is_link);
        assert_eq!(l.name, "current");
        // No group column (some servers).
        let n = parse_list_line("-rw-r--r-- 1 owner 77 Feb 29 2020 leap.txt", NOW).unwrap();
        assert_eq!((n.name.as_str(), n.size), ("leap.txt", 77));
        // Name with leading spaces kept, Kurdish names kept.
        let k = parse_list_line("-rw-r--r-- 1 u g 5 Jun 1 2024 کوردی.txt", NOW).unwrap();
        assert_eq!(k.name, "کوردی.txt");
        assert!(parse_list_line("total 12", NOW).is_none());
        assert!(parse_list_line("drwxr-xr-x 2 u g 4096 Jan 1 2020 .", NOW).is_none());
        assert!(parse_list_line("garbage line", NOW).is_none());
        let line = format_unix_line(&e, NOW);
        assert_eq!(parse_list_line(&line, NOW).unwrap().name, "old.txt");
    }

    #[test]
    fn windows_list() {
        let d = parse_list_line("01-15-24  10:30AM       <DIR>          wwwroot", NOW).unwrap();
        assert!(d.is_dir);
        assert_eq!(d.name, "wwwroot");
        assert_eq!(d.mtime, Some(unix_time(2024, 1, 15, 10, 30, 0)));
        let f = parse_list_line("06-02-2023  12:05PM              1,234 web config.xml", NOW).unwrap();
        assert_eq!((f.name.as_str(), f.size), ("web config.xml", 1234));
        assert_eq!(f.mtime, Some(unix_time(2023, 6, 2, 12, 5, 0)));
        let f = parse_list_line("06-02-23  12:05AM  10 a.txt", NOW).unwrap();
        assert_eq!(f.mtime, Some(unix_time(2023, 6, 2, 0, 5, 0)));
        let f = parse_list_line("06-02-2023  23:59  10 b.txt", NOW).unwrap();
        assert_eq!(f.mtime, Some(unix_time(2023, 6, 2, 23, 59, 0)));
    }
}
