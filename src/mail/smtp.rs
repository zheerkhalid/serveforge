//! A small SMTP server that accepts every mail and stores it, and a minimal
//! SMTP client used by "Send a test mail" and by the tests.
//!
//! Plain threads, one per connection. Nothing is ever relayed.

use super::store::Store;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Largest message accepted (advertised with `SIZE`).
pub const MAX_SIZE: usize = 52_428_800;
/// Most simultaneous connections.
pub const MAX_CONNECTIONS: usize = 64;
/// Longest command line accepted.
const MAX_COMMAND: usize = 4096;
/// Longest line inside a message (RFC 5321 says 1000; be generous).
const MAX_DATA_LINE: usize = 1 << 20;
const MAX_RECIPIENTS: usize = 1000;
const IDLE: Duration = Duration::from_secs(300);

const HOST: &str = "serveforge.localhost";

pub(super) struct Server {
    pub store: Arc<Store>,
    pub keep: usize,
    pub stop: Arc<AtomicBool>,
    pub active: Arc<AtomicUsize>,
}

/// Accepts connections until `stop` is set (and a connection wakes the loop).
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
            let _ = s.write_all(b"421 4.7.0 Too many connections, try again later\r\n");
            continue;
        }
        let server = server.clone();
        let spawned = std::thread::Builder::new()
            .name("smtp-conn".into())
            .spawn(move || {
                let end = stream.try_clone();
                let _ = session(stream, &server);
                if let Ok(s) = end {
                    close(s);
                }
                server.active.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            // The thread never ran, so neither did its decrement.
            active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Ends a connection so that the last answers arrive. Closing a socket at
/// once can reset the connection on Windows, and the reset destroys answers
/// the client has not read yet (seen with clients that send everything in one
/// go): finish sending, then wait briefly for the client to close.
fn close(mut s: TcpStream) {
    let _ = s.shutdown(std::net::Shutdown::Write);
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut buf = [0u8; 8192];
    let mut drained = 0usize;
    while drained < 2 << 20 {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// Outcome of reading one line.
enum Line {
    Ok(Vec<u8>),
    /// The line was longer than allowed; it has been skipped.
    TooLong,
    Eof,
}

/// Reads one line (without the line ending), at most `max` bytes.
fn read_line(r: &mut impl BufRead, max: usize) -> io::Result<Line> {
    let mut out = Vec::new();
    let mut too_long = false;
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return Ok(if out.is_empty() && !too_long {
                Line::Eof
            } else if too_long {
                Line::TooLong
            } else {
                Line::Ok(out)
            });
        }
        let (chunk, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (&buf[..i], i + 1),
            None => (buf, buf.len()),
        };
        let found = done <= buf.len() && buf.get(done - 1) == Some(&b'\n');
        if !too_long {
            if out.len() + chunk.len() > max {
                too_long = true;
                out.clear();
            } else {
                out.extend_from_slice(chunk);
            }
        }
        r.consume(done);
        if found {
            if too_long {
                return Ok(Line::TooLong);
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(Line::Ok(out));
        }
    }
}

fn reply(w: &mut impl Write, text: &str) -> io::Result<()> {
    w.write_all(text.as_bytes())?;
    w.write_all(b"\r\n")?;
    w.flush()
}

/// The address inside `<...>` after `FROM:` / `TO:`, and the parameters after it.
fn parse_path(arg: &str) -> Option<(String, String)> {
    let arg = arg.trim_start();
    if let Some(rest) = arg.strip_prefix('<') {
        let end = rest.find('>')?;
        let addr = rest[..end].trim();
        // Source routes (@a,@b:user@host) are obsolete; keep the mailbox.
        let addr = match addr.rfind(':') {
            Some(i) if addr.starts_with('@') => &addr[i + 1..],
            _ => addr,
        };
        Some((addr.to_string(), rest[end + 1..].trim().to_string()))
    } else {
        // Lenient: some clients forget the angle brackets.
        let mut it = arg.splitn(2, ' ');
        let addr = it.next()?.trim();
        if addr.is_empty() {
            return None;
        }
        Some((addr.to_string(), it.next().unwrap_or("").trim().to_string()))
    }
}

fn plausible(addr: &str) -> bool {
    addr.len() <= 320 && !addr.chars().any(|c| c.is_control() || c == ' ')
}

/// RFC 5322 date, in UTC.
pub fn rfc2822(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(m - 1) as usize];
    format!(
        "{weekday}, {d:02} {month} {y} {:02}:{:02}:{:02} +0000",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Days since 1970-01-01 to (year, month, day).
pub fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn received_header(helo: &str, peer: &str, rcpt: &[String]) -> String {
    let helo: String = helo.chars().filter(|c| !c.is_control()).take(100).collect();
    let helo = if helo.is_empty() {
        "unknown".into()
    } else {
        helo
    };
    let for_part = match rcpt {
        [one] if plausible(one) => format!(" for <{one}>"),
        _ => String::new(),
    };
    format!(
        "Received: from {helo} ([{peer}])\r\n\tby {HOST} (ServeForge mail catcher) with ESMTP{for_part};\r\n\t{}\r\n",
        rfc2822(crate::sys::now_unix())
    )
}

#[derive(Default)]
struct Transaction {
    from: Option<String>,
    rcpt: Vec<String>,
    /// BDAT chunks received so far.
    chunks: Vec<u8>,
    chunk_failed: bool,
}

fn session(stream: TcpStream, server: &Server) -> io::Result<()> {
    stream.set_read_timeout(Some(IDLE))?;
    stream.set_write_timeout(Some(Duration::from_secs(60)))?;
    let _ = stream.set_nodelay(true);
    let peer = stream
        .peer_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".into());
    let mut w = stream.try_clone()?;
    let mut r = BufReader::with_capacity(64 * 1024, stream);
    reply(
        &mut w,
        &format!("220 {HOST} ESMTP ServeForge mail catcher ready"),
    )?;

    let mut helo = String::new();
    let mut tx = Transaction::default();
    let mut errors = 0;
    loop {
        if server.stop.load(Ordering::SeqCst) {
            let _ = reply(&mut w, "421 4.3.2 Shutting down");
            return Ok(());
        }
        let line = match read_line(&mut r, MAX_COMMAND)? {
            Line::Eof => return Ok(()),
            Line::TooLong => {
                errors += 1;
                reply(&mut w, "500 5.5.2 Line too long")?;
                if errors >= 20 {
                    let _ = reply(&mut w, "421 4.7.0 Too many errors");
                    return Ok(());
                }
                continue;
            }
            Line::Ok(l) => String::from_utf8_lossy(&l).to_string(),
        };
        let (verb, arg) = match line.find(' ') {
            Some(i) => (line[..i].to_ascii_uppercase(), line[i + 1..].to_string()),
            None => (line.trim().to_ascii_uppercase(), String::new()),
        };
        let ok = match verb.as_str() {
            "EHLO" => {
                helo = arg.trim().to_string();
                tx = Transaction::default();
                w.write_all(
                    format!(
                        "250-{HOST} greets you\r\n250-SIZE {MAX_SIZE}\r\n250-8BITMIME\r\n250-SMTPUTF8\r\n250-PIPELINING\r\n250-CHUNKING\r\n250-ENHANCEDSTATUSCODES\r\n250-AUTH PLAIN LOGIN\r\n250 HELP\r\n"
                    )
                    .as_bytes(),
                )?;
                w.flush()?;
                true
            }
            "HELO" => {
                helo = arg.trim().to_string();
                tx = Transaction::default();
                reply(&mut w, &format!("250 {HOST}"))?;
                true
            }
            "MAIL" => {
                let rest = arg.trim_start();
                if !rest.to_ascii_uppercase().starts_with("FROM:") {
                    reply(&mut w, "501 5.5.4 Syntax: MAIL FROM:<address>")?;
                    false
                } else if tx.from.is_some() {
                    reply(&mut w, "503 5.5.1 Sender already given")?;
                    false
                } else {
                    match parse_path(&rest[5..]) {
                        Some((addr, params)) if plausible(&addr) => {
                            let size = params
                                .split_whitespace()
                                .find_map(|p| {
                                    let (k, v) = p.split_once('=')?;
                                    k.eq_ignore_ascii_case("SIZE")
                                        .then(|| v.parse::<u64>().ok())?
                                })
                                .unwrap_or(0);
                            if size > MAX_SIZE as u64 {
                                reply(&mut w, "552 5.3.4 Message size exceeds the limit")?;
                                false
                            } else {
                                tx.from = Some(addr);
                                reply(&mut w, "250 2.1.0 OK")?;
                                true
                            }
                        }
                        _ => {
                            reply(&mut w, "501 5.1.7 Bad sender address")?;
                            false
                        }
                    }
                }
            }
            "RCPT" => {
                let rest = arg.trim_start();
                if !rest.to_ascii_uppercase().starts_with("TO:") {
                    reply(&mut w, "501 5.5.4 Syntax: RCPT TO:<address>")?;
                    false
                } else if tx.from.is_none() {
                    reply(&mut w, "503 5.5.1 MAIL first")?;
                    false
                } else if tx.rcpt.len() >= MAX_RECIPIENTS {
                    reply(&mut w, "452 4.5.3 Too many recipients")?;
                    true
                } else {
                    match parse_path(&rest[3..]) {
                        Some((addr, _)) if !addr.is_empty() && plausible(&addr) => {
                            tx.rcpt.push(addr);
                            reply(&mut w, "250 2.1.5 OK")?;
                            true
                        }
                        _ => {
                            reply(&mut w, "501 5.1.3 Bad recipient address")?;
                            false
                        }
                    }
                }
            }
            "DATA" => {
                if tx.from.is_none() || tx.rcpt.is_empty() {
                    reply(&mut w, "503 5.5.1 Need MAIL and RCPT first")?;
                    false
                } else if !tx.chunks.is_empty() {
                    reply(&mut w, "503 5.5.1 BDAT in progress")?;
                    false
                } else {
                    reply(&mut w, "354 End data with <CR><LF>.<CR><LF>")?;
                    let (body, too_big) = read_data(&mut r)?;
                    if too_big {
                        reply(&mut w, "552 5.3.4 Message size exceeds the limit")?;
                    } else {
                        finish(&mut w, server, &helo, &peer, &tx, &body)?;
                    }
                    tx = Transaction::default();
                    true
                }
            }
            "BDAT" => {
                let mut it = arg.split_whitespace();
                let size = it.next().and_then(|n| n.parse::<usize>().ok());
                let last = it.next().is_some_and(|l| l.eq_ignore_ascii_case("LAST"));
                match size {
                    None => {
                        reply(&mut w, "501 5.5.4 Syntax: BDAT size [LAST]")?;
                        false
                    }
                    Some(n) => {
                        // The chunk must be read whatever happens.
                        let fits = tx.chunks.len().saturating_add(n) <= MAX_SIZE;
                        let mut taken = (&mut r).take(n as u64);
                        if fits && !tx.chunk_failed {
                            let before = tx.chunks.len();
                            taken.read_to_end(&mut tx.chunks)?;
                            if tx.chunks.len() - before < n {
                                return Ok(());
                            }
                        } else {
                            tx.chunk_failed = true;
                            let copied = io::copy(&mut taken, &mut io::sink())?;
                            if (copied as usize) < n {
                                return Ok(());
                            }
                        }
                        if tx.from.is_none() || tx.rcpt.is_empty() {
                            tx.chunks.clear();
                            reply(&mut w, "503 5.5.1 Need MAIL and RCPT first")?;
                        } else if tx.chunk_failed {
                            reply(&mut w, "552 5.3.4 Message size exceeds the limit")?;
                            if last {
                                tx = Transaction::default();
                            }
                        } else if last {
                            let body = std::mem::take(&mut tx.chunks);
                            finish(&mut w, server, &helo, &peer, &tx, &body)?;
                            tx = Transaction::default();
                        } else {
                            reply(&mut w, &format!("250 2.0.0 {n} octets received"))?;
                        }
                        true
                    }
                }
            }
            "RSET" => {
                tx = Transaction::default();
                reply(&mut w, "250 2.0.0 OK")?;
                true
            }
            "NOOP" => {
                reply(&mut w, "250 2.0.0 OK")?;
                true
            }
            "VRFY" | "EXPN" => {
                reply(
                    &mut w,
                    "252 2.5.2 Cannot verify, but will accept the message",
                )?;
                true
            }
            "HELP" => {
                reply(
                    &mut w,
                    "214 2.0.0 Commands: EHLO HELO MAIL RCPT DATA BDAT RSET NOOP VRFY AUTH QUIT",
                )?;
                true
            }
            "QUIT" => {
                let _ = reply(&mut w, "221 2.0.0 Bye");
                return Ok(());
            }
            "AUTH" => auth(&mut r, &mut w, &arg)?,
            "STARTTLS" => {
                reply(&mut w, "502 5.5.1 TLS is not offered: this catcher runs on 127.0.0.1 only; turn encryption off")?;
                false
            }
            "" => {
                reply(&mut w, "500 5.5.2 Empty command")?;
                false
            }
            _ => {
                reply(&mut w, "500 5.5.2 Command not recognised")?;
                false
            }
        };
        if !ok {
            errors += 1;
            if errors >= 20 {
                let _ = reply(&mut w, "421 4.7.0 Too many errors, closing");
                return Ok(());
            }
        }
    }
}

/// Any user name and password is accepted: some frameworks insist on logging in.
fn auth(r: &mut impl BufRead, w: &mut impl Write, arg: &str) -> io::Result<bool> {
    let mut it = arg.split_whitespace();
    let mech = it.next().unwrap_or("").to_ascii_uppercase();
    let initial = it.next();
    let mut ask = |w: &mut dyn Write, prompt: &str| -> io::Result<Option<String>> {
        w.write_all(format!("334 {prompt}\r\n").as_bytes())?;
        w.flush()?;
        match read_line(r, MAX_COMMAND)? {
            Line::Ok(l) => {
                let s = String::from_utf8_lossy(&l).trim().to_string();
                Ok(if s == "*" { None } else { Some(s) })
            }
            _ => Ok(None),
        }
    };
    let accepted = match mech.as_str() {
        "PLAIN" => match initial {
            Some(_) => true,
            None => ask(w, "")?.is_some(),
        },
        "LOGIN" => {
            let user_given = initial.is_some() || ask(w, "VXNlcm5hbWU6")?.is_some();
            user_given && ask(w, "UGFzc3dvcmQ6")?.is_some()
        }
        "" => {
            reply(w, "501 5.5.4 Syntax: AUTH mechanism")?;
            return Ok(false);
        }
        _ => {
            reply(w, "504 5.5.4 Use AUTH PLAIN or AUTH LOGIN")?;
            return Ok(false);
        }
    };
    if accepted {
        reply(
            w,
            "235 2.7.0 Authentication succeeded (any password is accepted)",
        )?;
    } else {
        reply(w, "501 5.7.0 Authentication cancelled")?;
    }
    Ok(accepted)
}

/// Reads a DATA section up to the lone dot, undoing dot-stuffing. Line ends
/// are normalised to CRLF. Returns the body and whether it was too large
/// (in which case the body is empty but the whole section was consumed).
fn read_data(r: &mut impl BufRead) -> io::Result<(Vec<u8>, bool)> {
    let mut body = Vec::new();
    let mut too_big = false;
    loop {
        let line = match read_line(r, MAX_DATA_LINE)? {
            Line::Eof => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof in DATA")),
            Line::TooLong => {
                too_big = true;
                continue;
            }
            Line::Ok(l) => l,
        };
        if line == b"." {
            return Ok((if too_big { Vec::new() } else { body }, too_big));
        }
        if too_big {
            continue;
        }
        let content = if line.first() == Some(&b'.') {
            &line[1..]
        } else {
            &line[..]
        };
        if body.len() + content.len() + 2 > MAX_SIZE {
            too_big = true;
            body = Vec::new();
            continue;
        }
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
}

fn finish(
    w: &mut impl Write,
    server: &Server,
    helo: &str,
    peer: &str,
    tx: &Transaction,
    body: &[u8],
) -> io::Result<()> {
    let mut raw = received_header(helo, peer, &tx.rcpt).into_bytes();
    raw.extend_from_slice(body);
    match server
        .store
        .save(tx.from.as_deref().unwrap_or(""), &tx.rcpt, &raw)
    {
        Ok(s) => {
            server.store.retain(server.keep);
            reply(w, &format!("250 2.0.0 OK: queued as {}", s.id))
        }
        Err(e) => {
            eprintln!("mail catcher: {e}");
            reply(w, "451 4.3.0 Could not store the message")
        }
    }
}

// --------------------------------------------------------------------------------------
// Client
// --------------------------------------------------------------------------------------

struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl Client {
    /// Reads a (possibly multi-line) reply; returns the code and the text.
    fn response(&mut self) -> Result<(u16, String), String> {
        let mut text = String::new();
        loop {
            let line = match read_line(&mut self.r, 64 * 1024).map_err(|e| e.to_string())? {
                Line::Ok(l) => String::from_utf8_lossy(&l).to_string(),
                Line::TooLong => return Err("The server sent a line that is too long.".into()),
                Line::Eof => return Err("The server closed the connection.".into()),
            };
            if line.len() < 3 {
                return Err(format!("Unexpected reply: {line}"));
            }
            let code: u16 = line
                .get(..3)
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| format!("Unexpected reply: {line}"))?;
            text.push_str(line.get(4..).unwrap_or(""));
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok((code, text));
            }
            text.push('\n');
        }
    }

    fn command(&mut self, cmd: &str, expect: u16) -> Result<String, String> {
        self.w
            .write_all(format!("{cmd}\r\n").as_bytes())
            .map_err(|e| e.to_string())?;
        let (code, text) = self.response()?;
        if code != expect {
            let shown = cmd.split(' ').next().unwrap_or(cmd);
            return Err(format!("The server answered {shown} with {code} {text}"));
        }
        Ok(text)
    }
}

/// Sends `raw` (a complete message with headers) over plain SMTP.
/// `addr` is "host:port", for example "127.0.0.1:1025".
pub fn send_mail(addr: &str, from: &str, to: &[&str], raw: &[u8]) -> Result<(), String> {
    if to.is_empty() {
        return Err("There is no recipient.".into());
    }
    let targets: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .map_err(|e| format!("Bad address {addr}: {e}"))?
        .collect();
    let mut stream = None;
    let mut last = String::from("no address");
    for t in targets {
        match TcpStream::connect_timeout(&t, Duration::from_secs(5)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e.to_string(),
        }
    }
    let stream = stream.ok_or_else(|| format!("Cannot connect to {addr}: {last}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| e.to_string())?;
    let mut c = Client {
        r: BufReader::new(stream.try_clone().map_err(|e| e.to_string())?),
        w: stream,
    };
    let (code, text) = c.response()?;
    if code != 220 {
        return Err(format!("The server is not ready: {code} {text}"));
    }
    c.command("EHLO localhost", 250)?;
    c.command(&format!("MAIL FROM:<{from}>"), 250)?;
    for t in to {
        c.command(&format!("RCPT TO:<{t}>"), 250)?;
    }
    c.command("DATA", 354)?;
    // Dot-stuffing, CRLF line ends.
    let mut data = Vec::with_capacity(raw.len() + 64);
    for line in raw.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.first() == Some(&b'.') {
            data.push(b'.');
        }
        data.extend_from_slice(line);
        data.extend_from_slice(b"\r\n");
    }
    // `split` yields a last empty piece when the message ends with a newline.
    if raw.ends_with(b"\n") {
        data.truncate(data.len() - 2);
    }
    data.extend_from_slice(b".\r\n");
    c.w.write_all(&data).map_err(|e| e.to_string())?;
    let (code, text) = c.response()?;
    if code != 250 {
        return Err(format!("The server refused the message: {code} {text}"));
    }
    let _ = c.command("QUIT", 221);
    Ok(())
}

/// A sample message: text and HTML versions and a small attachment.
pub fn test_message(smtp_port: u16) -> Vec<u8> {
    let now = crate::sys::now_unix();
    let boundary = format!("sf-{}", crate::sys::random_token(16));
    let alt = format!("sf-alt-{}", crate::sys::random_token(16));
    format!(
        "From: ServeForge <app@example.test>\r\n\
To: Someone <someone@example.com>\r\n\
Subject: Test mail from ServeForge\r\n\
Date: {date}\r\n\
Message-ID: <{id}@serveforge.localhost>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\
\r\n\
--{boundary}\r\n\
Content-Type: multipart/alternative; boundary=\"{alt}\"\r\n\
\r\n\
--{alt}\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: 8bit\r\n\
\r\n\
Hello!\r\n\
\r\n\
This mail was sent to the ServeForge mail catcher on 127.0.0.1:{smtp_port}.\r\n\
If you can read it, your sites can send mail too: nothing leaves this computer.\r\n\
\r\n\
--{alt}\r\n\
Content-Type: text/html; charset=utf-8\r\n\
Content-Transfer-Encoding: 8bit\r\n\
\r\n\
<!DOCTYPE html><html><body style=\"font-family:Segoe UI,sans-serif;color:#222\">\r\n\
<h2 style=\"margin:0 0 8px\">Hello!</h2>\r\n\
<p>This mail was sent to the <b>ServeForge mail catcher</b> on 127.0.0.1:{smtp_port}.</p>\r\n\
<p>If you can read it, your sites can send mail too: nothing leaves this computer.</p>\r\n\
</body></html>\r\n\
--{alt}--\r\n\
\r\n\
--{boundary}\r\n\
Content-Type: text/plain; charset=utf-8; name=\"hello.txt\"\r\n\
Content-Disposition: attachment; filename=\"hello.txt\"\r\n\
\r\n\
A small attachment, to try saving one.\r\n\
--{boundary}--\r\n",
        date = rfc2822(now),
        id = crate::sys::random_token(20),
    )
    .into_bytes()
}

/// Sends [`test_message`] to the catcher on 127.0.0.1:`smtp_port`.
pub fn send_test_mail(smtp_port: u16) -> Result<(), String> {
    send_mail(
        &format!("127.0.0.1:{smtp_port}"),
        "app@example.test",
        &["someone@example.com"],
        &test_message(smtp_port),
    )
}

/// Whether an SMTP server answers on 127.0.0.1:`port` (waits at most ~1 s).
pub fn is_running(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(400)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_millis(600)));
    let mut buf = [0u8; 4];
    let ok = s.read_exact(&mut buf).is_ok() && buf.starts_with(b"220");
    let _ = s.write_all(b"QUIT\r\n");
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_limits() {
        let mut r = io::Cursor::new(b"HELO a\r\nshort\nxxxxxxxxxx\r\nlast".to_vec());
        assert!(matches!(read_line(&mut r, 100).unwrap(), Line::Ok(l) if l == b"HELO a"));
        assert!(matches!(read_line(&mut r, 100).unwrap(), Line::Ok(l) if l == b"short"));
        assert!(matches!(read_line(&mut r, 5).unwrap(), Line::TooLong));
        assert!(matches!(read_line(&mut r, 100).unwrap(), Line::Ok(l) if l == b"last"));
        assert!(matches!(read_line(&mut r, 100).unwrap(), Line::Eof));
    }

    #[test]
    fn data_unstuffing() {
        let mut r = io::Cursor::new(b"Subject: x\r\n\r\n..dot\nline\r\n.\r\nNEXT\r\n".to_vec());
        let (body, big) = read_data(&mut r).unwrap();
        assert!(!big);
        assert_eq!(body, b"Subject: x\r\n\r\n.dot\r\nline\r\n");
        assert!(matches!(read_line(&mut r, 100).unwrap(), Line::Ok(l) if l == b"NEXT"));
    }

    #[test]
    fn paths() {
        assert_eq!(
            parse_path("<a@b.c> SIZE=10"),
            Some(("a@b.c".into(), "SIZE=10".into()))
        );
        assert_eq!(parse_path("<>"), Some((String::new(), String::new())));
        assert_eq!(parse_path(" a@b.c"), Some(("a@b.c".into(), String::new())));
        assert_eq!(parse_path("<@r1,@r2:u@h>").unwrap().0, "u@h");
        assert_eq!(parse_path("<unclosed"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(rfc2822(0), "Thu, 01 Jan 1970 00:00:00 +0000");
        assert_eq!(rfc2822(1_798_761_600), "Fri, 01 Jan 2027 00:00:00 +0000");
        assert_eq!(civil(-1), (1969, 12, 31));
    }
}
