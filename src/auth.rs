//! Databricks authentication through the community SDK's credential chain
//! (env vars, `~/.databrickscfg` profiles, Databricks CLI login, OAuth M2M,
//! cloud identities). The SDK caches and refreshes OAuth tokens itself; the
//! refresher here only notices a new token and hands it to DuckDB.

use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow, bail};
use community_databricks_core::auth::{
    BrowserLogin, CredentialsProvider, DEFAULT_REDIRECT_URI, DefaultCredentials, OAuthEndpoints,
};
use community_databricks_core::{ApiClient, Config as DbxConfig};

use crate::config::Workspace;

/// Where the browser comes back to: the port in [`DEFAULT_REDIRECT_URI`],
/// which is the redirect Databricks' `databricks-cli` client allows.
pub const REDIRECT_PORT: u16 = 8020;

struct Active {
    kind: String,
    provider: Arc<dyn CredentialsProvider>,
    api: ApiClient,
}

pub struct Auth {
    ws: Workspace,
    http: reqwest::Client,
    active: RwLock<Option<Active>>,
}

impl Auth {
    pub fn new(ws: Workspace) -> Self {
        Self {
            ws,
            http: reqwest::Client::new(),
            active: RwLock::new(None),
        }
    }

    /// Authenticate. `token` (from `--token` or the UI) wins over the chain.
    /// Returns the auth type that worked, e.g. `databricks-cli`. A session
    /// already in place is only replaced once the new one works.
    pub async fn login(&self, token: Option<String>) -> Result<String> {
        self.activate(token).await
    }

    fn browser_config(&self) -> DbxConfig {
        let mut cfg = DbxConfig::with_host(&self.ws.host);
        cfg.client_id = self.ws.oauth_client_id.clone();
        cfg
    }

    /// Start a browser sign-in (the SDK's `external-browser` flow): where
    /// to send the browser, and what to expect back.
    ///
    /// `back` is where the browser returns to when that is not this computer: a hub's
    /// own address, which the workspace's OAuth app must allow.
    pub async fn browser_start(&self, back: Option<&str>) -> Result<BrowserLogin> {
        debug_assert!(DEFAULT_REDIRECT_URI.ends_with(&format!(":{REDIRECT_PORT}")));
        // Never redirected: a redirect from the token endpoint would resend
        // the code or the refresh token to another address.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(60))
            .build()?;
        let cfg = self.browser_config();
        let ends = OAuthEndpoints::discover(&cfg, &http)
            .await
            .context("this workspace did not say where to sign in")?;
        // The SDK checks where the browser is sent; tokens must not travel in clear text either.
        let web = reqwest::Url::parse(&ends.token_endpoint).is_ok_and(|u| {
            let local = matches!(u.host_str(), Some("127.0.0.1" | "localhost"));
            u.scheme() == "https" || (u.scheme() == "http" && local)
        });
        if !web {
            bail!("the workspace's sign-in addresses are not https");
        }
        Ok(match back {
            Some(back) => BrowserLogin::start_with_redirect(&cfg, &http, back).await?,
            None => BrowserLogin::start(&cfg, &http).await?,
        })
    }

    /// Finish a browser sign-in with the code the browser came back with.
    /// The SDK keeps the tokens in memory and refreshes them.
    pub async fn browser_finish(&self, login: BrowserLogin, code: &str) -> Result<()> {
        let creds = login.finish(code).await?;
        let mut cfg = self.browser_config();
        // Said outright, so a DATABRICKS_AUTH_TYPE in the environment cannot veto it.
        cfg.auth_type = Some("external-browser".into());
        let cfg = cfg.resolve().await?;
        let api =
            ApiClient::from_resolved(cfg, DefaultCredentials::new(vec![Box::new(creds.clone())]))?;
        *self
            .active
            .write()
            .map_err(|_| anyhow!("auth lock poisoned"))? = Some(Active {
            kind: "external-browser".to_owned(),
            provider: Arc::new(creds),
            api,
        });
        Ok(())
    }

    async fn activate(&self, token: Option<String>) -> Result<String> {
        let mut cfg = DbxConfig::with_host(&self.ws.host);
        cfg.profile = self.ws.profile.clone();
        if let Some(t) = token {
            cfg = cfg.token(t);
            cfg.auth_type = Some("pat".into());
        }
        let cfg = cfg.resolve().await?;
        let (kind, provider) = DefaultCredentials::default()
            .configure(&cfg, &self.http)
            .await?;
        let api = ApiClient::from_resolved(cfg, DefaultCredentials::default())?;
        *self
            .active
            .write()
            .map_err(|_| anyhow!("auth lock poisoned"))? = Some(Active {
            kind: kind.to_owned(),
            provider,
            api,
        });
        Ok(kind.to_owned())
    }

    fn with<T>(&self, f: impl FnOnce(&Active) -> T) -> Result<T> {
        let guard = self
            .active
            .read()
            .map_err(|_| anyhow!("auth lock poisoned"))?;
        guard.as_ref().map(f).context("not signed in to Databricks")
    }

    pub fn kind(&self) -> Option<String> {
        self.with(|a| a.kind.clone()).ok()
    }

    /// An authenticated REST client for the workspace.
    pub fn api(&self) -> Result<ApiClient> {
        self.with(|a| a.api.clone())
    }

    /// The current bearer token; the SDK refreshes it when it is due.
    pub async fn bearer(&self) -> Result<String> {
        let provider = self.with(|a| Arc::clone(&a.provider))?;
        let headers = provider.headers().await?;
        headers
            .iter()
            .find(|(name, _)| name == reqwest::header::AUTHORIZATION)
            .and_then(|(_, v)| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_owned)
            .context("credentials did not produce a bearer token")
    }
}

/// Apply `token` if it differs from the last one applied. `Ok(true)` means
/// it was applied. `last` only moves on success, so a failure is retried.
pub fn refresh_once(
    token: String,
    last: &mut Option<String>,
    apply: impl FnOnce(&str, bool) -> Result<()>,
) -> Result<bool> {
    if last.as_deref() == Some(token.as_str()) {
        return Ok(false);
    }
    apply(&token, last.is_none())?;
    *last = Some(token);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn applies_once_per_distinct_token_and_retries_failures() {
        let calls = RefCell::new(Vec::new());
        let mut last = None;
        let mut step = |tok: &str, fail: bool| {
            refresh_once(tok.to_owned(), &mut last, |t, first| {
                calls.borrow_mut().push((t.to_owned(), first));
                if fail { Err(anyhow!("boom")) } else { Ok(()) }
            })
        };
        assert!(step("a", true).is_err());
        assert!(step("a", false).unwrap());
        assert!(!step("a", false).unwrap());
        assert!(step("b", false).unwrap());
        assert!(!step("b", false).unwrap());
        assert_eq!(
            *calls.borrow(),
            [
                ("a".to_owned(), true),
                ("a".to_owned(), true),
                ("b".to_owned(), false)
            ]
        );
    }
}
