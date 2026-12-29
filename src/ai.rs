//! The model behind Ask: a Databricks serving endpoint, any server that speaks the OpenAI
//! chat API (a model running on this machine included), or Amazon Bedrock.
//!
//! Whichever it is, it is sent the question and the names and types of the chosen tables'
//! columns, never rows, and its reply is run as read-only SQL like any other Ask.

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Method;
use serde_json::{Value, json};

use crate::config::{Ai, Provider};
use crate::sources::S3Keys;

const SYSTEM: &str = "You write DuckDB SQL for a business user. Reply with one SELECT \
statement and nothing else. Use only the tables and columns listed, with fully qualified, \
double-quoted names exactly as given. Never modify data. If the question cannot be \
answered from these tables, reply with a SQL comment explaining why.";
const MAX_TOKENS: u32 = 1024;

fn user(prompt: &str, schema: &str) -> String {
    format!("Tables:\n{schema}\n\nQuestion: {prompt}")
}

/// The request every OpenAI-style chat endpoint takes (Databricks serving does too).
pub fn chat_body(model: Option<&str>, prompt: &str, schema: &str) -> Value {
    let mut body = json!({
        "messages": [
            {"role": "system", "content": SYSTEM},
            {"role": "user", "content": user(prompt, schema)}
        ],
        "max_tokens": MAX_TOKENS,
        "temperature": 0.0
    });
    if let Some(model) = model {
        body["model"] = json!(model);
    }
    body
}

/// The text of an OpenAI-style reply.
pub fn chat_text(reply: &Value) -> Result<String> {
    Ok(match &reply["choices"][0]["message"]["content"] {
        Value::String(s) => s.clone(),
        // Some models reply with a list of typed parts.
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        _ => bail!("the model returned no text"),
    })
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

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(120))
        .build()?)
}

/// What a server said, as JSON; an error carries its status and the start of its words,
/// with `secret` taken out in case it repeats what it was sent.
async fn reply(res: reqwest::Response, secret: &str) -> Result<Value> {
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        let said: String = crate::sql::scrub(&text, secret).chars().take(300).collect();
        bail!("the model's server refused the request ({status}): {said}");
    }
    serde_json::from_str(&text).map_err(|_| anyhow!("the model's server did not reply with JSON"))
}

/// Ask a server that speaks the OpenAI chat API. `key` is optional: a model running on
/// this machine usually wants none.
async fn openai(ai: &Ai, key: Option<&str>, prompt: &str, schema: &str) -> Result<String> {
    let url = format!(
        "{}/chat/completions",
        ai.url.as_deref().context("ai.url")?.trim_end_matches('/')
    );
    let mut req = http()?
        .post(url)
        .json_body(&chat_body(ai.model.as_deref(), prompt, schema));
    if let Some(key) = key {
        req = req.bearer_auth(key);
    }
    let res = req
        .send()
        .await
        .context("cannot reach the model's server")?;
    chat_text(&reply(res, key.unwrap_or_default()).await?)
}

/// Bedrock's Converse request for the same question.
pub fn converse_body(prompt: &str, schema: &str) -> Value {
    json!({
        "system": [{"text": SYSTEM}],
        "messages": [{"role": "user", "content": [{"text": user(prompt, schema)}]}],
        "inferenceConfig": {"maxTokens": MAX_TOKENS, "temperature": 0.0}
    })
}

/// The text of a Converse reply.
pub fn converse_text(reply: &Value) -> Result<String> {
    let text: String = reply["output"]["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    if text.is_empty() {
        bail!("the model returned no text");
    }
    Ok(text)
}

/// Where Bedrock's Converse call for this model goes: AWS's own address for the region, or
/// `ai.url` (a VPC endpoint, say) in its place.
pub fn converse_url(ai: &Ai) -> Result<reqwest::Url> {
    let region = ai.region.as_deref().context("ai.region")?;
    let base = match &ai.url {
        Some(url) => url.trim_end_matches('/').to_owned(),
        None => format!("https://bedrock-runtime.{region}.amazonaws.com"),
    };
    let mut url = reqwest::Url::parse(&base).context("ai.url")?;
    // The model id may be an ARN, with ':' and '/' that must travel as one path segment.
    url.path_segments_mut()
        .map_err(|_| anyhow!("ai.url cannot have a path"))?
        .pop_if_empty()
        .extend([
            "model",
            ai.model.as_deref().context("ai.model")?,
            "converse",
        ]);
    Ok(url)
}

/// Sign a request to an AWS service with AWS keys (Signature Version 4).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign(
    req: reqwest::RequestBuilder,
    method: &str,
    url: &reqwest::Url,
    body: &[u8],
    keys: &aws_credential_types::Credentials,
    region: &str,
    service: &str,
    content_type: &str,
) -> Result<reqwest::RequestBuilder> {
    use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
    let identity = keys.clone().into();
    let mut settings = SigningSettings::default();
    if service == "s3" {
        // S3 alone wants the body's checksum sent as a header of its own.
        settings.payload_checksum_kind = aws_sigv4::http_request::PayloadChecksumKind::XAmzSha256;
    }
    let params = aws_sigv4::sign::v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name(service)
        .time(std::time::SystemTime::now())
        .settings(settings)
        .build()?
        .into();
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_owned(),
    };
    let headers = [("host", host.as_str()), ("content-type", content_type)];
    let signable = SignableRequest::new(
        method,
        url.as_str(),
        headers.into_iter(),
        SignableBody::Bytes(body),
    )?;
    let (instructions, _) = sign(signable, &params)?.into_parts();
    Ok(instructions
        .headers()
        .fold(req, |req, (name, value)| req.header(name, value)))
}

/// Ask a model on Amazon Bedrock. `keys` is the same JSON as an S3 source's secret; with
/// none, AWS's usual places are tried (environment, profile, instance role).
async fn bedrock(ai: &Ai, keys: Option<&str>, prompt: &str, schema: &str) -> Result<String> {
    let region = ai.region.as_deref().context("ai.region")?;
    let (credentials, secret) = match keys {
        Some(text) => {
            let k: S3Keys = serde_json::from_str(text).map_err(|_| {
                anyhow!("the ai secret must be JSON with access_key_id and secret_access_key")
            })?;
            let secret = k.secret_access_key.clone();
            (
                aws_credential_types::Credentials::new(
                    k.access_key_id,
                    k.secret_access_key,
                    k.session_token,
                    None,
                    "ucnb",
                ),
                secret,
            )
        }
        None => {
            use aws_credential_types::provider::ProvideCredentials;
            let cfg = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
            let found = cfg
                .credentials_provider()
                .context("no AWS credentials were found for Bedrock")?
                .provide_credentials()
                .await
                .map_err(|e| anyhow!("no AWS credentials were found for Bedrock: {e}"))?;
            let secret = found.secret_access_key().to_owned();
            (found, secret)
        }
    };
    let url = converse_url(ai)?;
    let body = serde_json::to_vec(&converse_body(prompt, schema))?;
    let req = http()?
        .request(Method::POST, url.clone())
        .header("content-type", "application/json")
        .body(body.clone());
    let res = sign(
        req,
        "POST",
        &url,
        &body,
        &credentials,
        region,
        "bedrock",
        "application/json",
    )?
    .send()
    .await
    .context("cannot reach Bedrock")?;
    converse_text(&reply(res, &secret).await?)
}

/// `reqwest` is built here without its JSON feature.
trait JsonBody {
    fn json_body(self, body: &Value) -> Self;
}

impl JsonBody for reqwest::RequestBuilder {
    fn json_body(self, body: &Value) -> Self {
        self.header("content-type", "application/json")
            .body(body.to_string())
    }
}

/// Ask the configured model for SQL. `secret` is its credential, already fetched, for the
/// providers that take one.
pub async fn ask(ai: &Ai, secret: Option<&str>, prompt: &str, schema: &str) -> Result<String> {
    let text = match ai.provider {
        Provider::Openai => openai(ai, secret, prompt, schema).await?,
        Provider::Bedrock => bedrock(ai, secret, prompt, schema).await?,
        Provider::Databricks => bail!("a Databricks model is asked through its workspace"),
    };
    Ok(extract_sql(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ai(provider: Provider) -> Ai {
        Ai {
            provider,
            endpoint: None,
            workspace: None,
            url: None,
            model: Some("m".into()),
            region: Some("eu-west-1".into()),
            secret: None,
        }
    }

    #[test]
    fn sql_is_extracted_from_fenced_and_plain_replies() {
        assert_eq!(extract_sql("```sql\nSELECT 1;\n```\nDone."), "SELECT 1");
        assert_eq!(extract_sql("SELECT 2;"), "SELECT 2");
        assert_eq!(extract_sql("Here:\n```\nSELECT 3\n```"), "SELECT 3");
    }

    #[test]
    fn requests_and_replies_of_both_shapes() {
        let chat = chat_body(Some("llama3.1"), "how many?", "\"a\".\"t\" (\"x\" INTEGER)");
        assert_eq!(chat["model"], "llama3.1");
        assert_eq!(chat["messages"][0]["role"], "system");
        let said = chat["messages"][1]["content"].as_str().unwrap();
        assert!(
            said.contains("\"x\" INTEGER") && said.contains("how many?"),
            "{said}"
        );
        assert!(chat_body(None, "q", "s").get("model").is_none());
        assert_eq!(
            chat_text(&json!({"choices": [{"message": {"content": "SELECT 1"}}]})).unwrap(),
            "SELECT 1"
        );
        assert_eq!(
            chat_text(&json!({"choices": [{"message": {"content": [{"type": "text", "text": "SELECT 2"}]}}]}))
                .unwrap(),
            "SELECT 2"
        );
        assert!(chat_text(&json!({"choices": []})).is_err());

        let converse = converse_body("how many?", "schema");
        assert_eq!(converse["system"][0]["text"], SYSTEM);
        assert_eq!(converse["inferenceConfig"]["maxTokens"], 1024);
        assert_eq!(
            converse_text(
                &json!({"output": {"message": {"content": [{"text": "SELECT "}, {"text": "3"}]}}})
            )
            .unwrap(),
            "SELECT 3"
        );
        assert!(converse_text(&json!({"output": {}})).is_err());
    }

    #[test]
    fn bedrock_requests_go_to_the_region_and_are_signed() {
        let mut bedrock = ai(Provider::Bedrock);
        bedrock.model =
            Some("arn:aws:bedrock:eu-west-1:123456789012:inference-profile/eu.x".into());
        let url = converse_url(&bedrock).unwrap();
        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.eu-west-1.amazonaws.com/model/arn:aws:bedrock:eu-west-1:123456789012:inference-profile%2Feu.x/converse"
        );
        bedrock.url = Some("https://vpce-1.bedrock-runtime.eu-west-1.vpce.amazonaws.com/".into());
        assert!(
            converse_url(&bedrock)
                .unwrap()
                .as_str()
                .starts_with("https://vpce-1.")
        );

        let keys = aws_credential_types::Credentials::new("AKID", "sk", None, None, "test");
        let req = sign(
            reqwest::Client::new().post(url.clone()),
            "POST",
            &url,
            b"{}",
            &keys,
            "eu-west-1",
            "bedrock",
            "application/json",
        )
        .unwrap()
        .build()
        .unwrap();
        let auth = req.headers()["authorization"].to_str().unwrap();
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AKID/")
                && auth.contains("/eu-west-1/bedrock/aws4_request"),
            "{auth}"
        );
        assert!(!auth.contains("sk,") && req.headers().contains_key("x-amz-date"));
    }
}
