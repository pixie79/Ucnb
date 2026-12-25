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
    /// `lakebase:<workspace>/<endpoint>`: a short-lived Lakebase database
    /// password, asked of the workspace with the user's sign-in.
    Lakebase { workspace: String, endpoint: String },
}

/// How long a short-lived credential is used before a new one is asked for: a Lakebase
/// password and the file addresses of a Delta Sharing share both last about an hour.
pub const RENEW_AFTER: std::time::Duration = std::time::Duration::from_secs(40 * 60);

/// Whether a source is due to be connected again: only those two run out, and only
/// once put in place at all. (A failed renewal leaves `connected` as it was, so it is
/// tried again.)
pub fn renewal_due(
    src: &Source,
    connected: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    let runs_out = src.kind == SourceKind::DeltaSharing
        || src
            .secret
            .as_deref()
            .is_some_and(|s| s.starts_with("lakebase:"));
    runs_out && connected.is_some_and(|at| now.saturating_duration_since(at) > RENEW_AFTER)
}

/// Functions that run SQL handed to them as text; a read-only request may not call them
/// (checked on DuckDB's parse of the statement, so spelling tricks do not matter).
pub const SQL_AS_TEXT: [&str; 6] = [
    "query",
    "query_table",
    "postgres_query",
    "postgres_execute",
    "athena_query",
    "athena_execute",
];

/// In every mode, refuse SQL that would reach a database source other than through
/// its catalog: an attach of the user's own, or the functions that send a database its
/// own SQL, which would go round a source that is not switched to writable. Matched
/// as words anywhere in the statement, so comments in front change nothing and a
/// mention inside a string is refused too.
pub fn check_database_access(statement: &str) -> Result<()> {
    let upper = statement.to_uppercase();
    let has = |word: &str| {
        upper
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == word)
    };
    // In every mode and wherever they appear, so no macro or view can carry them either.
    if [
        "POSTGRES_QUERY",
        "POSTGRES_EXECUTE",
        "ATHENA_QUERY",
        "ATHENA_EXECUTE",
    ]
    .iter()
    .any(|f| upper.contains(f))
    {
        bail!(
            "postgres_query, postgres_execute, athena_query and athena_execute are not available: read or write a database source through its catalog, e.g. orders_db.public.orders"
        );
    }
    // Any PostgreSQL attach of the user's own, named secret or not: DuckDB would pick up
    // a source's stored secret by itself, without the read-only settings.
    let postgres = [
        "POSTGRES",
        "POSTGRESQL",
        "POSTGRES_SCANNER",
        "ICEBERG",
        "ATHENA",
        "REDSHIFT",
    ]
    .iter()
    .any(|w| has(w));
    if has("ATTACH") && (has("SECRET") || postgres) {
        bail!(
            "this ATTACH is not allowed: a database or AWS catalog is added as a source in the config, and is attached for you"
        );
    }
    Ok(())
}

/// `glue://<account id>[:catalog[/sub]][/]` as the warehouse DuckDB attaches.
pub fn glue_warehouse(scope: &str) -> Option<&str> {
    let warehouse = scope.strip_prefix("glue://")?.trim_end_matches('/');
    let (account, catalog) = warehouse.split_once(':').unwrap_or((warehouse, ""));
    (account.len() == 12
        && account.chars().all(|c| c.is_ascii_digit())
        && catalog
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-/".contains(c))
        && (catalog.is_empty() == !warehouse.contains(':')))
    .then_some(warehouse)
}

/// `athena://<region>/<workgroup>[/]` as (region, the path DuckDB attaches).
pub fn athena_target(scope: &str) -> Option<(&str, &str)> {
    let path = scope.trim_end_matches('/');
    let (region, workgroup) = path.strip_prefix("athena://")?.split_once('/')?;
    let plain = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    (plain(region, "-") && plain(workgroup, "-_.")).then_some((region, path))
}

/// `redshift://<host>[:port]/<database>[/]`, the host being a Redshift cluster's or
/// serverless workgroup's own, as (region, the path DuckDB attaches).
pub fn redshift_target(scope: &str) -> Option<(&str, &str)> {
    let path = scope.trim_end_matches('/');
    let (address, database) = path.strip_prefix("redshift://")?.split_once('/')?;
    let (host, port) = address.split_once(':').unwrap_or((address, "5439"));
    let front = host
        .strip_suffix(".redshift.amazonaws.com")
        .or_else(|| host.strip_suffix(".redshift-serverless.amazonaws.com"))?;
    let region = front.rsplit('.').next()?;
    let plain = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || extra.contains(c))
    };
    (front.contains('.')
        && plain(front, "-.")
        && port.parse::<u16>().is_ok()
        && !database.is_empty()
        && database
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)))
    .then_some((region, path))
}

/// `postgres://host[:port]/database[/]` as (host, port, database).
pub fn postgres_address(scope: &str) -> Option<(&str, u16, &str)> {
    let (address, database) = scope.strip_prefix("postgres://")?.split_once('/')?;
    let database = database.trim_end_matches('/');
    let (host, port) = match address.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (address, 5432),
    };
    let plain = |s: &str, extra: &[char]| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
    };
    (plain(host, &['.', '-']) && plain(database, &['_', '-', '$']))
        .then_some((host, port, database))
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
            "lakebase" => rest.split_once('/').and_then(|(workspace, endpoint)| {
                let plain = !endpoint.is_empty()
                    && endpoint
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'));
                (!workspace.is_empty() && plain).then(|| Self::Lakebase {
                    workspace: workspace.to_owned(),
                    endpoint: endpoint.to_owned(),
                })
            }),
            _ => None,
        };
        parsed.with_context(|| {
            format!("secret {text:?} must be env:NAME, aws-sm:<name>[#field], databricks:<workspace>/<scope>/<key> or lakebase:<workspace>/<endpoint>")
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
        SecretRef::Lakebase {
            workspace,
            endpoint,
        } => {
            let body = serde_json::json!({ "endpoint": endpoint })
                .to_string()
                .into_bytes();
            let res: Value = workspace_api(workspace)?
                .execute(
                    Method::POST,
                    "/api/2.0/postgres/credentials",
                    &[],
                    Some(body),
                )
                .await?;
            res["token"]
                .as_str()
                .map(str::to_owned)
                .context("Databricks returned no database credential")
        }
    }
}

/// S3 keys as stored in a secret. Both the snake_case and the AWS
/// credential-file spellings are accepted.
#[derive(Deserialize)]
pub struct S3Keys {
    #[serde(alias = "AccessKeyId", alias = "aws_access_key_id")]
    pub access_key_id: String,
    #[serde(alias = "SecretAccessKey", alias = "aws_secret_access_key")]
    pub secret_access_key: String,
    #[serde(
        default,
        alias = "SessionToken",
        alias = "Token",
        alias = "aws_session_token"
    )]
    pub session_token: Option<String>,
}

pub struct Prepared {
    /// The DuckDB extension this kind of source needs.
    /// Loaded in this order before `sql` runs.
    pub extensions: &'static [&'static str],
    pub sql: String,
    /// Run after `sql` whether it worked or failed: takes away what must not stay.
    pub after: String,
    /// Values that must never appear in an error message or a log.
    pub sensitive: Vec<String>,
    /// The address prefix the credential is for.
    pub scope: String,
    /// The same credential for ucnb's own partial downloads of archives.
    pub fetch: Option<crate::archive::Cred>,
}

/// The statement that hands DuckDB a source's credential, limited to the
/// source's own URL prefix.
#[derive(Deserialize)]
struct IcebergLogin {
    client_id: String,
    client_secret: String,
    #[serde(default)]
    oauth2_server_uri: Option<String>,
    #[serde(default)]
    oauth2_scope: Option<String>,
}

/// `write`: ucnb's write mode is on, so a database source is attached writable.
pub fn prepare(name: &str, src: &Source, secret: Option<&str>, write: bool) -> Result<Prepared> {
    let mut parts: Vec<String> = Vec::new();
    let mut sensitive = Vec::new();
    let mut fetch = None;
    let needs_secret = || secret.with_context(|| format!("source {name} needs a secret"));
    if src.kind == SourceKind::Postgres {
        let (host, port, database) = postgres_address(&src.scope)
            .context("a postgres source needs postgres://host/database")?;
        let user = src
            .username
            .as_deref()
            .context("a postgres source needs a username")?;
        let password = needs_secret()?.to_owned();
        // Lakebase only accepts encrypted connections; elsewhere the server decides.
        let lakebase = src
            .secret
            .as_deref()
            .is_some_and(|s| s.starts_with("lakebase:"));
        // Read-only unless write mode is on: then the server itself is told to refuse
        // writes on this connection, whatever SQL arrives.
        let mut options = Vec::new();
        if !write {
            options.push("options='-c default_transaction_read_only=on'");
        }
        if lakebase {
            options.push("sslmode=require");
        }
        let options = options.join(" ");
        let read_only = if write { "" } else { ", READ_ONLY" };
        let (secret_name, catalog) = (quote_ident(&format!("src_{name}")), quote_ident(name));
        // The password lives in a DuckDB secret, never in the attach text, which DuckDB shows.
        // The secret is dropped once attached, or once attaching failed: left behind, an ATTACH of the user's own would
        // pick it up without the read-only settings, however its address was spelled.
        let sql = format!(
            "CREATE OR REPLACE TEMPORARY SECRET {secret_name} (TYPE postgres, HOST {}, PORT {port}, DATABASE {}, USER {}, PASSWORD {}); \
             DETACH DATABASE IF EXISTS {catalog}; \
             ATTACH {} AS {catalog} (TYPE postgres, SECRET {secret_name}{read_only});",
            quote_lit(host),
            quote_lit(database),
            quote_lit(user),
            quote_lit(&password),
            quote_lit(&options),
        );
        return Ok(Prepared {
            extensions: &["postgres_scanner"],
            sql,
            after: format!("DROP SECRET IF EXISTS {secret_name};"),
            sensitive: vec![password],
            scope: src.scope.clone(),
            fetch: None,
        });
    }
    let extensions: &'static [&'static str] = match src.kind {
        SourceKind::S3 | SourceKind::Glue | SourceKind::Athena | SourceKind::Redshift => {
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
            // Athena and Redshift say where they are in their address.
            let region = athena_target(&src.scope)
                .or_else(|| redshift_target(&src.scope))
                .map(|(region, _)| region)
                .or(src.region.as_deref());
            if let Some(region) = region {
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
            &["httpfs"]
        }
        SourceKind::Http => {
            let token = needs_secret()?.trim().to_owned();
            parts.push(format!("TYPE http, BEARER_TOKEN {}", quote_lit(&token)));
            fetch = Some(crate::archive::Cred::Bearer(token.clone()));
            sensitive.push(token);
            &["httpfs"]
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
            &["sshfs"]
        }
        SourceKind::Iceberg => {
            let text = needs_secret()?.trim();
            // A bearer token, or the client credentials the catalog exchanges for one.
            match serde_json::from_str::<IcebergLogin>(text) {
                Ok(login) => {
                    parts.push(format!(
                        "TYPE iceberg, CLIENT_ID {}, CLIENT_SECRET {}",
                        quote_lit(&login.client_id),
                        quote_lit(&login.client_secret)
                    ));
                    if let Some(uri) = &login.oauth2_server_uri {
                        parts.push(format!("OAUTH2_SERVER_URI {}", quote_lit(uri)));
                    }
                    if let Some(scope) = &login.oauth2_scope {
                        parts.push(format!("OAUTH2_SCOPE {}", quote_lit(scope)));
                    }
                    sensitive.push(login.client_secret);
                }
                Err(_) => {
                    parts.push(format!("TYPE iceberg, TOKEN {}", quote_lit(text)));
                    sensitive.push(text.to_owned());
                }
            }
            &["httpfs", "avro", "iceberg"]
        }
        SourceKind::DeltaSharing => {
            bail!("a delta_sharing source is prepared by asking its server")
        }
        SourceKind::Postgres => unreachable!("handled above"),
    };
    let secret_name = quote_ident(&format!("src_{name}"));
    let catalog = quote_ident(name);
    let read_only = if write { "" } else { ", READ_ONLY" };
    // (extensions, what to attach, its options). None of these secrets has a SCOPE: the keys
    // sign calls to the service and read the tables' files, wherever those are.
    let attach: Option<(&'static [&'static str], &str, String)> = match src.kind {
        SourceKind::Glue => Some((
            &["httpfs", "avro", "iceberg"],
            glue_warehouse(&src.scope).context("a glue source needs glue://<account id>")?,
            format!("TYPE iceberg, ENDPOINT_TYPE 'glue', SECRET {secret_name}{read_only}"),
        )),
        SourceKind::Athena => Some((
            &["httpfs", "athena"],
            athena_target(&src.scope)
                .context("an athena source needs athena://<region>/<workgroup>")?
                .1,
            format!(
                "TYPE athena, SECRET {}{read_only}",
                quote_lit(&format!("src_{name}"))
            ),
        )),
        // No READ_ONLY: Redshift's extension refuses it. What may be changed is decided by
        // the Redshift permissions of these keys, not by ucnb.
        SourceKind::Redshift => Some((
            &["httpfs", "redshift"],
            redshift_target(&src.scope)
                .context("a redshift source needs redshift://<host>/<database>")?
                .1,
            format!(
                "TYPE redshift, SECRET {}",
                quote_lit(&format!("src_{name}"))
            ),
        )),
        // An Iceberg REST catalog hands out its own short-lived access to the tables' files.
        SourceKind::Iceberg => Some((
            extensions,
            src.warehouse
                .as_deref()
                .context("an iceberg source needs a warehouse")?,
            format!(
                "TYPE iceberg, URI {}, SECRET {secret_name}{read_only}",
                quote_lit(src.scope.trim_end_matches('/'))
            ),
        )),
        _ => None,
    };
    if let Some((extensions, target, options)) = attach {
        return Ok(Prepared {
            extensions,
            after: String::new(),
            sql: format!(
                "CREATE OR REPLACE TEMPORARY SECRET {secret_name} ({}); \
                 DETACH DATABASE IF EXISTS {catalog}; \
                 ATTACH {} AS {catalog} ({options});",
                parts.join(", "),
                quote_lit(target),
            ),
            sensitive,
            scope: src.scope.clone(),
            fetch: None,
        });
    }
    parts.push(format!("SCOPE {}", quote_lit(&src.scope)));
    Ok(Prepared {
        extensions,
        after: String::new(),
        sql: format!(
            "CREATE OR REPLACE TEMPORARY SECRET {secret_name} ({});",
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
            write: false,
            warehouse: None,
        }
    }

    #[test]
    fn postgres_is_attached_read_only_with_its_password_in_a_secret() {
        let mut src = source(SourceKind::Postgres, "postgres://db.x.test:5433/orders/");
        src.username = Some("reader".into());
        src.secret = Some("env:PW".into());
        let p = prepare("orders_db", &src, Some("p'w"), false).unwrap();
        assert_eq!(p.extensions, ["postgres_scanner"]);
        assert!(
            p.sql.contains("TYPE postgres, HOST 'db.x.test', PORT 5433, DATABASE 'orders', USER 'reader', PASSWORD 'p''w'"),
            "{}",
            p.sql
        );
        // The attach text carries no password, and the catalog cannot be written to.
        let attach = p.sql.split(';').find(|s| s.contains("ATTACH '")).unwrap();
        assert!(
            attach.contains("default_transaction_read_only=on"),
            "{attach}"
        );
        assert!(
            attach
                .contains("AS \"orders_db\" (TYPE postgres, SECRET \"src_orders_db\", READ_ONLY)")
                && !attach.contains("p'"),
            "{attach}"
        );
        assert_eq!(p.after, "DROP SECRET IF EXISTS \"src_orders_db\";");
        assert_eq!(p.sensitive, ["p'w"]);
        assert!(
            prepare("orders_db", &src, None, false).is_err(),
            "no password, no attach"
        );

        // Write mode: no READ_ONLY, and the server is not told to refuse writes.
        let open = prepare("orders_db", &src, Some("p'w"), true).unwrap();
        assert!(
            open.sql
                .contains("ATTACH '' AS \"orders_db\" (TYPE postgres, SECRET \"src_orders_db\");"),
            "{}",
            open.sql
        );

        // Lakebase insists on TLS.
        src.secret = Some("lakebase:prod/projects/p/branches/b/endpoints/e".into());
        let lake = prepare("lake", &src, Some("token"), false).unwrap();
        assert!(
            lake.sql.contains("sslmode=require' AS \"lake\""),
            "{}",
            lake.sql
        );

        // No other way in, in any mode: not the pass-through functions, not an attach of one's own with the secret.
        for refused in [
            "SELECT * FROM postgres_query('orders_db', 'DELETE FROM orders RETURNING id')",
            "CALL Postgres_Execute('orders_db', 'DROP TABLE orders')",
            "  attach '' AS w (TYPE postgres, secret src_orders_db)",
            "/* note */ ATTACH '' AS w (TYPE postgres, SECRET src_orders_db)",
            "ATTACH '' AS w (TYPE postgres)",
            "ATTACH 'postgresql://db.x.test/orders' AS w",
            "ATTACH 'postgres:dbname=orders' AS w",
            "-- note\nATTACH '' AS w (TYPE postgres, SECRET src_orders_db)",
        ] {
            assert!(check_database_access(refused).is_err(), "{refused}");
        }
        for fine in [
            "SELECT * FROM orders_db.public.orders",
            "SELECT query, subquery(1) FROM log",
            "ATTACH 'local.duckdb' AS scratch",
            "CREATE SECRET mine (TYPE s3, KEY_ID 'a', SECRET 'b')",
        ] {
            assert!(check_database_access(fine).is_ok(), "{fine}");
        }

        // Only a Lakebase password and a Delta Sharing share are renewed, only once in place
        // for a while, and a failed renewal (which leaves the time unchanged) stays due.
        let now = std::time::Instant::now() + RENEW_AFTER * 3;
        let old = now - RENEW_AFTER - std::time::Duration::from_secs(1);
        let mut lakebase = source(SourceKind::Postgres, "postgres://h/d");
        lakebase.secret = Some("lakebase:prod/projects/p".into());
        assert!(renewal_due(&lakebase, Some(old), now));
        assert!(!renewal_due(&lakebase, Some(now - RENEW_AFTER / 2), now));
        assert!(
            !renewal_due(&lakebase, None, now),
            "never connected: left to start-up or a retry by hand"
        );
        let mut plain = source(SourceKind::Postgres, "postgres://h/d");
        plain.secret = Some("env:PW".into());
        assert!(!renewal_due(&plain, Some(old), now));
        let share = source(SourceKind::DeltaSharing, "https://h.test/");
        assert!(renewal_due(&share, Some(old), now));
        assert_eq!(postgres_address("postgres://h/d/"), Some(("h", 5432, "d")));
        assert_eq!(postgres_address("postgres://h:x/d"), None);
        assert!(matches!(
            SecretRef::parse("lakebase:prod/projects/p/branches/b/endpoints/e").unwrap(),
            SecretRef::Lakebase { workspace, endpoint }
                if workspace == "prod" && endpoint == "projects/p/branches/b/endpoints/e"
        ));
        assert!(SecretRef::parse("lakebase:prod/").is_err());
        assert!(SecretRef::parse("lakebase:prod/a b").is_err());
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
            false,
        )
        .unwrap();
        assert_eq!(
            p.sql,
            "CREATE OR REPLACE TEMPORARY SECRET \"src_ref\" (TYPE s3, KEY_ID 'AKID', SECRET 's3cr''et', \
             SESSION_TOKEN 'tok', REGION 'eu-west-2', SCOPE 's3://ref-bucket/prices/');"
        );
        assert_eq!(
            (p.extensions[0], p.sensitive),
            ("httpfs", vec!["s3cr'et".to_owned(), "tok".to_owned()])
        );

        src.endpoint = Some("http://127.0.0.1:9000".into());
        let p = prepare(
            "ref",
            &src,
            Some(r#"{"access_key_id": "a", "secret_access_key": "b"}"#),
            false,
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
            let err = format!(
                "{:#}",
                prepare("ref", &src, Some(wrong), false).err().unwrap()
            );
            assert!(
                !err.contains("hunter2") && !err.contains("just-a-string"),
                "{err}"
            );
        }
        assert!(prepare("ref", &src, None, false).is_err());
    }

    #[test]
    fn glue_is_attached_as_an_iceberg_catalog_with_its_keys_in_a_secret() {
        let mut src = source(SourceKind::Glue, "glue://123456789012:s3tablescatalog/b/");
        src.region = Some("eu-west-1".into());
        let keys = r#"{"access_key_id": "AKID", "secret_access_key": "s3cr'et"}"#;
        let p = prepare("lake", &src, Some(keys), false).unwrap();
        assert_eq!(p.extensions, ["httpfs", "avro", "iceberg"]);
        assert!(
            p.sql.contains("SECRET \"src_lake\" (TYPE s3, KEY_ID 'AKID', SECRET 's3cr''et', REGION 'eu-west-1');")
                && !p.sql.contains("SCOPE"),
            "{}",
            p.sql
        );
        assert!(
            p.sql.contains("ATTACH '123456789012:s3tablescatalog/b' AS \"lake\" (TYPE iceberg, ENDPOINT_TYPE 'glue', SECRET \"src_lake\", READ_ONLY);"),
            "{}",
            p.sql
        );
        assert_eq!(p.sensitive, ["s3cr'et"]);
        let open = prepare("lake", &src, Some(keys), true).unwrap();
        assert!(open.sql.contains("SECRET \"src_lake\");"), "{}", open.sql);
        assert!(
            prepare("lake", &src, None, false).is_err(),
            "no keys, no attach"
        );
        for (scope, ok) in [
            ("glue://123456789012", true),
            ("glue://123456789012:cat", true),
            ("glue://123456789012:", false),
            ("glue://1234", false),
            ("glue://123456789012:a'b", false),
            ("s3://123456789012", false),
        ] {
            assert_eq!(glue_warehouse(scope).is_some(), ok, "{scope}");
        }
    }

    #[test]
    fn athena_and_redshift_are_attached_with_keys_and_their_own_region() {
        let keys =
            r#"{"access_key_id": "AKID", "secret_access_key": "sk", "session_token": "tok"}"#;
        let athena = source(SourceKind::Athena, "athena://eu-west-1/duck-wg/");
        let p = prepare("ath", &athena, Some(keys), false).unwrap();
        assert_eq!(p.extensions, ["httpfs", "athena"]);
        assert!(
            p.sql.contains("SESSION_TOKEN 'tok', REGION 'eu-west-1');") && !p.sql.contains("SCOPE"),
            "{}",
            p.sql
        );
        assert!(
            p.sql.contains("ATTACH 'athena://eu-west-1/duck-wg' AS \"ath\" (TYPE athena, SECRET 'src_ath', READ_ONLY);"),
            "{}",
            p.sql
        );
        let open = prepare("ath", &athena, Some(keys), true).unwrap();
        assert!(open.sql.contains("SECRET 'src_ath');"), "{}", open.sql);

        // Redshift is never READ_ONLY, whichever mode: its extension refuses the option.
        let scope = "redshift://wg.123456789012.eu-north-1.redshift-serverless.amazonaws.com/dev/";
        let redshift = source(SourceKind::Redshift, scope);
        for write in [false, true] {
            let p = prepare("rs", &redshift, Some(keys), write).unwrap();
            assert_eq!(p.extensions, ["httpfs", "redshift"]);
            assert!(
                p.sql.contains("REGION 'eu-north-1');")
                    && p.sql.contains("ATTACH 'redshift://wg.123456789012.eu-north-1.redshift-serverless.amazonaws.com/dev' AS \"rs\" (TYPE redshift, SECRET 'src_rs');"),
                "{}",
                p.sql
            );
        }
        for (scope, ok) in [
            ("athena://eu-west-1/primary", true),
            ("athena://eu-west-1", false),
            ("athena://eu-west-1/a'b", false),
            (
                "redshift://c1.abc123.us-east-1.redshift.amazonaws.com:5439/dev",
                true,
            ),
            (
                "redshift://c1.abc123.us-east-1.redshift.amazonaws.com",
                false,
            ),
            ("redshift://evil.example.com/dev", false),
            ("redshift://redshift.amazonaws.com/dev", false),
            (
                "redshift://c1.abc.us-east-1.redshift.amazonaws.com/d'b",
                false,
            ),
        ] {
            let found = athena_target(scope).or_else(|| redshift_target(scope));
            assert_eq!(found.is_some(), ok, "{scope}");
        }
        // Athena may not be sent its own SQL; Redshift has no other way.
        assert!(
            SQL_AS_TEXT.contains(&"athena_execute") && !SQL_AS_TEXT.contains(&"redshift_query")
        );
        for refused in [
            "CREATE OR REPLACE VIEW v AS SELECT * FROM Athena_Query('ath', 'SELECT 1')",
            "ATTACH 'athena://eu-west-1/wg' AS w (TYPE athena)",
            "ATTACH '' AS w (TYPE redshift, WORKGROUP 'x')",
        ] {
            assert!(check_database_access(refused).is_err(), "{refused}");
        }
        // Called directly, in write mode, it is allowed.
        // Athena is used through its catalog; a comment in front changes nothing.
        for refused in [
            "SELECT * FROM athena_query('ath', 'SELECT 1')",
            "/* Athena's tables */ CREATE MACRO m() AS TABLE SELECT * FROM athena_query('ath', 'DROP TABLE t')",
            "CALL athena_execute('ath', 'CREATE VIEW v AS SELECT 1')",
        ] {
            assert!(check_database_access(refused).is_err(), "{refused}");
        }
        assert!(check_database_access("SELECT 1 AS \"view\" FROM ath.sales.orders").is_ok());
    }

    #[test]
    fn an_iceberg_rest_catalog_is_attached_with_a_token_or_client_credentials() {
        let mut src = source(SourceKind::Iceberg, "https://cat.x.test/api/iceberg/");
        src.warehouse = Some("my_share".into());
        let p = prepare("shared", &src, Some(" tok'en\n"), false).unwrap();
        assert_eq!(p.extensions, ["httpfs", "avro", "iceberg"]);
        assert!(
            p.sql.contains("SECRET \"src_shared\" (TYPE iceberg, TOKEN 'tok''en');")
                && p.sql.contains("ATTACH 'my_share' AS \"shared\" (TYPE iceberg, URI 'https://cat.x.test/api/iceberg', SECRET \"src_shared\", READ_ONLY);"),
            "{}",
            p.sql
        );
        assert_eq!(p.sensitive, ["tok'en"]);
        let login = r#"{"client_id": "id", "client_secret": "s3", "oauth2_server_uri": "https://idp.x.test/token", "oauth2_scope": "all-apis"}"#;
        let p = prepare("shared", &src, Some(login), true).unwrap();
        assert!(
            p.sql.contains("(TYPE iceberg, CLIENT_ID 'id', CLIENT_SECRET 's3', OAUTH2_SERVER_URI 'https://idp.x.test/token', OAUTH2_SCOPE 'all-apis');")
                && p.sql.contains("SECRET \"src_shared\");"),
            "{}",
            p.sql
        );
        assert_eq!(p.sensitive, ["s3"]);
        assert!(prepare("shared", &src, None, false).is_err());
    }

    #[test]
    fn http_and_sftp_secrets() {
        let p = prepare(
            "api",
            &source(SourceKind::Http, "https://api.example.com/"),
            Some(" tok'en\n"),
            false,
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
        let p = prepare("drop", &sftp, Some("pw"), false).unwrap();
        assert_eq!(
            p.sql,
            "CREATE OR REPLACE TEMPORARY SECRET \"src_drop\" (TYPE ssh, USERNAME 'etl', PASSWORD 'pw', PORT 2222, SCOPE 'sshfs://files.example.com');"
        );
        assert_eq!(
            (p.extensions[0], p.sensitive),
            ("sshfs", vec!["pw".to_owned()])
        );
        // A key file needs no secret, and nothing is sensitive.
        sftp.key_path = Some("/home/me/.ssh/id_ed25519".into());
        let p = prepare("drop", &sftp, None, false).unwrap();
        assert!(p.sql.contains("KEY_PATH '/home/me/.ssh/id_ed25519'") && p.sensitive.is_empty());
        sftp.key_path = None;
        assert!(prepare("drop", &sftp, None, false).is_err());
    }
}
