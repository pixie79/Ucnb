//! Schedules: the job files turned into EventBridge Scheduler schedules, by calling its
//! API directly. One schedule per job, all in a group that holds nothing else, so that
//! what is in the group can be made to match the files: made, changed and removed.
//!
//! The settings (`infra/platform.yaml`) belong to whoever runs the platform, not to the
//! people who write jobs: where the function, cluster and roles are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::{Job, Platform};

/// Where jobs run and who may start them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Infra {
    pub region: String,
    /// A schedule group for ucnb's jobs alone: schedules in it with no job file are removed.
    pub schedule_group: String,
    /// The role EventBridge Scheduler takes on to start a job.
    pub scheduler_role: String,
    /// The folder in the image that holds this repository's notebooks and SQL.
    pub job_root: String,
    /// Another address for the Scheduler API: a stand-in, for tests.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub lambda: Option<LambdaTarget>,
    #[serde(default)]
    pub fargate: Option<FargateTarget>,
    /// Run `ucnb jobs fold` every hour on this platform, to gather the run history
    /// into its daily files.
    #[serde(default)]
    pub fold_history: Option<Platform>,
    /// What `ucnb jobs infra` makes: without it the resources above are someone else's.
    #[serde(default)]
    pub stack: Option<Stack>,
    /// A hub for the team, made by the same template: a load balancer that signs people
    /// in, the hub's service and the task each person's session runs as.
    #[serde(default)]
    pub hub: Option<HubStack>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubStack {
    /// What its resources are named, and named from.
    #[serde(default = "hub_name")]
    pub name: String,
    /// The image the hub and its sessions run: the stack's, if left out.
    #[serde(default)]
    pub image: Option<String>,
    /// Where the config file is inside the image.
    pub config: String,
    /// The name people open it at, such as ucnb.example.com.
    pub domain: String,
    /// The ACM certificate for that name.
    pub certificate: String,
    /// Reachable from the internet, not only from inside the network.
    #[serde(default)]
    pub internet_facing: bool,
    /// The address ranges let in to the load balancer.
    pub allow: Vec<String>,
    /// The network it runs in: the one the stack makes, if left out.
    #[serde(default)]
    pub vpc: Option<String>,
    /// Private subnets for the hub and the sessions.
    #[serde(default)]
    pub subnets: Vec<String>,
    /// Subnets in two zones for the load balancer: `subnets`, if left out.
    #[serde(default)]
    pub load_balancer_subnets: Vec<String>,
    pub oidc: Oidc,
    /// A bucket to make for people's notebooks.
    #[serde(default)]
    pub notebooks_bucket: Option<String>,
    #[serde(default)]
    pub session: Size,
    /// What a session may read and write, each thing named.
    #[serde(default)]
    pub access: Access,
    #[serde(default = "a_month")]
    pub log_retention_days: u32,
}

fn hub_name() -> String {
    "ucnb-hub".to_owned()
}

/// Who signs people in at the load balancer.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Oidc {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub user_info_endpoint: String,
    pub client_id: String,
    /// The Secrets Manager secret that holds the client secret, under the key
    /// `client_secret`. The secret itself is never written down here.
    pub client_secret: String,
    #[serde(default = "oidc_scope")]
    pub scope: String,
    /// Which of the person's details names them.
    #[serde(default = "oidc_claim")]
    pub claim: String,
}

fn oidc_scope() -> String {
    "openid email".to_owned()
}

fn oidc_claim() -> String {
    "email".to_owned()
}

/// Each person's session: a Fargate size.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Size {
    pub cpu: u32,
    pub memory_mb: u32,
}

impl Default for Size {
    fn default() -> Self {
        Self {
            cpu: 1024,
            memory_mb: 4096,
        }
    }
}

/// What the generated CloudFormation template needs beyond the names above.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stack {
    /// The job image's address in ECR.
    pub image: String,
    /// A bucket to make for the run history.
    #[serde(default)]
    pub history_bucket: Option<String>,
    /// Managed policies given to the jobs' own roles: what lets a job reach its
    /// secrets and data.
    #[serde(default)]
    pub job_policies: Vec<String>,
    #[serde(default = "a_month")]
    pub log_retention_days: u32,
    /// Who is told when a job fails, by the job's importance.
    #[serde(default)]
    pub alerts: BTreeMap<String, Vec<Subscriber>>,
    /// An ECR repository to make for the job image, in a template of its own
    /// (`ucnb jobs infra --repository`): it must hold the image before the rest is made.
    #[serde(default)]
    pub repository: Option<String>,
    /// A network to make for Fargate jobs: private subnets that reach out through one
    /// NAT gateway, and a security group that lets nothing in.
    #[serde(default)]
    pub network: Option<Network>,
    /// What the jobs' own roles may read and write, each thing named.
    #[serde(default)]
    pub access: Access,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// The network's addresses, such as 10.40.0.0/16.
    pub cidr: String,
    /// How many availability zones the private subnets are spread over.
    #[serde(default = "two")]
    pub zones: u8,
}

fn two() -> u8 {
    2
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Access {
    /// Secrets Manager secrets, by ARN.
    pub secrets: Vec<String>,
    /// Buckets, or `bucket/prefix`, the jobs may read.
    pub read: Vec<String>,
    /// Buckets, or `bucket/prefix`, the jobs may read, write and delete in.
    pub write: Vec<String>,
}

fn a_month() -> u32 {
    30
}

/// One subscription to an alert topic, as SNS takes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscriber {
    pub protocol: String,
    pub endpoint: String,
}

/// The schedule that folds the run history. No job's schedule has this name: theirs
/// all hold a `.` between domain and job.
const FOLD: &str = "fold-history";

/// The one function that runs every Lambda job; its size is the ceiling for them all.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LambdaTarget {
    pub function: String,
    pub memory_mb: u32,
    pub timeout: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FargateTarget {
    pub cluster: String,
    pub task_definition: String,
    /// The container's name in the task definition.
    pub container: String,
    /// Empty only until a network the stack makes exists: then its Subnets output.
    #[serde(default)]
    pub subnets: Vec<String>,
    #[serde(default)]
    pub security_groups: Vec<String>,
    #[serde(default)]
    pub public_ip: bool,
}

impl Infra {
    pub fn load(path: &Path) -> Result<Infra> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        serde_norway::from_str(&text).with_context(|| format!("in {}", path.display()))
    }
}

/// Seconds a Lambda job must end before the function's own limit, so that it is ucnb
/// that says "timeout" and not Lambda that kills it without a word: time to write the
/// run's record (`history::WRITE_LIMIT`) and to report, with some to spare.
pub const LAMBDA_MARGIN: u64 = 10;

/// A schedule's name: the job's, with the one character a name may not hold swapped.
fn schedule_name(job: &str) -> String {
    job.replace('/', ".")
}

/// Five cron fields as EventBridge writes them: six fields, days of the week by name,
/// and `?` in whichever of the two day fields is not used.
pub fn aws_cron(schedule: &str) -> Result<String, String> {
    if let Some(problem) = crate::jobs::cron_problem(schedule) {
        return Err(problem);
    }
    let parts: Vec<&str> = schedule.split_whitespace().collect();
    // `*/n` has no meaning there, `first/n` does; a stepped range is written out.
    let field = |part: &str, low: u32| -> String {
        part.split(',')
            .map(|item| match item.split_once('/') {
                Some(("*", step)) => format!("{low}/{step}"),
                Some((range, step)) => match range.split_once('-') {
                    Some((from, to)) => (from.parse::<u32>().unwrap_or(0)
                        ..=to.parse::<u32>().unwrap_or(0))
                        .step_by(step.parse().unwrap_or(1))
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                    None => item.to_owned(),
                },
                None => item.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    // Days of the week are numbered differently there (1 is Sunday) and a range cannot
    // run past Saturday, so they are written out by name. 0 and 7 are both Sunday.
    const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
    let mut days = BTreeSet::new();
    for item in parts[4].split(',') {
        let (range, step) = item.split_once('/').unwrap_or((item, "1"));
        let (from, to) = match range.split_once('-') {
            Some((from, to)) => (from.parse().unwrap_or(0), to.parse().unwrap_or(0)),
            None if range == "*" => (0, 6),
            // "2/2" is every second day from Tuesday to the end of the week.
            None if item.contains('/') => (range.parse().unwrap_or(0), 6),
            None => (range.parse().unwrap_or(0), range.parse().unwrap_or(0)),
        };
        days.extend(
            (from..=to)
                .step_by(step.parse().unwrap_or(1))
                .map(|n: usize| n % 7),
        );
    }
    let (day_of_month, day_of_week) = match (parts[2] == "*", days.len() == 7) {
        (_, true) => (field(parts[2], 1), "?".to_owned()),
        (true, false) => (
            "?".to_owned(),
            days.iter().map(|d| DAYS[*d]).collect::<Vec<_>>().join(","),
        ),
        (false, false) => {
            return Err(format!(
                "schedule {schedule:?} limits both the day of the month and the day of the week: EventBridge can do one or the other, so leave one as *"
            ));
        }
    };
    Ok(format!(
        "cron({} {} {day_of_month} {} {day_of_week} *)",
        field(parts[0], 0),
        field(parts[1], 0),
        field(parts[3], 1)
    ))
}

/// The smallest CPU size Fargate sells with this much memory.
fn fargate_cpu(memory_mb: u32) -> Option<u32> {
    Some(match memory_mb.div_ceil(1024) {
        0..=2 => 256,
        3..=4 => 512,
        5..=8 => 1024,
        9..=16 => 2048,
        17..=30 => 4096,
        31..=60 => 8192,
        61..=120 => 16384,
        _ => return None,
    })
}

/// One job's command line: what follows `ucnb` in the container.
pub fn job_args(name: &str, job: &Job, job_root: &str) -> Vec<String> {
    // Always `/`: the plan may be made on Windows, the job runs on Linux.
    let inside = |file: &Path| {
        let file: Vec<_> = file
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        format!("{}/{}", job_root.trim_end_matches('/'), file.join("/"))
    };
    let mut args = vec![
        "--job".to_owned(),
        name.to_owned(),
        "--timeout".to_owned(),
        job.timeout.to_string(),
        // The rest is for Python, the runtime and what DuckDB does not count.
        "--memory-limit".to_owned(),
        format!("{}MB", u64::from(job.memory_mb) * 7 / 10),
        // In the status line, for the alert that goes with it.
        "--importance".to_owned(),
        format!("{:?}", job.importance).to_lowercase(),
    ];
    if job.write {
        args.push("--write".into());
    }
    if !job.workspace.is_empty() {
        args.extend(["--workspace".into(), job.workspace.join(",")]);
    }
    for (param, value) in &job.params {
        args.extend(["--param".into(), format!("{param}={value}")]);
    }
    if !job.needs.is_empty() {
        args.extend(["--needs".into(), job.needs.join(",")]);
    }
    if let Some(notebook) = &job.run {
        args.extend(["run".into(), inside(notebook)]);
        if let Some(out) = &job.out {
            args.extend(["--out-dir".into(), out.clone()]);
        }
        if job.python {
            args.push("--python".into());
        }
    } else if let Some(sql) = &job.sql {
        args.extend(["sql".into(), "--file".into(), inside(sql)]);
        if let Some(out) = &job.out {
            args.extend(["--out".into(), out.clone()]);
        }
    }
    args
}

/// Everything about the jobs that does not fit this platform. Each starts with its file.
pub fn problems(infra: &Infra, jobs: &BTreeMap<String, Job>) -> Vec<String> {
    let mut out = crate::infra::problems(infra);
    let group = &infra.schedule_group;
    let group_ok = !group.is_empty()
        && group.len() <= 64
        && group
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    match (infra.fold_history, &infra.lambda, &infra.fargate) {
        (Some(Platform::Lambda), None, _) | (Some(Platform::Fargate), _, None) => out.push(
            "infra/platform.yaml: fold_history names a platform that has no section".to_owned(),
        ),
        (Some(Platform::Lambda), Some(lambda), _) if lambda.timeout < LAMBDA_MARGIN + 30 => out.push(format!(
            "infra/platform.yaml: fold_history: lambda needs a function with a timeout of at least {} seconds",
            LAMBDA_MARGIN + 30
        )),
        _ => {}
    }
    if !group_ok || group == "default" {
        // "default" is where everyone else's schedules are: ucnb would remove them.
        out.push(format!(
            "schedule_group {group:?} must be a group for ucnb's jobs alone (letters, digits, - _ . and not \"default\")"
        ));
    }
    for (name, job) in jobs {
        let mut say = |problem: String| out.push(format!("jobs/{name}.yaml: {problem}"));
        if schedule_name(name).len() > 64 {
            say("the domain and job names together must be 63 characters or fewer".into());
        }
        if let Err(problem) = aws_cron(&job.schedule) {
            say(problem);
        }
        match (job.platform, &infra.lambda, &infra.fargate) {
            (Platform::Lambda, None, _) => say("the platform file has no lambda section".into()),
            (Platform::Fargate, _, None) => say("the platform file has no fargate section".into()),
            (Platform::Lambda, Some(lambda), _) => {
                if job.memory_mb > lambda.memory_mb {
                    say(format!(
                        "memory_mb {} is more than the Lambda function has ({}): use platform: fargate",
                        job.memory_mb, lambda.memory_mb
                    ));
                }
                if job.timeout + LAMBDA_MARGIN > lambda.timeout {
                    say(format!(
                        "timeout {} must be at least {LAMBDA_MARGIN} seconds under the Lambda function's ({}), so the job can say that it ran out of time",
                        job.timeout, lambda.timeout
                    ));
                }
            }
            (Platform::Fargate, _, Some(_)) => {
                if fargate_cpu(job.memory_mb).is_none() {
                    say(format!(
                        "memory_mb {}: sizes above 120 GB cannot be scheduled yet",
                        job.memory_mb
                    ));
                }
            }
        }
    }
    out
}

/// The schedule a job should have, as the Scheduler API takes it.
fn wanted(name: &str, job: &Job, infra: &Infra) -> Result<Value> {
    schedule(
        infra,
        name,
        job_args(name, job, &infra.job_root),
        job.platform,
        job.memory_mb,
        &aws_cron(&job.schedule).map_err(|e| anyhow!(e))?,
        &job.timezone,
        job.description.as_deref().unwrap_or_default(),
    )
}

/// The hourly schedule that folds the run history, if the platform asks for one.
fn fold_schedule(infra: &Infra) -> Result<Option<Value>> {
    let Some(platform) = infra.fold_history else {
        return Ok(None);
    };
    // Ten minutes, or what the function allows: its own limit would end the fold
    // unheard, where ucnb's ends it with a record of why.
    let timeout = match (platform, &infra.lambda) {
        (Platform::Lambda, Some(lambda)) => lambda.timeout.saturating_sub(LAMBDA_MARGIN).min(600),
        _ => 600,
    };
    let timeout = timeout.to_string();
    const MEMORY_MB: u32 = 1024;
    // If the history is not gathered, someone should hear.
    let mut args = vec!["--job", FOLD, "--timeout", &timeout, "--importance", "high"];
    // As for any job: 70% for DuckDB. In Lambda, ucnb takes it from the function's size.
    let limit = format!("{}MB", MEMORY_MB * 7 / 10);
    if platform == Platform::Fargate {
        args.extend(["--memory-limit", &limit]);
    }
    args.extend(["jobs", "fold"]);
    schedule(
        infra,
        FOLD,
        args.into_iter().map(str::to_owned).collect(),
        platform,
        MEMORY_MB,
        // Past the hour, when the runs that start on it have had time to end.
        "cron(7 * * * ? *)",
        "UTC",
        "Gathers the run history into its daily files",
    )
    .map(Some)
}

/// One schedule: `ucnb` with these arguments, on this platform, at these times.
#[allow(clippy::too_many_arguments)]
fn schedule(
    infra: &Infra,
    name: &str,
    args: Vec<String>,
    platform: Platform,
    memory_mb: u32,
    expression: &str,
    timezone: &str,
    description: &str,
) -> Result<Value> {
    let mut target = match platform {
        Platform::Lambda => {
            let lambda = infra.lambda.as_ref().context("no lambda section")?;
            json!({
                "Arn": lambda.function,
                "Input": json!({"job": name, "args": args}).to_string(),
            })
        }
        Platform::Fargate => {
            let fargate = infra.fargate.as_ref().context("no fargate section")?;
            if fargate.subnets.is_empty() {
                bail!(
                    "infra/platform.yaml: fargate.subnets is empty: put in the subnets jobs run in (the Subnets output of the stack, if it makes the network)"
                );
            }
            // With none named, a task gets the network's default group, which lets
            // everything out: not the HTTPS-only one the stack made.
            let made = infra
                .stack
                .as_ref()
                .is_some_and(|stack| stack.network.is_some());
            if made && fargate.security_groups.is_empty() {
                bail!(
                    "infra/platform.yaml: fargate.security_groups is empty: put in the SecurityGroup output of the stack, or jobs run in the network's default group"
                );
            }
            let cpu = fargate_cpu(memory_mb).context("memory above 120 GB")?;
            json!({
                "Arn": fargate.cluster,
                "EcsParameters": {
                    "TaskDefinitionArn": fargate.task_definition,
                    "LaunchType": "FARGATE",
                    "TaskCount": 1,
                    "NetworkConfiguration": {"awsvpcConfiguration": {
                        "Subnets": fargate.subnets,
                        "SecurityGroups": fargate.security_groups,
                        "AssignPublicIp": if fargate.public_ip { "ENABLED" } else { "DISABLED" },
                    }},
                },
                // For a task, the input is what this run changes in the task definition.
                "Input": json!({
                    "containerOverrides": [{"name": fargate.container, "command": args}],
                    "cpu": cpu.to_string(),
                    "memory": memory_mb.to_string(),
                }).to_string(),
            })
        }
    };
    target["RoleArn"] = json!(infra.scheduler_role);
    // If the job cannot be started (throttled, a role not ready), try for an hour and
    // stop: a run started hours late is worse than a run that is seen to be missing.
    // This is about starting; a job that starts and fails is not started again.
    target["RetryPolicy"] = json!({"MaximumEventAgeInSeconds": 3600, "MaximumRetryAttempts": 3});
    Ok(json!({
        "GroupName": infra.schedule_group,
        "ScheduleExpression": expression,
        "ScheduleExpressionTimezone": timezone,
        "State": "ENABLED",
        "Description": description.chars().take(512).collect::<String>(),
        "FlexibleTimeWindow": {"Mode": "OFF"},
        "Target": target,
    }))
}

/// Where what is there differs from what is wanted, as the names of the settings. What
/// is there may hold more (the service fills in its own defaults): only what ucnb sets
/// is compared.
fn differences(want: &Value, got: &Value, at: &str, out: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(want), _) => {
            for (key, want) in want {
                let at = if at.is_empty() {
                    key.clone()
                } else {
                    format!("{at}.{key}")
                };
                differences(want, got.get(key).unwrap_or(&Value::Null), &at, out);
            }
        }
        // An empty description comes back as none at all.
        (Value::String(want), Value::Null) if want.is_empty() => {}
        (Value::String(w), Value::String(g)) if w != g => {
            // The input is JSON in a string: the same JSON written another way is the same.
            let json = |s: &str| serde_json::from_str::<Value>(s).ok();
            if json(w).is_none() || json(w) != json(g) {
                out.push(at.to_owned());
            }
        }
        _ if want != got => out.push(at.to_owned()),
        _ => {}
    }
}

/// One change to make.
#[derive(Debug)]
pub enum Step {
    Create(String, Value),
    /// With the names of the settings that differ.
    Update(String, Value, Vec<String>),
    Delete(String),
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Step::Create(name, body) => write!(
                f,
                "create  {name}  {} {}",
                body["ScheduleExpression"].as_str().unwrap_or_default(),
                body["ScheduleExpressionTimezone"]
                    .as_str()
                    .unwrap_or_default()
            ),
            Step::Update(name, _, changed) => {
                write!(f, "update  {name}  ({})", changed.join(", "))
            }
            Step::Delete(name) => write!(f, "delete  {name}"),
        }
    }
}

/// The Scheduler API, signed the way every AWS API is.
pub struct Scheduler {
    http: reqwest::Client,
    base: String,
    region: String,
    group: String,
    keys: aws_credential_types::Credentials,
}

impl Scheduler {
    /// Credentials come from AWS's usual places: environment, profile, or the role of
    /// the machine or CI job this runs on.
    pub async fn new(infra: &Infra) -> Result<Scheduler> {
        use aws_credential_types::provider::ProvideCredentials;
        let cfg = aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await;
        let keys = cfg
            .credentials_provider()
            .context("no AWS credentials were found")?
            .provide_credentials()
            .await
            .map_err(|e| anyhow!("no AWS credentials were found: {e}"))?;
        Ok(Scheduler {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(15))
                .timeout(std::time::Duration::from_secs(60))
                .build()?,
            base: match &infra.endpoint {
                Some(endpoint) => endpoint.trim_end_matches('/').to_owned(),
                None => format!("https://scheduler.{}.amazonaws.com", infra.region),
            },
            region: infra.region.clone(),
            group: infra.schedule_group.clone(),
            keys,
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.base))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let body = body
            .map(serde_json::to_vec)
            .transpose()?
            .unwrap_or_default();
        let req = self
            .http
            .request(method.clone(), url.clone())
            .header("content-type", "application/json")
            .body(body.clone());
        let res = crate::ai::sign(
            req,
            method.as_str(),
            &url,
            &body,
            &self.keys,
            &self.region,
            "scheduler",
            "application/json",
        )?
        .send()
        .await
        .context("cannot reach EventBridge Scheduler")?;
        let status = res.status();
        let text = res.text().await?;
        if status == reqwest::StatusCode::NOT_FOUND && path == "/schedules" {
            bail!(
                "the schedule group {:?} does not exist in {}: it is made with the rest of the platform, not by ucnb",
                self.group,
                self.region
            );
        }
        if !status.is_success() {
            let said: String = crate::sql::scrub(&text, self.keys.secret_access_key())
                .chars()
                .take(300)
                .collect();
            bail!("EventBridge Scheduler refused {method} {path} ({status}): {said}");
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// The names of every schedule in the group.
    async fn names(&self) -> Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        let mut next: Option<String> = None;
        loop {
            let mut query = vec![
                ("ScheduleGroup", self.group.as_str()),
                ("MaxResults", "100"),
            ];
            if let Some(token) = &next {
                query.push(("NextToken", token));
            }
            let page = self.call(Method::GET, "/schedules", &query, None).await?;
            for schedule in page["Schedules"].as_array().into_iter().flatten() {
                names.extend(schedule["Name"].as_str().map(str::to_owned));
            }
            next = page["NextToken"].as_str().map(str::to_owned);
            if next.is_none() {
                return Ok(names);
            }
        }
    }

    /// What has to change for the group to match the jobs, and how many already do.
    pub async fn plan(
        &self,
        infra: &Infra,
        jobs: &BTreeMap<String, Job>,
    ) -> Result<(Vec<Step>, usize)> {
        let mut there = self.names().await?;
        let mut steps = Vec::new();
        let mut same = 0;
        let mut wanted_all = Vec::new();
        for (name, job) in jobs {
            wanted_all.push((schedule_name(name), wanted(name, job, infra)?));
        }
        wanted_all.extend(fold_schedule(infra)?.map(|want| (FOLD.to_owned(), want)));
        for (schedule, want) in wanted_all {
            if !there.remove(&schedule) {
                steps.push(Step::Create(schedule, want));
                continue;
            }
            let got = self
                .call(
                    Method::GET,
                    &format!("/schedules/{schedule}"),
                    &[("groupName", &self.group)],
                    None,
                )
                .await?;
            let mut changed = Vec::new();
            differences(&want, &got, "", &mut changed);
            if changed.is_empty() {
                same += 1;
            } else {
                steps.push(Step::Update(schedule, want, changed));
            }
        }
        steps.extend(there.into_iter().map(Step::Delete));
        Ok((steps, same))
    }

    pub async fn apply(&self, step: &Step) -> Result<()> {
        match step {
            Step::Create(name, body) => {
                self.call(Method::POST, &format!("/schedules/{name}"), &[], Some(body))
                    .await?
            }
            // An update replaces the whole schedule, which is what is wanted.
            Step::Update(name, body, _) => {
                self.call(Method::PUT, &format!("/schedules/{name}"), &[], Some(body))
                    .await?
            }
            Step::Delete(name) => {
                self.call(
                    Method::DELETE,
                    &format!("/schedules/{name}"),
                    &[("groupName", &self.group)],
                    None,
                )
                .await?
            }
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_the_stack_makes_must_be_copied_in_whole() {
        let job: Job = serde_norway::from_str(
            "sql: sql/report.sql\nschedule: \"15 6 * * *\"\nplatform: fargate\ntimeout: 300\nmemory_mb: 2048\n",
        )
        .unwrap();
        let platform = |fargate: &str| {
            let text = format!(
                "region: eu-west-1\nschedule_group: g\nscheduler_role: arn:aws:iam::1:role/s\njob_root: /work\nfargate: {{cluster: 'arn:aws:ecs:eu-west-1:1:cluster/c', task_definition: 'arn:aws:ecs:eu-west-1:1:task-definition/t', container: ucnb{fargate}}}\nstack: {{image: i, network: {{cidr: 10.40.0.0/16}}}}\n"
            );
            serde_norway::from_str::<Infra>(&text).unwrap()
        };
        let said =
            |fargate: &str| wanted("a/b", &job, &platform(fargate)).map_err(|e| e.to_string());
        assert!(said("").unwrap_err().contains("fargate.subnets is empty"));
        assert!(
            said(", subnets: [subnet-1]")
                .unwrap_err()
                .contains("fargate.security_groups is empty")
        );
        assert!(said(", subnets: [subnet-1], security_groups: [sg-1]").is_ok());
    }

    #[test]
    fn a_scheduled_job_is_told_what_to_wait_for() {
        let job: Job = serde_norway::from_str(
            "sql: sql/report.sql\nschedule: \"15 6 * * *\"\nplatform: lambda\ntimeout: 300\nmemory_mb: 2048\nneeds: [trading/positions, risk/exposure]\n",
        )
        .unwrap();
        let args = job_args("risk/report", &job, "/var/task").join(" ");
        assert!(
            args.contains(
                "--needs trading/positions,risk/exposure sql --file /var/task/sql/report.sql"
            ),
            "{args}"
        );
    }

    #[test]
    fn cron_is_rewritten_for_eventbridge() {
        for (ours, theirs) in [
            ("15 6 * * *", "cron(15 6 * * ? *)"),
            ("*/15 * * * *", "cron(0/15 * * * ? *)"),
            ("0 8 1 * *", "cron(0 8 1 * ? *)"),
            ("0 8 */2 1,7 *", "cron(0 8 1/2 1,7 ? *)"),
            ("0 9 * * 1-5", "cron(0 9 ? * MON,TUE,WED,THU,FRI *)"),
            // Friday to Sunday, with Sunday as 7: a range EventBridge cannot write.
            ("0 9 * * 5-7", "cron(0 9 ? * SUN,FRI,SAT *)"),
            ("0 9 * * 0,7", "cron(0 9 ? * SUN *)"),
            ("0 9 * * 1/2", "cron(0 9 ? * MON,WED,FRI *)"),
            ("0 9 * * 0-6", "cron(0 9 * * ? *)"),
            ("10-50/20 0 * * *", "cron(10,30,50 0 * * ? *)"),
        ] {
            assert_eq!(aws_cron(ours).as_deref(), Ok(theirs), "{ours}");
        }
        assert!(
            aws_cron("0 9 1 * 1")
                .unwrap_err()
                .contains("one or the other")
        );
        assert!(aws_cron("0 9 * *").is_err());
    }

    #[test]
    fn only_what_ucnb_sets_is_compared() {
        let want = json!({"State": "ENABLED", "Description": "", "Target": {"Arn": "a", "Input": "{\"a\":1,\"b\":2}"}});
        let got = json!({"State": "ENABLED", "Arn": "x", "CreationDate": 1,
            "Target": {"Arn": "a", "Input": "{\"b\": 2, \"a\": 1}", "RetryPolicy": {}}});
        let mut out = Vec::new();
        differences(&want, &got, "", &mut out);
        assert!(out.is_empty(), "{out:?}");
        let got = json!({"State": "DISABLED", "Target": {"Arn": "a", "Input": "{\"a\":2}"}});
        differences(&want, &got, "", &mut out);
        assert_eq!(out, ["State", "Target.Input"]);
    }

    #[test]
    fn fargate_cpu_is_the_smallest_sold_with_the_memory() {
        for (mb, cpu) in [
            (512, 256),
            (2048, 256),
            (3072, 512),
            (8192, 1024),
            (16384, 2048),
            (30720, 4096),
            (32768, 8192),
            (122880, 16384),
        ] {
            assert_eq!(fargate_cpu(mb), Some(cpu), "{mb}");
        }
        assert_eq!(fargate_cpu(249856), None);
    }
}
