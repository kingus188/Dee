use crate::config::env_value;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub struct Auth {
    basic: Option<String>,
    peer: Option<String>,
    key: [u8; 32],
}
impl Auth {
    pub(crate) fn new(pass: &str) -> Self {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self {
            peer: None,
            basic: (!pass.is_empty())
                .then(|| format!("Basic {}", STANDARD.encode(format!("demo:{pass}")))),
            key,
        }
    }
    pub fn peers_enabled(&self) -> bool {
        self.basic.is_some() || self.peer.is_some()
    }
    pub fn can_delegate(&self) -> bool {
        self.basic.is_some() || (self.peer.is_some() && env_value("AUTH_DISABLED") != "1")
    }
    pub(crate) fn credential(&self, raw: &[u8]) -> bool {
        [&self.peer, &self.basic]
            .into_iter()
            .flatten()
            .any(|s| bool::from(s.as_bytes().ct_eq(raw)))
    }
    pub(crate) fn sign(&self, expires: i64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("hmac key");
        mac.update(expires.to_string().as_bytes());
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    }

    pub(crate) fn configure_peer(&mut self, token: &str) -> Result<(), &'static str> {
        if !token.is_empty() {
            if token.len() != 43
                || !token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err("PEER_TOKEN 格式无效");
            }
            self.peer = Some(format!("Bearer {token}"));
        }

        Ok(())
    }

    pub(crate) fn basic_enabled(&self) -> bool {
        self.basic.is_some()
    }

    pub(crate) fn accepts_basic(&self, raw: &[u8]) -> bool {
        self.basic
            .as_ref()
            .is_some_and(|expected| bool::from(expected.as_bytes().ct_eq(raw)))
    }

    pub(crate) fn valid_session(&self, expires: i64, token: &str) -> bool {
        expires > Utc::now().timestamp()
            && bool::from(self.sign(expires).as_bytes().ct_eq(token.as_bytes()))
    }
}
