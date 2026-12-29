//! Mail secrets at rest. The database of a workspace is also in Cloudflare's
//! recovery points, so a sign-in is kept there only encrypted (AES-256-GCM),
//! with a key made from a secret of the Worker, which is not in the database.
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use basewright_core::push::{b64url, b64url_decode};
use sha2::{Digest, Sha256};

const NONCE: usize = 12;

pub struct Key(Aes256Gcm);

impl Key {
    /// From the Worker's own secret; one that is too short to be a key is no key.
    pub fn new(secret: &str) -> Option<Key> {
        let secret = secret.trim_start_matches('\u{feff}').trim();
        if secret.chars().count() < 32 {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(b"basewright mail secrets v1\0");
        hash.update(secret.as_bytes());
        Aes256Gcm::new_from_slice(&hash.finalize()).ok().map(Key)
    }

    /// `place` is where the value is kept: it opens nowhere else.
    pub fn seal(&self, place: &str, text: &str) -> Option<String> {
        let mut nonce = [0u8; NONCE];
        getrandom::getrandom(&mut nonce).ok()?;
        let sealed = self.0.encrypt(Nonce::from_slice(&nonce), Payload { msg: text.as_bytes(), aad: place.as_bytes() }).ok()?;
        Some(format!("v1.{}", b64url(&[&nonce[..], &sealed].concat())))
    }

    pub fn open(&self, place: &str, sealed: &str) -> Option<String> {
        let bytes = b64url_decode(sealed.strip_prefix("v1.")?)?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE)?;
        let text = self.0.decrypt(Nonce::from_slice(nonce), Payload { msg: sealed, aad: place.as_bytes() }).ok()?;
        String::from_utf8(text).ok()
    }
}

#[test]
fn a_secret_opens_only_with_its_key_and_in_its_place() {
    let key = |c: &str| Key::new(&c.repeat(32)).unwrap();
    let sealed = key("a").seal("Mail/signin", "refresh token").unwrap();
    assert!(!sealed.contains("refresh"));
    assert_ne!(sealed, key("a").seal("Mail/signin", "refresh token").unwrap());
    assert_eq!(key("a").open("Mail/signin", &sealed).as_deref(), Some("refresh token"));
    assert_eq!(key("b").open("Mail/signin", &sealed), None);
    assert_eq!(key("a").open("Other/signin", &sealed), None);
    for bad in ["", "v1.", "v1.AAAA", "refresh token"] {
        assert_eq!(key("a").open("Mail/signin", bad), None);
    }
    assert!(Key::new("short").is_none());
}
