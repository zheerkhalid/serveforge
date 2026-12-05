//! Tests against servers started by hand on this PC (never the internet):
//!
//! * SFTP: `docker run -d --name serveforge-test-sftp -p 127.0.0.1:12222:22
//!   atmoz/sftp sftptest:Inv3nted-Pass:::upload`
//! * FTPS: pyftpdlib with a self-signed certificate, explicit on 127.0.0.1:12121
//!   and implicit on 127.0.0.1:12990, user `ftpstest` / `Inv3nted-Pass`.
//!   Session-reuse tests: servers that refuse data connections whose TLS
//!   session is not resumed (`SSL_session_reused` checked in the data
//!   handler), TLS 1.2 only on 12122 and TLS 1.3 on 12123.
//!   `SF_CONNS` / `SF_PAR_PORT` tune the parallel test.
//!
//! Run with `cargo test --lib ftp::live_tests -- --ignored`.

use super::client::{self, ConnectParams, Error, Remote};
use super::known_hosts::{KeyKind, KnownHosts, Trust};
use super::Protocol;

fn params(protocol: Protocol, port: u16, user: &str) -> ConnectParams {
    ConnectParams {
        protocol,
        host: "127.0.0.1".into(),
        port,
        user: user.into(),
        password: "Inv3nted-Pass".into(),
        passive: true,
        timeout_secs: 15,
        ..ConnectParams::default()
    }
}

/// First connect asks; "trust and remember" works; a changed key is refused.
fn trust_flow(p: &ConnectParams, kind: KeyKind) -> (Box<dyn Remote>, Trust) {
    let dir = super::test_dir("live-kh");
    let mut known = KnownHosts::load(&dir.join("known_hosts.json"));
    let req = match client::connect(p, &Trust { known: known.clone(), once: None }) {
        Err(Error::Trust(r)) => r,
        Err(e) => panic!("expected a trust question, got {e}"),
        Ok(_) => panic!("expected a trust question, got a connection"),
    };
    assert_eq!(req.kind, kind);
    assert!(req.fingerprint.starts_with("SHA256:"));
    assert!(req.previous.is_none());

    // Trust once.
    let once = Trust { known: known.clone(), once: Some(req.fingerprint.clone()) };
    let mut c = client::connect(p, &once).expect("trust once");
    c.close();

    // A different remembered key -> refused with the old key shown.
    known.remember(&p.host, p.port, kind, &req.key_type, "SHA256:not-the-real-key");
    match client::connect(p, &Trust { known: known.clone(), once: None }) {
        Err(Error::Trust(r)) => assert_eq!(r.previous.unwrap().fingerprint, "SHA256:not-the-real-key"),
        Err(e) => panic!("expected a changed-key warning, got {e}"),
        Ok(_) => panic!("a changed key must not connect"),
    }

    // Replace and remember.
    known.remember(&p.host, p.port, kind, &req.key_type, &req.fingerprint);
    known.save().unwrap();
    let trust = Trust { known: KnownHosts::load(&dir.join("known_hosts.json")), once: None };
    let c = client::connect(p, &trust).expect("remembered");
    std::fs::remove_dir_all(&dir).unwrap();
    (c, trust)
}

fn exercise(c: &mut dyn Remote, base: &str, folder: &str) {
    let dir = super::rjoin(base, folder);
    let _ = client::remove_tree(c, &dir);
    c.mkdir(&dir).unwrap();
    let file = format!("{dir}/کوردی data.bin");
    let content: Vec<u8> = (0..1_000_000u32).map(|i| (i * 7 % 253) as u8).collect();
    let mut first = &content[..400_000];
    c.upload(&file, 0, &mut first, &mut |_| true).unwrap();
    assert_eq!(c.size(&file).unwrap(), Some(400_000));
    let mut rest = &content[400_000..];
    c.upload(&file, 400_000, &mut rest, &mut |_| true).unwrap();
    assert_eq!(c.size(&file).unwrap(), Some(1_000_000));
    let names: Vec<String> = c.list(&dir).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, vec!["کوردی data.bin".to_string()]);
    let mut out = Vec::new();
    c.download(&file, 0, &mut out, &mut |_| true).unwrap();
    assert_eq!(out, content);
    let mut tail = Vec::new();
    c.download(&file, 654_321, &mut tail, &mut |_| true).unwrap();
    assert_eq!(tail, &content[654_321..]);
    let renamed = format!("{dir}/renamed.bin");
    c.rename(&file, &renamed).unwrap();
    assert_eq!(c.size(&renamed).unwrap(), Some(1_000_000));
    assert!(c.mtime(&renamed).unwrap().is_some());
    client::remove_tree(c, &dir).unwrap();
    assert!(!c.list(base).unwrap().iter().any(|e| e.name == folder));
}

#[test]
#[ignore = "needs the atmoz/sftp container on 127.0.0.1:12222"]
fn sftp_live() {
    let p = params(Protocol::Sftp, 12222, "sftptest");
    let mut bad = p.clone();
    bad.password = "wrong".into();
    let (mut c, trust) = trust_flow(&p, KeyKind::Ssh);
    assert!(matches!(client::connect(&bad, &trust), Err(Error::Auth(_))));
    assert!(c.describe().starts_with("SFTP"));
    let home = c.pwd().unwrap();
    exercise(c.as_mut(), &format!("{}/upload", home.trim_end_matches('/')), "sf live sftp");
    c.chmod(&format!("{}/upload", home.trim_end_matches('/')), 0o755).unwrap();
    c.close();
}

#[test]
#[ignore = "needs the atmoz/sftp container on 127.0.0.1:12222 with src/ftp/testdata/k_plain.pub and k_enc.pub in /home/sftptest/.ssh/keys"]
fn sftp_ed25519_key_live() {
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ftp/testdata");
    let mut p = params(Protocol::Sftp, 12222, "sftptest");
    p.password.clear();
    let trust = {
        let probe = Trust { known: KnownHosts::load(&super::test_dir("live-kh-key").join("kh.json")), once: None };
        let mut q = p.clone();
        q.key_file = data.join("k_plain").to_string_lossy().to_string();
        match client::connect(&q, &probe) {
            Err(Error::Trust(r)) => Trust { known: probe.known, once: Some(r.fingerprint) },
            Err(e) => panic!("expected a trust question, got {e}"),
            Ok(_) => panic!("expected a trust question"),
        }
    };
    // New-format Ed25519 keys, plain and with a passphrase: no password at all.
    for (file, pass) in [("k_plain", ""), ("k_enc", "Inv3nted-Pass")] {
        let mut q = p.clone();
        q.key_file = data.join(file).to_string_lossy().to_string();
        q.passphrase = pass.into();
        let mut c = client::connect(&q, &trust).unwrap_or_else(|e| panic!("{file}: {e}"));
        let home = c.pwd().unwrap();
        assert!(c.list(&format!("{}/upload", home.trim_end_matches('/'))).is_ok());
        c.close();
    }
    // A wrong passphrase and a new-format RSA key are refused with a plain reason.
    let mut q = p.clone();
    q.key_file = data.join("k_enc").to_string_lossy().to_string();
    q.passphrase = "wrong".into();
    match client::connect(&q, &trust) {
        Err(Error::Auth(m)) => assert!(m.contains("passphrase of the key is not right"), "{m}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a wrong passphrase must not log in"),
    }
    q.key_file = data.join("k_rsa").to_string_lossy().to_string();
    q.passphrase.clear();
    match client::connect(&q, &trust) {
        Err(Error::Auth(m)) => assert!(m.contains("ssh-keygen -p -m PEM"), "{m}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("the RSA key is not registered on the server"),
    }
}

#[test]
#[ignore = "needs the pyftpdlib FTPS server on 127.0.0.1:12121"]
fn ftps_explicit_live() {
    for passive in [true, false] {
        let mut p = params(Protocol::FtpsExplicit, 12121, "ftpstest");
        p.passive = passive;
        let (mut c, _) = trust_flow(&p, KeyKind::Tls);
        assert!(c.describe().contains("explicit"));
        exercise(c.as_mut(), "/", if passive { "sf explicit passive" } else { "sf explicit active" });
        c.close();
    }
}

#[test]
#[ignore = "needs the pyftpdlib FTPS server on 127.0.0.1:12990"]
fn ftps_implicit_live() {
    let p = params(Protocol::FtpsImplicit, 12990, "ftpstest");
    let (mut c, _) = trust_flow(&p, KeyKind::Tls);
    assert!(c.describe().contains("implicit"));
    exercise(c.as_mut(), "/", "sf implicit");
    c.close();
}

/// Trusts the server's certificate once and connects.
fn trusted(p: &ConnectParams) -> Box<dyn Remote> {
    let trust = Trust { known: KnownHosts::load(&super::test_dir("live-kh-once").join("kh.json")), once: None };
    let fp = match client::connect(p, &trust) {
        Err(Error::Trust(r)) => r.fingerprint,
        Err(e) => panic!("expected a trust question, got {e}"),
        Ok(c) => return c,
    };
    client::connect(p, &Trust { known: trust.known, once: Some(fp) }).expect("connect")
}

#[test]
#[ignore = "needs pyftpdlib FTPS servers that require TLS session reuse: TLS 1.2 only on 127.0.0.1:12122, TLS 1.3 on 12123"]
fn ftps_session_reuse_live() {
    // The servers refuse data connections that do not resume the control
    // connection's TLS session (like vsftpd's require_ssl_reuse).
    for port in [12122, 12123] {
        for passive in [true, false] {
            let mut p = params(Protocol::FtpsExplicit, port, "ftpstest");
            p.passive = passive;
            let mut c = trusted(&p);
            let folder = format!("sf reuse {port} {}", if passive { "passive" } else { "active" });
            exercise(c.as_mut(), "/", &folder);
            c.close();
        }
    }
}

#[test]
#[ignore = "needs the pyftpdlib FTPS server on 127.0.0.1:12121"]
fn ftps_parallel_connections_live() {
    // Several connections uploading and downloading at the same time (the
    // transfer queue does this); this used to stall with TLS 1.3.
    let n: usize = std::env::var("SF_CONNS").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let threads: Vec<_> = (0..n)
        .map(|i| {
            std::thread::spawn(move || {
                let port = std::env::var("SF_PAR_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(12121);
                let p = params(Protocol::FtpsExplicit, port, "ftpstest");
                let mut c = trusted(&p);
                let dir = format!("/sf parallel {i} {}", crate::sys::random_token(6));
                let _ = client::remove_tree(c.as_mut(), &dir);
                c.mkdir(&dir).unwrap();
                let content: Vec<u8> = (0..3_000_000u32).map(|n| (n * 13 % 251) as u8).collect();
                for round in 0..4 {
                    let f = format!("{dir}/f{round}.bin");
                    let mut input = &content[..];
                    c.upload(&f, 0, &mut input, &mut |n| { if std::env::var_os("SF_TRACE").is_some() { eprintln!("up {n}"); } true }).unwrap();
                    let mut out = Vec::new();
                    c.download(&f, 0, &mut out, &mut |_| true).unwrap();
                    assert!(out == content, "round {round} of connection {i}");
                    let _ = c.list(&dir).unwrap();
                }
                client::remove_tree(c.as_mut(), &dir).unwrap();
                c.close();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
}
