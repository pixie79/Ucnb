//! Databricks REST calls: notebook import/export and prompt-to-SQL.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use community_databricks_core::ApiClient;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};

/// Download a workspace notebook as `.ipynb` JSON.
pub async fn export_notebook(api: &ApiClient, path: &str) -> Result<Value> {
    let query = [
        ("path".to_owned(), path.to_owned()),
        ("format".to_owned(), "JUPYTER".to_owned()),
    ];
    let res: Value = api
        .execute(Method::GET, "/api/2.0/workspace/export", &query, None)
        .await?;
    let content = res["content"]
        .as_str()
        .context("export returned no content")?;
    Ok(serde_json::from_slice(&B64.decode(content)?)?)
}

/// Upload `.ipynb` JSON to a workspace path.
pub async fn import_notebook(
    api: &ApiClient,
    path: &str,
    ipynb: &Value,
    overwrite: bool,
) -> Result<()> {
    let body = json!({
        "path": path,
        "format": "JUPYTER",
        "overwrite": overwrite,
        "content": B64.encode(serde_json::to_vec(ipynb)?),
    });
    let _: Value = api
        .json(Method::POST, "/api/2.0/workspace/import", &body)
        .await?;
    Ok(())
}

const SYSTEM: &str = "You write DuckDB SQL for a business user. Reply with one SELECT \
statement and nothing else. Use only the tables and columns listed, with fully qualified, \
double-quoted names exactly as given. Never modify data. If the question cannot be \
answered from these tables, reply with a SQL comment explaining why.";

/// Ask a serving endpoint for SQL. Only table and column names and types
/// are sent, never rows.
pub async fn ask(api: &ApiClient, endpoint: &str, prompt: &str, schema: &str) -> Result<String> {
    let body = json!({
        "messages": [
            {"role": "system", "content": SYSTEM},
            {"role": "user", "content": format!("Tables:\n{schema}\n\nQuestion: {prompt}")}
        ],
        "max_tokens": 1024,
        "temperature": 0.0
    });
    let res: Value = api
        .json(
            Method::POST,
            &format!("/serving-endpoints/{endpoint}/invocations"),
            &body,
        )
        .await?;
    let content = &res["choices"][0]["message"]["content"];
    let text = match content {
        Value::String(s) => s.clone(),
        // Some models reply with a list of typed parts.
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => bail!("the model returned no text"),
    };
    Ok(extract_sql(&text))
}

/// The SQL inside the first code fence, or the whole reply.
pub fn extract_sql(reply: &str) -> String {
    let body = match reply.split_once("```") {
        Some((_, rest)) => {
            let inner = rest.split_once("```").map_or(rest, |(inner, _)| inner);
            // Drop a language tag such as `sql` on the fence line.
            match inner.split_once('\n') {
                Some((tag, sql)) if tag.trim().chars().all(char::is_alphanumeric) => sql,
                _ => inner,
            }
        }
        None => reply,
    };
    body.trim().trim_end_matches(';').trim().to_owned()
}

// ---- Genie ----------------------------------------------------------------

const GENIE_POLL: Duration = Duration::from_millis(800);
const GENIE_TIMEOUT: Duration = Duration::from_secs(300);
/// Rows kept from one Genie answer; more than this is flagged as truncated.
const GENIE_MAX_ROWS: usize = 1_000_000;

#[derive(Debug, Default, Serialize)]
pub struct GenieAnswer {
    pub conversation_id: String,
    pub message_id: String,
    /// Genie's reply in words, if it gave one.
    pub text: Option<String>,
    /// The SQL Genie wrote (Databricks dialect), if it ran a query.
    pub sql: Option<String>,
    pub description: Option<String>,
    /// With the two ids above, lets the same SQL be run again later.
    pub attachment_id: Option<String>,
}

#[derive(Debug, Default)]
pub struct GenieResult {
    /// Column name and DuckDB type.
    pub columns: Vec<(String, String)>,
    pub rows: Vec<Vec<Option<String>>>,
    pub truncated: bool,
}

/// Ids come back from the API and go into URL paths, so keep them plain.
pub(crate) fn id(v: &Value, what: &str) -> Result<String> {
    let s = v.as_str().unwrap_or_default();
    if s.is_empty()
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("Genie returned no usable {what}");
    }
    Ok(s.to_owned())
}

/// Ask a Genie space and wait for its answer. With `conversation`, the
/// question is a follow-up in that conversation.
pub async fn genie_ask(
    api: &ApiClient,
    space: &str,
    question: &str,
    conversation: Option<&str>,
) -> Result<GenieAnswer> {
    let base = format!("/api/2.0/genie/spaces/{space}");
    let body = json!({"content": question});
    let started: Value = match conversation {
        Some(c) => {
            let c = id(&json!(c), "conversation id")?;
            api.json(
                Method::POST,
                &format!("{base}/conversations/{c}/messages"),
                &body,
            )
            .await?
        }
        None => {
            api.json(Method::POST, &format!("{base}/start-conversation"), &body)
                .await?
        }
    };
    let first = |keys: &[&[&str]]| {
        keys.iter()
            .map(|path| path.iter().fold(&started, |v, k| &v[*k]))
            .find(|v| v.is_string())
            .cloned()
            .unwrap_or(Value::Null)
    };
    let conversation_id = id(
        &first(&[
            &["conversation_id"],
            &["conversation", "conversation_id"],
            &["conversation", "id"],
        ]),
        "conversation id",
    )?;
    let message_id = id(
        &first(&[
            &["message_id"],
            &["message", "message_id"],
            &["message", "id"],
            &["id"],
        ]),
        "message id",
    )?;

    let path = format!("{base}/conversations/{conversation_id}/messages/{message_id}");
    let deadline = Instant::now() + GENIE_TIMEOUT;
    let message = loop {
        let m: Value = api.execute(Method::GET, &path, &[], None).await?;
        match m["status"].as_str().unwrap_or_default() {
            "COMPLETED" => break m,
            s @ ("FAILED" | "CANCELLED" | "QUERY_RESULT_EXPIRED") => {
                let why = m["error"]["error"].as_str().unwrap_or("no reason given");
                bail!("Genie could not answer ({s}): {why}");
            }
            _ if Instant::now() > deadline => bail!(
                "Genie did not answer within {} seconds",
                GENIE_TIMEOUT.as_secs()
            ),
            _ => tokio::time::sleep(GENIE_POLL).await,
        }
    };

    let mut answer = GenieAnswer {
        conversation_id,
        message_id,
        ..Default::default()
    };
    for a in message["attachments"].as_array().into_iter().flatten() {
        if let Some(sql) = a["query"]["query"].as_str()
            && answer.sql.is_none()
        {
            answer.sql = Some(sql.to_owned());
            answer.description = a["query"]["description"].as_str().map(str::to_owned);
            answer.attachment_id = Some(id(&a["attachment_id"], "attachment id")?);
        }
        if let Some(t) = a["text"]["content"].as_str()
            && answer.text.is_none()
        {
            answer.text = Some(t.to_owned());
        }
    }
    Ok(answer)
}

/// The DuckDB type for a column of a Databricks statement result.
fn duck_type(col: &Value) -> String {
    let text = col["type_text"].as_str().unwrap_or_default().to_uppercase();
    match col["type_name"].as_str().unwrap_or_default() {
        "BOOLEAN" => "BOOLEAN",
        "BYTE" => "TINYINT",
        "SHORT" => "SMALLINT",
        "INT" => "INTEGER",
        "LONG" => "BIGINT",
        "FLOAT" => "FLOAT",
        "DOUBLE" => "DOUBLE",
        "DATE" => "DATE",
        "TIMESTAMP" => "TIMESTAMPTZ",
        "TIMESTAMP_NTZ" => "TIMESTAMP",
        // `type_text` is server-supplied and ends up in SQL: accept only DECIMAL(p,s).
        "DECIMAL"
            if text.starts_with("DECIMAL(")
                && text.ends_with(')')
                && text[8..text.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == ',') =>
        {
            return text;
        }
        "DECIMAL" => "DOUBLE",
        // Strings, and nested or exotic types, stay as text.
        _ => "VARCHAR",
    }
    .to_owned()
}

fn text_cell(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Download one presigned result file. It is cloud storage, not Databricks,
/// so the Databricks token must not go with the request.
async fn fetch_link(
    http: &reqwest::Client,
    url: &str,
    format: &str,
) -> Result<Vec<Vec<Option<String>>>> {
    let loopback = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
    if !url.starts_with("https://") && !loopback {
        bail!("refusing a result link that is not https");
    }
    let bytes = http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    match format {
        "ARROW_STREAM" => {
            let reader =
                arrow::ipc::reader::StreamReader::try_new(std::io::Cursor::new(bytes), None)?;
            let batches = reader.collect::<std::result::Result<Vec<_>, _>>()?;
            crate::engine::text_rows(&batches)
        }
        "JSON_ARRAY" => {
            let rows: Vec<Vec<Value>> = serde_json::from_slice(&bytes)?;
            Ok(rows
                .iter()
                .map(|r| r.iter().map(text_cell).collect())
                .collect())
        }
        other => bail!("Genie returned its result as {other}, which ucnb cannot read yet"),
    }
}

fn attachment_path(
    space: &str,
    conversation: &str,
    message: &str,
    attachment: &str,
    tail: &str,
) -> Result<String> {
    for part in [conversation, message, attachment] {
        id(&json!(part), "Genie id")?;
    }
    Ok(format!(
        "/api/2.0/genie/spaces/{space}/conversations/{conversation}/messages/{message}/attachments/{attachment}/{tail}"
    ))
}

/// Fetch the rows behind a Genie query attachment, whether they come inline
/// or as links to files, following every chunk.
pub async fn genie_result(
    api: &ApiClient,
    http: &reqwest::Client,
    space: &str,
    answer: &GenieAnswer,
) -> Result<GenieResult> {
    let attachment = answer
        .attachment_id
        .as_deref()
        .context("this answer has no query result")?;
    let path = attachment_path(
        space,
        &answer.conversation_id,
        &answer.message_id,
        attachment,
        "query-result",
    )?;
    let res: Value = api.execute(Method::GET, &path, &[], None).await?;
    statement_rows(api, http, &res["statement_response"]).await
}

/// Run an earlier answer's SQL again on Databricks, without asking Genie
/// to write it again, and fetch the fresh rows.
pub async fn genie_rerun(
    api: &ApiClient,
    http: &reqwest::Client,
    space: &str,
    conversation: &str,
    message: &str,
    attachment: &str,
) -> Result<GenieResult> {
    let run = attachment_path(space, conversation, message, attachment, "execute-query")?;
    let poll = attachment_path(space, conversation, message, attachment, "query-result")?;
    let mut res: Value = api.json(Method::POST, &run, &json!({})).await?;
    let deadline = Instant::now() + GENIE_TIMEOUT;
    loop {
        let st = &res["statement_response"];
        match st["status"]["state"].as_str().unwrap_or("SUCCEEDED") {
            "PENDING" | "RUNNING" if Instant::now() > deadline => {
                bail!(
                    "the query did not finish within {} seconds",
                    GENIE_TIMEOUT.as_secs()
                )
            }
            "PENDING" | "RUNNING" => {
                tokio::time::sleep(GENIE_POLL).await;
                res = api.execute(Method::GET, &poll, &[], None).await?;
            }
            "SUCCEEDED" => return statement_rows(api, http, st).await,
            other => {
                let why = st["status"]["error"]["message"]
                    .as_str()
                    .unwrap_or("no reason given");
                bail!("Databricks could not run the query again ({other}): {why}");
            }
        }
    }
}

/// The rows of a Statement Execution response, following every chunk.
async fn statement_rows(
    api: &ApiClient,
    http: &reqwest::Client,
    st: &Value,
) -> Result<GenieResult> {
    let manifest = &st["manifest"];
    let format = manifest["format"]
        .as_str()
        .unwrap_or("JSON_ARRAY")
        .to_owned();
    let mut out = GenieResult {
        columns: manifest["schema"]["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                (
                    c["name"].as_str().unwrap_or("column").to_owned(),
                    duck_type(c),
                )
            })
            .collect(),
        truncated: manifest["truncated"].as_bool().unwrap_or(false),
        ..Default::default()
    };
    let mut part = st["result"].clone();
    // shortcut: at most 10,000 chunks, raise if a result legitimately has more
    for _ in 0..10_000 {
        for row in part["data_array"].as_array().into_iter().flatten() {
            out.rows.push(
                row.as_array()
                    .into_iter()
                    .flatten()
                    .map(text_cell)
                    .collect(),
            );
        }
        let links = part["external_links"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for link in &links {
            let url = link["external_link"]
                .as_str()
                .context("result link without a URL")?;
            out.rows.extend(fetch_link(http, url, &format).await?);
        }
        if out.rows.len() > GENIE_MAX_ROWS {
            out.rows.truncate(GENIE_MAX_ROWS);
            out.truncated = true;
            break;
        }
        let next = part["next_chunk_internal_link"].as_str().or_else(|| {
            links
                .last()
                .and_then(|l| l["next_chunk_internal_link"].as_str())
        });
        match next {
            None => break,
            // Only ever follow the server to more chunks of a statement.
            Some(p) if p.starts_with("/api/2.0/sql/statements/") && !p.contains("..") => {
                part = api.execute(Method::GET, p, &[], None).await?;
            }
            Some(p) => bail!("unexpected next-chunk link {p:?}"),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sql_from_model_replies() {
        assert_eq!(extract_sql("SELECT 1;"), "SELECT 1");
        assert_eq!(
            extract_sql("Here you go:\n```sql\nSELECT a\nFROM t;\n```\nEnjoy"),
            "SELECT a\nFROM t"
        );
        assert_eq!(extract_sql("```\nSELECT 2\n```"), "SELECT 2");
        assert_eq!(extract_sql("```SELECT 3```"), "SELECT 3");
        assert_eq!(extract_sql("```sql\nSELECT 4"), "SELECT 4");
    }

    #[test]
    fn databricks_types_map_to_duckdb_safely() {
        let ty = |name: &str, text: &str| duck_type(&json!({"type_name": name, "type_text": text}));
        assert_eq!(ty("LONG", "BIGINT"), "BIGINT");
        assert_eq!(ty("DECIMAL", "decimal(12,2)"), "DECIMAL(12,2)");
        assert_eq!(ty("TIMESTAMP_NTZ", ""), "TIMESTAMP");
        assert_eq!(ty("STRUCT", "STRUCT<a:INT>"), "VARCHAR");
        // A hostile type string must never reach the CAST.
        assert_eq!(ty("DECIMAL", "DECIMAL(1,1)); DROP TABLE t; --"), "DOUBLE");
        assert!(id(&json!("01ef-ab_9"), "x").is_ok());
        assert!(id(&json!("../../secrets"), "x").is_err() && id(&Value::Null, "x").is_err());
    }
}
