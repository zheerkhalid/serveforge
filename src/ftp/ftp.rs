//! FTP and FTPS (explicit `AUTH TLS` and implicit TLS) on std sockets and
//! Windows SChannel.
//!
//! TLS 1.2 and 1.3 are offered. Every connection of a session uses the same
//! SChannel credential, so data connections resume the control connection's
//! TLS session (servers that require session reuse accept them). When a data
//! connection fails under TLS 1.3, that server gets TLS 1.2 for the rest of
//! the run and the session reconnects.
//!
//! Certificates are verified by Windows. When that fails (a self-signed
//! local server), the connection is opened once more *without* sending any
//! credentials, only to read the certificate's SHA-256 fingerprint, and the
//! user is asked. An accepted fingerprint is then required on every
//! connection (control and data) to that `host:port`.

use super::client::{net_text, ConnectParams, Error, Progress, Remote, Result};
use super::known_hosts::{fingerprint, KeyKind, Trust, TrustRequest};
use super::listing::{parse_ftp_timestamp, parse_list_line, parse_mlsd_line};
use super::{Entry, Protocol};
use schannel::schannel_cred::{Direction, Protocol as TlsProtocol, SchannelCred};
use schannel::tls_stream::{Builder as TlsBuilder, HandshakeError, TlsStream};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const CERT_TYPE: &str = "X.509 certificate";

enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            Stream::Tls(s) => s.get_ref(),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// How TLS certificates are checked.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TlsMode {
    /// Windows must trust the certificate and the host name.
    Verify,
    /// Any certificate whose SHA-256 fingerprint is exactly this one.
    Pinned(String),
    /// Only read the fingerprint, then stop (nothing is sent).
    Probe,
}

/// Internal connect failure.
enum Fail {
    /// The TLS handshake failed in Verify mode.
    Tls(String),
    /// A pinned certificate did not match: the fingerprint seen.
    Mismatch(String),
    /// Probe finished: the fingerprint seen.
    Probe(String),
    E(Error),
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        Fail::E(e)
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::E(e.into())
    }
}

/// Servers (`host:port`) whose data connections failed under TLS 1.3 in
/// this run: later connections to them offer TLS 1.2 at most.
static TLS12_ONLY: std::sync::Mutex<Vec<(String, u16)>> = std::sync::Mutex::new(Vec::new());

fn tls12_only(host: &str, port: u16) -> bool {
    TLS12_ONLY
        .lock()
        .map(|l| l.iter().any(|(h, p)| *p == port && h.eq_ignore_ascii_case(host)))
        .unwrap_or(false)
}

fn remember_tls12_only(host: &str, port: u16) {
    if let Ok(mut l) = TLS12_ONLY.lock() {
        if !l.iter().any(|(h, p)| *p == port && h.eq_ignore_ascii_case(host)) {
            l.push((host.to_string(), port));
        }
    }
}

/// Is this reply a refused or failed TLS data connection? (522: the data
/// connection's TLS was refused, e.g. "session reuse required"; 425/426: the
/// data connection could not be opened or broke.)
fn data_tls_refused(code: u16) -> bool {
    matches!(code, 522 | 425 | 426)
}

/// One SChannel credential for the control connection and every data
/// connection of a session. SChannel only resumes a TLS session when the same
/// credential handle and target name are used again, and many servers
/// (vsftpd `require_ssl_reuse`, FileZilla Server, ProFTPD without
/// `NoSessionReuseRequired`) refuse data connections that do not resume the
/// control connection's session.
fn tls_credential(tls13: bool) -> std::result::Result<SchannelCred, Fail> {
    let protocols: &[TlsProtocol] = if tls13 {
        &[TlsProtocol::Tls12, TlsProtocol::Tls13]
    } else {
        &[TlsProtocol::Tls12]
    };
    SchannelCred::builder()
        .enabled_protocols(protocols)
        .acquire(Direction::Outbound)
        .map_err(|e| Fail::E(Error::Net(format!("TLS is not available: {e}"))))
}

fn tls_wrap(
    tcp: TcpStream,
    domain: &str,
    mode: &TlsMode,
    cred: &SchannelCred,
) -> std::result::Result<TlsStream<TcpStream>, Fail> {
    let mut b = TlsBuilder::new();
    b.domain(domain);
    if *mode != TlsMode::Verify {
        // The certificate's fingerprint is compared below instead.
        b.accept_invalid_hostnames(true);
        b.verify_callback(|_| Ok(()));
    }
    let stream = match b.connect(cred.clone(), tcp) {
        Ok(s) => s,
        Err(HandshakeError::Failure(e)) => {
            let text = format!("The TLS handshake failed: {e}");
            return Err(match mode {
                TlsMode::Verify => Fail::Tls(text),
                _ => Fail::E(Error::Net(text)),
            });
        }
        Err(HandshakeError::Interrupted(_)) => {
            return Err(Fail::E(Error::Net("The server did not answer in time (TLS).".into())))
        }
    };
    let fp = stream.peer_certificate().map(|c| fingerprint(c.to_der())).unwrap_or_default();
    match mode {
        TlsMode::Verify => Ok(stream),
        TlsMode::Pinned(want) if *want == fp => Ok(stream),
        TlsMode::Pinned(_) => Err(Fail::Mismatch(fp)),
        TlsMode::Probe => Err(Fail::Probe(fp)),
    }
}

#[derive(Debug)]
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    /// The text after the code on the last line.
    fn text(&self) -> String {
        let last = self.lines.last().map(String::as_str).unwrap_or("");
        last.get(4..).unwrap_or("").trim().to_string()
    }
    fn class(&self) -> u16 {
        self.code / 100
    }
    fn error(&self) -> Error {
        let msg = format!("The server answered: {} {}", self.code, self.text());
        match self.code {
            421 | 425 | 426 => Error::Net(msg),
            530 => Error::Auth("The server refused the user name or password.".into()),
            _ => Error::Remote(msg),
        }
    }
}

pub struct FtpClient {
    ctrl: BufReader<Stream>,
    host: String,
    peer: IpAddr,
    tls: Option<TlsMode>,
    /// The credential shared by the control and data connections (FTPS).
    cred: Option<SchannelCred>,
    /// TLS 1.3 is offered (falls back to 1.2 for this server when a data
    /// connection fails under it).
    tls13: bool,
    port: u16,
    passive: bool,
    epsv: bool,
    mlsd: bool,
    timeout: Duration,
    implicit: bool,
}

fn read_reply(r: &mut BufReader<Stream>) -> Result<Reply> {
    let mut lines = Vec::new();
    let mut code: Option<u16> = None;
    loop {
        let mut buf = Vec::new();
        let n = r.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Err(Error::Net("The connection was closed by the server.".into()));
        }
        let line = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
        let parsed = line
            .get(..3)
            .filter(|c| c.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|c| c.parse::<u16>().ok());
        let sep = line.as_bytes().get(3).copied();
        match code {
            None => {
                let Some(c) = parsed else {
                    return Err(Error::Net(format!("Not an FTP server (it said \"{}\").", line.chars().take(60).collect::<String>())));
                };
                code = Some(c);
                lines.push(line);
                if sep != Some(b'-') {
                    break;
                }
            }
            Some(c) => {
                let end = parsed == Some(c) && sep != Some(b'-');
                lines.push(line);
                if end {
                    break;
                }
            }
        }
    }
    Ok(Reply {
        code: code.unwrap_or(0),
        lines,
    })
}

fn send(r: &mut BufReader<Stream>, line: &str) -> Result<()> {
    if line.contains(['\r', '\n']) {
        return Err(Error::Remote("File names may not contain line breaks.".into()));
    }
    let s = r.get_mut();
    s.write_all(line.as_bytes())?;
    s.write_all(b"\r\n")?;
    s.flush()?;
    Ok(())
}

fn command(r: &mut BufReader<Stream>, line: &str) -> Result<Reply> {
    send(r, line)?;
    read_reply(r)
}

fn command_ok(r: &mut BufReader<Stream>, line: &str) -> Result<Reply> {
    let rep = command(r, line)?;
    if rep.class() == 2 {
        Ok(rep)
    } else {
        Err(rep.error())
    }
}

fn tcp_connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| Error::Net(format!("The host name \"{host}\" could not be found.")))?
        .collect();
    let mut last = None;
    for a in addrs {
        match TcpStream::connect_timeout(&a, timeout) {
            Ok(s) => {
                s.set_read_timeout(Some(timeout))?;
                s.set_write_timeout(Some(timeout))?;
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(match last {
        Some(e) => Error::Net(net_text(&e)),
        None => Error::Net(format!("The host name \"{host}\" could not be found.")),
    })
}

/// `(h1,h2,h3,h4,p1,p2)` from a 227 reply: the port only (the address of
/// the control connection is used, which also works behind NAT).
fn parse_pasv(text: &str) -> Option<u16> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let nums: Vec<u16> = text[start..]
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .take(6)
        .filter_map(|s| s.parse().ok())
        .collect();
    if nums.len() < 6 || nums[4] > 255 || nums[5] > 255 {
        return None;
    }
    Some(nums[4] * 256 + nums[5])
}

/// `(|||port|)` from a 229 reply.
fn parse_epsv(text: &str) -> Option<u16> {
    let open = text.find('(')?;
    let inner = &text[open + 1..text[open..].find(')')? + open];
    let delim = inner.chars().next()?;
    inner.split(delim).nth(3)?.parse().ok()
}

/// Parses `"path" is current directory` (doubled quotes are one quote).
fn parse_pwd(text: &str) -> Option<String> {
    let start = text.find('"')? + 1;
    let mut out = String::new();
    let mut chars = text[start..].chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if chars.peek() == Some(&'"') {
                chars.next();
                out.push('"');
            } else {
                return Some(out);
            }
        } else {
            out.push(c);
        }
    }
    None
}

impl FtpClient {
    pub fn connect(params: &ConnectParams, trust: &Trust) -> Result<FtpClient> {
        let tls13 = !tls12_only(params.host.trim(), params.port);
        Self::connect_with(params, trust, tls13)
    }

    fn connect_with(params: &ConnectParams, trust: &Trust, tls13: bool) -> Result<FtpClient> {
        let secure = params.protocol != Protocol::Ftp;
        let host = params.host.trim();
        let pin = if secure { trust.tls_pin(host, params.port) } else { None };
        let mode = pin.map(TlsMode::Pinned).unwrap_or(TlsMode::Verify);
        match Self::open(params, secure.then_some(mode.clone()), tls13) {
            Ok(c) => Ok(c),
            Err(Fail::E(e)) => Err(e),
            Err(Fail::Tls(reason)) => match Self::open(params, Some(TlsMode::Probe), tls13) {
                Err(Fail::Probe(fp)) => {
                    let mut req = match trust.verify(host, params.port, KeyKind::Tls, CERT_TYPE, &fp) {
                        Err(r) => r,
                        Ok(()) => return Self::open(params, Some(TlsMode::Pinned(fp)), tls13).map_err(fail_to_error),
                    };
                    req.reason = reason;
                    Err(Error::Trust(Box::new(req)))
                }
                Err(Fail::E(e)) => Err(e),
                _ => Err(Error::Net(reason)),
            },
            Err(Fail::Mismatch(fp)) => match trust.verify(host, params.port, KeyKind::Tls, CERT_TYPE, &fp) {
                Err(req) => Err(Error::Trust(Box::new(TrustRequest {
                    reason: "The certificate is not the one that was accepted before.".into(),
                    ..req
                }))),
                Ok(()) => Self::open(params, Some(TlsMode::Pinned(fp)), tls13).map_err(fail_to_error),
            },
            Err(Fail::Probe(_)) => Err(Error::Net("Unexpected TLS state.".into())),
        }
    }

    fn open(params: &ConnectParams, tls: Option<TlsMode>, tls13: bool) -> std::result::Result<FtpClient, Fail> {
        let host = params.host.trim();
        let timeout = params.timeout();
        let tcp = tcp_connect(host, params.port, timeout)?;
        let peer = tcp.peer_addr()?.ip();
        let implicit = params.protocol == Protocol::FtpsImplicit;
        let cred = match tls {
            Some(_) => Some(tls_credential(tls13)?),
            None => None,
        };
        let stream = match (&tls, &cred, implicit) {
            (Some(mode), Some(cred), true) => Stream::Tls(Box::new(tls_wrap(tcp, host, mode, cred)?)),
            _ => Stream::Plain(tcp),
        };
        let mut ctrl = BufReader::new(stream);
        let mut hello = read_reply(&mut ctrl)?;
        while hello.code == 120 {
            hello = read_reply(&mut ctrl)?;
        }
        if hello.class() != 2 {
            return Err(hello.error().into());
        }
        if let (Some(mode), Some(cred), false) = (&tls, &cred, implicit) {
            let r = command(&mut ctrl, "AUTH TLS")?;
            if r.class() != 2 {
                return Err(Fail::E(Error::Remote(format!(
                    "The server does not offer FTPS (AUTH TLS: {} {}). Use plain FTP or SFTP.",
                    r.code,
                    r.text()
                ))));
            }
            let tcp = match ctrl.into_inner() {
                Stream::Plain(t) => t,
                Stream::Tls(_) => unreachable!(),
            };
            ctrl = BufReader::new(Stream::Tls(Box::new(tls_wrap(tcp, host, mode, cred)?)));
        }
        if tls.is_some() {
            command_ok(&mut ctrl, "PBSZ 0")?;
            command_ok(&mut ctrl, "PROT P")?;
        }
        let mut c = FtpClient {
            ctrl,
            host: host.to_string(),
            peer,
            tls13: tls13 && tls.is_some(),
            tls,
            cred,
            port: params.port,
            passive: params.passive,
            epsv: true,
            mlsd: false,
            timeout,
            implicit,
        };
        c.login(params)?;
        c.features();
        command_ok(&mut c.ctrl, "TYPE I")?;
        Ok(c)
    }

    fn login(&mut self, params: &ConnectParams) -> Result<()> {
        let user = params.user_or_anonymous();
        let r = command(&mut self.ctrl, &format!("USER {user}"))?;
        let r = match r.code {
            230 => return Ok(()),
            331 | 332 => command(&mut self.ctrl, &format!("PASS {}", params.password))?,
            _ => return Err(r.error()),
        };
        match r.code {
            230 | 202 => Ok(()),
            332 => Err(Error::Auth("The server asks for an account (ACCT), which is not supported.".into())),
            530 | 430 => Err(Error::Auth("The server refused the user name or password.".into())),
            _ => Err(r.error()),
        }
    }

    fn features(&mut self) {
        let Ok(r) = command(&mut self.ctrl, "FEAT") else { return };
        if r.class() != 2 {
            return;
        }
        let mut utf8 = false;
        for l in &r.lines[1..] {
            let f = l.trim().to_ascii_uppercase();
            if f.starts_with("MLST") || f.starts_with("MLSD") {
                self.mlsd = true;
            }
            if f == "UTF8" {
                utf8 = true;
            }
        }
        if utf8 {
            let _ = command(&mut self.ctrl, "OPTS UTF8 ON");
        }
    }

    fn data_tcp_passive(&mut self) -> Result<TcpStream> {
        let mut port = None;
        if self.epsv {
            let r = command(&mut self.ctrl, "EPSV")?;
            if r.code == 229 {
                port = parse_epsv(&r.text());
            }
            if port.is_none() {
                self.epsv = false;
            }
        }
        if port.is_none() {
            let r = command(&mut self.ctrl, "PASV")?;
            if r.code != 227 {
                return Err(r.error());
            }
            port = parse_pasv(&r.text());
        }
        let port = port.ok_or_else(|| Error::Net("The server sent a passive address that could not be read.".into()))?;
        let tcp = TcpStream::connect_timeout(&SocketAddr::new(self.peer, port), self.timeout)
            .map_err(|e| Error::Net(format!("Could not open the data connection (passive, port {port}): {}", net_text(&e))))?;
        Ok(tcp)
    }

    fn data_listener_active(&mut self) -> Result<TcpListener> {
        let local = self.ctrl.get_ref().tcp().local_addr()?.ip();
        let l = TcpListener::bind((local, 0))?;
        let port = l.local_addr()?.port();
        let r = match local {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                command(
                    &mut self.ctrl,
                    &format!("PORT {},{},{},{},{},{}", o[0], o[1], o[2], o[3], port >> 8, port & 255),
                )?
            }
            IpAddr::V6(v6) => command(&mut self.ctrl, &format!("EPRT |2|{v6}|{port}|"))?,
        };
        if r.class() != 2 {
            return Err(r.error());
        }
        Ok(l)
    }

    /// Opens a data connection for `cmd` (after `REST offset` when > 0).
    fn open_data(&mut self, cmd: &str, offset: u64) -> Result<Stream> {
        let (mut tcp, listener) = if self.passive {
            (Some(self.data_tcp_passive()?), None)
        } else {
            (None, Some(self.data_listener_active()?))
        };
        if offset > 0 {
            let r = command(&mut self.ctrl, &format!("REST {offset}"))?;
            if r.code != 350 {
                return Err(Error::Remote(format!("The server cannot resume transfers ({} {}).", r.code, r.text())));
            }
        }
        let r = command(&mut self.ctrl, cmd)?;
        if r.class() != 1 {
            return Err(self.data_reply_error(&r));
        }
        if let Some(l) = listener {
            l.set_nonblocking(true)?;
            let deadline = Instant::now() + self.timeout;
            loop {
                match l.accept() {
                    Ok((s, _)) => {
                        s.set_nonblocking(false)?;
                        tcp = Some(s);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() > deadline {
                            return Err(Error::Net("The server did not open the data connection (active mode). Try passive mode.".into()));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let tcp = tcp.expect("data connection");
        tcp.set_read_timeout(Some(self.timeout))?;
        tcp.set_write_timeout(Some(self.timeout))?;
        match (&self.tls, &self.cred) {
            (Some(mode), Some(cred)) => {
                // The control connection already proved which certificate is good.
                let mode = match mode {
                    TlsMode::Probe => TlsMode::Verify,
                    m => m.clone(),
                };
                match tls_wrap(tcp, &self.host, &mode, cred) {
                    Ok(s) => Ok(Stream::Tls(Box::new(s))),
                    Err(f) => Err(match fail_to_error(f) {
                        Error::Trust(_) => Error::Net("The data connection presented another certificate.".into()),
                        e => self.tls13_failed(e),
                    }),
                }
            }
            _ => Ok(Stream::Plain(tcp)),
        }
    }

    /// The error for a refused data command or transfer. A refused TLS data
    /// connection under TLS 1.3 switches this server to TLS 1.2 and becomes
    /// a network error, so the session reconnects and tries again.
    fn data_reply_error(&mut self, r: &Reply) -> Error {
        if data_tls_refused(r.code) {
            self.tls13_failed(r.error())
        } else {
            r.error()
        }
    }

    /// Under TLS 1.3: remember TLS 1.2 for this server and ask for a reconnect.
    fn tls13_failed(&mut self, e: Error) -> Error {
        if !self.tls13 {
            return e;
        }
        self.tls13 = false;
        remember_tls12_only(&self.host, self.port);
        Error::Net(format!("{e} (connecting again with TLS 1.2)"))
    }

    /// Passes a transfer's result on, turning network errors under TLS 1.3
    /// into a switch to TLS 1.2 for the next connection.
    fn tls13_check<T>(&mut self, r: Result<T>) -> Result<T> {
        match r {
            Err(e @ Error::Net(_)) => Err(self.tls13_failed(e)),
            other => other,
        }
    }

    /// Closes the data connection and reads the final reply.
    fn close_data(&mut self, mut data: Stream) -> Result<()> {
        if let Stream::Tls(s) = &mut data {
            // Let SChannel process what the server sent meanwhile (TLS 1.3
            // session tickets), so the next data connection can resume the
            // session; then say goodbye properly.
            if s.get_ref().set_nonblocking(true).is_ok() {
                let mut sink = [0u8; 4096];
                for _ in 0..64 {
                    match s.read(&mut sink) {
                        Ok(n) if n > 0 => continue,
                        _ => break,
                    }
                }
                let _ = s.get_ref().set_nonblocking(false);
            }
            let _ = s.shutdown();
        }
        let _ = data.tcp().shutdown(std::net::Shutdown::Write);
        drain(data.tcp(), self.timeout.min(Duration::from_secs(5)));
        drop(data);
        let r = read_reply(&mut self.ctrl)?;
        if r.class() == 2 {
            Ok(())
        } else {
            Err(self.data_reply_error(&r))
        }
    }

    fn read_listing(&mut self, cmd: &str) -> Result<Vec<u8>> {
        let r = self.read_listing_inner(cmd);
        self.tls13_check(r)
    }

    fn read_listing_inner(&mut self, cmd: &str) -> Result<Vec<u8>> {
        let mut data = self.open_data(cmd, 0)?;
        let mut buf = Vec::new();
        data.read_to_end(&mut buf)?;
        self.close_data(data)?;
        Ok(buf)
    }

    /// After an abort the control connection is in an unknown state.
    fn abort(&mut self) {
        let _ = send(&mut self.ctrl, "ABOR");
        let _ = self.ctrl.get_ref().tcp().shutdown(std::net::Shutdown::Both);
    }
}

/// Reads and throws away whatever the server still sends on a data connection
/// whose sending side is closed, until the server closes it too (or `limit`).
///
/// With TLS 1.3 the server sends session tickets right after the handshake,
/// which an upload never reads. Windows answers `closesocket` on a socket
/// with unread data with a reset instead of a normal close, and servers then
/// throw the upload away and never send their "226 complete" reply: this was
/// the "TLS 1.3 uploads stall" problem.
fn drain(tcp: &TcpStream, limit: Duration) {
    let _ = tcp.set_read_timeout(Some(limit.max(Duration::from_millis(50))));
    let deadline = Instant::now() + limit;
    let mut sink = [0u8; 8192];
    let mut r = tcp;
    let mut total = 0usize;
    while Instant::now() < deadline && total < 1 << 20 {
        match r.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}

fn fail_to_error(f: Fail) -> Error {
    match f {
        Fail::E(e) => e,
        Fail::Tls(s) => Error::Net(s),
        Fail::Mismatch(fp) | Fail::Probe(fp) => Error::Net(format!("Unexpected certificate {fp}.")),
    }
}

impl Remote for FtpClient {
    fn pwd(&mut self) -> Result<String> {
        let r = command_ok(&mut self.ctrl, "PWD")?;
        Ok(parse_pwd(&r.text()).unwrap_or_else(|| "/".into()))
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let now = crate::sys::now_unix();
        if self.mlsd {
            match self.read_listing(&format!("MLSD {path}")) {
                Ok(raw) => {
                    return Ok(String::from_utf8_lossy(&raw)
                        .lines()
                        .filter_map(parse_mlsd_line)
                        .collect())
                }
                Err(Error::Remote(msg)) if msg.contains(" 500 ") || msg.contains(" 502 ") => self.mlsd = false,
                Err(e) => return Err(e),
            }
        }
        // LIST with a path breaks on names with spaces on many servers: change folder first.
        command_ok(&mut self.ctrl, &format!("CWD {path}"))?;
        let raw = self.read_listing("LIST")?;
        Ok(String::from_utf8_lossy(&raw)
            .lines()
            .filter_map(|l| parse_list_line(l, now))
            .collect())
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        command_ok(&mut self.ctrl, &format!("MKD {path}")).map(|_| ())
    }

    fn rmdir(&mut self, path: &str) -> Result<()> {
        command_ok(&mut self.ctrl, &format!("RMD {path}")).map(|_| ())
    }

    fn delete(&mut self, path: &str) -> Result<()> {
        command_ok(&mut self.ctrl, &format!("DELE {path}")).map(|_| ())
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let r = command(&mut self.ctrl, &format!("RNFR {from}"))?;
        if r.code != 350 {
            return Err(r.error());
        }
        command_ok(&mut self.ctrl, &format!("RNTO {to}")).map(|_| ())
    }

    fn size(&mut self, path: &str) -> Result<Option<u64>> {
        let r = command(&mut self.ctrl, &format!("SIZE {path}"))?;
        match r.code {
            213 => Ok(r.text().trim().parse().ok()),
            550 | 450 | 551 => Ok(None),
            500 | 502 => {
                // No SIZE: look the file up in its folder.
                let dir = super::rparent(path);
                let name = super::rname(path).to_string();
                Ok(self
                    .list(&dir)?
                    .into_iter()
                    .find(|e| e.name == name && !e.is_dir)
                    .map(|e| e.size))
            }
            _ => Err(r.error()),
        }
    }

    fn mtime(&mut self, path: &str) -> Result<Option<i64>> {
        let r = command(&mut self.ctrl, &format!("MDTM {path}"))?;
        Ok(if r.code == 213 { parse_ftp_timestamp(&r.text()) } else { None })
    }

    fn download(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> Result<u64> {
        let r = self.download_inner(path, offset, out, progress);
        self.tls13_check(r)
    }

    fn upload(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> Result<u64> {
        let r = self.upload_inner(path, offset, input, progress);
        self.tls13_check(r)
    }

    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        command_ok(&mut self.ctrl, &format!("SITE CHMOD {mode:o} {path}")).map(|_| ())
    }

    fn describe(&self) -> String {
        match (&self.tls, self.implicit) {
            (None, _) => "FTP, not encrypted".into(),
            (Some(TlsMode::Pinned(_)), false) => "FTPS (explicit TLS, accepted certificate)".into(),
            (Some(TlsMode::Pinned(_)), true) => "FTPS (implicit TLS, accepted certificate)".into(),
            (Some(_), false) => "FTPS (explicit TLS)".into(),
            (Some(_), true) => "FTPS (implicit TLS)".into(),
        }
    }

    fn noop(&mut self) -> Result<()> {
        command_ok(&mut self.ctrl, "NOOP").map(|_| ())
    }

    fn close(&mut self) {
        let _ = command(&mut self.ctrl, "QUIT");
        if let Stream::Tls(s) = self.ctrl.get_mut() {
            let _ = s.shutdown();
        }
    }
}

impl FtpClient {
    fn download_inner(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> Result<u64> {
        let mut data = self.open_data(&format!("RETR {path}"), offset)?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            let n = match data.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.abort();
                    return Err(e.into());
                }
            };
            out.write_all(&buf[..n]).map_err(|e| Error::Remote(format!("Could not write the local file: {e}")))?;
            done += n as u64;
            if !progress(offset + done) {
                drop(data);
                self.abort();
                return Err(Error::Aborted);
            }
        }
        self.close_data(data)?;
        Ok(done)
    }

    fn upload_inner(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> Result<u64> {
        let cmd = if offset > 0 { format!("APPE {path}") } else { format!("STOR {path}") };
        let mut data = self.open_data(&cmd, 0)?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            let n = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.abort();
                    return Err(Error::Remote(format!("Could not read the local file: {e}")));
                }
            };
            if let Err(e) = data.write_all(&buf[..n]) {
                self.abort();
                return Err(e.into());
            }
            done += n as u64;
            if !progress(offset + done) {
                drop(data);
                self.abort();
                return Err(Error::Aborted);
            }
        }
        data.flush()?;
        self.close_data(data)?;
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls12_fallback_is_remembered_per_server() {
        assert!(!tls12_only("fallback.test.invalid", 2121));
        remember_tls12_only("Fallback.TEST.invalid", 2121);
        remember_tls12_only("fallback.test.invalid", 2121);
        assert!(tls12_only("fallback.test.invalid", 2121));
        assert!(!tls12_only("fallback.test.invalid", 990));
        assert!(data_tls_refused(522) && data_tls_refused(425) && data_tls_refused(426));
        assert!(!data_tls_refused(550) && !data_tls_refused(530));
        // Credentials can be made with and without TLS 1.3.
        assert!(tls_credential(true).is_ok());
        assert!(tls_credential(false).is_ok());
    }

    #[test]
    fn draining_a_closed_data_socket_reads_everything() {
        // A peer that has sent bytes we never read, then closes: draining
        // reads them all and stops at the end instead of waiting.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(&[7u8; 50_000]).unwrap();
            let mut b = [0u8; 16];
            let _ = s.read(&mut b);
        });
        let c = TcpStream::connect(addr).unwrap();
        c.shutdown(std::net::Shutdown::Write).unwrap();
        let t0 = Instant::now();
        drain(&c, Duration::from_secs(5));
        assert!(t0.elapsed() < Duration::from_secs(3));
        t.join().unwrap();
    }

    #[test]
    fn reply_parsers() {
        assert_eq!(parse_pasv("Entering Passive Mode (127,0,0,1,195,80)."), Some(195 * 256 + 80));
        assert_eq!(parse_pasv("Entering Passive Mode 127,0,0,1,4,1"), Some(1025));
        assert_eq!(parse_pasv("nonsense"), None);
        assert_eq!(parse_epsv("Entering Extended Passive Mode (|||50123|)"), Some(50123));
        assert_eq!(parse_epsv("Entering Extended Passive Mode (!!!21!)"), Some(21));
        assert_eq!(parse_pwd("\"/home/user\" is the current directory").as_deref(), Some("/home/user"));
        assert_eq!(parse_pwd("\"/a \"\"q\"\" b\" ok").as_deref(), Some("/a \"q\" b"));
    }
}
