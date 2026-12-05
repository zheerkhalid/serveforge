//! SFTP over SSH (libssh2 with the Windows CNG crypto backend).
//!
//! The host key is checked against [`Trust`] right after the key exchange,
//! before any password or key is sent.
//!
//! Login: the key file (OpenSSH-format Ed25519 keys through [`super::sshkey`],
//! PEM RSA keys through libssh2), then a running SSH agent when there is no
//! password, then the password.

use super::client::{net_text, ConnectParams, Error, Progress, Remote, Result};
use super::known_hosts::{fingerprint, KeyKind, Trust};
use super::listing::mode_to_perms;
use super::Entry;
use ssh2::{HostKeyType, OpenFlags, OpenType, Session, Sftp};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;

pub struct SftpClient {
    session: Session,
    sftp: Sftp,
    key_type: &'static str,
}

fn key_type_name(t: HostKeyType) -> &'static str {
    match t {
        HostKeyType::Rsa => "ssh-rsa",
        HostKeyType::Dss => "ssh-dss",
        HostKeyType::Ecdsa256 => "ecdsa-sha2-nistp256",
        HostKeyType::Ecdsa384 => "ecdsa-sha2-nistp384",
        HostKeyType::Ecdsa521 => "ecdsa-sha2-nistp521",
        HostKeyType::Ed25519 => "ssh-ed25519",
        HostKeyType::Unknown => "unknown",
    }
}

/// SFTP status codes worth a sentence.
fn sftp_error(e: ssh2::Error, what: &str) -> Error {
    match e.code() {
        ssh2::ErrorCode::SFTP(2) => Error::Remote(format!("{what}: no such file or folder.")),
        ssh2::ErrorCode::SFTP(3) => Error::Remote(format!("{what}: permission denied.")),
        ssh2::ErrorCode::SFTP(4) => Error::Remote(format!("{what}: the server refused (failure).")),
        ssh2::ErrorCode::SFTP(11) => Error::Remote(format!("{what}: it already exists.")),
        ssh2::ErrorCode::SFTP(18) => Error::Remote(format!("{what}: the folder is not empty.")),
        ssh2::ErrorCode::SFTP(n) => Error::Remote(format!("{what}: SFTP error {n}.")),
        // libssh2 session errors: timeouts, socket errors, disconnects.
        ssh2::ErrorCode::Session(-9) => Error::Net("The server did not answer in time.".into()),
        ssh2::ErrorCode::Session(_) => Error::Net(format!("{what}: {}", e.message())),
    }
}

struct Answer<'a>(&'a str);

impl ssh2::KeyboardInteractivePrompt for Answer<'_> {
    fn prompt<'p>(&mut self, _user: &str, _instructions: &str, prompts: &[ssh2::Prompt<'p>]) -> Vec<String> {
        prompts.iter().map(|_| self.0.to_string()).collect()
    }
}

/// Logs in with the key file: OpenSSH-format Ed25519 keys are signed here,
/// other keys (PEM RSA) go to libssh2.
fn key_login(session: &Session, user: &str, params: &ConnectParams) -> std::result::Result<(), String> {
    let path = Path::new(&params.key_file);
    let text = std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&text);
    if super::sshkey::is_openssh_format(&text) {
        let key = super::sshkey::parse(&text, &params.passphrase)?;
        return super::sshkey::userauth(session, user, &key).map_err(|e| e.message().to_string());
    }
    let pass = (!params.passphrase.is_empty()).then_some(params.passphrase.as_str());
    session.userauth_pubkey_file(user, None, path, pass).map_err(|e| {
        if text.contains("PuTTY-User-Key-File") {
            "PuTTY .ppk files cannot be used; export the key in OpenSSH format with PuTTYgen.".to_string()
        } else if text.contains("BEGIN EC PRIVATE KEY") {
            "ECDSA keys are not supported for SFTP; use an Ed25519 or RSA key.".to_string()
        } else {
            e.message().to_string()
        }
    })
}

/// Tries the identities of a running SSH agent (Windows OpenSSH agent or Pageant).
fn agent_login(session: &Session, user: &str) -> std::result::Result<(), String> {
    let mut agent = session.agent().map_err(|e| e.message().to_string())?;
    agent.connect().map_err(|_| "no agent is running".to_string())?;
    agent.list_identities().map_err(|e| e.message().to_string())?;
    let ids = agent.identities().map_err(|e| e.message().to_string())?;
    let mut last = "the agent holds no keys".to_string();
    // At most a few keys: servers count every attempt (MaxAuthTries).
    for id in ids.iter().take(3) {
        match agent.userauth(user, id) {
            Ok(()) => break,
            Err(e) => last = e.message().to_string(),
        }
    }
    let _ = agent.disconnect();
    if session.authenticated() {
        Ok(())
    } else {
        Err(last)
    }
}

impl SftpClient {
    pub fn connect(params: &ConnectParams, trust: &Trust) -> Result<SftpClient> {
        let host = params.host.trim();
        let timeout = params.timeout();
        let addrs: Vec<SocketAddr> = (host, params.port)
            .to_socket_addrs()
            .map_err(|_| Error::Net(format!("The host name \"{host}\" could not be found.")))?
            .collect();
        let mut tcp = None;
        let mut last = None;
        for a in addrs {
            match TcpStream::connect_timeout(&a, timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| match last {
            Some(e) => Error::Net(net_text(&e)),
            None => Error::Net(format!("The host name \"{host}\" could not be found.")),
        })?;
        let mut session = Session::new().map_err(|e| Error::Net(e.message().to_string()))?;
        session.set_timeout(timeout.as_millis() as u32);
        session.set_tcp_stream(tcp);
        session
            .handshake()
            .map_err(|e| Error::Net(format!("The SSH handshake failed: {}", e.message())))?;

        let (key, kt) = session
            .host_key()
            .ok_or_else(|| Error::Net("The server did not send a host key.".into()))?;
        let key_type = key_type_name(kt);
        let fp = fingerprint(key);
        if let Err(req) = trust.verify(host, params.port, KeyKind::Ssh, key_type, &fp) {
            let _ = session.disconnect(None, "host key not trusted", None);
            return Err(Error::Trust(Box::new(req)));
        }

        let user = params.user_or_anonymous();
        let methods = session.auth_methods(user).unwrap_or("password").to_string();
        let mut errors = Vec::new();
        if !params.key_file.is_empty() && methods.contains("publickey") {
            if let Err(e) = key_login(&session, user, params) {
                errors.push(format!("key: {e}"));
            }
        }
        // Keys held by the Windows OpenSSH agent or Pageant (any type, also
        // Ed25519 and new-format RSA), when no password is there to try.
        if !session.authenticated() && params.password.is_empty() && methods.contains("publickey") {
            if let Err(e) = agent_login(&session, user) {
                if params.key_file.is_empty() {
                    errors.push(format!("ssh-agent: {e}"));
                }
            }
        }
        if !session.authenticated() && !params.password.is_empty() && methods.contains("password") {
            if let Err(e) = session.userauth_password(user, &params.password) {
                errors.push(format!("password: {}", e.message()));
            }
        }
        if !session.authenticated() && !params.password.is_empty() && methods.contains("keyboard-interactive") {
            let mut a = Answer(&params.password);
            if let Err(e) = session.userauth_keyboard_interactive(user, &mut a) {
                errors.push(format!("keyboard-interactive: {}", e.message()));
            }
        }
        if !session.authenticated() {
            let detail = if errors.is_empty() {
                format!("the server accepts: {methods}")
            } else {
                errors.join("; ")
            };
            return Err(Error::Auth(format!("The server refused the login ({detail}).")));
        }
        let sftp = session
            .sftp()
            .map_err(|e| Error::Net(format!("The server has no SFTP service: {}", e.message())))?;
        Ok(SftpClient { session, sftp, key_type })
    }
}

impl Remote for SftpClient {
    fn pwd(&mut self) -> Result<String> {
        let p = self.sftp.realpath(Path::new(".")).map_err(|e| sftp_error(e, "Current folder"))?;
        Ok(p.to_string_lossy().replace('\\', "/"))
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let items = self.sftp.readdir(Path::new(path)).map_err(|e| sftp_error(e, path))?;
        let mut out = Vec::with_capacity(items.len());
        for (p, st) in items {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let is_link = st.file_type().is_symlink();
            let is_dir = if is_link {
                self.sftp.stat(&p).map(|s| s.is_dir()).unwrap_or(false)
            } else {
                st.is_dir()
            };
            out.push(Entry {
                name,
                is_dir,
                is_link,
                size: if is_dir { 0 } else { st.size.unwrap_or(0) },
                mtime: st.mtime.map(|t| t as i64),
                perms: st.perm.map(|m| mode_to_perms(m & 0o777)).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.sftp.mkdir(Path::new(path), 0o755).map_err(|e| sftp_error(e, path))
    }

    fn rmdir(&mut self, path: &str) -> Result<()> {
        self.sftp.rmdir(Path::new(path)).map_err(|e| sftp_error(e, path))
    }

    fn delete(&mut self, path: &str) -> Result<()> {
        self.sftp.unlink(Path::new(path)).map_err(|e| sftp_error(e, path))
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.sftp
            .rename(Path::new(from), Path::new(to), None)
            .map_err(|e| sftp_error(e, from))
    }

    fn size(&mut self, path: &str) -> Result<Option<u64>> {
        match self.sftp.stat(Path::new(path)) {
            Ok(st) if st.is_dir() => Ok(None),
            Ok(st) => Ok(Some(st.size.unwrap_or(0))),
            Err(e) if matches!(e.code(), ssh2::ErrorCode::SFTP(2)) => Ok(None),
            Err(e) => Err(sftp_error(e, path)),
        }
    }

    fn mtime(&mut self, path: &str) -> Result<Option<i64>> {
        match self.sftp.stat(Path::new(path)) {
            Ok(st) => Ok(st.mtime.map(|t| t as i64)),
            Err(e) if matches!(e.code(), ssh2::ErrorCode::SFTP(2)) => Ok(None),
            Err(e) => Err(sftp_error(e, path)),
        }
    }

    fn download(&mut self, path: &str, offset: u64, out: &mut dyn Write, progress: Progress) -> Result<u64> {
        let mut f = self.sftp.open(Path::new(path)).map_err(|e| sftp_error(e, path))?;
        if offset > 0 {
            f.seek(SeekFrom::Start(offset))?;
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            let n = match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            out.write_all(&buf[..n]).map_err(|e| Error::Remote(format!("Could not write the local file: {e}")))?;
            done += n as u64;
            if !progress(offset + done) {
                return Err(Error::Aborted);
            }
        }
        Ok(done)
    }

    fn upload(&mut self, path: &str, offset: u64, input: &mut dyn Read, progress: Progress) -> Result<u64> {
        let flags = if offset > 0 {
            OpenFlags::WRITE | OpenFlags::CREATE
        } else {
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
        };
        let mut f = self
            .sftp
            .open_mode(Path::new(path), flags, 0o644, OpenType::File)
            .map_err(|e| sftp_error(e, path))?;
        if offset > 0 {
            f.seek(SeekFrom::Start(offset))?;
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        loop {
            let n = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Error::Remote(format!("Could not read the local file: {e}"))),
            };
            f.write_all(&buf[..n])?;
            done += n as u64;
            if !progress(offset + done) {
                return Err(Error::Aborted);
            }
        }
        f.flush()?;
        f.close().map_err(|e| sftp_error(e, path))?;
        Ok(done)
    }

    fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let st = ssh2::FileStat {
            size: None,
            uid: None,
            gid: None,
            perm: Some(mode & 0o7777),
            atime: None,
            mtime: None,
        };
        self.sftp.setstat(Path::new(path), st).map_err(|e| sftp_error(e, path))
    }

    fn describe(&self) -> String {
        format!("SFTP ({})", self.key_type)
    }

    fn noop(&mut self) -> Result<()> {
        self.sftp
            .realpath(Path::new("."))
            .map(|_| ())
            .map_err(|e| sftp_error(e, "Keep-alive"))
    }

    fn close(&mut self) {
        let _ = self.session.disconnect(None, "bye", None);
    }
}
