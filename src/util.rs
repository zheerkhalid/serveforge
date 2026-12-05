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

#[cfg(test)]
mod tests {
    use super::*;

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
