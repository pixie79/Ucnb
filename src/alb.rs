//! Who is asking, proved: an AWS Application Load Balancer that has signed a person in
//! passes their details on in a signed token (`x-amzn-oidc-data`). Checking the
//! signature here means the hub need not simply believe a header: a request that did
//! not come through that load balancer names nobody.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use base64::Engine as _;
use serde_json::Value;

use crate::config::HubAlb;

pub const HEADER: &str = "x-amzn-oidc-data";

pub struct Alb {
    cfg: HubAlb,
    http: reqwest::Client,
    /// The load balancer's public keys by id, as fetched: it changes them now and then.
    keys: Mutex<BTreeMap<String, Vec<u8>>>,
}

/// What every public key for this curve starts with when written out in full; the 65
/// bytes of the key itself follow.
const P256_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The key inside a PEM public key file.
fn point(pem: &str) -> Result<Vec<u8>> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .context("the load balancer's key is not PEM")?;
    match der.strip_prefix(&P256_PREFIX) {
        Some(point) if point.len() == 65 => Ok(point.to_vec()),
        _ => bail!("the load balancer's key is not a P-256 public key"),
    }
}

/// One part of the token. The load balancer pads its base64, which the standard for
/// these tokens leaves off: accept both.
fn part(text: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .context("not a token")
}

impl Alb {
    pub fn new(cfg: &HubAlb) -> Result<Alb> {
        Ok(Alb {
            cfg: cfg.clone(),
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(10))
                .build()?,
            keys: Default::default(),
        })
    }

    async fn key(&self, id: &str) -> Result<Vec<u8>> {
        if let Some(key) = self.keys.lock().unwrap().get(id) {
            return Ok(key.clone());
        }
        // The id goes into an address: nothing but what an id is made of.
        if id.is_empty()
            || id.len() > 64
            || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            bail!("not a key id");
        }
        let base = match &self.cfg.keys_url {
            Some(url) => url.trim_end_matches('/').to_owned(),
            None => format!(
                "https://public-keys.auth.elb.{}.amazonaws.com",
                self.cfg.region
            ),
        };
        let res = self
            .http
            .get(format!("{base}/{id}"))
            .send()
            .await
            .context("cannot fetch the load balancer's key")?;
        if !res.status().is_success() {
            bail!("the load balancer has no key {id}");
        }
        let key = point(&res.text().await?)?;
        let mut keys = self.keys.lock().unwrap();
        // A handful are ever in use; anything more is someone making ids up.
        if keys.len() >= 16 {
            keys.clear();
        }
        keys.insert(id.to_owned(), key.clone());
        Ok(key)
    }

    /// The person the load balancer vouches for in this token.
    pub async fn user(&self, token: &str) -> Result<String> {
        let mut parts = token.split('.');
        let (Some(head), Some(body), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("not a token");
        };
        let header: Value = serde_json::from_slice(&part(head)?).context("not a token")?;
        if header["alg"] != "ES256" {
            bail!("the token is not signed the way a load balancer signs");
        }
        // Any load balancer in the region can sign: only this one may vouch here.
        if header["signer"].as_str() != Some(&self.cfg.arn) {
            bail!("the token is from another load balancer");
        }
        let key = self.key(header["kid"].as_str().unwrap_or_default()).await?;
        // Signed as sent, padding and all.
        let signed = &token[..head.len() + 1 + body.len()];
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
            .verify(signed.as_bytes(), &part(signature)?)
            .map_err(|_| anyhow::anyhow!("the token's signature is wrong"))?;
        let claims: Value = serde_json::from_slice(&part(body)?).context("not a token")?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        // The load balancer puts the expiry in the signed header; some tokens carry
        // one among the claims too. There must be one, and none may have passed.
        let mut dated = false;
        for exp in [&header["exp"], &claims["exp"]] {
            // A number, or a number written as text; anything else is no expiry at all.
            let at = match exp {
                Value::Null => continue,
                Value::String(text) => text.parse::<u64>().ok(),
                other => other.as_u64(),
            };
            if at.is_none_or(|at| at <= now) {
                bail!("the token has expired");
            }
            dated = true;
        }
        if !dated {
            bail!("the token has expired");
        }
        match claims[&self.cfg.claim].as_str().map(str::trim) {
            Some(user) if !user.is_empty() && user.len() <= 256 => Ok(user.to_owned()),
            _ => bail!(
                "the token has no {:?}: set claim under [hub.alb] to one it has",
                self.cfg.claim
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_from_its_file_and_padding_is_optional() {
        let mut der = P256_PREFIX.to_vec();
        der.extend([4u8; 65]);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&der);
        let pem = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n{}\n-----END PUBLIC KEY-----\n",
            &b64[..64],
            &b64[64..]
        );
        assert_eq!(point(&pem).unwrap(), [4u8; 65]);
        assert!(point("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----").is_err());
        assert_eq!(part("eyJhIjoxfQ==").unwrap(), part("eyJhIjoxfQ").unwrap());
        assert!(part("not base64!").is_err());
    }
}
