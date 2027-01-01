//! The part of the ECS API the hub needs: start a task, find where it is, tag it with
//! its person, stop it, and list the hub's own tasks. Called directly and signed here,
//! like the scheduler (`schedule`), so there is no AWS SDK crate for it.

use std::net::IpAddr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
use serde_json::{Value, json};

use crate::config::HubEcs;

/// Set on every task the hub starts, and how it finds them again after a restart.
const STARTED_BY: &str = "ucnb-hub";
pub const USER_TAG: &str = "ucnb-user";
const TOKEN_ENV: &str = "UCNB_SESSION_TOKEN";

pub struct Ecs {
    cfg: HubEcs,
    http: reqwest::Client,
    /// Asked on every call: a role's keys are replaced every few hours.
    keys: SharedCredentialsProvider,
}

/// A tag's value may hold only these; a person's name is one.
pub fn tag_ok(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 256
        && user
            .chars()
            .all(|c| c.is_alphanumeric() || " +-=._:/@".contains(c))
}

/// What a described task says about itself.
pub struct Task {
    pub arn: String,
    pub running: bool,
    pub stopped: bool,
    pub why_stopped: String,
    pub ip: Option<IpAddr>,
    pub token: Option<String>,
    pub user: Option<String>,
}

fn task(t: &Value) -> Task {
    let named = |list: &Value, key: &str, name: &str, value: &str| {
        list.as_array()
            .into_iter()
            .flatten()
            .find(|item| item[key] == name)
            .and_then(|item| item[value].as_str())
            .map(str::to_owned)
    };
    let attachments = t["attachments"].as_array().into_iter().flatten();
    let overrides = t["overrides"]["containerOverrides"]
        .as_array()
        .into_iter()
        .flatten();
    Task {
        arn: t["taskArn"].as_str().unwrap_or_default().to_owned(),
        running: t["lastStatus"] == "RUNNING",
        stopped: matches!(
            t["lastStatus"].as_str(),
            Some("DEACTIVATING" | "STOPPING" | "DEPROVISIONING" | "STOPPED" | "DELETED")
        ),
        why_stopped: t["stoppedReason"].as_str().unwrap_or_default().to_owned(),
        ip: attachments
            .filter_map(|a| named(&a["details"], "name", "privateIPv4Address", "value"))
            .find_map(|ip| ip.parse().ok()),
        token: overrides
            .filter_map(|c| named(&c["environment"], "name", TOKEN_ENV, "value"))
            .next(),
        user: named(&t["tags"], "key", USER_TAG, "value"),
    }
}

impl Ecs {
    pub async fn new(cfg: &HubEcs) -> Result<Ecs> {
        let aws = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        Ok(Ecs {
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

    pub fn port(&self) -> u16 {
        self.cfg.port
    }

    async fn call(&self, action: &str, body: Value) -> Result<Value> {
        let url: reqwest::Url = match &self.cfg.endpoint {
            Some(endpoint) => endpoint.parse()?,
            None => format!("https://ecs.{}.amazonaws.com/", self.cfg.region).parse()?,
        };
        let keys = self
            .keys
            .provide_credentials()
            .await
            .map_err(|e| anyhow!("no AWS credentials were found: {e}"))?;
        let body = serde_json::to_vec(&body)?;
        let kind = "application/x-amz-json-1.1";
        let req = self
            .http
            .post(url.clone())
            .header("content-type", kind)
            .header(
                "x-amz-target",
                format!("AmazonEC2ContainerServiceV20141113.{action}"),
            )
            .body(body.clone());
        let res = crate::ai::sign(
            req,
            "POST",
            &url,
            &body,
            &keys,
            &self.cfg.region,
            "ecs",
            kind,
        )?
        .send()
        .await
        .context("cannot reach ECS")?;
        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            let said: String = crate::sql::scrub(&text, keys.secret_access_key())
                .chars()
                .take(300)
                .collect();
            bail!("ECS refused {action} ({status}): {said}");
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Start a task for `user`, or a spare for nobody yet. Returns its ARN at once:
    /// the task is not up yet.
    pub async fn run(&self, token: &str, user: Option<&str>) -> Result<String> {
        let cfg = &self.cfg;
        let mut body = json!({
            "cluster": cfg.cluster,
            "taskDefinition": cfg.task_definition,
            "count": 1,
            "startedBy": STARTED_BY,
            "networkConfiguration": {"awsvpcConfiguration": {
                "subnets": cfg.subnets,
                "securityGroups": cfg.security_groups,
                "assignPublicIp": if cfg.public_ip { "ENABLED" } else { "DISABLED" },
            }},
            "overrides": {"containerOverrides": [{
                "name": cfg.container,
                "command": ["--port", cfg.port.to_string()],
                "environment": [
                    {"name": TOKEN_ENV, "value": token},
                    {"name": "UCNB_LISTEN", "value": "0.0.0.0"},
                ],
            }]},
            "tags": user.map(|u| json!([{"key": USER_TAG, "value": u}])).unwrap_or(json!([])),
        });
        match &cfg.capacity_provider {
            Some(provider) => {
                body["capacityProviderStrategy"] =
                    json!([{"capacityProvider": provider, "weight": 1}])
            }
            None => body["launchType"] = json!("FARGATE"),
        }
        let reply = self.call("RunTask", body).await?;
        match reply["tasks"][0]["taskArn"].as_str() {
            Some(arn) => Ok(arn.to_owned()),
            None => bail!(
                "ECS started no task: {}",
                reply["failures"][0]["reason"]
                    .as_str()
                    .unwrap_or("no reason given")
            ),
        }
    }

    /// Wait until the task is running and say where it is.
    pub async fn wait(&self, arn: &str) -> Result<IpAddr> {
        // Pulling the image is most of it: minutes on a cold machine.
        for _ in 0..200 {
            let found = self.describe(&[arn.to_owned()]).await?;
            match found.first() {
                Some(t) if t.stopped => bail!(
                    "the session's task stopped as it started: {}",
                    t.why_stopped
                ),
                Some(Task {
                    running: true,
                    ip: Some(ip),
                    ..
                }) => return Ok(*ip),
                _ => {}
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        bail!("the session's task did not start in time")
    }

    /// The tasks with these ARNs that ECS still knows of.
    pub async fn describe(&self, arns: &[String]) -> Result<Vec<Task>> {
        let mut out = Vec::new();
        for some in arns.chunks(100) {
            let reply = self
                .call(
                    "DescribeTasks",
                    json!({"cluster": self.cfg.cluster, "tasks": some, "include": ["TAGS"]}),
                )
                .await?;
            out.extend(reply["tasks"].as_array().into_iter().flatten().map(task));
        }
        Ok(out)
    }

    /// Every task this hub (or the one before it) started that is still wanted.
    pub async fn mine(&self) -> Result<Vec<Task>> {
        let mut arns = Vec::new();
        let mut next = Value::Null;
        loop {
            // ECS takes startedBy only as the one filter; without another it lists
            // the tasks it wants running.
            let mut body = json!({"cluster": self.cfg.cluster, "startedBy": STARTED_BY});
            if !next.is_null() {
                body["nextToken"] = next;
            }
            let page = self.call("ListTasks", body).await?;
            arns.extend(
                page["taskArns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a.as_str().map(str::to_owned)),
            );
            next = page["nextToken"].clone();
            if next.is_null() {
                return self.describe(&arns).await;
            }
        }
    }

    pub async fn tag(&self, arn: &str, user: &str) -> Result<()> {
        self.call(
            "TagResource",
            json!({"resourceArn": arn, "tags": [{"key": USER_TAG, "value": user}]}),
        )
        .await
        .map(drop)
    }

    pub async fn stop(&self, arn: &str, reason: &str) -> Result<()> {
        self.call(
            "StopTask",
            json!({"cluster": self.cfg.cluster, "task": arn, "reason": reason}),
        )
        .await
        .map(drop)
    }
}
