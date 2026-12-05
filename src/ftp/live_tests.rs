//! Tests against servers started by hand on this PC (never the internet):
//!
//! * SFTP: `docker run -d --name serveforge-test-sftp -p 127.0.0.1:12222:22
//!   atmoz/sftp sftptest:Inv3nted-Pass:::upload`
//! * FTPS: pyftpdlib with a self-signed certificate, explicit on 127.0.0.1:12121
//!   and implicit on 127.0.0.1:12990, user `ftpstest` / `Inv3nted-Pass`.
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
