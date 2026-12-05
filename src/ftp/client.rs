//! One interface over FTP, FTPS and SFTP.

use super::known_hosts::{Trust, TrustRequest};
use super::{rjoin, Entry, Protocol};
use std::io::{Read, Write};

/// Everything needed to open a connection. Secrets live only in memory.
#[derive(Clone, Default)]
pub struct ConnectParams {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// SFTP private key file.
    pub key_file: String,
    pub passphrase: String,
    /// FTP: passive (true) or active data connections.
    pub passive: bool,
    pub timeout_secs: u64,
}

impl std::fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectParams")
            .field("protocol", &self.protocol)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &if self.password.is_empty() { "" } else { "<hidden>" })
            .field("key_file", &self.key_file)
            .field("passive", &self.passive)
            .finish()
    }
}

impl ConnectParams {
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.timeout_secs.clamp(3, 300))
    }

    pub fn user_or_anonymous(&self) -> &str {
        if self.user.trim().is_empty() {
            "anonymous"
        } else {
            self.user.trim()
        }
    }
}

/// What went wrong. Only [`Error::Net`] is worth retrying automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The connection failed or dropped (timeouts, resets...).
    Net(String),
    /// The server refused the request (no such file, permission...).
    Remote(String),
    /// The user name, password or key was refused.
    Auth(String),
    /// The host key or certificate needs the user's decision.
    Trust(Box<TrustRequest>),
    /// Stopped on purpose (pause / cancel).
    Aborted,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Net(s) | Error::Remote(s) | Error::Auth(s) => f.write_str(s),
            Error::Trust(t) => write!(f, "The server's identity for {}:{} is not trusted yet.", t.host, t.port),
            Error::Aborted => f.write_str("Stopped."),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Net(net_text(&e))
    }
}

/// A readable sentence for a socket error.
pub fn net_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => "The server refused the connection (nothing listens on that port?).".into(),
        TimedOut | WouldBlock => "The server did not answer in time.".into(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => {
            "The connection was closed by the server.".into()
        }
        _ => format!("Network error: {e}"),
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Progress callback: total bytes of the file done so far. Return false to stop.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// A connected remote file system.
pub trait Remote: Send {
    /// The current folder (the login folder right after connecting).
    fn pwd(&mut self) -> Result<String>;
    /// Lists a folder (absolute path).
    fn list(&mut self, path: &str) -> Result<Vec<Entry>>;
    fn mkdir(&mut self, path: &str) -> Result<()>;
    fn rmdir(&mut self, path: &str) -> Result<()>;
    fn delete(&mut self, path: &str) -> Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    /// Size of a file; Ok(None) when it does not exist (or is a folder).
    fn size(&mut self, path: &str) -> Result<Option<u64>>;
    fn mtime(&mut self, path: &str) -> Result<Option<i64>>;
    /// Writes the file into `out`, starting at `offset` (resume).
    /// Returns the bytes transferred in this call.
    fn download(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> Result<u64>;
    /// Reads `input` (already positioned at `offset`) into the file; with
    /// `offset > 0` the data is appended after the first `offset` bytes.
    fn upload(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> Result<u64>;
    /// Unix permissions (SFTP, and FTP servers that know `SITE CHMOD`).
    fn chmod(&mut self, path: &str, mode: u32) -> Result<()>;
    /// A short description: "FTPS (TLS 1.x)", "SFTP (ssh-ed25519)".
    fn describe(&self) -> String;
    /// Keeps the connection alive; errors mean it is gone.
    fn noop(&mut self) -> Result<()>;
    fn close(&mut self);
}

/// Opens and logs in.
pub fn connect(params: &ConnectParams, trust: &Trust) -> Result<Box<dyn Remote>> {
    if params.host.trim().is_empty() {
        return Err(Error::Remote("Enter a host name.".into()));
    }
    match params.protocol {
        Protocol::Sftp => Ok(Box::new(super::sftp::SftpClient::connect(params, trust)?)),
        _ => Ok(Box::new(super::ftp::FtpClient::connect(params, trust)?)),
    }
}

/// Deletes a folder with everything in it.
pub fn remove_tree(r: &mut dyn Remote, path: &str) -> Result<()> {
    for e in r.list(path)? {
        let p = rjoin(path, &e.name);
        if e.is_dir && !e.is_link {
            remove_tree(r, &p)?;
        } else {
            r.delete(&p)?;
        }
    }
    r.rmdir(path)
}

/// Every file below a remote folder: (path relative to `root` with `/`, entry).
/// Folders come before their content, with `is_dir` set.
pub fn walk_remote(r: &mut dyn Remote, root: &str) -> Result<Vec<(String, Entry)>> {
    let mut out = Vec::new();
    let mut stack = vec![String::new()];
    while let Some(rel) = stack.pop() {
        let dir = if rel.is_empty() { root.to_string() } else { rjoin(root, &rel) };
        for e in r.list(&dir)? {
            let child = if rel.is_empty() { e.name.clone() } else { format!("{rel}/{}", e.name) };
            if e.is_dir && !e.is_link {
                stack.push(child.clone());
            }
            out.push((child, e));
        }
    }
    Ok(out)
}
