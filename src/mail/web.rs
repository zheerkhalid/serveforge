//! The web viewer: one HTML page and a small JSON API, on 127.0.0.1 only.
//!
//! Protections: requests whose `Host` is not this server's own address are
//! refused (DNS rebinding); changes need an `X-Requested-With` header, which a
//! cross-site form cannot send; mail HTML is served with a strict content
//! security policy (no scripts, remote pictures only on request) and shown in
//! a sandboxed frame.

use super::store::{valid_id, Store};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const PAGE: &str = include_str!("viewer.html");
const MAX_CONNECTIONS: usize = 64;
const MAX_HEAD: usize = 16 * 1024;

pub(super) struct Server {
    pub store: Arc<Store>,
    pub port: u16,
    pub stop: Arc<AtomicBool>,
    pub active: Arc<AtomicUsize>,
}

pub(super) fn serve(listener: TcpListener, server: Arc<Server>) {
    for conn in listener.incoming() {
        if server.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = conn else { continue };
        let active = server.active.clone();
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let mut s = stream;
            let _ = s.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let server = server.clone();
        let spawned = std::thread::Builder::new()
            .name("mail-web".into())
            .spawn(move || {
                let _ = connection(stream, &server);
                server.active.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

pub(super) struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub(super) struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    fn new(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Response {
        Response {
            status,
            content_type,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn json(value: &serde_json::Value) -> Response {
        Response::new(200, "application/json; charset=utf-8", value.to_string())
    }

    fn error(status: u16, text: &str) -> Response {
        Response::new(
            status,
            "application/json; charset=utf-8",
            serde_json::json!({ "error": text }).to_string(),
        )
    }

    fn with(mut self, name: &str, value: impl Into<String>) -> Response {
        self.headers.push((name.to_string(), value.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

fn percent_decode(s: &str, plus_space: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 3 <= b.len() => {
                match std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' if plus_space => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Reads the request line and headers. `None` for a closed or broken connection.
fn read_request(r: &mut impl BufRead) -> io::Result<Result<Request, u16>> {
    let mut lines = Vec::new();
    let mut total = 0;
    loop {
        let mut line = Vec::new();
        let n = r
            .by_ref()
            .take((MAX_HEAD + 1 - total) as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            if lines.is_empty() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
            }
            return Ok(Err(400));
        }
        total += n;
        if total > MAX_HEAD {
            return Ok(Err(431));
        }
        if !line.ends_with(b"\n") {
            return Ok(Err(400));
        }
        let text = String::from_utf8_lossy(&line)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if text.is_empty() {
            if lines.is_empty() {
                continue; // Stray empty line before a request.
            }
            break;
        }
        lines.push(text);
        if lines.len() > 100 {
            return Ok(Err(431));
        }
    }
    let mut first = lines[0].split(' ');
    let (Some(method), Some(target), Some(version)) = (first.next(), first.next(), first.next())
    else {
        return Ok(Err(400));
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Ok(Err(400));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k, true), percent_decode(v, true))
        })
        .collect();
    let mut headers = Vec::new();
    for l in &lines[1..] {
        let Some((k, v)) = l.split_once(':') else {
            return Ok(Err(400));
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(Ok(Request {
        method: method.to_string(),
        path: percent_decode(path, false),
        query,
        headers,
    }))
}

fn write_response(w: &mut impl Write, resp: &Response, head_only: bool) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len()
    );
    let mut has_csp = false;
    for (k, v) in &resp.headers {
        has_csp |= k.eq_ignore_ascii_case("Content-Security-Policy");
        // Header values never contain line breaks.
        let v: String = v.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_csp {
        head.push_str("Content-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nX-Frame-Options: DENY\r\n");
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    if !head_only {
        w.write_all(&resp.body)?;
    }
    w.flush()
}

fn connection(stream: TcpStream, server: &Server) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let mut w = stream.try_clone()?;
    let mut r = BufReader::new(stream);
    let result = respond(&mut r, &mut w, server);
    // Lingering close: a socket closed with unread request bytes is reset by
    // Windows, and the reset can destroy the response before the browser
    // reads it (seen with error answers such as 413 and 431). Finish sending,
    // then drain what the client still sends, briefly.
    let _ = w.flush();
    let _ = w.shutdown(std::net::Shutdown::Write);
    let _ = r.get_ref().set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 8192];
    let mut drained = 0usize;
    while drained < 2 << 20 {
        match r.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
    result
}

fn respond(r: &mut BufReader<TcpStream>, w: &mut TcpStream, server: &Server) -> io::Result<()> {
    let req = match read_request(r)? {
        Ok(req) => req,
        Err(status) => {
            return write_response(w, &Response::error(status, reason(status)), false);
        }
    };
    // Discard a small body (DELETE / POST carry none that we need).
    let len: u64 = req
        .header("Content-Length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > 1 << 20 {
        return write_response(w, &Response::error(413, "Too large"), false);
    }
    io::copy(&mut r.by_ref().take(len), &mut io::sink())?;
    let resp = handle(&req, &server.store, server.port);
    write_response(w, &resp, req.method == "HEAD")
}

/// Whether the `Host` header names this server (and not a domain that merely
/// resolves to 127.0.0.1).
pub(super) fn host_allowed(host: Option<&str>, port: u16) -> bool {
    let Some(host) = host else { return false };
    let host = host.trim().to_ascii_lowercase();
    [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .contains(&host)
}

fn content_disposition(kind: &str, name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " ._-()[]".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut encoded = String::new();
    for b in name.as_bytes() {
        if b.is_ascii_alphanumeric() || b"._-".contains(b) {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// Adds `<base target="_blank">` (after a doctype, which must stay first).
fn with_base_target(html: &str) -> String {
    let base = "<base target=\"_blank\">";
    let trimmed = html.trim_start();
    // `get`: the ninth byte may be inside a Kurdish or Arabic letter.
    if trimmed.get(..9).is_some_and(|t| t.eq_ignore_ascii_case("<!doctype")) {
        if let Some(end) = trimmed.find('>') {
            return format!("{}{base}{}", &trimmed[..=end], &trimmed[end + 1..]);
        }
    }
    format!("{base}{html}")
}

const PAGE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
const HTML_CSP_LOCAL: &str = "default-src 'none'; img-src data: cid:; style-src 'unsafe-inline'; font-src data:; frame-ancestors 'self'; sandbox allow-popups allow-popups-to-escape-sandbox";
const HTML_CSP_REMOTE: &str = "default-src 'none'; img-src data: cid: http: https:; style-src 'unsafe-inline' http: https:; font-src data: http: https:; frame-ancestors 'self'; sandbox allow-popups allow-popups-to-escape-sandbox";

pub(super) fn handle(req: &Request, store: &Store, port: u16) -> Response {
    if !host_allowed(req.header("Host"), port) {
        return Response::error(403, "This server only answers to 127.0.0.1 and localhost.");
    }
    let method = if req.method == "HEAD" {
        "GET"
    } else {
        req.method.as_str()
    };
    let writes = matches!(method, "DELETE" | "POST");
    if writes {
        // A cross-site form cannot set custom headers; a script elsewhere
        // would need a CORS preflight, which this server never grants.
        if req
            .header("X-Requested-With")
            .is_none_or(|v| v.trim().is_empty())
        {
            return Response::error(403, "Missing X-Requested-With header.");
        }
        if let Some(origin) = req.header("Origin") {
            let ok = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
                .iter()
                .any(|o| origin.eq_ignore_ascii_case(&format!("{o}:{port}")));
            if !ok {
                return Response::error(403, "Cross-site requests are not allowed.");
            }
        }
    }
    let parts: Vec<&str> = req.path.trim_end_matches('/').split('/').skip(1).collect();
    match (method, parts.as_slice()) {
        ("GET", [] | [""] | ["index.html"]) => Response::new(200, "text/html; charset=utf-8", PAGE)
            .with("Content-Security-Policy", PAGE_CSP)
            .with("X-Frame-Options", "DENY"),
        ("GET", ["api", "messages"]) => {
            let all = store.list();
            let total = all.len();
            let unread = all.iter().filter(|s| !s.read).count();
            let q = req.param("q").unwrap_or("");
            let limit: usize = req
                .param("limit")
                .and_then(|v| v.parse().ok())
                .unwrap_or(500)
                .min(5000);
            let messages: Vec<_> = all
                .into_iter()
                .filter(|s| s.matches(q))
                .take(limit)
                .collect();
            Response::json(&serde_json::json!({
                "total": total,
                "unread": unread,
                "messages": messages,
            }))
        }
        ("DELETE", ["api", "messages"]) => {
            let n = store.delete_all();
            Response::json(&serde_json::json!({ "deleted": n }))
        }
        (_, ["api", "messages", id, ..]) if !valid_id(id) => Response::error(404, "No such mail."),
        ("GET", ["api", "messages", id]) => match store.get(id) {
            Some(d) => Response::json(&serde_json::to_value(&d).unwrap_or_default()),
            None => Response::error(404, "No such mail."),
        },
        ("DELETE", ["api", "messages", id]) => {
            if store.delete(id) {
                Response::json(&serde_json::json!({ "deleted": 1 }))
            } else {
                Response::error(404, "No such mail.")
            }
        }
        ("POST", ["api", "messages", id, "read"]) => {
            if store.mark_read(id, req.param("unread").is_none()) {
                Response::json(&serde_json::json!({ "ok": true }))
            } else {
                Response::error(404, "No such mail.")
            }
        }
        ("GET", ["api", "messages", id, "raw"]) => match store.raw(id) {
            Some(raw) => {
                let resp = Response::new(200, "text/plain; charset=utf-8", raw);
                if req.param("download").is_some() {
                    resp.with(
                        "Content-Disposition",
                        content_disposition("attachment", &format!("{id}.eml")),
                    )
                } else {
                    resp
                }
            }
            None => Response::error(404, "No such mail."),
        },
        ("GET", ["api", "messages", id, "html"]) => match store.html(id) {
            Some(html) => {
                // Links open outside the frame.
                let body = with_base_target(&html);
                let csp = if req.param("remote").is_some() {
                    HTML_CSP_REMOTE
                } else {
                    HTML_CSP_LOCAL
                };
                Response::new(200, "text/html; charset=utf-8", body)
                    // No X-Frame-Options: the sandbox makes the frame's origin
                    // opaque, and SAMEORIGIN would then block it everywhere.
                    // `frame-ancestors 'self'` in the policy does the job.
                    .with("Content-Security-Policy", csp)
            }
            None => Response::error(404, "This mail has no HTML version."),
        },
        ("GET", ["api", "messages", id, "attachments", n]) => {
            match n
                .parse::<usize>()
                .ok()
                .and_then(|n| store.attachment(id, n))
            {
                Some((info, bytes)) => Response::new(200, "application/octet-stream", bytes).with(
                    "Content-Disposition",
                    content_disposition("attachment", &info.name),
                ),
                None => Response::error(404, "No such attachment."),
            }
        }
        ("GET" | "DELETE" | "POST", _) => Response::error(404, "Not found."),
        _ => Response::error(405, "Method not allowed.").with("Allow", "GET, HEAD, POST, DELETE"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, host: &str, extra: &[(&str, &str)]) -> Request {
        let mut headers = vec![("Host".to_string(), host.to_string())];
        headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        Request {
            method: method.into(),
            path: path.into(),
            query: query
                .split('&')
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (k, v) = p.split_once('=').unwrap_or((p, ""));
                    (k.to_string(), v.to_string())
                })
                .collect(),
            headers,
        }
    }

    #[test]
    fn host_check() {
        assert!(host_allowed(Some("127.0.0.1:18025"), 18025));
        assert!(host_allowed(Some("LOCALHOST:18025"), 18025));
        assert!(host_allowed(Some("[::1]:18025"), 18025));
        assert!(!host_allowed(Some("evil.example:18025"), 18025));
        assert!(!host_allowed(Some("127.0.0.1:80"), 18025));
        assert!(!host_allowed(None, 18025));
    }

    #[test]
    fn routes_and_protections() {
        let tmp = super::super::store::tests::TempDir::new("web");
        let store = Store::new(&tmp.0);
        let s = store
            .save("a@example.test", &["b@example.test".into()], b"Subject: Hi\r\nContent-Type: text/html\r\n\r\n<p>x</p><img src=\"https://example.com/a.png\">\r\n")
            .unwrap();
        let h = "127.0.0.1:18025";
        assert_eq!(
            handle(&req("GET", "/", "rebind.example:18025", &[]), &store, 18025).status,
            403
        );
        let page = handle(&req("GET", "/", h, &[]), &store, 18025);
        assert_eq!(page.status, 200);
        let list = handle(&req("GET", "/api/messages?q=hi", h, &[]), &store, 18025);
        let v: serde_json::Value = serde_json::from_slice(&list.body).unwrap();
        assert_eq!(v["messages"][0]["subject"], "Hi");
        let html = handle(
            &req("GET", &format!("/api/messages/{}/html", s.id), h, &[]),
            &store,
            18025,
        );
        assert_eq!(html.status, 200);
        let csp = &html
            .headers
            .iter()
            .find(|(k, _)| k == "Content-Security-Policy")
            .unwrap()
            .1;
        assert!(csp.contains("sandbox") && !csp.contains("https:"));
        let d: serde_json::Value = serde_json::from_slice(
            &handle(
                &req("GET", &format!("/api/messages/{}", s.id), h, &[]),
                &store,
                18025,
            )
            .body,
        )
        .unwrap();
        assert_eq!(d["remote_content"], true);
        assert_eq!(
            handle(
                &req("GET", "/api/messages/..%5Cx/raw", h, &[]),
                &store,
                18025
            )
            .status,
            404
        );
        // Deleting needs the custom header and a same-origin Origin.
        let path = format!("/api/messages/{}", s.id);
        assert_eq!(
            handle(&req("DELETE", &path, h, &[]), &store, 18025).status,
            403
        );
        let x = ("X-Requested-With", "test");
        assert_eq!(
            handle(
                &req("DELETE", &path, h, &[x, ("Origin", "http://evil.example")]),
                &store,
                18025
            )
            .status,
            403
        );
        assert_eq!(
            handle(
                &req(
                    "DELETE",
                    &path,
                    h,
                    &[x, ("Origin", "http://127.0.0.1:18025")]
                ),
                &store,
                18025
            )
            .status,
            200
        );
        assert!(store.list().is_empty());
        assert_eq!(handle(&req("PUT", "/", h, &[]), &store, 18025).status, 405);
    }

    #[test]
    fn helpers() {
        assert_eq!(percent_decode("a%20b+c%zz", true), "a b c%zz");
        assert_eq!(percent_decode("%", false), "%");
        let cd = content_disposition("attachment", "ڕاپۆرت \"x\".pdf");
        assert!(cd.starts_with("attachment; filename=\"_"));
        assert!(cd.contains("filename*=UTF-8''%DA%95"));
        assert_eq!(
            with_base_target("<!DOCTYPE html><p>"),
            "<!DOCTYPE html><base target=\"_blank\"><p>"
        );
        assert_eq!(with_base_target("<p>"), "<base target=\"_blank\"><p>");
        assert_eq!(with_base_target("سڵاو لە هەمووان"), "<base target=\"_blank\">سڵاو لە هەمووان");
        assert!(!cd.contains('\n'));
    }
}
