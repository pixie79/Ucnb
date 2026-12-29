//! Where a hub keeps people's notebooks: a bucket, with a folder for each person. The
//! hub reads and writes it, never a session, so a session (and the Python in it) needs
//! no way into the bucket and cannot reach anyone else's notebooks.
//!
//! The S3 API, called directly: AWS itself, or anything that speaks it (MinIO, R2, a
//! test's stand-in) through `endpoint`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use reqwest::{Method, StatusCode};

use crate::config::HubNotebooks;

pub struct Store {
    cfg: HubNotebooks,
    http: reqwest::Client,
    /// Asked on every call: a role's keys are replaced every few hours.
    keys: SharedCredentialsProvider,
}

/// A name as one piece of an object's key, using only characters that every signer and
/// every store writes the same way: letters, digits, `.` and `-`, with anything else
/// as `_` and its two hex digits. Different names never give the same piece.
fn escape(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' => (b as char).to_string(),
            _ => format!("_{b:02x}"),
        })
        .collect()
}

fn unescape(piece: &str) -> Option<String> {
    let mut bytes = Vec::new();
    let mut rest = piece.bytes();
    while let Some(b) = rest.next() {
        bytes.push(match b {
            b'_' => {
                let hex = [rest.next()?, rest.next()?];
                u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
            }
            _ => b,
        });
    }
    String::from_utf8(bytes).ok()
}

/// The text between each `<tag>` and `</tag>`. Enough for a listing, whose keys are
/// made by `escape` and so hold nothing that XML writes differently.
fn between<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    xml.split(&open)
        .skip(1)
        .filter_map(|after| after.split(&close).next())
        .collect()
}

impl Store {
    pub async fn new(cfg: &HubNotebooks) -> Result<Store> {
        let aws = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Ok(Store {
            cfg: cfg.clone(),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(60))
                .build()?,
            keys: aws
                .credentials_provider()
                .context("no AWS credentials were found")?,
        })
    }

    /// One person's folder, ending in `/`.
    fn folder(&self, user: &str) -> String {
        let prefix = self.cfg.prefix.trim_matches('/');
        match prefix.is_empty() {
            true => format!("{}/", escape(user)),
            false => format!("{prefix}/{}/", escape(user)),
        }
    }

    async fn call(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Result<(StatusCode, String)> {
        let cfg = &self.cfg;
        let mut url: reqwest::Url = match &cfg.endpoint {
            Some(endpoint) => {
                format!("{}/{}/{key}", endpoint.trim_end_matches('/'), cfg.bucket).parse()?
            }
            None => format!(
                "https://{}.s3.{}.amazonaws.com/{key}",
                cfg.bucket, cfg.region
            )
            .parse()?,
        };
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let keys = self
            .keys
            .provide_credentials()
            .await
            .map_err(|e| anyhow!("no AWS credentials were found: {e}"))?;
        let kind = "application/json";
        let req = self
            .http
            .request(method.clone(), url.clone())
            .header("content-type", kind)
            .body(body.clone());
        let res = crate::ai::sign(
            req,
            method.as_str(),
            &url,
            &body,
            &keys,
            &cfg.region,
            "s3",
            kind,
        )?
        .send()
        .await
        .context("cannot reach the notebook store")?;
        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() && status != StatusCode::NOT_FOUND {
            let code = between(&text, "Code")
                .first()
                .copied()
                .unwrap_or("no reason given");
            bail!("the notebook store refused ({status}): {code}");
        }
        Ok((status, text))
    }

    /// The names of this person's notebooks.
    pub async fn list(&self, user: &str) -> Result<Vec<String>> {
        let folder = self.folder(user);
        let mut names = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", folder.as_str())];
            if let Some(token) = &next {
                query.push(("continuation-token", token));
            }
            let (status, xml) = self.call(Method::GET, "", &query, Vec::new()).await?;
            if status == StatusCode::NOT_FOUND {
                bail!("the notebook store has no bucket {:?}", self.cfg.bucket);
            }
            names.extend(
                between(&xml, "Key")
                    .into_iter()
                    .filter_map(|key| unescape(key.strip_prefix(&folder)?))
                    .filter(|name| crate::ipynb::safe_name(name).is_ok()),
            );
            next = between(&xml, "NextContinuationToken")
                .first()
                .map(|t| t.replace("&amp;", "&"));
            if next.is_none() {
                names.sort();
                return Ok(names);
            }
        }
    }

    /// One notebook's bytes, or `None` if this person has none of that name.
    pub async fn get(&self, user: &str, name: &str) -> Result<Option<String>> {
        let key = format!(
            "{}{}",
            self.folder(user),
            escape(crate::ipynb::safe_name(name)?)
        );
        let (status, text) = self.call(Method::GET, &key, &[], Vec::new()).await?;
        Ok((status != StatusCode::NOT_FOUND).then_some(text))
    }

    pub async fn put(&self, user: &str, name: &str, bytes: Vec<u8>) -> Result<()> {
        let key = format!(
            "{}{}",
            self.folder(user),
            escape(crate::ipynb::safe_name(name)?)
        );
        let (status, _) = self.call(Method::PUT, &key, &[], bytes).await?;
        if status == StatusCode::NOT_FOUND {
            bail!("the notebook store has no bucket {:?}", self.cfg.bucket);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_key_pieces_and_come_back() {
        for (name, piece) in [
            ("mark@example.com", "mark_40example.com"),
            ("Sales report.ipynb", "Sales_20report.ipynb"),
            ("a_b/c", "a_5fb_2fc"),
            ("été.ipynb", "_c3_a9t_c3_a9.ipynb"),
        ] {
            assert_eq!(escape(name), piece);
            assert_eq!(unescape(piece).as_deref(), Some(name));
        }
        // Nobody's name can reach into another's folder.
        assert!(!escape("../bob").contains('/') && !escape("..").is_empty());
        assert_eq!(unescape("_4"), None);
        assert_eq!(unescape("_zz"), None);
        assert_eq!(
            between("<a><Key>x/1</Key><b/><Key>x/2</Key></a>", "Key"),
            ["x/1", "x/2"]
        );
    }
}
