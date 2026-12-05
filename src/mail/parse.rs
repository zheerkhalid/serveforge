//! Reading caught messages: raw RFC 5322 bytes to what the viewers show.
//!
//! MIME itself (encodings, charsets, multipart trees, encoded words) is done by
//! `mail-parser`; this module picks out the parts the mail catcher needs.

use base64::Engine;
use mail_parser::{Address, MessageParser, MimeHeaders, PartType};
use serde::{Deserialize, Serialize};

/// What the list of mails needs, computed once when a mail arrives and kept in
/// the sidecar file next to the message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    /// File name stem in the mail folder; set when read from the store.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// SMTP envelope sender (`MAIL FROM`); empty for the null sender.
    pub envelope_from: String,
    /// SMTP envelope recipients (`RCPT TO`), which include Bcc.
    pub envelope_to: Vec<String>,
    /// When the catcher received it (Unix seconds).
    pub received: i64,
    /// Size of the stored message in bytes.
    pub size: u64,
    pub read: bool,
    /// `From:` as "Name <address>" (or just the address).
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    /// The `Date:` header (Unix seconds), 0 when missing or unreadable.
    pub date: i64,
    pub has_attachments: bool,
    pub snippet: String,
}

impl Summary {
    /// The sender's name, or the address when there is no name.
    pub fn from_display(&self) -> &str {
        let s = self.from.trim();
        if s.is_empty() {
            return if self.envelope_from.is_empty() {
                "(no sender)"
            } else {
                &self.envelope_from
            };
        }
        match s.find(" <") {
            Some(i) if i > 0 => s[..i].trim().trim_matches('"'),
            _ => s.trim_start_matches('<').trim_end_matches('>'),
        }
    }

    /// Does this mail match a search? Empty search matches everything.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let hay = [
            self.from.as_str(),
            self.subject.as_str(),
            self.snippet.as_str(),
            self.envelope_from.as_str(),
        ];
        q.split_whitespace().all(|word| {
            hay.iter().any(|h| h.to_lowercase().contains(word))
                || self
                    .to
                    .iter()
                    .chain(&self.cc)
                    .chain(&self.envelope_to)
                    .any(|h| h.to_lowercase().contains(word))
        })
    }
}

/// One attachment (or inline part such as an image referenced by `cid:`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    /// Position in [`Detail::attachments`], used to fetch the bytes.
    pub index: usize,
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub content_id: Option<String>,
    pub inline: bool,
}

/// Everything shown when one mail is opened.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Detail {
    pub summary: Summary,
    pub headers: Vec<(String, String)>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<AttachmentInfo>,
    /// The HTML body loads pictures or styles from the internet.
    pub remote_content: bool,
}

/// Messages bigger than this are not parsed (they are still stored and can be
/// downloaded raw).
pub const MAX_PARSE: usize = 60 * 1024 * 1024;

fn mailboxes(addr: Option<&Address>) -> Vec<String> {
    let Some(addr) = addr else {
        return Vec::new();
    };
    addr.iter()
        .filter_map(|a| {
            let email = a.address.as_deref().unwrap_or("").trim();
            let name = a.name.as_deref().unwrap_or("").trim().trim_matches('"');
            match (name.is_empty(), email.is_empty()) {
                (true, true) => None,
                (true, false) => Some(email.to_string()),
                (false, true) => Some(name.to_string()),
                (false, false) => Some(format!("{name} <{email}>")),
            }
        })
        .collect()
}

fn mime_of(part: &mail_parser::MessagePart) -> String {
    part.content_type()
        .map(|c| match &c.c_subtype {
            Some(s) => format!("{}/{}", c.c_type, s),
            None => c.c_type.to_string(),
        })
        .unwrap_or_else(|| "application/octet-stream".into())
        .to_ascii_lowercase()
}

fn part_bytes<'a>(part: &'a mail_parser::MessagePart) -> &'a [u8] {
    match &part.body {
        PartType::Message(m) => m.raw_message(),
        _ => part.contents(),
    }
}

/// Collapses runs of white space into single spaces.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cuts `s` to at most `max` characters, adding an ellipsis.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Parses a raw message. Never fails: input that is not mail is shown as text.
pub fn parse(raw: &[u8]) -> Detail {
    let mut d = Detail::default();
    d.summary.size = raw.len() as u64;
    let parsed = if raw.len() <= MAX_PARSE {
        MessageParser::default().parse(raw)
    } else {
        None
    };
    let Some(msg) = parsed else {
        let text = String::from_utf8_lossy(&raw[..raw.len().min(1 << 20)]).to_string();
        d.summary.snippet = ellipsize(&squash(&text), 160);
        d.text = Some(text);
        return d;
    };
    let s = &mut d.summary;
    s.subject = squash(msg.subject().unwrap_or(""));
    s.from = mailboxes(msg.from()).into_iter().next().unwrap_or_default();
    s.to = mailboxes(msg.to());
    s.cc = mailboxes(msg.cc());
    s.date = msg.date().map(|t| t.to_timestamp()).unwrap_or(0);
    d.headers = msg
        .headers_raw()
        .map(|(n, v)| (n.to_string(), squash(v)))
        .collect();

    // Bodies: mail-parser converts between text and HTML when only one exists;
    // keep only the ones really in the message.
    d.text = msg.text_bodies().find_map(|p| match &p.body {
        PartType::Text(t) => Some(t.to_string()),
        _ => None,
    });
    d.html = msg.html_bodies().find_map(|p| match &p.body {
        PartType::Html(h) => Some(h.to_string()),
        _ => None,
    });

    for id in &msg.attachments {
        let Some(part) = msg.parts.get(*id as usize) else {
            continue;
        };
        let mime = mime_of(part);
        let name = match part.attachment_name() {
            Some(n) if !n.trim().is_empty() => n.trim().to_string(),
            _ => match &part.body {
                PartType::Message(m) => {
                    format!("{}.eml", safe_file_name(m.subject().unwrap_or("message")))
                }
                _ => format!("attachment.{}", mime.rsplit('/').next().unwrap_or("bin")),
            },
        };
        let inline = part
            .content_disposition()
            .map(|c| c.c_type.eq_ignore_ascii_case("inline"))
            .unwrap_or(false);
        d.attachments.push(AttachmentInfo {
            index: d.attachments.len(),
            name,
            mime,
            size: part_bytes(part).len(),
            content_id: part
                .content_id()
                .map(|c| c.trim().trim_matches(|c| c == '<' || c == '>').to_string())
                .filter(|c| !c.is_empty()),
            inline,
        });
    }

    let body = match (&d.text, &d.html) {
        (Some(t), _) => t.clone(),
        (None, Some(h)) => html_to_text(h),
        _ => String::new(),
    };
    d.summary.snippet = ellipsize(&squash(&body), 160);
    // Pictures shown inside the HTML (by `cid:`) do not count as attachments.
    let html_lower = d.html.as_deref().unwrap_or("").to_ascii_lowercase();
    d.summary.has_attachments = d.attachments.iter().any(|a| match &a.content_id {
        Some(cid) => !html_lower.contains(&format!("cid:{}", cid.to_ascii_lowercase())),
        None => true,
    });
    d.remote_content = d.html.as_deref().is_some_and(has_remote_content);
    d
}

/// The decoded bytes of attachment number `index` (as in [`Detail::attachments`]).
pub fn attachment_bytes(raw: &[u8], index: usize) -> Option<Vec<u8>> {
    let msg = MessageParser::default().parse(raw)?;
    let id = *msg.attachments.get(index)?;
    Some(part_bytes(msg.parts.get(id as usize)?).to_vec())
}

/// The HTML body with `cid:` references replaced by `data:` addresses of the
/// inline parts, so that it can be shown on its own.
pub fn html_with_inline_images(raw: &[u8]) -> Option<String> {
    let msg = MessageParser::default().parse(raw)?;
    let html = msg.html_bodies().find_map(|p| match &p.body {
        PartType::Html(h) => Some(h.to_string()),
        _ => None,
    })?;
    if !html.contains("cid:") {
        return Some(html);
    }
    let mut cids: Vec<(String, String)> = Vec::new();
    let mut budget: usize = 30 * 1024 * 1024;
    for id in &msg.attachments {
        let Some(part) = msg.parts.get(*id as usize) else {
            continue;
        };
        let Some(cid) = part.content_id() else {
            continue;
        };
        let bytes = part_bytes(part);
        if bytes.len() > budget {
            continue;
        }
        budget -= bytes.len();
        let mime = mime_of(part);
        let mime = if mime.starts_with("image/") || mime.starts_with("font/") {
            mime
        } else {
            "application/octet-stream".into()
        };
        let data = format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        );
        cids.push((cid.trim().trim_matches(['<', '>']).to_string(), data));
    }
    Some(replace_cids(&html, &cids))
}

fn replace_cids(html: &str, cids: &[(String, String)]) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = find_ascii_ci(rest, "cid:") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let end = after
            .find(|c: char| c == '"' || c == '\'' || c == ')' || c == '>' || c.is_whitespace())
            .unwrap_or(after.len());
        let wanted = percent_decode(&after[..end]);
        match cids.iter().find(|(c, _)| c.eq_ignore_ascii_case(&wanted)) {
            Some((_, data)) => out.push_str(data),
            None => out.push_str(&rest[pos..pos + 4 + end]),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let n = needle.as_bytes();
    hay.as_bytes()
        .windows(n.len())
        .position(|w| w.eq_ignore_ascii_case(n))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && s.is_char_boundary(i + 3) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Whether HTML loads anything from the internet (pictures, styles, fonts).
pub fn has_remote_content(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    [
        "src=\"http",
        "src='http",
        "src=http",
        "url(http",
        "url(\"http",
        "url('http",
        "background=\"http",
        "srcset=\"http",
    ]
    .iter()
    .any(|p| compact.contains(p))
        || compact.contains("src=\"//")
        || compact.contains("url(//")
}

/// Plain text from HTML, for snippets: drops tags, styles and scripts.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Skip whole blocks whose content is never shown.
            let mut skipped = false;
            for tag in ["style", "script", "head", "title"] {
                let open = format!("<{tag}");
                if lower[i..].starts_with(&open) {
                    let close = format!("</{tag}");
                    if let Some(end) = lower[i..].find(&close) {
                        let end = i + end;
                        i = lower[end..]
                            .find('>')
                            .map(|e| end + e + 1)
                            .unwrap_or(bytes.len());
                        skipped = true;
                    }
                    break;
                }
            }
            if skipped {
                out.push(' ');
                continue;
            }
            if lower[i..].starts_with("<!--") {
                i = lower[i..]
                    .find("-->")
                    .map(|e| i + e + 3)
                    .unwrap_or(bytes.len());
                continue;
            }
            let end = lower[i..]
                .find('>')
                .map(|e| i + e + 1)
                .unwrap_or(bytes.len());
            let tag = &lower[i..end];
            if tag.starts_with("<br")
                || tag.starts_with("<p")
                || tag.starts_with("</p")
                || tag.starts_with("<div")
                || tag.starts_with("</div")
                || tag.starts_with("<tr")
                || tag.starts_with("<li")
                || tag.starts_with("<h")
            {
                out.push('\n');
            } else {
                out.push(' ');
            }
            i = end;
            continue;
        }
        let next = html[i..].find('<').map(|e| i + e).unwrap_or(bytes.len());
        out.push_str(&decode_entities(&html[i..next]));
        i = next;
    }
    // Tidy: trim lines and drop runs of blank lines.
    let mut tidy = String::new();
    let mut blank = 0;
    for line in out.lines() {
        let l = squash(line);
        if l.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        tidy.push_str(&l);
        tidy.push('\n');
    }
    tidy.trim().to_string()
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        let end = after.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| {
            let name = &after[..e];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                "zwnj" => Some('\u{200C}'),
                "copy" => Some('©'),
                "reg" => Some('®'),
                "hellip" => Some('…'),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                _ => {
                    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = name.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A file name that Windows accepts, made from any text.
pub fn safe_file_name(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).to_string();
    if s.is_empty() {
        s = "file".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    ellipsize(&s, 120).replace('…', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTI: &str = "From: \"Shop\" <shop@example.test>\r\n\
To: someone@example.com, Other <other@example.com>\r\n\
Subject: =?UTF-8?B?2KjDqtiu2ozYsdio24zbjNiq?=\r\n\
Date: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: multipart/related; boundary=\"b2\"\r\n\
\r\n\
--b2\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<html><head><style>p{color:red}</style></head><body><p>Hello &amp; welcome</p><img src=\"cid:logo@x\"></body></html>\r\n\
--b2\r\n\
Content-Type: image/png\r\n\
Content-ID: <logo@x>\r\n\
Content-Disposition: inline\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--b2--\r\n\
--b1\r\n\
Content-Type: text/plain; name=\"notes.txt\"\r\n\
Content-Disposition: attachment; filename=\"notes.txt\"\r\n\
\r\n\
some notes\r\n\
--b1--\r\n";

    #[test]
    fn parses_headers_bodies_and_attachments() {
        let d = parse(MULTI.as_bytes());
        assert_eq!(d.summary.from, "Shop <shop@example.test>");
        assert_eq!(d.summary.from_display(), "Shop");
        assert_eq!(d.summary.to.len(), 2);
        assert!(!d.summary.subject.is_empty());
        assert!(d.summary.date > 0);
        assert!(d.html.as_deref().unwrap().contains("Hello"));
        assert_eq!(d.text, None);
        assert_eq!(d.summary.snippet, "Hello & welcome");
        assert_eq!(d.attachments.len(), 2);
        assert!(d.summary.has_attachments);
        let notes = d
            .attachments
            .iter()
            .find(|a| a.name == "notes.txt")
            .unwrap();
        let bytes = attachment_bytes(MULTI.as_bytes(), notes.index).unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes).trim(), "some notes");
        let html = html_with_inline_images(MULTI.as_bytes()).unwrap();
        assert!(
            html.contains("data:image/png;base64,iVBORw0KGgo="),
            "{html}"
        );
        assert!(!d.remote_content);
    }

    #[test]
    fn garbage_is_shown_as_text() {
        let d = parse(b"\x00\x01 not a mail");
        assert_eq!(d.summary.size, 13);
        let d = parse(b"");
        assert_eq!(d.summary.size, 0);
    }

    #[test]
    fn html_text_and_entities() {
        let t =
            html_to_text("<p>A&nbsp;&lt;b&gt;</p><script>x()</script><div>B &#x41; &#66;</div>");
        assert_eq!(t, "A <b>\n\nB A B");
        assert!(has_remote_content(
            "<img src=\"https://example.com/a.png\">"
        ));
        assert!(has_remote_content(
            "<td style=\"background: url( 'http://x/y')\">"
        ));
        assert!(!has_remote_content(
            "<img src=\"data:image/png;base64,AAA\">"
        ));
    }

    #[test]
    fn search_and_names() {
        let s = Summary {
            from: "Team <team@example.test>".into(),
            subject: "Your order 1042".into(),
            to: vec!["someone@example.com".into()],
            ..Default::default()
        };
        assert!(s.matches("order team"));
        assert!(s.matches("SOMEONE@"));
        assert!(!s.matches("invoice"));
        assert_eq!(safe_file_name("a/b:c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_file_name("con.txt"), "_con.txt");
        assert_eq!(safe_file_name("  "), "file");
    }
}
