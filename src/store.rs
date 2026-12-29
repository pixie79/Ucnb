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

/// A bucket, over the S3 API. Keys must hold only letters, digits, `.`, `-`, `_` and
/// `/`: characters every signer and every store writes the same way.
pub struct Bucket {
    bucket: String,
    region: String,
    endpoint: Option<String>,
    http: reqwest::Client,
    /// Asked on every call: a role's keys are replaced every few hours.
    keys: SharedCredentialsProvider,
}

impl Bucket {
    pub async fn new(bucket: &str, region: &str, endpoint: Option<&str>) -> Result<Bucket> {
        let aws = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Ok(Bucket {
            bucket: bucket.to_owned(),
            region: region.to_owned(),
            endpoint: endpoint.map(str::to_owned),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(60))
                .build()?,
            keys: aws
                .credentials_provider()
                .context("no AWS credentials were found")?,
        })
    }

    /// One call. Not found is an answer, not an error; anything else refused is.
    async fn call(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        let mut url: reqwest::Url = match &self.endpoint {
            Some(endpoint) => {
                format!("{}/{}/{key}", endpoint.trim_end_matches('/'), self.bucket).parse()?
            }
            None => format!(
                "https://{}.s3.{}.amazonaws.com/{key}",
                self.bucket, self.region
            )
            .parse()?,
        };
        // `#` or `?` in a key would cut the path short and name another object.
        if url.fragment().is_some() || url.query().is_some() {
            bail!("the key {key:?} cannot be used: it holds # or ?");
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let keys = self
            .keys
            .provide_credentials()
            .await
            .map_err(|e| anyhow!("no AWS credentials were found: {e}"))?;
        let kind = "application/octet-stream";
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
            &self.region,
            "s3",
            kind,
        )?
        .send()
        .await
        .with_context(|| format!("cannot reach the bucket {:?}", self.bucket))?;
        let status = res.status();
        let bytes = res.bytes().await?.to_vec();
        if !status.is_success() && status != StatusCode::NOT_FOUND {
            let text = String::from_utf8_lossy(&bytes);
            let code = between(&text, "Code")
                .first()
                .copied()
                .unwrap_or("no reason given");
            bail!("the bucket {:?} refused ({status}): {code}", self.bucket);
        }
        Ok((status, bytes))
    }

    fn missing(&self) -> anyhow::Error {
        anyhow!("there is no bucket {:?}", self.bucket)
    }

    /// Every key that starts with `prefix`.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut found = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if let Some(token) = &next {
                query.push(("continuation-token", token));
            }
            let (status, xml) = self.call(Method::GET, "", &query, Vec::new()).await?;
            if status == StatusCode::NOT_FOUND {
                return Err(self.missing());
            }
            let xml = String::from_utf8_lossy(&xml);
            found.extend(between(&xml, "Key").into_iter().map(str::to_owned));
            next = between(&xml, "NextContinuationToken")
                .first()
                .map(|t| t.replace("&amp;", "&"));
            if next.is_none() {
                return Ok(found);
            }
        }
    }

    /// An object's bytes, or `None` if there is none of that key.
    pub async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let (status, bytes) = self.call(Method::GET, key, &[], Vec::new()).await?;
        Ok((status != StatusCode::NOT_FOUND).then_some(bytes))
    }

    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let (status, _) = self.call(Method::PUT, key, &[], bytes).await?;
        match status == StatusCode::NOT_FOUND {
            true => Err(self.missing()),
            false => Ok(()),
        }
    }

    /// Gone already is as good as removed.
    pub async fn delete(&self, key: &str) -> Result<()> {
        self.call(Method::DELETE, key, &[], Vec::new())
            .await
            .map(drop)
    }
}

/// A hub's notebooks: a folder in a bucket for each person.
pub struct Store {
    bucket: Bucket,
    prefix: String,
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
        Ok(Store {
            bucket: Bucket::new(&cfg.bucket, &cfg.region, cfg.endpoint.as_deref()).await?,
            prefix: cfg.prefix.trim_matches('/').to_owned(),
        })
    }

    /// One person's folder, ending in `/`.
    fn folder(&self, user: &str) -> String {
        match self.prefix.is_empty() {
            true => format!("{}/", escape(user)),
            false => format!("{}/{}/", self.prefix, escape(user)),
        }
    }

    /// The names of this person's notebooks.
    pub async fn list(&self, user: &str) -> Result<Vec<String>> {
        let folder = self.folder(user);
        let mut names: Vec<String> = self
            .bucket
            .list(&folder)
            .await?
            .iter()
            .filter_map(|key| unescape(key.strip_prefix(&folder)?))
            .filter(|name| crate::ipynb::safe_name(name).is_ok())
            .collect();
        names.sort();
        Ok(names)
    }

    /// One notebook's text, or `None` if this person has none of that name.
    pub async fn get(&self, user: &str, name: &str) -> Result<Option<String>> {
        let key = format!(
            "{}{}",
            self.folder(user),
            escape(crate::ipynb::safe_name(name)?)
        );
        let found = self.bucket.get(&key).await?;
        Ok(found.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    pub async fn put(&self, user: &str, name: &str, bytes: Vec<u8>) -> Result<()> {
        let key = format!(
            "{}{}",
            self.folder(user),
            escape(crate::ipynb::safe_name(name)?)
        );
        self.bucket.put(&key, bytes).await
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
