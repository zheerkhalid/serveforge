//! Private keys in OpenSSH's own format (`-----BEGIN OPENSSH PRIVATE KEY-----`,
//! what `ssh-keygen` writes by default).
//!
//! libssh2 with Windows CNG cannot read this format and has no Ed25519, so
//! Ed25519 keys are read here (also when protected with a passphrase:
//! bcrypt-pbkdf with aes256-ctr / aes128-ctr, as `ssh-keygen` does) and the
//! login signature is made here, through libssh2's sign callback. RSA keys in
//! the new format get a plain explanation of how to convert them.

use std::ffi::{c_int, c_uchar, c_void};

const MAGIC: &[u8] = b"openssh-key-v1\0";
const BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const END: &str = "-----END OPENSSH PRIVATE KEY-----";

/// A key read from an OpenSSH-format file.
pub enum Key {
    Ed25519 {
        /// The public key in SSH wire format (`string "ssh-ed25519" + string key`).
        public_blob: Vec<u8>,
        signing: ed25519_dalek::SigningKey,
    },
}

impl std::fmt::Debug for Key {
    // Never prints the secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Key::Ed25519 { .. } => f.write_str("Key::Ed25519"),
        }
    }
}

/// Is this file text an OpenSSH-format private key?
pub fn is_openssh_format(text: &str) -> bool {
    text.trim_start().starts_with(BEGIN)
}

struct Reader<'a> {
    b: &'a [u8],
}

impl<'a> Reader<'a> {
    fn u32(&mut self) -> Result<u32, String> {
        if self.b.len() < 4 {
            return Err(damaged());
        }
        let v = u32::from_be_bytes([self.b[0], self.b[1], self.b[2], self.b[3]]);
        self.b = &self.b[4..];
        Ok(v)
    }
    fn string(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        if self.b.len() < n {
            return Err(damaged());
        }
        let (s, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(s)
    }
}

fn damaged() -> String {
    "The key file is damaged or not an OpenSSH private key.".into()
}

fn ssh_string(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s);
}

/// Reads an OpenSSH-format private key. `passphrase` is used when the key is
/// protected.
pub fn parse(text: &str, passphrase: &str) -> Result<Key, String> {
    use base64::Engine;
    let start = text.find(BEGIN).ok_or_else(damaged)? + BEGIN.len();
    let end = text[start..].find(END).ok_or_else(damaged)? + start;
    let b64: String = text[start..end].chars().filter(|c| !c.is_whitespace()).collect();
    let raw = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| damaged())?;
    let body = raw.strip_prefix(MAGIC).ok_or_else(damaged)?;
    let mut r = Reader { b: body };
    let cipher = String::from_utf8_lossy(r.string()?).to_string();
    let kdf = String::from_utf8_lossy(r.string()?).to_string();
    let kdf_options = r.string()?;
    if r.u32()? != 1 {
        return Err("The key file holds several keys; use a file with one key.".into());
    }
    let _public = r.string()?;
    let mut private = r.string()?.to_vec();

    match (cipher.as_str(), kdf.as_str()) {
        ("none", "none") => {}
        ("aes256-ctr" | "aes128-ctr", "bcrypt") => {
            if passphrase.is_empty() {
                return Err("The key is protected by a passphrase. Type it in the passphrase field.".into());
            }
            let mut o = Reader { b: kdf_options };
            let salt = o.string()?;
            let rounds = o.u32()?;
            if rounds == 0 || rounds > 10_000 {
                return Err(damaged());
            }
            let key_len = if cipher == "aes256-ctr" { 32 } else { 16 };
            let mut kiv = vec![0u8; key_len + 16];
            bcrypt_pbkdf::bcrypt_pbkdf(passphrase.as_bytes(), salt, rounds, &mut kiv).map_err(|_| damaged())?;
            use ctr::cipher::{KeyIvInit, StreamCipher};
            let (k, iv) = kiv.split_at(key_len);
            if key_len == 32 {
                ctr::Ctr128BE::<aes::Aes256>::new(k.into(), iv.into()).apply_keystream(&mut private);
            } else {
                ctr::Ctr128BE::<aes::Aes128>::new(k.into(), iv.into()).apply_keystream(&mut private);
            }
        }
        (c, _) => {
            return Err(format!(
                "The key is protected with \"{c}\", which ServeForge cannot read. Change its passphrase with \
                 ssh-keygen -p -f <key> (it then uses aes256-ctr)."
            ))
        }
    }

    let mut p = Reader { b: &private };
    let (c1, c2) = (p.u32()?, p.u32()?);
    if c1 != c2 {
        return Err(if cipher == "none" {
            damaged()
        } else {
            "The passphrase of the key is not right.".into()
        });
    }
    let kind = String::from_utf8_lossy(p.string()?).to_string();
    match kind.as_str() {
        "ssh-ed25519" => {
            let public = p.string()?;
            let secret = p.string()?;
            if public.len() != 32 || secret.len() != 64 {
                return Err(damaged());
            }
            let seed: [u8; 32] = secret[..32].try_into().map_err(|_| damaged())?;
            let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
            if signing.verifying_key().as_bytes() != public {
                return Err(damaged());
            }
            let mut public_blob = Vec::new();
            ssh_string(&mut public_blob, b"ssh-ed25519");
            ssh_string(&mut public_blob, public);
            Ok(Key::Ed25519 { public_blob, signing })
        }
        "ssh-rsa" => Err("This RSA key is in OpenSSH's newer file format, which the SFTP library cannot read. \
             Convert a copy with: ssh-keygen -p -m PEM -f <copy of the key>. Ed25519 keys work as they are."
            .into()),
        other => Err(format!(
            "\"{other}\" keys are not supported for SFTP. Use an Ed25519 key, or an RSA key in PEM format."
        )),
    }
}

/// The signature callback libssh2 calls with the data to sign.
extern "C" fn sign_ed25519(
    _session: *mut c_void,
    sig: *mut *mut c_uchar,
    sig_len: *mut usize,
    data: *const c_uchar,
    data_len: usize,
    abstract_: *mut *mut c_void,
) -> c_int {
    extern "C" {
        fn malloc(size: usize) -> *mut c_void;
    }
    // SAFETY: `abstract_` points at the pointer to the SigningKey passed to
    // libssh2_userauth_publickey below, which outlives the call; `data` is
    // `data_len` bytes owned by libssh2; the signature is allocated with the
    // C allocator that libssh2's default `free` releases.
    unsafe {
        if abstract_.is_null() || (*abstract_).is_null() || data.is_null() {
            return -1;
        }
        use ed25519_dalek::Signer;
        let key = &*(*abstract_ as *const ed25519_dalek::SigningKey);
        let msg = std::slice::from_raw_parts(data, data_len);
        let s = key.sign(msg).to_bytes();
        let buf = malloc(s.len()) as *mut u8;
        if buf.is_null() {
            return -1;
        }
        std::ptr::copy_nonoverlapping(s.as_ptr(), buf, s.len());
        *sig = buf;
        *sig_len = s.len();
    }
    0
}

type SignFn = extern "C" fn(*mut c_void, *mut *mut c_uchar, *mut usize, *const c_uchar, usize, *mut *mut c_void) -> c_int;

extern "C" {
    // In libssh2 (linked through libssh2-sys), not declared by it.
    fn libssh2_userauth_publickey(
        session: *mut c_void,
        username: *const c_uchar,
        pubkeydata: *const c_uchar,
        pubkeydata_len: usize,
        sign_callback: SignFn,
        abstract_: *mut *mut c_void,
    ) -> c_int;
}

/// Logs in with the key. Returns libssh2's error on failure.
pub fn userauth(session: &ssh2::Session, user: &str, key: &Key) -> Result<(), ssh2::Error> {
    let Key::Ed25519 { public_blob, signing } = key;
    let user_c = std::ffi::CString::new(user)
        .map_err(|_| ssh2::Error::new(ssh2::ErrorCode::Session(-34), "The user name contains a zero byte."))?;
    let mut abstract_: *mut c_void = signing as *const _ as *mut c_void;
    let rc = {
        let mut raw = session.raw();
        let raw_ptr = &mut *raw as *mut _ as *mut c_void;
        // SAFETY: a live session (the guard is held for the call); the
        // strings and the key outlive the call.
        unsafe {
            libssh2_userauth_publickey(
                raw_ptr,
                user_c.as_ptr() as *const c_uchar,
                public_blob.as_ptr(),
                public_blob.len(),
                sign_ed25519,
                &mut abstract_,
            )
        }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(ssh2::Error::from_session_error(session, rc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Invented test keys made with ssh-keygen for these tests only (plain
    // Ed25519, Ed25519 with the passphrase "Inv3nted-Pass", RSA in the new format).
    const PLAIN: &str = include_str!("testdata/k_plain");
    const PLAIN_PUB: &str = include_str!("testdata/k_plain.pub");
    const ENCRYPTED: &str = include_str!("testdata/k_enc");
    const ENCRYPTED_PUB: &str = include_str!("testdata/k_enc.pub");
    const RSA_NEW: &str = include_str!("testdata/k_rsa");

    fn pub_blob(line: &str) -> Vec<u8> {
        use base64::Engine;
        let b64 = line.split_whitespace().nth(1).unwrap();
        base64::engine::general_purpose::STANDARD.decode(b64).unwrap()
    }

    #[test]
    fn ed25519_plain_and_encrypted() {
        use ed25519_dalek::{Signer, Verifier};
        for (text, public, pass) in [(PLAIN, PLAIN_PUB, ""), (ENCRYPTED, ENCRYPTED_PUB, "Inv3nted-Pass")] {
            let Key::Ed25519 { public_blob, signing } = parse(text, pass).unwrap();
            assert_eq!(public_blob, pub_blob(public), "the public key matches the .pub file");
            let sig = signing.sign(b"data");
            assert!(signing.verifying_key().verify(b"data", &sig).is_ok());
        }
        assert!(parse(ENCRYPTED, "").unwrap_err().contains("passphrase"));
        assert!(parse(ENCRYPTED, "wrong").unwrap_err().contains("passphrase of the key is not right"));
    }

    #[test]
    fn rsa_in_new_format_explains_conversion() {
        assert!(is_openssh_format(RSA_NEW));
        assert!(parse(RSA_NEW, "").unwrap_err().contains("ssh-keygen -p -m PEM"));
    }

    #[test]
    fn format_detection() {
        assert!(is_openssh_format("  -----BEGIN OPENSSH PRIVATE KEY-----\nabc"));
        assert!(!is_openssh_format("-----BEGIN RSA PRIVATE KEY-----\nabc"));
        assert!(parse("-----BEGIN OPENSSH PRIVATE KEY-----\n!!\n-----END OPENSSH PRIVATE KEY-----", "").is_err());
    }
}
