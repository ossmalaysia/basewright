//! Web Push on the Worker. The core owns subscriptions, claims and retries.
use crate::{mail::Web, Workspace};
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes128Gcm, Nonce,
};
use basewright_core::{
    push::{self, Due, Outcome},
    unix_millis, Connection,
};
use hkdf::Hkdf;
use p256::{
    ecdh::diffie_hellman,
    ecdsa::{signature::Signer, Signature, SigningKey},
    pkcs8::{DecodePrivateKey, EncodePrivateKey},
    PublicKey, SecretKey,
};
use sha2::Sha256;
use std::time::Duration;
use worker::{js_sys, Headers, Method, Request, RequestInit, RequestRedirect};

fn secret() -> Result<SecretKey, &'static str> {
    loop {
        let mut bytes = [0; 32];
        getrandom::getrandom(&mut bytes).map_err(|_| "no random source")?;
        if let Ok(key) = SecretKey::from_slice(&bytes) {
            return Ok(key);
        }
    }
}

pub fn ensure_keys(db: &Connection) -> Result<(), String> {
    if !push::settings().on || push::public_key(db).is_some() {
        return Ok(());
    }
    let key = secret()?;
    let der = key.to_pkcs8_der().map_err(|_| "could not encode the push key")?;
    push::store_keys(db, &key.public_key().to_sec1_bytes(), der.as_bytes())
}

fn encrypt(p256dh: &[u8], auth: &[u8], payload: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut salt = [0; 16];
    getrandom::getrandom(&mut salt).map_err(|_| "no random source")?;
    record(p256dh, auth, payload, &secret()?, &salt)
}

// RFC 8291 §3.4 and RFC 8188, a single final record.
fn record(p256dh: &[u8], auth: &[u8], payload: &[u8], ephemeral: &SecretKey, salt: &[u8; 16]) -> Result<Vec<u8>, &'static str> {
    let browser = PublicKey::from_sec1_bytes(p256dh).map_err(|_| "invalid subscription point")?;
    let shared = diffie_hellman(ephemeral.to_nonzero_scalar(), browser.as_affine());
    let public = ephemeral.public_key().to_sec1_bytes();
    let mut info = b"WebPush: info\0".to_vec();
    info.extend_from_slice(p256dh);
    info.extend_from_slice(&public);
    let mut ikm = [0; 32];
    Hkdf::<Sha256>::new(Some(auth), shared.raw_secret_bytes())
        .expand(&info, &mut ikm)
        .map_err(|_| "push secret")?;
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut key = [0; 16];
    let mut nonce = [0; 12];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut key).map_err(|_| "push key")?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| "push nonce")?;
    let mut plain = payload.to_vec();
    plain.push(2);
    let cipher = Aes128Gcm::new_from_slice(&key).map_err(|_| "push key")?;
    let sealed = cipher
        .encrypt(&Nonce::from(nonce), plain.as_slice())
        .map_err(|_| "push encryption")?;
    let mut body = salt.to_vec();
    body.extend_from_slice(&4096u32.to_be_bytes());
    body.push(public.len() as u8);
    body.extend_from_slice(&public);
    body.extend_from_slice(&sealed);
    Ok(body)
}

fn vapid(key: &SigningKey, public: &str, endpoint: &str) -> String {
    let input = push::signing_input(endpoint, &push::settings().subject, unix_millis() / 1000);
    let sig: Signature = key.sign(input.as_bytes());
    format!("vapid t={}.{}, k={}", input, push::b64url(&sig.to_bytes()), public)
}

fn request(d: &Due, key: &SigningKey, public: &str, local: Option<&str>) -> Result<Request, &'static str> {
    if push::normalize_endpoint(&d.endpoint).as_deref() != Some(d.endpoint.as_str()) {
        return Err("invalid push service");
    }
    let body = encrypt(&d.p256dh, &d.auth, &d.payload)?;
    let headers = Headers::new();
    for (name, value) in push::headers(vapid(key, public, &d.endpoint)) {
        headers.set(name, &value).map_err(|_| "push header")?;
    }
    let url = match local {
        Some(base) => format!("{}/{}", base.trim_end_matches('/'), &d.endpoint[8..]),
        None => d.endpoint.clone(),
    };
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_redirect(RequestRedirect::Manual)
        .with_body(Some(js_sys::Uint8Array::from(body.as_slice()).into()));
    Request::new_with_init(&url, &init).map_err(|_| "push request")
}

impl Workspace {
    pub(super) async fn send_pushes(&self) {
        let start = unix_millis();
        let (due, private, public) = {
            let server = self.server.borrow();
            let Some(s) = server.as_ref() else { return };
            let db = &s.app.db;
            let due = push::due(db, 20);
            if due.is_empty() {
                return;
            }
            (due, push::private_key(db), push::public_key(db))
        };
        let Some(public) = public else { return };
        let key = private.and_then(|bytes| SigningKey::from_pkcs8_der(&bytes).ok());
        let local = self.env.var("BASEWRIGHT_TEST_PUSH_URL").ok().map(|v| v.to_string()).filter(|u| {
            u.strip_prefix("http://127.0.0.1:")
                .is_some_and(|port| port.trim_end_matches('/').parse::<u16>().is_ok())
        });
        for d in due {
            if unix_millis().saturating_sub(start) >= 5_000 {
                break;
            }
            if !self.server.borrow().as_ref().is_some_and(|s| push::claim(&s.app.db, &d)) {
                continue;
            }
            let prepared = key
                .as_ref()
                .ok_or("invalid signing key")
                .and_then(|k| request(&d, k, &public, local.as_deref()));
            let outcome = match prepared {
                Ok(req) => match Web::ask(req, Duration::from_secs(10)).await {
                    Ok(post) => {
                        let body = post.answer.body.unwrap_or_default();
                        push::outcome_of(post.answer.status, &String::from_utf8_lossy(&body))
                    }
                    Err(_) => Outcome::Retry("no answer".into()),
                },
                Err(why) => Outcome::Failed(why.into()),
            };
            if let Some(s) = self.server.borrow().as_ref() {
                push::delivered(&s.app.db, &d, outcome);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{signature::Verifier, VerifyingKey};

    fn decode(s: &str) -> Vec<u8> {
        push::b64url_decode(s).unwrap()
    }

    #[test]
    fn rfc_8291_appendix_a() {
        let sender = SecretKey::from_slice(&decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        let ua = decode("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let salt = decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = record(
            &ua,
            &decode("BTBZMqHH6r4Tts7J_aSIgg"),
            b"When I grow up, I want to be a watermelon",
            &sender,
            &salt,
        )
        .unwrap();
        assert_eq!(
            body,
            decode(concat!(
                "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml",
                "mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT",
                "pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
            ))
        );
    }

    #[test]
    fn vapid_signature_verifies() {
        let key = secret().unwrap();
        let public = key.public_key().to_sec1_bytes();
        let der = key.to_pkcs8_der().unwrap();
        let signer = SigningKey::from_pkcs8_der(der.as_bytes()).unwrap();
        let auth = vapid(&signer, &push::b64url(&public), "https://fcm.googleapis.com/x");
        let token = auth.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap().0;
        let (input, sig) = token.rsplit_once('.').unwrap();
        VerifyingKey::from_sec1_bytes(&public)
            .unwrap()
            .verify(input.as_bytes(), &Signature::from_slice(&decode(sig)).unwrap())
            .unwrap();
    }

    #[test]
    fn rejects_an_invalid_point() {
        assert!(encrypt(&[4; 65], &[0; 16], b"x").is_err());
    }
}
