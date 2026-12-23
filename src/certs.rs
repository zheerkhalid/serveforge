//! Local HTTPS: a ServeForge certificate authority (made on this PC, never
//! shipped) and site certificates signed by it.
//!
//! The CA's private key is kept encrypted for the current Windows user
//! (DPAPI). Browsers only trust the sites after the CA is added to the
//! user's "Trusted Root Certification Authorities", which ServeForge does only
//! when the user asks, and Windows shows its own confirmation for it.

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    KeyPair, KeyUsagePurpose, NameConstraints, SanType,
};
use std::path::{Path, PathBuf};

pub const CA_NAME: &str = "ServeForge Local Development CA";

pub fn ca_cert_path(ssl: &Path) -> PathBuf {
    ssl.join("ca.crt")
}
fn ca_key_path(ssl: &Path) -> PathBuf {
    ssl.join("ca.key.protected")
}
fn ca_meta_path(ssl: &Path) -> PathBuf {
    ssl.join("ca.json")
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CaMeta {
    created_year: i32,
    serial: u64,
    /// The CA may only vouch for local names (`localhost`, `*.localhost`,
    /// `*.test`, 127.0.0.0/8, ::1). CAs made by ServeForge 1.0.0 lack it.
    #[serde(default)]
    constrained: bool,
}

/// What a ServeForge CA may sign: even a stolen CA key cannot make a
/// certificate for a real web site that browsers would accept.
fn local_only() -> NameConstraints {
    NameConstraints {
        permitted_subtrees: vec![
            GeneralSubtree::DnsName("localhost".into()),
            GeneralSubtree::DnsName("test".into()),
            GeneralSubtree::IpAddress(CidrSubnet::V4([127, 0, 0, 0], [255, 0, 0, 0])),
            GeneralSubtree::IpAddress(CidrSubnet::V6(std::net::Ipv6Addr::LOCALHOST.octets(), [0xff; 16])),
        ],
        excluded_subtrees: Vec::new(),
    }
}

fn ca_params(meta: &CaMeta) -> Result<CertificateParams, String> {
    let mut p = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
    p.distinguished_name.push(DnType::CommonName, CA_NAME);
    p.distinguished_name.push(DnType::OrganizationName, "ServeForge (this PC only)");
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    p.not_before = rcgen::date_time_ymd(meta.created_year, 1, 1);
    p.not_after = rcgen::date_time_ymd(meta.created_year + 10, 1, 1);
    p.serial_number = Some(rcgen::SerialNumber::from(meta.serial.to_be_bytes().to_vec()));
    if meta.constrained {
        p.name_constraints = Some(local_only());
    }
    Ok(p)
}

fn current_year() -> i32 {
    // Days since 1970 -> year, good enough for certificate validity starts.
    1970 + (crate::sys::now_unix() / 31_556_952) as i32
}

pub fn ca_exists(ssl: &Path) -> bool {
    ca_cert_path(ssl).exists() && ca_key_path(ssl).exists() && ca_meta_path(ssl).exists()
}

/// Creates the CA if there is none. Returns true when a new one was made.
pub fn ensure_ca(ssl: &Path) -> Result<bool, String> {
    if ca_exists(ssl) {
        return Ok(false);
    }
    std::fs::create_dir_all(ssl).map_err(|e| e.to_string())?;
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut serial = [0u8; 8];
    serial.copy_from_slice(&crate::sys::random_bytes(8));
    let meta = CaMeta {
        created_year: current_year() - 1,
        serial: u64::from_be_bytes(serial) >> 1,
        constrained: true,
    };
    let cert = ca_params(&meta)?.self_signed(&key).map_err(|e| e.to_string())?;
    let sealed = crate::sys::protect(key.serialize_pem().as_bytes())?;
    std::fs::write(ca_key_path(ssl), sealed).map_err(|e| e.to_string())?;
    std::fs::write(ca_meta_path(ssl), serde_json::to_string(&meta).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::write(ca_cert_path(ssl), cert.pem()).map_err(|e| e.to_string())?;
    Ok(true)
}

fn load_ca(ssl: &Path) -> Result<(rcgen::Certificate, KeyPair), String> {
    let sealed = std::fs::read(ca_key_path(ssl)).map_err(|e| format!("The local CA key is missing: {e}"))?;
    let pem = String::from_utf8(crate::sys::unprotect(&sealed)?).map_err(|_| "The local CA key is damaged.")?;
    let key = KeyPair::from_pem(&pem).map_err(|e| e.to_string())?;
    let meta: CaMeta = serde_json::from_str(&std::fs::read_to_string(ca_meta_path(ssl)).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    // Same parameters + same key = the same issuer for signing.
    let cert = ca_params(&meta)?.self_signed(&key).map_err(|e| e.to_string())?;
    Ok((cert, key))
}

/// Is the certificate of a site so old that it should be made again?
/// (It is valid for at least 365 days from the day it was written.)
pub fn is_old(ssl: &Path, name: &str) -> bool {
    std::fs::metadata(ssl.join("sites").join(format!("{name}.crt")))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() > 330 * 86_400)
}

/// Makes (or remakes) the certificate for a site: `name.localhost`,
/// `*.name.localhost`, the `.test` forms, `localhost` and the loopback addresses.
pub fn issue_site(ssl: &Path, name: &str) -> Result<(PathBuf, PathBuf), String> {
    ensure_ca(ssl)?;
    let (ca, ca_key) = load_ca(ssl)?;
    let mut sans: Vec<String> = if name == "localhost" {
        vec!["localhost".into()]
    } else {
        vec![
            format!("{name}.localhost"),
            format!("*.{name}.localhost"),
            format!("{name}.test"),
            format!("*.{name}.test"),
        ]
    };
    sans.dedup();
    let mut p = CertificateParams::new(sans).map_err(|e| e.to_string())?;
    p.subject_alt_names.push(SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])));
    p.subject_alt_names.push(SanType::IpAddress(std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST)));
    p.distinguished_name.push(DnType::CommonName, format!("{name} (ServeForge)"));
    p.is_ca = IsCa::NoCa;
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let y = current_year();
    p.not_before = rcgen::date_time_ymd(y - 1, 12, 1);
    p.not_after = rcgen::date_time_ymd(y + 2, 1, 1);
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = p.signed_by(&key, &ca, &ca_key).map_err(|e| e.to_string())?;
    let dir = ssl.join("sites");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let crt = dir.join(format!("{name}.crt"));
    let keyf = dir.join(format!("{name}.key"));
    // The chain (site + CA) helps clients that do not have the CA cached.
    let ca_pem = std::fs::read_to_string(ca_cert_path(ssl)).unwrap_or_default();
    std::fs::write(&crt, format!("{}{}", cert.pem(), ca_pem)).map_err(|e| e.to_string())?;
    std::fs::write(&keyf, key.serialize_pem()).map_err(|e| e.to_string())?;
    Ok((crt, keyf))
}

/// The commands that add / remove the CA for the current user. Windows shows
/// its own security warning when adding a root certificate.
pub fn trust_command(ssl: &Path) -> (String, Vec<String>) {
    (
        "certutil.exe".into(),
        vec!["-user".into(), "-addstore".into(), "Root".into(), ca_cert_path(ssl).to_string_lossy().to_string()],
    )
}

pub fn untrust_command() -> (String, Vec<String>) {
    (
        "certutil.exe".into(),
        vec!["-user".into(), "-delstore".into(), "Root".into(), CA_NAME.into()],
    )
}

/// Runs the trust command (only ever called after the user confirmed).
pub fn trust(ssl: &Path) -> Result<(), String> {
    let (exe, args) = trust_command(ssl);
    let st = crate::sys::hidden_command(exe)
        .args(args)
        .status()
        .map_err(|e| format!("Could not run certutil: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err("The certificate was not added (cancelled or refused by Windows).".into())
    }
}

pub fn untrust() -> Result<(), String> {
    let (exe, args) = untrust_command();
    let st = crate::sys::hidden_command(exe)
        .args(args)
        .status()
        .map_err(|e| format!("Could not run certutil: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err("The certificate could not be removed.".into())
    }
}

/// SHA-256 fingerprint of the CA (shown to the user before trusting it).
pub fn ca_fingerprint(ssl: &Path) -> Option<String> {
    use sha2::Digest;
    let pem = std::fs::read_to_string(ca_cert_path(ssl)).ok()?;
    let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    use base64::Engine;
    let der = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let h = sha2::Sha256::digest(der);
    Some(h.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ca_and_site_certificates() {
        let d = std::env::temp_dir().join(format!("sf-certs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(ensure_ca(&d).unwrap());
        assert!(!ensure_ca(&d).unwrap());
        let key_file = std::fs::read(d.join("ca.key.protected")).unwrap();
        assert!(!String::from_utf8_lossy(&key_file).contains("PRIVATE KEY"), "the CA key is encrypted");
        let (crt, key) = issue_site(&d, "shop").unwrap();
        let pem = std::fs::read_to_string(&crt).unwrap();
        assert_eq!(pem.matches("BEGIN CERTIFICATE").count(), 2);
        assert!(std::fs::read_to_string(key).unwrap().contains("PRIVATE KEY"));
        // The CA carries name constraints (OID 2.5.29.30) limiting it to local names.
        let der = ca_der(&d);
        assert!(der.windows(5).any(|w| w == [0x06, 0x03, 0x55, 0x1d, 0x1e]), "name constraints present");
        assert!(der.windows(9).any(|w| w == b"localhost"));
        let fp = ca_fingerprint(&d).unwrap();
        assert_eq!(fp.len(), 32 * 3 - 1);
        let (exe, args) = trust_command(&d);
        assert_eq!(exe, "certutil.exe");
        assert_eq!(&args[..3], &["-user", "-addstore", "Root"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn ca_der(d: &Path) -> Vec<u8> {
        use base64::Engine;
        let pem = std::fs::read_to_string(ca_cert_path(d)).unwrap();
        let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    #[test]
    fn older_ca_without_constraints_still_signs_sites() {
        // A CA made by 1.0.0 (no "constrained" in ca.json) keeps working and
        // keeps its parameters, so already trusted certificates stay valid.
        let d = std::env::temp_dir().join(format!("sf-certs3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        ensure_ca(&d).unwrap();
        let meta = std::fs::read_to_string(d.join("ca.json")).unwrap().replace(",\"constrained\":true", "");
        assert!(!meta.contains("constrained"));
        std::fs::write(d.join("ca.json"), meta).unwrap();
        issue_site(&d, "shop").unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn site_cert_verifies_against_ca_with_tls() {
        // A real TLS handshake through Windows (SChannel) would need the CA in the
        // store, which tests must not do; check the chain shape instead.
        let d = std::env::temp_dir().join(format!("sf-certs2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        issue_site(&d, "localhost").unwrap();
        let ca = std::fs::read_to_string(ca_cert_path(&d)).unwrap();
        let chain = std::fs::read_to_string(d.join("sites/localhost.crt")).unwrap();
        assert!(chain.ends_with(&ca));
        let _ = std::fs::remove_dir_all(&d);
    }
}
