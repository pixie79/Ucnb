//! External sources: data outside Unity Catalog (S3, HTTPS, SFTP) whose
//! credentials come from a secret store, never from the config file or a
//! notebook. Each source becomes a temporary DuckDB secret limited to its
//! own URL prefix, so SQL just reads `FROM 's3://bucket/file.parquet'`.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use community_databricks_core::ApiClient;
use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::config::{Source, SourceKind};
use crate::sql::{quote_ident, quote_lit};

/// Where a source's credential is kept.
#[derive(Debug, PartialEq)]
pub enum SecretRef {
    /// `env:NAME`
    Env(String),
    /// `aws-sm:<name or ARN>[#field]`
    AwsSm { id: String, field: Option<String> },
    /// `databricks:<workspace>/<scope>/<key>`
    Databricks {
        workspace: String,
        scope: String,
        key: String,
    },
}

impl SecretRef {
    pub fn parse(text: &str) -> Result<Self> {
        let (kind, rest) = text.split_once(':').unwrap_or(("", text));
        let parsed = match kind {
            "env"
                if !rest.is_empty()
                    && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                Some(Self::Env(rest.to_owned()))
            }
            "aws-sm" => {
                let (id, field) = match rest.rsplit_once('#') {
                    Some((id, field)) => (id, Some(field.to_owned())),
                    None => (rest, None),
                };
                (!id.is_empty() && field.as_deref() != Some("")).then(|| Self::AwsSm {
                    id: id.to_owned(),
                    field,
                })
            }
            "databricks" => match rest.split('/').collect::<Vec<_>>()[..] {
                [w, s, k] if ![w, s, k].contains(&"") => Some(Self::Databricks {
                    workspace: w.to_owned(),
                    scope: s.to_owned(),
                    key: k.to_owned(),
                }),
                _ => None,
            },
            _ => None,
        };
        parsed.with_context(|| {
            format!("secret {text:?} must be env:NAME, aws-sm:<name>[#field] or databricks:<workspace>/<scope>/<key>")
        })
    }
}

/// One field of a JSON secret, or the whole value when no field is asked for.
fn pick(value: String, field: Option<&str>) -> Result<String> {
    let Some(field) = field else {
        return Ok(value);
    };
    // No cause attached: a parse error can quote the secret.
    let json: Value = serde_json::from_str(&value)
        .map_err(|_| anyhow!("the secret is not JSON, so it has no fields"))?;
    match &json[field] {
        Value::String(s) => Ok(s.clone()),
        Value::Null => bail!("the secret has no field {field:?}"),
        other => Ok(other.to_string()),
    }
}

/// Read a credential from its store. `workspace_api` gives the signed-in
/// client for a named workspace.
pub async fn fetch(
    secret: &SecretRef,
    workspace_api: impl Fn(&str) -> Result<ApiClient>,
) -> Result<String> {
    match secret {
        SecretRef::Env(name) => {
            // No cause attached: the error for a value that is not text quotes the value.
            std::env::var(name)
                .map_err(|_| anyhow!("environment variable {name} is not set, or is not text"))
        }
        SecretRef::AwsSm { id, field } => {
            // The user's ordinary AWS sign-in: environment, profile or SSO.
            let cfg = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            let out = aws_sdk_secretsmanager::Client::new(&cfg)
                .get_secret_value()
                .secret_id(id)
                .send()
                .await
                .map_err(|e| {
                    anyhow!(
                        "AWS Secrets Manager: {}",
                        aws_sdk_secretsmanager::error::DisplayErrorContext(&e)
                    )
                })?;
            let value = out
                .secret_string()
                .context("that secret has no text value")?
                .to_owned();
            pick(value, field.as_deref())
        }
        SecretRef::Databricks {
            workspace,
            scope,
            key,
        } => {
            let query = [
                ("scope".to_owned(), scope.clone()),
                ("key".to_owned(), key.clone()),
            ];
            let res: Value = workspace_api(workspace)?
                .execute(Method::GET, "/api/2.0/secrets/get", &query, None)
                .await?;
            let bytes = B64.decode(
                res["value"]
                    .as_str()
                    .context("Databricks returned no secret value")?,
            )?;
            String::from_utf8(bytes).context("the Databricks secret is not text")
        }
    }
}

/// S3 keys as stored in a secret. Both the snake_case and the AWS
/// credential-file spellings are accepted.
#[derive(Deserialize)]
struct S3Keys {
    #[serde(alias = "AccessKeyId", alias = "aws_access_key_id")]
    access_key_id: String,
    #[serde(alias = "SecretAccessKey", alias = "aws_secret_access_key")]
    secret_access_key: String,
    #[serde(
        default,
        alias = "SessionToken",
        alias = "Token",
        alias = "aws_session_token"
    )]
    session_token: Option<String>,
}

pub struct Prepared {
    /// The DuckDB extension this kind of source needs.
    pub extension: &'static str,
    pub sql: String,
    /// Values that must never appear in an error message or a log.
    pub sensitive: Vec<String>,
    /// The address prefix the credential is for.
    pub scope: String,
    /// The same credential for ucnb's own partial downloads of archives.
    pub fetch: Option<crate::archive::Cred>,
}

/// The statement that hands DuckDB a source's credential, limited to the
/// source's own URL prefix.
pub fn prepare(name: &str, src: &Source, secret: Option<&str>) -> Result<Prepared> {
    let mut parts: Vec<String> = Vec::new();
    let mut sensitive = Vec::new();
    let mut fetch = None;
    let needs_secret = || secret.with_context(|| format!("source {name} needs a secret"));
    let extension = match src.kind {
        SourceKind::S3 => {
            // No cause attached: a parse error can quote the secret.
            let keys: S3Keys = serde_json::from_str(needs_secret()?).map_err(|_| {
                anyhow!("an S3 secret must be JSON with access_key_id and secret_access_key (and optionally session_token)")
            })?;
            parts.push(format!(
                "TYPE s3, KEY_ID {}, SECRET {}",
                quote_lit(&keys.access_key_id),
                quote_lit(&keys.secret_access_key)
            ));
            fetch = Some(crate::archive::Cred::S3 {
                key: keys.access_key_id.clone(),
                secret: keys.secret_access_key.clone(),
                token: keys.session_token.clone(),
                region: src.region.clone(),
                endpoint: src.endpoint.clone(),
            });
            sensitive.push(keys.secret_access_key);
            if let Some(token) = keys.session_token {
                parts.push(format!("SESSION_TOKEN {}", quote_lit(&token)));
                sensitive.push(token);
            }
            if let Some(region) = &src.region {
                parts.push(format!("REGION {}", quote_lit(region)));
            }
            if let Some(endpoint) = &src.endpoint {
                // An S3-compatible store: address it by path, and without TLS if it says http.
                let (host, tls) = match endpoint.strip_prefix("http://") {
                    Some(host) => (host, false),
                    None => (endpoint.strip_prefix("https://").unwrap_or(endpoint), true),
                };
                parts.push(format!(
                    "ENDPOINT {}, URL_STYLE 'path', USE_SSL {tls}",
                    quote_lit(host)
                ));
            }
            "httpfs"
        }
        SourceKind::Http => {
            let token = needs_secret()?.trim().to_owned();
            parts.push(format!("TYPE http, BEARER_TOKEN {}", quote_lit(&token)));
            fetch = Some(crate::archive::Cred::Bearer(token.clone()));
            sensitive.push(token);
            "httpfs"
        }
        SourceKind::Sftp => {
            let user = src
                .username
                .as_deref()
                .context("an sftp source needs a username")?;
            parts.push(format!("TYPE ssh, USERNAME {}", quote_lit(user)));
            match (&src.key_path, secret) {
                (Some(path), _) => {
                    let path = path.to_str().context("key_path is not valid UTF-8")?;
                    parts.push(format!("KEY_PATH {}", quote_lit(path)));
                }
                (None, Some(password)) => {
                    parts.push(format!("PASSWORD {}", quote_lit(password)));
                    sensitive.push(password.to_owned());
                }
                (None, None) => {
                    bail!("an sftp source needs a key_path or a secret holding the password")
                }
            }
            if let Some(port) = src.port {
                parts.push(format!("PORT {port}"));
            }
            "sshfs"
        }
    };
    parts.push(format!("SCOPE {}", quote_lit(&src.scope)));
    Ok(Prepared {
        extension,
        sql: format!(
            "CREATE OR REPLACE TEMPORARY SECRET {} ({});",
            quote_ident(&format!("src_{name}")),
            parts.join(", ")
        ),
        sensitive,
        scope: src.scope.clone(),
        fetch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(kind: SourceKind, scope: &str) -> Source {
        Source {
            kind,
            scope: scope.into(),
            secret: None,
            region: None,
            endpoint: None,
            username: None,
            port: None,
            key_path: None,
        }
    }

    #[test]
    fn secret_references_parse_strictly() {
        assert_eq!(
            SecretRef::parse("env:REF_TOKEN").unwrap(),
            SecretRef::Env("REF_TOKEN".into())
        );
        assert_eq!(
            SecretRef::parse("aws-sm:arn:aws:secretsmanager:eu-west-2:1:secret:ref/data-AbC#token")
                .unwrap(),
            SecretRef::AwsSm {
                id: "arn:aws:secretsmanager:eu-west-2:1:secret:ref/data-AbC".into(),
                field: Some("token".into())
            }
        );
        assert_eq!(
            SecretRef::parse("aws-sm:ref/data").unwrap(),
            SecretRef::AwsSm {
                id: "ref/data".into(),
                field: None
            }
        );
        assert_eq!(
            SecretRef::parse("databricks:prod/etl/sftp-password").unwrap(),
            SecretRef::Databricks {
                workspace: "prod".into(),
                scope: "etl".into(),
                key: "sftp-password".into()
            }
        );
        for bad in [
            "",
            "plain-text-password",
            "env:",
            "env:A B",
            "aws-sm:",
            "aws-sm:x#",
            "databricks:prod/etl",
            "databricks://k",
            "vault:x",
        ] {
            assert!(SecretRef::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fields_are_picked_from_json_secrets() {
        let json = r#"{"token": "abc", "port": 22}"#.to_owned();
        assert_eq!(pick(json.clone(), None).unwrap(), json);
        assert_eq!(pick(json.clone(), Some("token")).unwrap(), "abc");
        assert_eq!(pick(json.clone(), Some("port")).unwrap(), "22");
        assert!(pick(json, Some("nope")).is_err());
        assert!(pick("not json".into(), Some("token")).is_err());
    }

    #[test]
    fn s3_secret_is_scoped_and_marks_what_is_sensitive() {
        let mut src = source(SourceKind::S3, "s3://ref-bucket/prices/");
        src.region = Some("eu-west-2".into());
        let p = prepare(
            "ref",
            &src,
            Some(r#"{"AccessKeyId": "AKID", "SecretAccessKey": "s3cr'et", "Token": "tok"}"#),
        )
        .unwrap();
        assert_eq!(
            p.sql,
            "CREATE OR REPLACE TEMPORARY SECRET \"src_ref\" (TYPE s3, KEY_ID 'AKID', SECRET 's3cr''et', \
             SESSION_TOKEN 'tok', REGION 'eu-west-2', SCOPE 's3://ref-bucket/prices/');"
        );
        assert_eq!(
            (p.extension, p.sensitive),
            ("httpfs", vec!["s3cr'et".to_owned(), "tok".to_owned()])
        );

        src.endpoint = Some("http://127.0.0.1:9000".into());
        let p = prepare(
            "ref",
            &src,
            Some(r#"{"access_key_id": "a", "secret_access_key": "b"}"#),
        )
        .unwrap();
        assert!(
            p.sql
                .contains("ENDPOINT '127.0.0.1:9000', URL_STYLE 'path', USE_SSL false"),
            "{}",
            p.sql
        );
        for wrong in [
            "just-a-string",
            "\"hunter2-the-secret\"",
            "{\"access_key_id\": \"hunter2-the-secret\"}",
        ] {
            let err = format!("{:#}", prepare("ref", &src, Some(wrong)).err().unwrap());
            assert!(
                !err.contains("hunter2") && !err.contains("just-a-string"),
                "{err}"
            );
        }
        assert!(prepare("ref", &src, None).is_err());
    }

    #[test]
    fn http_and_sftp_secrets() {
        let p = prepare(
            "api",
            &source(SourceKind::Http, "https://api.example.com/"),
            Some(" tok'en\n"),
        )
        .unwrap();
        assert_eq!(
            p.sql,
            "CREATE OR REPLACE TEMPORARY SECRET \"src_api\" (TYPE http, BEARER_TOKEN 'tok''en', SCOPE 'https://api.example.com/');"
        );
        assert_eq!(p.sensitive, ["tok'en"]);

        let mut sftp = source(SourceKind::Sftp, "sshfs://files.example.com");
        sftp.username = Some("etl".into());
        sftp.port = Some(2222);
        let p = prepare("drop", &sftp, Some("pw")).unwrap();
        assert_eq!(
            p.sql,
            "CREATE OR REPLACE TEMPORARY SECRET \"src_drop\" (TYPE ssh, USERNAME 'etl', PASSWORD 'pw', PORT 2222, SCOPE 'sshfs://files.example.com');"
        );
        assert_eq!((p.extension, p.sensitive), ("sshfs", vec!["pw".to_owned()]));
        // A key file needs no secret, and nothing is sensitive.
        sftp.key_path = Some("/home/me/.ssh/id_ed25519".into());
        let p = prepare("drop", &sftp, None).unwrap();
        assert!(p.sql.contains("KEY_PATH '/home/me/.ssh/id_ed25519'") && p.sensitive.is_empty());
        sftp.key_path = None;
        assert!(prepare("drop", &sftp, None).is_err());
    }
}
