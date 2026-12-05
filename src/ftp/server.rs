//! A small FTP server for testing: one folder, one user, plain FTP, std
//! threads. It binds to 127.0.0.1 unless the local network is allowed.
//!
//! Every path is resolved inside the served folder: `..` can never climb
//! above it, drive letters, `:` (alternate data streams) and control
//! characters are refused, and links that lead outside are refused too.

use super::listing::{format_ftp_timestamp, format_mlsd_line, format_unix_line};
use super::{system_to_unix, Entry};
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub root: PathBuf,
    pub user: String,
    pub password: String,
    pub bind: IpAddr,
    pub port: u16,
}

pub type Log = Arc<Mutex<VecDeque<String>>>;

pub struct FtpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    clients: Arc<AtomicUsize>,
    log: Log,
}

impl FtpServer {
    pub fn start(cfg: ServerConfig) -> Result<FtpServer, String> {
        let root = std::fs::canonicalize(&cfg.root)
            .map_err(|e| format!("The folder {} cannot be used: {e}", cfg.root.display()))?;
        if !root.is_dir() {
            return Err(format!("{} is not a folder.", cfg.root.display()));
        }
        if cfg.user.trim().is_empty() || cfg.password.is_empty() {
            return Err("Choose a user name and a password.".into());
        }
        let listener = TcpListener::bind((cfg.bind, cfg.port))
            .map_err(|e| format!("Port {} cannot be used: {e}", cfg.port))?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let clients = Arc::new(AtomicUsize::new(0));
        let log: Log = Arc::new(Mutex::new(VecDeque::new()));
        let cfg = Arc::new(ServerConfig { root, ..cfg });
        let (s, c, l) = (stop.clone(), clients.clone(), log.clone());
        let thread = std::thread::Builder::new()
            .name("ftp-server".into())
            .spawn(move || accept_loop(listener, cfg, s, c, l))
            .map_err(|e| e.to_string())?;
        Ok(FtpServer {
            addr,
            stop,
            thread: Some(thread),
            clients,
            log,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn clients(&self) -> usize {
        self.clients.load(Ordering::Relaxed)
    }

    /// The last commands (passwords are never logged).
    pub fn log_lines(&self) -> Vec<String> {
        self.log.lock().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FtpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn push_log(log: &Log, line: String) {
    if let Ok(mut l) = log.lock() {
        if l.len() >= 300 {
            l.pop_front();
        }
        l.push_back(line);
    }
}

fn accept_loop(listener: TcpListener, cfg: Arc<ServerConfig>, stop: Arc<AtomicBool>, clients: Arc<AtomicUsize>, log: Log) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let _ = stream.set_nonblocking(false);
                let (cfg, stop, clients, log) = (cfg.clone(), stop.clone(), clients.clone(), log.clone());
                clients.fetch_add(1, Ordering::SeqCst);
                push_log(&log, format!("{peer} connected"));
                let _ = std::thread::Builder::new().name("ftp-server-conn".into()).spawn(move || {
                    let mut c = Conn::new(stream, peer, cfg, stop, log.clone());
                    let _ = c.run();
                    push_log(&log, format!("{peer} disconnected"));
                    clients.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Resolves a client path against the current folder, as a virtual path
/// that starts with `/`. Fails for anything that could leave the folder.
pub fn resolve_virtual(cwd: &str, arg: &str) -> Result<String, &'static str> {
    if arg.chars().any(|c| c.is_control()) {
        return Err("Invalid characters in the path.");
    }
    let joined = if arg.starts_with('/') || arg.starts_with('\\') {
        arg.to_string()
    } else {
        format!("{cwd}/{arg}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err("The path leaves the shared folder.");
                }
            }
            p if p.contains(':') => return Err("Drive letters and ':' are not allowed."),
            p if p.trim_end_matches([' ', '.']).is_empty() => return Err("Invalid file name."),
            p => parts.push(p),
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

/// The real path of a virtual one (already checked by [`resolve_virtual`]).
pub fn real_path(root: &Path, virt: &str) -> PathBuf {
    virt.split('/').filter(|p| !p.is_empty()).fold(root.to_path_buf(), |p, part| p.join(part))
}

/// Whether `path` (or, if it does not exist yet, its nearest existing
/// parent) really lies inside `root` once links are followed.
pub fn inside(root: &Path, path: &Path) -> bool {
    let mut p = path.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&p) {
            return c.starts_with(root);
        }
        if !p.pop() {
            return false;
        }
    }
}

fn entry_of(name: String, md: &std::fs::Metadata) -> Entry {
    Entry {
        name,
        is_dir: md.is_dir(),
        is_link: false,
        size: if md.is_dir() { 0 } else { md.len() },
        mtime: md.modified().ok().map(system_to_unix),
        perms: String::new(),
    }
}

struct Conn {
    ctrl: TcpStream,
    peer: SocketAddr,
    buf: Vec<u8>,
    cfg: Arc<ServerConfig>,
    stop: Arc<AtomicBool>,
    log: Log,
    cwd: String,
    user: Option<String>,
    logged_in: bool,
    rest: u64,
    rename_from: Option<PathBuf>,
    pasv: Option<TcpListener>,
    port_addr: Option<SocketAddr>,
}

type Reply = std::io::Result<()>;

impl Conn {
    fn new(ctrl: TcpStream, peer: SocketAddr, cfg: Arc<ServerConfig>, stop: Arc<AtomicBool>, log: Log) -> Conn {
        Conn {
            ctrl,
            peer,
            buf: Vec::new(),
            cfg,
            stop,
            log,
            cwd: "/".into(),
            user: None,
            logged_in: false,
            rest: 0,
            rename_from: None,
            pasv: None,
            port_addr: None,
        }
    }

    fn reply(&mut self, code: u16, text: &str) -> Reply {
        self.ctrl.write_all(format!("{code} {text}\r\n").as_bytes())
    }

    /// The next command line, or None when the client left / the server stops.
    fn read_line(&mut self) -> Option<String> {
        let started = Instant::now();
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Some(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string());
            }
            if self.stop.load(Ordering::SeqCst) || started.elapsed() > Duration::from_secs(900) {
                return None;
            }
            if self.buf.len() > 8192 {
                return None;
            }
            let mut chunk = [0u8; 1024];
            match self.ctrl.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => return None,
            }
        }
    }

    fn run(&mut self) -> Reply {
        self.ctrl.set_read_timeout(Some(Duration::from_millis(300)))?;
        self.ctrl.set_write_timeout(Some(Duration::from_secs(30)))?;
        self.reply(220, "ServeForge test FTP server ready.")?;
        while let Some(line) = self.read_line() {
            let (cmd, arg) = match line.split_once(' ') {
                Some((c, a)) => (c.to_ascii_uppercase(), a.to_string()),
                None => (line.to_ascii_uppercase(), String::new()),
            };
            let shown = if cmd == "PASS" { "PASS ****".to_string() } else { line.clone() };
            push_log(&self.log, format!("{} > {shown}", self.peer));
            if cmd == "QUIT" {
                self.reply(221, "Goodbye.")?;
                break;
            }
            self.command(&cmd, &arg)?;
        }
        Ok(())
    }

    fn resolve(&self, arg: &str) -> Result<(String, PathBuf), &'static str> {
        let virt = resolve_virtual(&self.cwd, arg)?;
        let real = real_path(&self.cfg.root, &virt);
        if !inside(&self.cfg.root, &real) {
            return Err("The path leaves the shared folder.");
        }
        Ok((virt, real))
    }

    fn command(&mut self, cmd: &str, arg: &str) -> Reply {
        let open = matches!(cmd, "USER" | "PASS" | "SYST" | "FEAT" | "OPTS" | "NOOP" | "AUTH" | "PBSZ" | "PROT");
        if !self.logged_in && !open {
            return self.reply(530, "Please log in with USER and PASS.");
        }
        match cmd {
            "USER" => {
                self.user = Some(arg.to_string());
                self.logged_in = false;
                self.reply(331, "Password required.")
            }
            "PASS" => {
                let ok_user = self.user.as_deref() == Some(self.cfg.user.as_str());
                let ok_pass = constant_eq(arg.as_bytes(), self.cfg.password.as_bytes());
                if ok_user && ok_pass {
                    self.logged_in = true;
                    self.reply(230, "Logged in.")
                } else {
                    std::thread::sleep(Duration::from_millis(800));
                    self.reply(530, "Login incorrect.")
                }
            }
            "AUTH" | "PBSZ" | "PROT" | "CCC" => self.reply(502, "TLS is not offered by this test server."),
            "SYST" => self.reply(215, "UNIX Type: L8"),
            "FEAT" => {
                self.ctrl.write_all(
                    b"211-Features:\r\n UTF8\r\n MLST type*;size*;modify*;perm*;\r\n EPSV\r\n PASV\r\n REST STREAM\r\n SIZE\r\n MDTM\r\n211 End\r\n",
                )
            }
            "OPTS" => self.reply(200, "OK."),
            "NOOP" => self.reply(200, "OK."),
            "PWD" | "XPWD" => {
                let text = format!("\"{}\" is the current directory.", self.cwd.replace('"', "\"\""));
                self.reply(257, &text)
            }
            "CWD" | "XCWD" => match self.resolve(arg) {
                Ok((virt, real)) if real.is_dir() => {
                    self.cwd = virt;
                    self.reply(250, "Folder changed.")
                }
                Ok(_) => self.reply(550, "No such folder."),
                Err(e) => self.reply(550, e),
            },
            "CDUP" | "XCUP" => {
                if self.cwd != "/" {
                    self.cwd = super::rparent(&self.cwd);
                }
                self.reply(250, "Folder changed.")
            }
            "TYPE" => self.reply(200, "Type set (binary transfers)."),
            "MODE" => {
                if arg.eq_ignore_ascii_case("S") {
                    self.reply(200, "Stream mode.")
                } else {
                    self.reply(504, "Only stream mode.")
                }
            }
            "STRU" => {
                if arg.eq_ignore_ascii_case("F") {
                    self.reply(200, "File structure.")
                } else {
                    self.reply(504, "Only file structure.")
                }
            }
            "PASV" | "EPSV" => self.passive(cmd == "EPSV"),
            "PORT" | "EPRT" => self.active(cmd == "EPRT", arg),
            "REST" => match arg.trim().parse::<u64>() {
                Ok(n) => {
                    self.rest = n;
                    self.reply(350, &format!("Restarting at {n}."))
                }
                Err(_) => self.reply(501, "Bad offset."),
            },
            "LIST" | "NLST" | "MLSD" => self.listing(cmd, arg),
            "MLST" => {
                let target = if arg.trim().is_empty() { "." } else { arg.trim() };
                match self.resolve(target) {
                    Ok((virt, real)) => match std::fs::metadata(&real) {
                        Ok(md) => {
                            let line = format_mlsd_line(&entry_of(virt.clone(), &md));
                            self.ctrl.write_all(format!("250-Listing {virt}\r\n {line}\r\n250 End\r\n").as_bytes())
                        }
                        Err(_) => self.reply(550, "No such file or folder."),
                    },
                    Err(e) => self.reply(550, e),
                }
            }
            "RETR" => self.retr(arg),
            "STOR" | "APPE" => self.stor(arg, cmd == "APPE"),
            "DELE" => match self.resolve(arg) {
                Ok((_, real)) if real.is_file() => match std::fs::remove_file(&real) {
                    Ok(()) => self.reply(250, "Deleted."),
                    Err(e) => self.reply(550, &format!("Could not delete: {e}")),
                },
                Ok(_) => self.reply(550, "No such file."),
                Err(e) => self.reply(550, e),
            },
            "MKD" | "XMKD" => match self.resolve(arg) {
                Ok((virt, real)) => match std::fs::create_dir(&real) {
                    Ok(()) => self.reply(257, &format!("\"{}\" created.", virt.replace('"', "\"\""))),
                    Err(e) => self.reply(550, &format!("Could not create the folder: {e}")),
                },
                Err(e) => self.reply(550, e),
            },
            "RMD" | "XRMD" => match self.resolve(arg) {
                Ok((virt, _)) if virt == "/" => self.reply(550, "The shared folder itself cannot be removed."),
                Ok((_, real)) => match std::fs::remove_dir(&real) {
                    Ok(()) => self.reply(250, "Folder removed."),
                    Err(e) => self.reply(550, &format!("Could not remove the folder: {e}")),
                },
                Err(e) => self.reply(550, e),
            },
            "RNFR" => match self.resolve(arg) {
                Ok((virt, real)) if real.exists() && virt != "/" => {
                    self.rename_from = Some(real);
                    self.reply(350, "Ready for RNTO.")
                }
                Ok(_) => self.reply(550, "No such file or folder."),
                Err(e) => self.reply(550, e),
            },
            "RNTO" => {
                let Some(from) = self.rename_from.take() else {
                    return self.reply(503, "Send RNFR first.");
                };
                match self.resolve(arg) {
                    Ok((virt, _)) if virt == "/" => self.reply(553, "Invalid name."),
                    Ok((_, to)) => match std::fs::rename(&from, &to) {
                        Ok(()) => self.reply(250, "Renamed."),
                        Err(e) => self.reply(550, &format!("Could not rename: {e}")),
                    },
                    Err(e) => self.reply(553, e),
                }
            }
            "SIZE" => match self.resolve(arg) {
                Ok((_, real)) => match std::fs::metadata(&real) {
                    Ok(md) if md.is_file() => self.reply(213, &md.len().to_string()),
                    _ => self.reply(550, "No such file."),
                },
                Err(e) => self.reply(550, e),
            },
            "MDTM" => match self.resolve(arg) {
                Ok((_, real)) => match std::fs::metadata(&real).and_then(|m| m.modified()) {
                    Ok(t) => self.reply(213, &format_ftp_timestamp(system_to_unix(t))),
                    Err(_) => self.reply(550, "No such file."),
                },
                Err(e) => self.reply(550, e),
            },
            "ABOR" => self.reply(225, "No transfer to abort."),
            "SITE" => self.reply(202, "SITE commands are not needed here."),
            "ALLO" => self.reply(202, "No storage allocation necessary."),
            _ => self.reply(502, "Command not implemented."),
        }
    }

    fn passive(&mut self, extended: bool) -> Reply {
        let ip = self.ctrl.local_addr()?.ip();
        let l = match TcpListener::bind((ip, 0)) {
            Ok(l) => l,
            Err(_) => return self.reply(425, "Cannot open a data port."),
        };
        let port = l.local_addr()?.port();
        self.pasv = Some(l);
        self.port_addr = None;
        if extended {
            self.reply(229, &format!("Entering Extended Passive Mode (|||{port}|)"))
        } else {
            match ip {
                IpAddr::V4(v4) => {
                    let o = v4.octets();
                    let text = format!(
                        "Entering Passive Mode ({},{},{},{},{},{}).",
                        o[0], o[1], o[2], o[3], port >> 8, port & 255
                    );
                    self.reply(227, &text)
                }
                IpAddr::V6(_) => self.reply(522, "Use EPSV on IPv6."),
            }
        }
    }

    fn active(&mut self, extended: bool, arg: &str) -> Reply {
        let addr = if extended {
            let delim = arg.chars().next().unwrap_or('|');
            let f: Vec<&str> = arg.split(delim).collect();
            match (f.get(2).and_then(|s| s.parse::<IpAddr>().ok()), f.get(3).and_then(|s| s.parse::<u16>().ok())) {
                (Some(ip), Some(port)) => Some(SocketAddr::new(ip, port)),
                _ => None,
            }
        } else {
            let n: Vec<u8> = arg.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            (n.len() == 6).then(|| {
                SocketAddr::new(
                    IpAddr::from([n[0], n[1], n[2], n[3]]),
                    (n[4] as u16) << 8 | n[5] as u16,
                )
            })
        };
        match addr {
            // Only to the client itself: no "FTP bounce" to other machines.
            Some(a) if a.ip() == self.peer.ip() && a.port() >= 1024 => {
                self.port_addr = Some(a);
                self.pasv = None;
                self.reply(200, "Active mode accepted.")
            }
            Some(_) => self.reply(504, "Active mode is only allowed to your own address."),
            None => self.reply(501, "Bad address."),
        }
    }

    fn open_data(&mut self) -> std::io::Result<TcpStream> {
        let stream = if let Some(l) = self.pasv.take() {
            l.set_nonblocking(true)?;
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                match l.accept() {
                    Ok((s, peer)) if peer.ip() == self.peer.ip() => break s,
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() > deadline || self.stop.load(Ordering::SeqCst) {
                            return Err(std::io::ErrorKind::TimedOut.into());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => return Err(e),
                }
            }
        } else if let Some(a) = self.port_addr.take() {
            TcpStream::connect_timeout(&a, Duration::from_secs(20))?
        } else {
            return Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "no PASV/PORT"));
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        stream.set_write_timeout(Some(Duration::from_secs(60)))?;
        Ok(stream)
    }

    /// Sends `data` over a new data connection with the 150 / 226 replies.
    fn send_data(&mut self, data: &[u8]) -> Reply {
        self.reply(150, "Opening data connection.")?;
        match self.open_data() {
            Ok(mut s) => {
                let ok = s.write_all(data).is_ok();
                let _ = s.shutdown(std::net::Shutdown::Both);
                if ok {
                    self.reply(226, "Transfer complete.")
                } else {
                    self.reply(426, "Connection closed; transfer aborted.")
                }
            }
            Err(_) => self.reply(425, "Cannot open the data connection."),
        }
    }

    fn listing(&mut self, cmd: &str, arg: &str) -> Reply {
        // Ignore ls-style options ("LIST -la").
        let path: String = arg
            .split(' ')
            .skip_while(|t| t.starts_with('-'))
            .collect::<Vec<_>>()
            .join(" ");
        let target = if path.trim().is_empty() { ".".to_string() } else { path };
        let (_, real) = match self.resolve(&target) {
            Ok(r) => r,
            Err(e) => return self.reply(550, e),
        };
        let mut entries = Vec::new();
        if real.is_dir() {
            match std::fs::read_dir(&real) {
                Ok(rd) => {
                    for e in rd.flatten() {
                        let Ok(md) = std::fs::metadata(e.path()) else { continue };
                        if !inside(&self.cfg.root, &e.path()) {
                            continue;
                        }
                        entries.push(entry_of(e.file_name().to_string_lossy().into_owned(), &md));
                    }
                }
                Err(e) => return self.reply(550, &format!("Could not list: {e}")),
            }
        } else if let Ok(md) = std::fs::metadata(&real) {
            if cmd == "MLSD" {
                return self.reply(501, "Not a folder.");
            }
            let name = real.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            entries.push(entry_of(name, &md));
        } else {
            return self.reply(550, "No such file or folder.");
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let now = crate::sys::now_unix();
        let mut out = String::new();
        for e in &entries {
            let line = match cmd {
                "NLST" => e.name.clone(),
                "MLSD" => format_mlsd_line(e),
                _ => format_unix_line(e, now),
            };
            out.push_str(&line);
            out.push_str("\r\n");
        }
        self.send_data(out.as_bytes())
    }

    fn retr(&mut self, arg: &str) -> Reply {
        let offset = std::mem::take(&mut self.rest);
        let real = match self.resolve(arg) {
            Ok((_, r)) if r.is_file() => r,
            Ok(_) => return self.reply(550, "No such file."),
            Err(e) => return self.reply(550, e),
        };
        let mut f = match std::fs::File::open(&real) {
            Ok(f) => f,
            Err(e) => return self.reply(550, &format!("Could not open: {e}")),
        };
        if offset > 0 && f.seek(SeekFrom::Start(offset)).is_err() {
            return self.reply(554, "Bad restart offset.");
        }
        self.reply(150, "Opening data connection.")?;
        let mut s = match self.open_data() {
            Ok(s) => s,
            Err(_) => return self.reply(425, "Cannot open the data connection."),
        };
        let ok = copy_until_stop(&mut f, &mut s, &self.stop);
        let _ = s.shutdown(std::net::Shutdown::Both);
        if ok {
            self.reply(226, "Transfer complete.")
        } else {
            self.reply(426, "Connection closed; transfer aborted.")
        }
    }

    fn stor(&mut self, arg: &str, append: bool) -> Reply {
        let offset = std::mem::take(&mut self.rest);
        let real = match self.resolve(arg) {
            Ok((virt, _)) if virt == "/" => return self.reply(553, "Invalid name."),
            Ok((_, r)) if r.is_dir() => return self.reply(553, "A folder has that name."),
            Ok((_, r)) => r,
            Err(e) => return self.reply(553, e),
        };
        let opened = if append {
            std::fs::OpenOptions::new().append(true).create(true).open(&real)
        } else if offset > 0 {
            std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&real).and_then(|mut f| {
                f.set_len(offset)?;
                f.seek(SeekFrom::Start(offset))?;
                Ok(f)
            })
        } else {
            std::fs::File::create(&real)
        };
        let mut f = match opened {
            Ok(f) => f,
            Err(e) => return self.reply(550, &format!("Could not write: {e}")),
        };
        self.reply(150, "Ready to receive.")?;
        let mut s = match self.open_data() {
            Ok(s) => s,
            Err(_) => return self.reply(425, "Cannot open the data connection."),
        };
        let ok = copy_until_stop(&mut s, &mut f, &self.stop);
        let _ = f.flush();
        if ok {
            self.reply(226, "Transfer complete.")
        } else {
            self.reply(426, "Connection closed; transfer aborted.")
        }
    }
}

fn copy_until_stop(from: &mut dyn Read, to: &mut dyn Write, stop: &AtomicBool) -> bool {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        match from.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    return false;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ftp::client::{self, ConnectParams, Error};
    use crate::ftp::known_hosts::Trust;
    use crate::ftp::Protocol;

    #[test]
    fn path_jail() {
        assert_eq!(resolve_virtual("/", "a/b").unwrap(), "/a/b");
        assert_eq!(resolve_virtual("/a", "b/../c").unwrap(), "/a/c");
        assert_eq!(resolve_virtual("/a/b", "..").unwrap(), "/a");
        assert_eq!(resolve_virtual("/a", "/x").unwrap(), "/x");
        assert_eq!(resolve_virtual("/a", "\\x\\y").unwrap(), "/x/y");
        assert_eq!(resolve_virtual("/", "").unwrap(), "/");
        assert!(resolve_virtual("/", "..").is_err());
        assert!(resolve_virtual("/a", "../../etc").is_err());
        assert!(resolve_virtual("/", "C:\\Windows").is_err());
        assert!(resolve_virtual("/", "c:/x").is_err());
        assert!(resolve_virtual("/", "file.txt:stream").is_err());
        assert!(resolve_virtual("/", "a\r\nDELE b").is_err());
        assert!(resolve_virtual("/", "...").is_err());
        assert_eq!(real_path(Path::new("D:\\root"), "/a/b"), PathBuf::from("D:\\root\\a\\b"));

        let dir = crate::ftp::test_dir("jail");
        let root = std::fs::canonicalize(&dir).unwrap();
        std::fs::create_dir(root.join("in")).unwrap();
        assert!(inside(&root, &root.join("in")));
        assert!(inside(&root, &root.join("in").join("not-yet.txt")));
        assert!(!inside(&root, root.parent().unwrap()));
        // A junction that points outside the folder is refused.
        let outside = crate::ftp::test_dir("jail-out");
        let link = root.join("escape");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if made {
            assert!(!inside(&root, &link));
            assert!(!inside(&root, &link.join("x.txt")));
            std::fs::remove_dir(&link).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    fn params(port: u16, passive: bool) -> ConnectParams {
        ConnectParams {
            protocol: Protocol::Ftp,
            host: "127.0.0.1".into(),
            port,
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            passive,
            timeout_secs: 10,
            ..ConnectParams::default()
        }
    }

    /// The client against our own server: everything the app does.
    #[test]
    fn client_against_local_server() {
        let dir = crate::ftp::test_dir("srv");
        let mut server = FtpServer::start(ServerConfig {
            root: dir.clone(),
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
        })
        .unwrap();
        let port = server.addr().port();
        let trust = Trust::default();

        // Wrong password.
        let mut bad = params(port, true);
        bad.password = "nope".into();
        assert!(matches!(client::connect(&bad, &trust), Err(Error::Auth(_))));

        for passive in [true, false] {
            let mut c = client::connect(&params(port, passive), &trust).unwrap();
            assert_eq!(c.pwd().unwrap(), "/");
            let sub = if passive { "/پاسیڤ folder" } else { "/active folder" };
            c.mkdir(sub).unwrap();
            let file = format!("{sub}/data file.bin");
            let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

            // Upload in two parts: the first 100 000 bytes, then resume (APPE).
            let mut first = &content[..100_000];
            c.upload(&file, 0, &mut first, &mut |_| true).unwrap();
            assert_eq!(c.size(&file).unwrap(), Some(100_000));
            let mut rest = &content[100_000..];
            let mut last = 0;
            c.upload(&file, 100_000, &mut rest, &mut |d| {
                last = d;
                true
            })
            .unwrap();
            assert_eq!(last, 300_000);
            assert_eq!(c.size(&file).unwrap(), Some(300_000));
            assert!(c.mtime(&file).unwrap().is_some());

            let list = c.list(sub).unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].name, "data file.bin");
            assert_eq!(list[0].size, 300_000);

            // Full download, then a resumed download from 123 456.
            let mut out = Vec::new();
            c.download(&file, 0, &mut out, &mut |_| true).unwrap();
            assert_eq!(out, content);
            let mut tail = Vec::new();
            c.download(&file, 123_456, &mut tail, &mut |_| true).unwrap();
            assert_eq!(tail, &content[123_456..]);

            // An aborted download leaves a usable server; reconnect like the worker does.
            let mut sink = Vec::new();
            let r = c.download(&file, 0, &mut sink, &mut |d| d < 70_000);
            assert_eq!(r, Err(Error::Aborted));
            drop(c);
            let mut c = client::connect(&params(port, passive), &trust).unwrap();

            let renamed = format!("{sub}/renamed.bin");
            c.rename(&file, &renamed).unwrap();
            assert_eq!(c.size(&file).unwrap(), None);
            assert_eq!(c.size(&renamed).unwrap(), Some(300_000));
            assert!(matches!(c.rmdir(sub), Err(Error::Remote(_))), "not empty");
            client::remove_tree(c.as_mut(), sub).unwrap();
            assert!(c.list("/").unwrap().is_empty());
            // Escapes are refused by the server.
            assert!(c.list("/../..").is_err());
            c.close();
        }
        assert!(!server.log_lines().iter().any(|l| l.contains("Inv3nted")));
        server.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A tab's browsing worker: connect, list, change, lose the server.
    #[test]
    fn session_against_local_server() {
        use crate::ftp::known_hosts::KnownHosts;
        use crate::ftp::queue::{self, TrustSource};
        use crate::ftp::session::{Cmd, Event, Session};
        let dir = crate::ftp::test_dir("sess");
        std::fs::create_dir(dir.join("www")).unwrap();
        let mut server = FtpServer::start(ServerConfig {
            root: dir.clone(),
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
        })
        .unwrap();
        let trust = TrustSource {
            known: Arc::new(Mutex::new(KnownHosts::in_memory())),
            once: Arc::new(Mutex::new(None)),
        };
        let mut s = Session::spawn(3, params(server.addr().port(), true), trust, queue::new_shared(), Arc::new(|| {}));
        let pending = std::cell::RefCell::new(std::collections::VecDeque::new());
        let next = |s: &Session, want: &dyn Fn(&Event) -> bool| -> Event {
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut seen = Vec::new();
            while Instant::now() < deadline {
                pending.borrow_mut().extend(s.poll());
                while let Some(e) = pending.borrow_mut().pop_front() {
                    if want(&e) {
                        return e;
                    }
                    seen.push(format!("{e:?}"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("timed out; saw {seen:?}");
        };
        s.send(Cmd::Connect { start_dir: "/www".into() });
        assert!(matches!(next(&s, &|e| matches!(e, Event::Connected { .. })), Event::Connected { .. }));
        match next(&s, &|e| matches!(e, Event::Listing { .. })) {
            Event::Listing { path, entries } => assert_eq!((path.as_str(), entries.len()), ("/www", 0)),
            _ => unreachable!(),
        }
        s.send(Cmd::Mkdir("/www/new".into()));
        assert!(matches!(next(&s, &|e| matches!(e, Event::Changed(_))), Event::Changed(_)));
        s.send(Cmd::Rename("/www/new".into(), "/www/renamed".into()));
        next(&s, &|e| matches!(e, Event::Changed(_)));
        assert!(dir.join("www/renamed").is_dir());
        s.send(Cmd::Delete(vec![("/www/renamed".into(), true)]));
        next(&s, &|e| matches!(e, Event::Changed(_)));
        assert!(!dir.join("www/renamed").exists());
        s.send(Cmd::List("/missing".into()));
        assert!(matches!(next(&s, &|e| matches!(e, Event::Failed(_))), Event::Failed(_)));
        // The server goes away: the tab reports it instead of hanging.
        server.stop();
        s.send(Cmd::List("/www".into()));
        assert!(matches!(next(&s, &|e| matches!(e, Event::Disconnected(_))), Event::Disconnected(_)));
        s.shutdown();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The transfer queue and its worker, end to end, with resume.
    #[test]
    fn queue_worker_against_local_server() {
        use crate::ftp::known_hosts::KnownHosts;
        use crate::ftp::queue::{self, Direction, Policy, State, TransferWorker, TrustSource};
        let dir = crate::ftp::test_dir("q");
        let root = dir.join("root");
        let local = dir.join("local");
        std::fs::create_dir_all(root.join("site/css")).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(root.join("site/index.html"), vec![b'x'; 50_000]).unwrap();
        std::fs::write(root.join("site/css/app.css"), b"body{}").unwrap();
        let mut server = FtpServer::start(ServerConfig {
            root: root.clone(),
            user: "tester".into(),
            password: "Inv3nted-Pass".into(),
            bind: "127.0.0.1".parse().unwrap(),
            port: 0,
        })
        .unwrap();
        let q = queue::new_shared();
        let trust = TrustSource {
            known: Arc::new(Mutex::new(KnownHosts::in_memory())),
            once: Arc::new(Mutex::new(None)),
        };
        let mut worker = TransferWorker::spawn(7, params(server.addr().port(), true), trust, q.clone(), Arc::new(|| {}));
        let wait = |pred: &dyn Fn(&queue::Queue) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if pred(&q.lock()) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            false
        };

        // A partial local file is resumed (Policy::Resume), the folder is recursive.
        std::fs::create_dir_all(local.join("site")).unwrap();
        std::fs::write(local.join("site/index.html"), vec![b'x'; 20_000]).unwrap();
        {
            let mut g = q.lock();
            let id = g.add(7, Direction::Download, local.join("site"), "/site".into(), true, 0);
            g.get_mut(id).unwrap().policy = Some(Policy::Resume);
        }
        q.notify();
        assert!(wait(&|g| g.jobs.len() == 3 && g.jobs.iter().all(|j| j.state == State::Done)));
        assert_eq!(std::fs::metadata(local.join("site/index.html")).unwrap().len(), 50_000);
        assert_eq!(std::fs::read(local.join("site/css/app.css")).unwrap(), b"body{}");

        // Upload onto an existing file: the job waits for a decision.
        std::fs::write(local.join("new.txt"), b"hello").unwrap();
        std::fs::write(root.join("new.txt"), b"old").unwrap();
        let id = q.lock().add(7, Direction::Upload, local.join("new.txt"), "/new.txt".into(), false, 5);
        q.notify();
        assert!(wait(&|g| matches!(g.get(id).unwrap().state, State::Conflict(3))));
        q.lock().resolve(id, Policy::Rename, false);
        q.notify();
        assert!(wait(&|g| g.get(id).unwrap().state == State::Done));
        assert_eq!(std::fs::read(root.join("new (1).txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(root.join("new.txt")).unwrap(), b"old");

        // A missing remote file fails without retries.
        let id = q.lock().add(7, Direction::Download, local.join("x"), "/missing.bin".into(), false, 0);
        q.notify();
        assert!(wait(&|g| matches!(g.get(id).unwrap().state, State::Failed(_))));

        worker.stop();
        server.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
