//! A Delta Sharing client: enough of the open protocol to list a share's
//! tables and ask for each table's files, which DuckDB then reads as Parquet.
//!
//! The sharing server answers a table query with short-lived, pre-signed
//! addresses of Parquet files. ucnb turns them into views in a catalog named
//! after the source, and asks again before the addresses run out.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::config::Source;
use crate::sources::Prepared;
use crate::sql::{quote_ident, quote_lit};

// shortcut: a table of more files than this is left out, since its view would be one huge
// statement; read such a table as Iceberg, or raise this once a real share needs it.
const MAX_FILES: usize = 2000;
const PAGE: usize = 500;
/// The most of one reply that is read: 2,000 files with their addresses fit several times over.
const MAX_REPLY: usize = 32 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct SharedTable {
    pub schema: String,
    pub name: String,
    /// Each file's address and the values of the partition columns, which are not in the file.
    pub files: Vec<File>,
    /// DuckDB types of the partition columns.
    pub partitions: BTreeMap<String, String>,
    /// The table's declared columns of plain types, in order, as (name, DuckDB type): a column
    /// added since the files were written is in no file, and reads as NULL.
    pub columns: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Listed {
    #[serde(default)]
    items: Vec<Item>,
    #[serde(default, rename = "nextPageToken")]
    next: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    name: String,
    schema: String,
}

/// A plain Delta type as DuckDB spells it; `None` for nested or unknown types.
fn duck_type(delta: &Value) -> Option<String> {
    Some(match delta.as_str()? {
        "string" => "VARCHAR".into(),
        "binary" => "BLOB".into(),
        "long" => "BIGINT".into(),
        "integer" => "INTEGER".into(),
        "short" => "SMALLINT".into(),
        "byte" => "TINYINT".into(),
        "double" => "DOUBLE".into(),
        "float" => "FLOAT".into(),
        "boolean" => "BOOLEAN".into(),
        "date" => "DATE".into(),
        "timestamp" => "TIMESTAMPTZ".into(),
        "timestamp_ntz" => "TIMESTAMP".into(),
        d if d.starts_with("decimal(")
            && d.ends_with(')')
            && d[8..d.len() - 1]
                .chars()
                .all(|c| c.is_ascii_digit() || c == ',') =>
        {
            d.to_uppercase()
        }
        _ => return None,
    })
}

fn url(endpoint: &str, segments: &[&str]) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(endpoint).context("the sharing server's address")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("the sharing server's address cannot have a path"))?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

/// The body of a reply, read up to a limit; `Ok(None)` when it is larger. An error says what
/// the server said, cut short and with the token taken out in case the server repeats it.
async fn body(mut reply: reqwest::Response, what: &str, token: &str) -> Result<Option<String>> {
    let status = reply.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await? {
        if bytes.len() + chunk.len() > MAX_REPLY {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    if !status.is_success() {
        let said: String = crate::sql::scrub(&text, token).chars().take(200).collect();
        bail!("the sharing server refused {what} ({status}): {said}");
    }
    Ok(Some(text.into_owned()))
}

/// A file's address and the values of its partition columns.
type File = (String, BTreeMap<String, Option<String>>);
/// A table's files, the DuckDB types of its partition columns and its declared plain columns;
/// or why it cannot be read.
type Readable =
    std::result::Result<(Vec<File>, BTreeMap<String, String>, Vec<(String, String)>), String>;

/// One table's files, from the lines of a query reply.
fn files(reply: &str, local_ok: bool) -> Result<Readable> {
    let mut found = Vec::new();
    let mut partitions = BTreeMap::new();
    let mut columns = Vec::new();
    for line in reply.lines().filter(|l| !l.trim().is_empty()) {
        let line: Value = serde_json::from_str(line).context("a line of the server's reply")?;
        if let Some(needs) = line["protocol"]["minReaderVersion"].as_i64()
            && needs > 1
        {
            return Ok(Err(format!(
                "it needs Delta reader version {needs} (deletion vectors or column mapping)"
            )));
        }
        if let Some(meta) = line.get("metaData") {
            let schema: Value = serde_json::from_str(meta["schemaString"].as_str().unwrap_or("{}"))
                .unwrap_or_default();
            let fields = schema["fields"].as_array().into_iter().flatten();
            columns = fields
                .filter_map(|f| Some((f["name"].as_str()?.to_owned(), duck_type(&f["type"])?)))
                .collect();
            for column in meta["partitionColumns"].as_array().into_iter().flatten() {
                let Some(column) = column.as_str() else {
                    continue;
                };
                let kind = columns
                    .iter()
                    .find(|(name, _)| name == column)
                    .map_or_else(|| "VARCHAR".into(), |(_, kind)| kind.clone());
                partitions.insert(column.to_owned(), kind);
            }
        }
        if let Some(file) = line.get("file") {
            let address = file["url"].as_str().context("a file without an address")?;
            // A sharing server must not be able to point ucnb at local files; only a test
            // build talking to a server on this machine may.
            if !address.starts_with("https://") && !local_ok {
                bail!("the sharing server named a file that is not an https address");
            }
            let values = file["partitionValues"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.as_str().map(str::to_owned)))
                .collect();
            if found.len() == MAX_FILES {
                return Ok(Err(format!("it has more than {MAX_FILES} files")));
            }
            found.push((address.to_owned(), values));
        }
    }
    Ok(if found.is_empty() && columns.is_empty() {
        Err("it has no files and no plain columns to show".into())
    } else {
        Ok((found, partitions, columns))
    })
}

/// Every table of `share` with its files, and the tables left out with the reason.
pub async fn tables(
    endpoint: &str,
    share: &str,
    token: &str,
) -> Result<(Vec<SharedTable>, Vec<String>)> {
    // A server that accepts a connection and then says nothing must not hold up start-up, or
    // the refresher that also renews other sources.
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    // Never in a release build, whatever the config says.
    let local_ok = cfg!(debug_assertions)
        && reqwest::Url::parse(endpoint).is_ok_and(|u| {
            u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost"))
        });
    let mut listed = Vec::new();
    let mut page: Option<String> = None;
    let mut seen = std::collections::BTreeSet::new();
    loop {
        let mut at = url(endpoint, &["shares", share, "all-tables"])?;
        at.query_pairs_mut()
            .append_pair("maxResults", &PAGE.to_string());
        if let Some(token) = &page {
            at.query_pairs_mut().append_pair("pageToken", token);
        }
        let reply = http.get(at).bearer_auth(token).send().await?;
        let text = body(reply, "the list of tables", token)
            .await?
            .context("the server's list of tables is too large")?;
        let part: Listed = serde_json::from_str(&text).context("the server's list of tables")?;
        listed.extend(part.items);
        match part.next.filter(|t| !t.is_empty()) {
            // A server that keeps handing back the same page would never finish.
            Some(next) if !seen.insert(next.clone()) => {
                bail!("the sharing server's list of tables repeats itself")
            }
            Some(next) => page = Some(next),
            None => break,
        }
    }
    let (mut found, mut skipped) = (Vec::new(), Vec::new());
    for item in listed {
        let at = url(
            endpoint,
            &[
                "shares",
                share,
                "schemas",
                &item.schema,
                "tables",
                &item.name,
                "query",
            ],
        )?;
        let reply = http
            .post(at)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .header("delta-sharing-capabilities", "responseformat=parquet")
            .body("{}")
            .send()
            .await?;
        let what = format!("{}.{}", item.schema, item.name);
        // A server may refuse one table (a kind it does not serve this way) while the rest
        // are fine; only a refusal of who we are stops everything.
        let status = reply.status();
        if status.is_client_error() && !matches!(status.as_u16(), 401 | 403) {
            let why = match body(reply, &what, token).await {
                Err(e) => e.to_string(),
                Ok(_) => status.to_string(),
            };
            skipped.push(format!("{what}: {why}"));
            continue;
        }
        let readable = match body(reply, &what, token).await? {
            Some(text) => files(&text, local_ok)?,
            None => Err(format!("its file list is larger than {MAX_REPLY} bytes")),
        };
        match readable {
            Ok((files, partitions, columns)) => found.push(SharedTable {
                schema: item.schema,
                name: item.name,
                files,
                partitions,
                columns,
            }),
            Err(why) => skipped.push(format!("{what}: {why}")),
        }
    }
    Ok((found, skipped))
}

/// The statements that show `tables` as views in a catalog called `catalog`, and drop the
/// views in `existing` (schema, view) of tables that are no longer there to read.
pub fn views_sql(catalog: &str, tables: &[SharedTable], existing: &[(String, String)]) -> String {
    let catalog = quote_ident(catalog);
    // Views are replaced in place, so a query running during a refresh keeps working.
    let mut sql = format!("ATTACH IF NOT EXISTS ':memory:' AS {catalog};\n");
    for t in tables {
        let schema = format!("{catalog}.{}", quote_ident(&t.schema));
        // Files that share their partition values are read together.
        let mut groups: BTreeMap<&BTreeMap<String, Option<String>>, Vec<&str>> = BTreeMap::new();
        for (address, values) in &t.files {
            groups.entry(values).or_default().push(address);
        }
        // First the declared columns, with no rows: they fix the order, and a column that is
        // in no file yet still exists, as NULL.
        let mut parts = Vec::new();
        if !t.columns.is_empty() {
            let declared: Vec<String> = t
                .columns
                .iter()
                .map(|(column, kind)| format!("CAST(NULL AS {kind}) AS {}", quote_ident(column)))
                .collect();
            parts.push(format!("SELECT {} WHERE false", declared.join(", ")));
        }
        parts.extend(groups.iter().map(|(values, addresses)| {
            let list: Vec<String> = addresses.iter().map(|a| quote_lit(a)).collect();
            let extra: String = t
                .partitions
                .iter()
                .map(|(column, kind)| {
                    let value = match values.get(column).and_then(Option::as_deref) {
                        Some(v) => quote_lit(v),
                        None => "NULL".into(),
                    };
                    format!(", CAST({value} AS {kind}) AS {}", quote_ident(column))
                })
                .collect();
            // Partition values come from the server, never from a folder name in the address.
            format!(
                "SELECT *{extra} FROM read_parquet([{}], union_by_name = true, hive_partitioning = false)",
                list.join(", ")
            )
        }));
        sql.push_str(&format!(
            "CREATE SCHEMA IF NOT EXISTS {schema};\nCREATE OR REPLACE VIEW {schema}.{} AS {};\n",
            quote_ident(&t.name),
            parts.join(" UNION ALL BY NAME ")
        ));
    }
    for (schema, view) in existing {
        if !tables
            .iter()
            .any(|t| t.schema == *schema && t.name == *view)
        {
            sql.push_str(&format!(
                "DROP VIEW IF EXISTS {catalog}.{}.{};\n",
                quote_ident(schema),
                quote_ident(view)
            ));
        }
    }
    sql
}

/// Ask the sharing server for the share's tables and prepare their views.
pub async fn prepare(
    name: &str,
    src: &Source,
    token: Option<&str>,
    existing: &[(String, String)],
) -> Result<Prepared> {
    let token = token
        .with_context(|| format!("source {name} needs a secret"))?
        .trim();
    let share = src
        .warehouse
        .as_deref()
        .with_context(|| format!("source {name} needs a share"))?;
    // Nothing the server sent may carry the token into an error, however it failed to parse.
    let (tables, skipped) = tables(&src.scope, share, token)
        .await
        .map_err(|e| anyhow!("{}", crate::sql::scrub(&format!("{e:#}"), token)))?;
    for why in &skipped {
        tracing::warn!("source {name}: left out {}", crate::sql::scrub(why, token));
    }
    // httpfs only when a file is fetched over https (a test's server names local files).
    let remote = tables
        .iter()
        .any(|t| t.files.iter().any(|(a, _)| a.starts_with("https://")));
    Ok(Prepared {
        extensions: if remote { &["httpfs"] } else { &[] },
        sql: views_sql(name, &tables, existing),
        after: String::new(),
        sensitive: vec![token.to_owned()],
        scope: src.scope.clone(),
        fetch: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_reply_becomes_files_with_typed_partitions() {
        let reply = r#"{"protocol":{"minReaderVersion":1}}
{"metaData":{"id":"x","format":{"provider":"parquet"},"schemaString":"{\"type\":\"struct\",\"fields\":[{\"name\":\"stake\",\"type\":\"decimal(12,2)\"},{\"name\":\"tags\",\"type\":{\"type\":\"array\"}},{\"name\":\"day\",\"type\":\"date\"},{\"name\":\"shop\",\"type\":\"integer\"}]}","partitionColumns":["day","shop"]}}
{"file":{"url":"https://store.test/day=2026-12-24/shop=7/a.parquet?sig=1","id":"a","partitionValues":{"day":"2026-12-24","shop":"7"},"size":10}}
{"file":{"url":"https://store.test/b.parquet?sig=2","id":"b","partitionValues":{"day":"2026-12-24","shop":"7"},"size":10}}
{"file":{"url":"https://store.test/c.parquet?sig=3","id":"c","partitionValues":{"day":null,"shop":"8"},"size":10}}
"#;
        let (files, partitions, columns) = super::files(reply, false).unwrap().unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(partitions["day"], "DATE");
        assert_eq!(partitions["shop"], "INTEGER");
        // The nested column is left for the files to describe.
        let names: Vec<_> = columns.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["stake", "day", "shop"]);
        let table = SharedTable {
            schema: "sales".into(),
            name: "o'rders".into(),
            files,
            partitions,
            columns,
        };
        let gone = [
            ("sales".to_owned(), "o'rders".to_owned()),
            ("sales".to_owned(), "withdrawn".to_owned()),
        ];
        let sql = views_sql("partner", &[table], &gone);
        assert!(
            sql.starts_with("ATTACH IF NOT EXISTS ':memory:' AS \"partner\";"),
            "{sql}"
        );
        assert!(
            sql.contains("CREATE OR REPLACE VIEW \"partner\".\"sales\".\"o'rders\" AS SELECT CAST(NULL AS DECIMAL(12,2)) AS \"stake\", CAST(NULL AS DATE) AS \"day\", CAST(NULL AS INTEGER) AS \"shop\" WHERE false UNION ALL BY NAME SELECT *, CAST(NULL AS DATE) AS \"day\", CAST('8' AS INTEGER) AS \"shop\" FROM read_parquet(['https://store.test/c.parquet?sig=3'], union_by_name = true, hive_partitioning = false) UNION ALL BY NAME SELECT *, CAST('2026-12-24' AS DATE) AS \"day\", CAST('7' AS INTEGER) AS \"shop\" FROM read_parquet(['https://store.test/day=2026-12-24/shop=7/a.parquet?sig=1', 'https://store.test/b.parquet?sig=2'], union_by_name = true, hive_partitioning = false);"),
            "{sql}"
        );
        // A view whose table is no longer shared goes; the one still shared stays.
        assert!(
            sql.ends_with("DROP VIEW IF EXISTS \"partner\".\"sales\".\"withdrawn\";\n"),
            "{sql}"
        );
        assert_eq!(sql.matches("DROP VIEW").count(), 1);
    }

    #[test]
    fn tables_this_client_cannot_read_are_left_out_and_local_files_refused() {
        let newer = r#"{"protocol":{"minReaderVersion":3}}"#;
        assert!(
            files(newer, false)
                .unwrap()
                .unwrap_err()
                .contains("reader version 3")
        );
        let empty = r#"{"protocol":{"minReaderVersion":1}}"#;
        assert!(
            files(empty, false)
                .unwrap()
                .unwrap_err()
                .contains("no files")
        );
        // No files but a known shape: an empty table, not a missing one.
        let shaped = r#"{"metaData":{"schemaString":"{\"fields\":[{\"name\":\"id\",\"type\":\"long\"}]}","partitionColumns":[]}}"#;
        let (none, _, columns) = files(shaped, false).unwrap().unwrap();
        assert!(none.is_empty());
        assert_eq!(columns, [("id".to_owned(), "BIGINT".to_owned())]);
        let local = r#"{"file":{"url":"/etc/secret.parquet","id":"a","partitionValues":{}}}"#;
        assert!(
            files(local, false).is_err(),
            "a server cannot name local files"
        );
        assert!(
            files(local, true).unwrap().is_ok(),
            "except a test's own server"
        );
        let one = r#"{"file":{"url":"https://s.test/f.parquet","id":"a","partitionValues":{}}}"#;
        let many = format!("{one}\n").repeat(MAX_FILES + 1);
        assert!(
            files(&many, false)
                .unwrap()
                .unwrap_err()
                .contains("more than 2000 files")
        );
        assert_eq!(
            duck_type(&"decimal(10,2)".into()).as_deref(),
            Some("DECIMAL(10,2)")
        );
        assert_eq!(duck_type(&"decimal(1); DROP".into()), None);
        assert_eq!(duck_type(&serde_json::json!({"type": "array"})), None);
        assert_eq!(
            url(
                "https://h.test/delta-sharing/",
                &["shares", "a b", "all-tables"]
            )
            .unwrap()
            .as_str(),
            "https://h.test/delta-sharing/shares/a%20b/all-tables"
        );
    }
}
