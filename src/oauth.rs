//! Browser sign-in: OAuth authorisation code with PKCE, as `databricks
//! auth login` does it. Written against plain endpoints so it can move
//! into the community SDK unchanged.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Databricks' public client for command-line tools. Its registered
/// redirect is fixed, which is why the callback listens on this port.
pub const DEFAULT_CLIENT: &str = "databricks-cli";
pub const REDIRECT_PORT: u16 = 8020;
const REDIRECT: &str = "http://localhost:8020";
const SCOPES: &str = "all-apis offline_access";

/// A sign-in that has been started and is waiting for the browser.
pub struct Pending {
    /// Where to send the user's browser.
    pub url: String,
    pub state: String,
    verifier: String,
    pub token_endpoint: String,
    pub client_id: String,
}

pub struct Tokens {
    pub access: String,
    pub refresh: Option<String>,
    pub expires_at: Instant,
}

fn random() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no OS randomness: {e}"))?;
    Ok(B64URL.encode(bytes))
}

pub fn start(
    authorization_endpoint: &str,
    token_endpoint: &str,
    client_id: &str,
) -> Result<Pending> {
    let (state, verifier) = (random()?, random()?);
    let challenge = B64URL.encode(Sha256::digest(verifier.as_bytes()));
    let url = reqwest::Url::parse_with_params(
        authorization_endpoint,
        [
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", REDIRECT),
            ("scope", SCOPES),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    )
    .context("the workspace's sign-in address is not a URL")?;
    // The browser is sent to one and the code and tokens to the other, so
    // both must be https (or this machine, for tests) and nothing else.
    let web = |u: &reqwest::Url| {
        let local = matches!(u.host_str(), Some("127.0.0.1" | "localhost"));
        u.scheme() == "https" || (u.scheme() == "http" && local)
    };
    if !web(&url) || !reqwest::Url::parse(token_endpoint).is_ok_and(|u| web(&u)) {
        bail!("the workspace's sign-in addresses are not https");
    }
    Ok(Pending {
        url: url.into(),
        state,
        verifier,
        token_endpoint: token_endpoint.to_owned(),
        client_id: client_id.to_owned(),
    })
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

async fn token(endpoint: &str, form: &[(&str, &str)]) -> Result<Tokens> {
    // Never redirected: a redirect would resend the code or refresh token to another address.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()?;
    let res = http
        .post(endpoint)
        .form(form)
        .send()
        .await
        .context("cannot reach the sign-in service")?;
    let status = res.status();
    if !status.is_success() {
        // The body can echo what was sent; the status says enough.
        bail!("the sign-in service refused ({status})");
    }
    let t: TokenResponse = res
        .json()
        .await
        .context("unexpected answer from the sign-in service")?;
    Ok(Tokens {
        access: t.access_token,
        refresh: t.refresh_token,
        expires_at: Instant::now() + Duration::from_secs(t.expires_in.unwrap_or(3600)),
    })
}

/// Swap the code the browser came back with for tokens.
pub async fn exchange(p: &Pending, code: &str) -> Result<Tokens> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", &p.verifier),
        ("client_id", &p.client_id),
        ("redirect_uri", REDIRECT),
    ];
    token(&p.token_endpoint, &form).await
}

pub async fn refresh(endpoint: &str, client_id: &str, refresh: &str) -> Result<Tokens> {
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh),
        ("client_id", client_id),
    ];
    let mut t = token(endpoint, &form).await?;
    // A service that does not rotate refresh tokens sends none back.
    t.refresh.get_or_insert_with(|| refresh.to_owned());
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_builds_a_pkce_request_and_refuses_odd_addresses() {
        let p = start(
            "https://w.test/oidc/v1/authorize",
            "https://w.test/oidc/v1/token",
            DEFAULT_CLIENT,
        )
        .unwrap();
        let url = reqwest::Url::parse(&p.url).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "databricks-cli");
        assert_eq!(q["redirect_uri"], "http://localhost:8020");
        assert_eq!(q["state"], p.state);
        assert_eq!(
            q["code_challenge"],
            B64URL.encode(Sha256::digest(p.verifier.as_bytes()))
        );
        assert!(
            !p.url.contains(&p.verifier),
            "the verifier never goes to the browser"
        );
        let again = start("https://w.test/a", "https://w.test/t", DEFAULT_CLIENT).unwrap();
        assert_ne!(p.state, again.state);
        for bad in [
            "javascript:alert(1)",
            "http://w.test/authorize",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(
                start(bad, "https://w.test/t", DEFAULT_CLIENT).is_err(),
                "{bad}"
            );
        }
        assert!(
            start(
                "http://127.0.0.1:9/authorize",
                "http://127.0.0.1:9/token",
                DEFAULT_CLIENT
            )
            .is_ok()
        );
        // Tokens are never sent over plain HTTP either.
        assert!(
            start(
                "https://w.test/authorize",
                "http://w.test/token",
                DEFAULT_CLIENT
            )
            .is_err()
        );
        assert!(start("https://w.test/authorize", "x", DEFAULT_CLIENT).is_err());
    }
}
