//! Databricks authentication through the community SDK's credential chain
//! (env vars, `~/.databrickscfg` profiles, Databricks CLI login, OAuth M2M,
//! cloud identities). The SDK caches and refreshes OAuth tokens itself; the
//! refresher here only notices a new token and hands it to DuckDB.

use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow};
use community_databricks_core::auth::{CredentialsProvider, DefaultCredentials};
use community_databricks_core::{ApiClient, Config as DbxConfig};

use crate::config::Workspace;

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
    /// Returns the auth type that worked, e.g. `databricks-cli`.
    pub async fn login(&self, token: Option<String>) -> Result<String> {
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
