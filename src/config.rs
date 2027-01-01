//! Per-user configuration. No secrets live here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const EXAMPLE: &str = r#"[server]
port = 8642
notebook_dir = "."
max_rows = 10000
read_only = true

# One block per workspace. They can be different accounts with different
# sign-ins; every catalog from every workspace is queryable side by side.
[workspaces.prod]
host = "https://<workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
# DuckDB reserves the names main, temp, system and memory, so a catalog
# called `main` must have a prefix. Here it is queried as `prod_main`.
prefix = "prod_"
# profile = "PROD"
# extensions = ["azure"]

# [workspaces.uat]
# host = "https://<other-workspace>.cloud.databricks.com"
# catalogs = ["main"]
# aws_region = "eu-west-2"
# profile = "UAT"
# Two workspaces with a catalog of the same name need a prefix on one:
# this one's `main` is then queried as `uat_main`.
# prefix = "uat_"

# The model behind Ask. It is sent the question and column names and types, never rows.
# A Databricks serving endpoint:
# [ai]
# endpoint = "<serving-endpoint-name>"
# workspace = "prod"
# Or any server that speaks the OpenAI chat API, a model on this machine included
# (leave the secret out if it wants no key):
# [ai]
# provider = "openai"
# url = "http://localhost:11434/v1"
# model = "llama3.1"
# secret = "env:OPENAI_API_KEY"
# Or Amazon Bedrock (the secret is the same JSON keys as an S3 source; without one,
# AWS's usual places are tried):
# [ai]
# provider = "bedrock"
# region = "eu-west-1"
# model = "eu.anthropic.claude-sonnet-4-5-20250929-v1:0"
# secret = "aws-sm:prod/ucnb/bedrock"

# Data outside Unity Catalog. The credential is looked up when ucnb starts;
# only where to find it goes here. Then read it in SQL by its address,
# e.g. FROM 's3://ref-bucket/prices/latest.parquet'.
# [sources.ref_prices]
# kind = "s3"
# scope = "s3://ref-bucket/prices/"
# region = "eu-west-2"
# secret = "aws-sm:ref/prices-reader"
#
# [sources.partner_api]
# kind = "http"
# scope = "https://api.partner.example/"
# secret = "databricks:prod/etl/partner-token"
#
# A PostgreSQL database is attached as a catalog named after the source:
# FROM orders_db.public.orders. Read-only unless it says write = true and
# read_only is false; a job's --write makes every database writable.
# [sources.orders_db]
# kind = "postgres"
# scope = "postgres://db.example.com:5432/orders"
# username = "reader"
# secret = "env:ORDERS_DB_PASSWORD"
# write = true
#
# An AWS Glue catalog (Iceberg tables only), attached the same way:
# FROM lake.sales.orders. The secret is the same JSON as for kind = "s3".
# [sources.lake]
# kind = "glue"
# scope = "glue://123456789012"
# region = "eu-west-1"
# secret = "aws-sm:prod/ucnb/glue-reader"
#
# An Amazon Athena workgroup (one that runs the DuckDB engine): FROM ath.sales.orders.
# [sources.ath]
# kind = "athena"
# scope = "athena://eu-west-1/my-duckdb-workgroup"
# secret = "aws-sm:prod/ucnb/athena-reader"
#
# Amazon Redshift lists no tables; it is sent its own SQL:
#   FROM redshift_query('rs', 'SELECT ... FROM public.orders')
# WARNING: ucnb's read-only mode does not apply to it. Whatever SQL is sent runs with
# the Redshift permissions of these keys, so give them SELECT only.
# [sources.rs]
# kind = "redshift"
# scope = "redshift://my-wg.123456789012.eu-west-1.redshift-serverless.amazonaws.com/dev"
# secret = "aws-sm:prod/ucnb/redshift-reader"
#
# An Iceberg REST catalog, e.g. a Databricks share read as Iceberg: FROM shared.sales.orders.
# The secret is a bearer token, or JSON with client_id and client_secret.
# [sources.shared]
# kind = "iceberg"
# scope = "https://dbc-1234.cloud.databricks.com/api/2.0/delta-sharing/metastores/<id>/iceberg"
# warehouse = "my_share"
# secret = "env:SHARE_TOKEN"
#
# A Delta Sharing share from any sharing server (the endpoint and bearerToken of the
# provider's .share file): FROM partner.sales.orders.
# [sources.partner]
# kind = "delta_sharing"
# scope = "https://sharing.partner.example/delta-sharing/"
# share = "my_share"
# secret = "env:PARTNER_SHARE_TOKEN"
#
# Lakebase is Postgres too. Its password is a token that ucnb asks the
# workspace for, with your sign-in, and renews while it runs.
# [sources.lake]
# kind = "postgres"
# scope = "postgres://ep-example.database.eu-west-1.databricks.com/databricks_postgres"
# username = "you@example.com"
# secret = "lakebase:prod/projects/my-project/branches/production/endpoints/my-compute"

# Limit what SQL can reach. With "enforce", SQL can only read from the
# workspaces and sources in this file plus the entries in `allow`, cannot
# read or write local files outside `allow`, and cannot install extensions.
# The storage buckets behind your Unity Catalog tables must be listed.
# [network]
# mode = "enforce"
# allow = ["s3://my-uc-table-bucket/", "/home/me/data/"]

# Python cells. Off by default: Python runs on this computer with your own
# access to files and the network (it is not sandboxed). It needs `uv`
# installed. Data is reached with ucnb.sql("..."), which returns a
# pyarrow.Table; ucnb's credentials are never given to Python.
# [python]
# enabled = true
# packages = ["pandas", "numpy"]
# Or a pip requirements file, with pinned versions. For a private index
# (Artifactory, a company PyPI) set UV_DEFAULT_INDEX in the environment.
# requirements = "/etc/ucnb/requirements.txt"
# PySpark-style code (spark.table(...), spark.sql(...), DataFrame calls) run
# as SQL through ucnb. There is no Spark: it is translated by SQLFrame.
# spark = true

# Run history: every job run given a name (--job) leaves a record here of how
# it ended, and `ucnb jobs fold`, run hourly, gathers them into one Parquet
# file per day. A folder, or s3://bucket/folder with its region.
# [history]
# url = "s3://ucnb-history/prod"
# region = "eu-west-1"

# `ucnb hub`: one address for a team. Each person gets a ucnb of their own,
# started on their first visit and stopped when idle. It must sit behind a
# proxy that signs people in and names them in a header, and be reachable
# from that proxy only: the hub believes the header.
# [hub]
# listen = "127.0.0.1:8640"
# user_header = "x-forwarded-email"
# public_url = "https://ucnb.example.com"
# idle_seconds = 1800
# spare = 1
# max_sessions = 20
# Behind an AWS Application Load Balancer that signs people in, in place of
# user_header: the load balancer's signed token is checked, so nothing has to
# be taken on trust.
# [hub.alb]
# arn = "arn:aws:elasticloadbalancing:eu-west-1:123456789012:loadbalancer/app/ucnb/0123456789abcdef"
# region = "eu-west-1"
# claim = "email"
# Keep each person's notebooks in a bucket, in a folder of their own, so they
# are still there after their session has stopped. Only the hub reads and
# writes the bucket.
# [hub.notebooks]
# bucket = "ucnb-notebooks"
# region = "eu-west-1"
# prefix = "notebooks"
# A container per person on ECS instead of a process on the hub's machine.
# Fargate unless capacity_provider names another (an EC2 scaling group).
# [hub.ecs]
# region = "eu-west-1"
# cluster = "ucnb"
# task_definition = "ucnb-session"
# container = "ucnb"
# subnets = ["subnet-0abc"]
# security_groups = ["sg-0abc"]

# Genie spaces people can ask from a notebook cell.
# [genie.sales]
# space_id = "<genie-space-id>"
# workspace = "prod"
"#;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: Server,
    /// Shorthand for a single workspace named `default`. Always `None`
    /// after [`Config::parse`]; read `workspaces` instead.
    #[serde(default)]
    workspace: Option<Workspace>,
    #[serde(default)]
    pub workspaces: BTreeMap<String, Workspace>,
    pub ai: Option<Ai>,
    /// Genie spaces by a short name of your choosing.
    #[serde(default)]
    pub genie: BTreeMap<String, Genie>,
    /// Data outside Unity Catalog, by a short name of your choosing.
    #[serde(default)]
    pub sources: BTreeMap<String, Source>,
    /// Which hosts and folders SQL may reach.
    #[serde(default)]
    pub network: Network,
    /// Python cells.
    #[serde(default)]
    pub python: Python,
    /// `ucnb hub`: one address for many people.
    #[serde(default)]
    pub hub: Hub,
    /// Where every job run leaves its record.
    #[serde(default)]
    pub history: Option<History>,
    /// The notebook's Jobs page.
    #[serde(default)]
    pub jobs: Jobs,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Jobs {
    /// The jobs repository's top folder: with it the page also shows what the
    /// schedules say (missed, awaited, scheduled).
    pub root: Option<PathBuf>,
    /// Seconds between the page's refreshes. 0: only when asked.
    pub refresh: u64,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            root: None,
            refresh: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    /// A folder, or `s3://bucket/folder`.
    pub url: String,
    /// The bucket's region.
    #[serde(default)]
    pub region: Option<String>,
    /// Another store that speaks the S3 API, or a stand-in for tests.
    #[serde(default)]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hub {
    pub listen: std::net::SocketAddr,
    /// The header in which the proxy in front names the signed-in person.
    pub user_header: Option<String>,
    /// A session nobody has used for this long is stopped.
    pub idle_seconds: u64,
    /// Sessions kept started and unclaimed, so the next person does not wait.
    pub spare: usize,
    pub max_sessions: usize,
    /// How long a request waits for a session to start before the person is shown
    /// "starting" instead. Keep it under the proxy's own time limit.
    pub wait_seconds: u64,
    /// The address people open the hub at, such as `https://ucnb.example.com`. With it,
    /// "Sign in with browser" works: Databricks sends the browser back here.
    pub public_url: Option<String>,
    /// Take the person from an AWS load balancer's signed token instead of a header.
    pub alb: Option<HubAlb>,
    /// Keep each person's notebooks in a bucket, so they outlive a session.
    pub notebooks: Option<HubNotebooks>,
    /// Run each session as an ECS task. Without it, sessions are processes on the
    /// hub's own machine.
    pub ecs: Option<HubEcs>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubEcs {
    pub region: String,
    pub cluster: String,
    pub task_definition: String,
    /// The container's name in the task definition.
    pub container: String,
    pub subnets: Vec<String>,
    #[serde(default)]
    pub security_groups: Vec<String>,
    #[serde(default)]
    pub public_ip: bool,
    /// The port a session listens on.
    #[serde(default = "session_port")]
    pub port: u16,
    /// Run on this capacity provider (an EC2 scaling group, say) instead of Fargate.
    #[serde(default)]
    pub capacity_provider: Option<String>,
    /// Another address for the ECS API: a stand-in, for tests.
    #[serde(default)]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubAlb {
    /// The load balancer that signs people in: only its word is taken.
    pub arn: String,
    pub region: String,
    /// Which of the person's details names them.
    #[serde(default = "email")]
    pub claim: String,
    /// Another address for the load balancer's public keys: a stand-in, for tests.
    #[serde(default)]
    pub keys_url: Option<String>,
}

fn email() -> String {
    "email".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubNotebooks {
    pub bucket: String,
    pub region: String,
    /// A folder in the bucket to keep them under.
    #[serde(default)]
    pub prefix: String,
    /// Another store that speaks the S3 API (MinIO, R2), or a stand-in for tests.
    #[serde(default)]
    pub endpoint: Option<String>,
}

fn session_port() -> u16 {
    8642
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            listen: ([127, 0, 0, 1], 8640).into(),
            user_header: None,
            idle_seconds: 1800,
            spare: 0,
            max_sessions: 20,
            wait_seconds: 20,
            public_url: None,
            alb: None,
            notebooks: None,
            ecs: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Python {
    /// Off unless switched on: a Python cell runs code on this computer
    /// with the user's own access to files and the network.
    #[serde(default)]
    pub enabled: bool,
    /// Extra packages for Python cells, as pip requirements (`pandas`,
    /// `numpy>=2`). pyarrow is always there.
    #[serde(default)]
    pub packages: Vec<String>,
    /// A pip requirements file to install as well, given to uv as it is. Unlike
    /// `packages` it may hold pins, hashes and index options: it is the operator's own.
    #[serde(default)]
    pub requirements: Option<PathBuf>,
    /// Give Python cells a PySpark-style `spark` (made with SQLFrame) whose
    /// DataFrame code runs as SQL through ucnb. Adds the `sqlframe` package.
    #[serde(default)]
    pub spark: bool,
}

/// What `python.spark` installs. The shim uses SQLFrame internals, so the
/// major version is held; CI builds a fresh environment and would show a break.
const SQLFRAME: &str = "sqlframe>=4.13,<5";

impl Python {
    /// Every package the Python environment needs besides pyarrow.
    pub fn env_packages(&self) -> Vec<String> {
        let mut all = self.packages.clone();
        if self.spark {
            all.push(SQLFRAME.to_owned());
        }
        all
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    #[serde(default)]
    pub mode: NetworkMode,
    /// Extra places SQL may read: `s3://bucket/`, `https://host/` or an
    /// absolute folder. Workspaces and sources are allowed automatically.
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// SQL can reach any address and any local file.
    #[default]
    Off,
    /// SQL can reach only the allowed hosts, buckets and folders.
    Enforce,
}

/// Plain HTTP is only acceptable to this machine. The host is parsed:
/// `http://localhost.evil.test` is not loopback.
fn is_loopback_http(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "localhost"))
    })
}

/// `scheme://host/` of a URL: the finest rule DuckDB applies reliably
/// (it matches a path as text, so `/ok/../other` passes an `/ok/` rule).
fn host_level(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split('/').next()?;
    let ok = !scheme.is_empty()
        && scheme.chars().all(|c| c.is_ascii_alphanumeric())
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'));
    ok.then(|| format!("{scheme}://{host}/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    S3,
    Http,
    Sftp,
    /// A PostgreSQL database (Lakebase included), attached (read-only unless write mode is on) as a
    /// catalog named after the source.
    Postgres,
    /// An AWS Glue catalog of Iceberg tables, attached the same way.
    Glue,
    /// An Amazon Athena workgroup, attached the same way (AWS's own extension).
    Athena,
    /// An Amazon Redshift cluster or workgroup. It lists no tables: it is queried with
    /// `redshift_query('<name>', '<Redshift SQL>')`, and ucnb's read-only mode does not reach it.
    Redshift,
    /// An Iceberg REST catalog (a Databricks share read as Iceberg, Polaris, Lakekeeper, ...),
    /// attached the same way.
    Iceberg,
    /// A Delta Sharing share: ucnb asks the sharing server for each table's files and
    /// shows them as views in a catalog named after the source. Read-only by nature.
    DeltaSharing,
}

impl SourceKind {
    /// Whether this source is a database attached as a catalog, not files read by address.
    pub fn is_database(self) -> bool {
        matches!(
            self,
            Self::Postgres
                | Self::Glue
                | Self::Athena
                | Self::Redshift
                | Self::Iceberg
                | Self::DeltaSharing
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub kind: SourceKind,
    /// The URL prefix the credential is valid for, e.g. `s3://bucket/path/`.
    /// For a database, its address: `postgres://host:5432/database`.
    pub scope: String,
    /// Where the credential is kept: `env:NAME`, `aws-sm:<name>[#field]`,
    /// `databricks:<workspace>/<scope>/<key>`, or for Lakebase
    /// `lakebase:<workspace>/<endpoint>`. Never the credential itself.
    #[serde(default)]
    pub secret: Option<String>,
    /// S3: the bucket's region.
    #[serde(default)]
    pub region: Option<String>,
    /// S3-compatible stores: `host:port`, with `http://` in front for no TLS.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// SFTP and Postgres: the account. SFTP: its port and, instead of a
    /// password, a key file.
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub key_path: Option<PathBuf>,
    /// A database: writable when the notebook is not read-only. A job's
    /// `--write` makes every database source writable without it.
    #[serde(default)]
    pub write: bool,
    /// Iceberg: the warehouse to attach (for a Databricks share, the share's name).
    /// Delta Sharing: the share.
    #[serde(default, alias = "share")]
    pub warehouse: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Genie {
    pub space_id: String,
    /// Which workspace the space lives in. Optional when there is only one.
    #[serde(default)]
    pub workspace: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    pub port: u16,
    pub notebook_dir: PathBuf,
    pub max_rows: usize,
    pub read_only: bool,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            port: 8642,
            notebook_dir: PathBuf::from("."),
            max_rows: 10_000,
            read_only: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub host: String,
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub aws_region: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    /// Extra DuckDB extensions to load, e.g. `azure`.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Detach and re-attach catalogs whenever the token rotates. On by
    /// default: the unity_catalog extension keeps the token a catalog was
    /// attached with, so a replaced secret alone leaves it on the old one.
    #[serde(default = "yes")]
    pub reattach_on_refresh: bool,
    /// OAuth client for "Sign in with browser". Default: Databricks' own
    /// `databricks-cli` client. A custom app must allow the redirect
    /// `http://localhost:8020`.
    #[serde(default)]
    pub oauth_client_id: Option<String>,
    /// Put in front of each catalog name to form the name it is queried by.
    #[serde(default)]
    pub prefix: String,
}

impl Workspace {
    /// The name a catalog is attached and queried under.
    pub fn alias(&self, catalog: &str) -> String {
        format!("{}{catalog}", self.prefix)
    }
}

/// Who runs the model that Ask sends questions to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// A Databricks model serving endpoint, through a signed-in workspace.
    #[default]
    Databricks,
    /// Any server that speaks the OpenAI chat API: OpenAI, a gateway, or a model running
    /// on this machine (Ollama, LM Studio, llama.cpp, vLLM).
    Openai,
    /// Amazon Bedrock.
    Bedrock,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ai {
    #[serde(default)]
    pub provider: Provider,
    /// Databricks: the serving endpoint's name.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Databricks: which workspace serves the model. Optional when there is only one.
    #[serde(default)]
    pub workspace: Option<String>,
    /// OpenAI-style: the API's base address, e.g. `http://localhost:11434/v1`.
    /// Bedrock: an address to use in place of AWS's own for the region (optional).
    #[serde(default)]
    pub url: Option<String>,
    /// OpenAI-style and Bedrock: the model to ask.
    #[serde(default)]
    pub model: Option<String>,
    /// Bedrock: the AWS region.
    #[serde(default)]
    pub region: Option<String>,
    /// Where the credential is kept, as for a source. OpenAI-style: an API key (none for
    /// most models on this machine). Bedrock: AWS keys as JSON (none: AWS's usual places).
    #[serde(default)]
    pub secret: Option<String>,
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn yes() -> bool {
    true
}

/// Database names DuckDB will not let a catalog be attached as.
const RESERVED: [&str; 4] = ["main", "temp", "system", "memory"];

/// Workspace names and prefixes end up inside SQL identifiers.
fn is_ident(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Config {
    /// Every place SQL may reach when the allowlist is enforced.
    pub fn allowed(&self) -> Vec<String> {
        let hosts = self.workspaces.values().map(|w| w.host.as_str());
        let scopes = self.sources.values().map(|s| s.scope.as_str());
        let mut all: Vec<String> = hosts
            .chain(scopes)
            .filter_map(host_level)
            .chain(self.network.allow.iter().cloned())
            .collect();
        all.sort();
        all.dedup();
        all
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text).context("config file is not valid")?;
        if cfg.server.max_rows == 0 {
            bail!("server.max_rows must be at least 1");
        }
        if let Some(single) = cfg.workspace.take()
            && cfg.workspaces.insert("default".into(), single).is_some()
        {
            bail!("use either [workspace] or [workspaces.default], not both");
        }
        let mut aliases = BTreeSet::new();
        for (name, ws) in &mut cfg.workspaces {
            if name.is_empty() || !is_ident(name) {
                bail!("workspace name {name:?} may only use letters, digits and _");
            }
            if !is_ident(&ws.prefix) {
                bail!("workspaces.{name}.prefix may only use letters, digits and _");
            }
            ws.host = ws.host.trim().trim_end_matches('/').to_owned();
            if !ws.host.starts_with("https://") && !is_loopback_http(&ws.host) {
                bail!("workspaces.{name}.host must start with https://");
            }
            if let Some(id) = &ws.oauth_client_id
                && (id.is_empty()
                    || !id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
            {
                bail!("workspaces.{name}.oauth_client_id is not a valid client id");
            }
            if ws.catalogs.is_empty() || ws.catalogs.iter().any(|c| c.trim().is_empty()) {
                bail!("workspaces.{name}.catalogs needs at least one catalog name");
            }
            // Interpolated into INSTALL/LOAD, so keep them to plain names.
            if let Some(bad) = ws.extensions.iter().find(|e| !is_name(e)) {
                bail!("workspaces.{name}.extensions: {bad:?} is not a valid extension name");
            }
            for c in &ws.catalogs {
                let alias = ws.alias(c);
                // DuckDB keeps these names for itself and refuses to attach under them.
                if RESERVED.contains(&alias.to_lowercase().as_str()) {
                    bail!(
                        "DuckDB reserves the name {alias:?}, so that catalog needs a prefix: add e.g. \
                         prefix = \"{name}_\" under [workspaces.{name}] and query it as {name}_{c}"
                    );
                }
                if !aliases.insert(alias.clone()) {
                    bail!(
                        "catalog name {alias:?} is used twice; give one workspace a prefix, \
                         e.g. prefix = \"{name}_\" under [workspaces.{name}]"
                    );
                }
            }
        }
        let only = (cfg.workspaces.len() == 1)
            .then(|| cfg.workspaces.keys().next().cloned())
            .flatten();
        for (name, g) in &mut cfg.genie {
            if name.is_empty() || !is_ident(name) {
                bail!("genie name {name:?} may only use letters, digits and _");
            }
            // The id goes into a URL path.
            if g.space_id.is_empty()
                || !g
                    .space_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                bail!("genie.{name}.space_id is not a valid space id");
            }
            match &g.workspace {
                Some(w) if !cfg.workspaces.contains_key(w) => {
                    bail!("genie.{name}.workspace {w:?} is not one of the configured workspaces")
                }
                Some(_) => {}
                None if only.is_some() => g.workspace = only.clone(),
                None => bail!("set genie.{name}.workspace to the workspace that holds the space"),
            }
        }
        // DuckDB matches catalog names whatever their case.
        let mut catalogs: BTreeSet<String> = aliases.iter().map(|a| a.to_lowercase()).collect();
        for (name, src) in &mut cfg.sources {
            // A scope is matched as a prefix: end it at a boundary, so
            // `https://host` cannot also cover `https://host.evil.test`.
            if !src.scope.ends_with('/') {
                src.scope.push('/');
            }
            if name.is_empty() || !is_ident(name) {
                bail!("source name {name:?} may only use letters, digits and _");
            }
            // No host or bucket would make the credential cover every address.
            if host_level(&src.scope).is_none() {
                bail!(
                    "sources.{name}.scope needs a host or bucket, e.g. https://api.example.com/ or s3://bucket/"
                );
            }
            let loopback = is_loopback_http(&src.scope);
            let scheme_ok = match src.kind {
                SourceKind::S3 => src.scope.starts_with("s3://"),
                // A bearer token must not travel in clear text.
                SourceKind::Http => src.scope.starts_with("https://") || loopback,
                SourceKind::Sftp => src.scope.starts_with("sshfs://"),
                SourceKind::Postgres => crate::sources::postgres_address(&src.scope).is_some(),
                SourceKind::Glue => crate::sources::glue_warehouse(&src.scope).is_some(),
                SourceKind::Athena => crate::sources::athena_target(&src.scope).is_some(),
                SourceKind::Redshift => crate::sources::redshift_target(&src.scope).is_some(),
                // The token must not travel in clear text.
                SourceKind::Iceberg | SourceKind::DeltaSharing => {
                    src.scope.starts_with("https://") || loopback
                }
            };
            if !scheme_ok {
                bail!(
                    "sources.{name}.scope must start with s3://, https:// or sshfs:// to match its kind, for postgres be postgres://host[:port]/database, for glue be glue://<account id>[:catalog], for athena be athena://<region>/<workgroup>, for redshift be redshift://<its host>/<database>, or for iceberg and delta_sharing be the server's https:// address"
                );
            }
            if src.write && !src.kind.is_database() {
                bail!("sources.{name}: write = true is for database sources");
            }
            if src.kind.is_database() {
                // It is attached under its own name, beside the workspaces' catalogs.
                let lower = name.to_lowercase();
                if RESERVED.contains(&lower.as_str()) {
                    bail!("sources.{name}: DuckDB already uses the name {name:?}; pick another");
                }
                if !catalogs.insert(lower) {
                    bail!(
                        "sources.{name}: a workspace catalog or another source is already called {name:?}; pick another name"
                    );
                }
                if cfg.network.mode == NetworkMode::Enforce {
                    bail!(
                        "sources.{name} is a database, which cannot be used with network.mode = \"enforce\" yet"
                    );
                }
            }
            if let Some(e) = &src.endpoint
                && !e
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
            {
                bail!(
                    "sources.{name}.endpoint must be host:port, optionally with http:// in front"
                );
            }
            match &src.secret {
                Some(text) => {
                    let parsed = crate::sources::SecretRef::parse(text)
                        .with_context(|| format!("sources.{name}.secret"))?;
                    use crate::sources::SecretRef;
                    if matches!(parsed, SecretRef::Lakebase { .. })
                        && src.kind != SourceKind::Postgres
                    {
                        bail!("sources.{name}.secret: lakebase: is for a postgres source");
                    }
                    if let SecretRef::Databricks { workspace, .. }
                    | SecretRef::Lakebase { workspace, .. } = &parsed
                        && !cfg.workspaces.contains_key(workspace)
                    {
                        bail!(
                            "sources.{name}.secret names workspace {workspace:?}, which is not configured"
                        );
                    }
                }
                None if src.kind == SourceKind::Sftp && src.key_path.is_some() => {}
                None => bail!("sources.{name} needs a secret (where its credential is kept)"),
            }
            if matches!(src.kind, SourceKind::Iceberg | SourceKind::DeltaSharing) {
                // A share is a name; an Iceberg warehouse may also be a location (s3://bucket/path).
                let extra = if src.kind == SourceKind::Iceberg {
                    "_-.:/"
                } else {
                    "_-."
                };
                let ok = src.warehouse.as_deref().is_some_and(|w| {
                    !w.is_empty()
                        && w.chars()
                            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
                });
                if !ok {
                    bail!(
                        "sources.{name} needs warehouse = \"<name>\" (for a share: share = \"<name>\"), using letters, digits, _ - and . (an iceberg warehouse may also be a location such as s3://bucket/path)"
                    );
                }
            } else if src.warehouse.is_some() {
                bail!(
                    "sources.{name}: warehouse (or share) is for iceberg and delta_sharing sources"
                );
            }
            if src.kind == SourceKind::DeltaSharing && src.write {
                bail!("sources.{name}: a Delta Sharing share can only be read");
            }
            if src.kind == SourceKind::Redshift && src.write {
                bail!(
                    "sources.{name}: write has no effect on redshift; what its queries may change is decided by the Redshift permissions of its keys"
                );
            }
            if src.kind == SourceKind::Glue && src.region.is_none() {
                bail!("sources.{name} needs a region, e.g. region = \"eu-west-1\"");
            }
            if matches!(src.kind, SourceKind::Sftp | SourceKind::Postgres) && src.username.is_none()
            {
                bail!("sources.{name} needs a username");
            }
        }
        for p in &cfg.python.packages {
            // Names and version ranges only: no URLs, paths or options for uv.
            let plain = !p.is_empty()
                && p.starts_with(|c: char| c.is_ascii_alphanumeric())
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.[],<>=!~".contains(c));
            if !plain {
                bail!(
                    "python.packages entry {p:?} must be a package name with an optional version range, e.g. \"pandas>=2\""
                );
            }
        }
        if let Some(file) = &cfg.python.requirements
            && !file.is_absolute()
        {
            bail!(
                "python.requirements must be a full path, e.g. \"/etc/ucnb/requirements.txt\" (got {})",
                file.display()
            );
        }
        if cfg.python.enabled && cfg.network.mode == NetworkMode::Enforce {
            bail!(
                "python.enabled cannot be used with network.mode = \"enforce\": the allowlist does not cover what Python does"
            );
        }
        for entry in &mut cfg.network.allow {
            let folder = Path::new(entry.as_str()).is_absolute();
            let whole_host = host_level(entry)
                .filter(|h| h.trim_end_matches('/') == entry.trim_end_matches('/'));
            match (folder, whole_host) {
                (true, _) => {
                    if !entry.ends_with(std::path::MAIN_SEPARATOR) {
                        entry.push(std::path::MAIN_SEPARATOR);
                    }
                }
                (false, Some(h)) => *entry = h,
                (false, None) => bail!(
                    "network.allow entry {entry:?} must be a whole host or bucket (s3://bucket/, https://host/) or an absolute folder"
                ),
            }
        }
        if let Some(ai) = &mut cfg.ai {
            let model_ok = |extra: &str| {
                ai.model.as_deref().is_some_and(|m| {
                    !m.is_empty()
                        && m.chars()
                            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
                })
            };
            let unused = |fields: &[(&str, bool)]| -> Result<()> {
                match fields.iter().find(|(_, set)| *set) {
                    Some((field, _)) => {
                        bail!("ai.{field} does not apply to this ai.provider")
                    }
                    None => Ok(()),
                }
            };
            if let Some(secret) = &ai.secret {
                let parsed = crate::sources::SecretRef::parse(secret)?;
                if matches!(parsed, crate::sources::SecretRef::Lakebase { .. }) {
                    bail!("ai.secret cannot be a lakebase: secret");
                }
                if let crate::sources::SecretRef::Databricks { workspace, .. } = &parsed
                    && !cfg.workspaces.contains_key(workspace)
                {
                    bail!("ai.secret names workspace {workspace:?}, which is not configured");
                }
            }
            match ai.provider {
                Provider::Databricks => {
                    if !ai.endpoint.as_deref().is_some_and(is_name) {
                        bail!("ai.endpoint must be a serving endpoint name");
                    }
                    unused(&[
                        ("url", ai.url.is_some()),
                        ("model", ai.model.is_some()),
                        ("region", ai.region.is_some()),
                        ("secret", ai.secret.is_some()),
                    ])?;
                }
                Provider::Openai => {
                    // A key must not travel in clear text, except to a model on this machine.
                    let url = ai.url.as_deref().unwrap_or_default();
                    if !(url.starts_with("https://") || is_loopback_http(url)) {
                        bail!(
                            "ai.url must be the API's https:// address, or http:// on this machine (localhost or 127.0.0.1)"
                        );
                    }
                    if !model_ok("._-:/") {
                        bail!("ai.model must name the model to ask");
                    }
                    unused(&[
                        ("endpoint", ai.endpoint.is_some()),
                        ("workspace", ai.workspace.is_some()),
                        ("region", ai.region.is_some()),
                    ])?;
                }
                Provider::Bedrock => {
                    let region_ok = ai.region.as_deref().is_some_and(|r| {
                        !r.is_empty()
                            && r.chars()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    });
                    if !region_ok {
                        bail!("ai.region must be the AWS region, e.g. \"eu-west-1\"");
                    }
                    if !model_ok("._-:/") {
                        bail!("ai.model must be a Bedrock model id or inference profile");
                    }
                    if let Some(url) = &ai.url
                        && !(url.starts_with("https://") || is_loopback_http(url))
                    {
                        bail!("ai.url must be an https:// address");
                    }
                    unused(&[
                        ("endpoint", ai.endpoint.is_some()),
                        ("workspace", ai.workspace.is_some()),
                    ])?;
                }
            }
            if ai.provider == Provider::Databricks {
                match (&ai.workspace, cfg.workspaces.len()) {
                    (Some(w), _) if !cfg.workspaces.contains_key(w) => {
                        bail!("ai.workspace {w:?} is not one of the configured workspaces")
                    }
                    (None, 1) => ai.workspace = cfg.workspaces.keys().next().cloned(),
                    (None, n) if n > 1 => {
                        bail!("set ai.workspace to the workspace that serves the model")
                    }
                    _ => {}
                }
            }
        }
        Ok(cfg)
    }

    /// `explicit` if given, else the default path if it exists, else defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = match explicit {
            Some(p) => Some(p.to_owned()),
            None => default_path().filter(|p| p.exists()),
        };
        match path {
            Some(p) => {
                let text = std::fs::read_to_string(&p)
                    .with_context(|| format!("cannot read config {}", p.display()))?;
                // Settings only the place it runs knows (a hub's load balancer, its
                // subnets), laid over the file by whatever starts ucnb there.
                match std::env::var("UCNB_CONFIG_EXTRA") {
                    Ok(extra) if !extra.trim().is_empty() => Self::parse(&overlaid(&text, &extra)?)
                        .with_context(|| format!("in {} with UCNB_CONFIG_EXTRA", p.display())),
                    _ => Self::parse(&text).with_context(|| format!("in {}", p.display())),
                }
            }
            None => Ok(Self::default()),
        }
    }
}

/// A config file's text with more settings laid over it: a table is merged into the
/// table of the same name, and anything else replaces what was there.
fn overlaid(text: &str, extra: &str) -> Result<String> {
    fn lay(under: &mut toml::Table, over: toml::Table) {
        for (key, value) in over {
            match (under.get_mut(&key), value) {
                (Some(toml::Value::Table(under)), toml::Value::Table(over)) => lay(under, over),
                (_, value) => {
                    under.insert(key, value);
                }
            }
        }
    }
    let mut under: toml::Table = toml::from_str(text).context("config file is not valid")?;
    let over: toml::Table = toml::from_str(extra).context("UCNB_CONFIG_EXTRA is not valid TOML")?;
    lay(&mut under, over);
    Ok(toml::to_string(&under)?)
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".config")))?;
    Some(base.join("ucnb").join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_the_place_it_runs_are_laid_over_the_file() {
        let file = "[hub]\nspare = 2\nidle_seconds = 600\n[hub.ecs]\nregion = \"eu-west-1\"\ncluster = \"old\"\ntask_definition = \"t\"\ncontainer = \"c\"\nsubnets = [\"subnet-old\"]\n";
        let extra = "[hub]\nidle_seconds = 900\n[hub.ecs]\ncluster = \"new\"\nsubnets = [\"subnet-a\", \"subnet-b\"]\n[hub.alb]\narn = \"arn:x\"\nregion = \"eu-west-1\"\n";
        let cfg = Config::parse(&overlaid(file, extra).unwrap()).unwrap();
        // Kept, replaced, replaced whole (a list), and added.
        assert_eq!((cfg.hub.spare, cfg.hub.idle_seconds), (2, 900));
        let ecs = cfg.hub.ecs.unwrap();
        assert_eq!(
            (ecs.cluster.as_str(), ecs.task_definition.as_str()),
            ("new", "t")
        );
        assert_eq!(ecs.subnets, ["subnet-a", "subnet-b"]);
        assert_eq!(cfg.hub.alb.unwrap().arn, "arn:x");
        assert!(overlaid(file, "not toml").is_err());
    }

    #[test]
    fn defaults_are_safe() {
        let c = Config::parse("").unwrap();
        assert!(c.server.read_only);
        assert_eq!(c.server.max_rows, 10_000);
        assert!(c.workspaces.is_empty());
    }

    #[test]
    fn example_parses_and_single_workspace_shorthand_works() {
        let c = Config::parse(EXAMPLE).unwrap();
        assert_eq!(c.workspaces["prod"].catalogs, ["main"]);
        let c = Config::parse(
            "[workspace]\nhost='https://x.test/'\ncatalogs=['a']\n[ai]\nendpoint='m'",
        )
        .unwrap();
        assert_eq!(c.workspaces["default"].host, "https://x.test");
        assert!(
            c.workspaces["default"].reattach_on_refresh,
            "tokens rotate hourly, so this must default on"
        );
        assert_eq!(c.ai.unwrap().workspace.as_deref(), Some("default"));
        let c = Config::parse(
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.sales]\nspace_id='01ef-ab'",
        )
        .unwrap();
        assert_eq!(c.genie["sales"].workspace.as_deref(), Some("default"));
    }

    const TWO: &str = "[workspaces.prod]\nhost='https://p.test'\ncatalogs=['sales','ref']\n\
                       [workspaces.uat]\nhost='https://u.test'\ncatalogs=['sales']\n";

    #[test]
    fn several_workspaces_need_distinct_catalog_names() {
        let err = Config::parse(TWO).unwrap_err().to_string();
        assert!(err.contains("\"sales\"") && err.contains("prefix"), "{err}");
        let c = Config::parse(&format!("{TWO}prefix='uat_'")).unwrap();
        assert_eq!(c.workspaces["uat"].alias("sales"), "uat_sales");
        assert_eq!(c.workspaces["prod"].alias("sales"), "sales");
        // With two workspaces the model's home must be named.
        assert!(Config::parse(&format!("{TWO}prefix='uat_'\n[ai]\nendpoint='m'")).is_err());
        // Other providers need no workspace at all.
        let ai = |body: &str| Config::parse(&format!("[ai]\n{body}"));
        let local =
            ai("provider='openai'\nurl='http://localhost:11434/v1'\nmodel='llama3.1'").unwrap();
        assert_eq!(local.ai.as_ref().unwrap().provider, Provider::Openai);
        assert!(
            ai("provider='openai'\nurl='https://api.x.test/v1'\nmodel='gpt-x'\nsecret='env:K'")
                .is_ok()
        );
        assert!(
            ai("provider='openai'\nurl='http://api.x.test/v1'\nmodel='m'").is_err(),
            "a key in clear text"
        );
        assert!(
            ai("provider='openai'\nurl='https://api.x.test/v1'").is_err(),
            "needs a model"
        );
        assert!(
            ai("provider='openai'\nurl='https://api.x.test/v1'\nmodel='m'\nendpoint='e'").is_err()
        );
        assert!(
            ai("provider='bedrock'\nregion='eu-west-1'\nmodel='eu.anthropic.claude-x-v1:0'")
                .is_ok()
        );
        assert!(
            ai("provider='bedrock'\nmodel='m'").is_err(),
            "needs a region"
        );
        assert!(
            ai("provider='bedrock'\nregion='eu-west-1'\nmodel='m'\nsecret='lakebase:w/e'").is_err()
        );
        assert!(
            ai("provider='bedrock'\nregion='eu-west-1'\nmodel='m'\nsecret='databricks:nope/s/k'")
                .is_err()
        );
        assert!(
            ai("endpoint='m'\nmodel='x'").is_err(),
            "model is not for Databricks"
        );
        let c = Config::parse(&format!(
            "{TWO}prefix='uat_'\n[ai]\nendpoint='m'\nworkspace='uat'"
        ))
        .unwrap();
        assert_eq!(c.ai.unwrap().workspace.as_deref(), Some("uat"));
    }

    #[test]
    fn allowlist_is_built_per_host_and_bucket() {
        // An absolute folder is spelled differently on Windows.
        let (folder, listed) = match cfg!(windows) {
            true => (r"C:\data\in", r"C:\data\in\"),
            false => ("/data/in", "/data/in/"),
        };
        let c = Config::parse(&format!(
            "[workspaces.prod]\nhost='https://p.test'\ncatalogs=['sales']\n\
             [sources.ref]\nkind='s3'\nscope='s3://ref-bucket/prices/2026/'\nsecret='env:K'\n\
             [sources.api]\nkind='http'\nscope='https://api.x.test/v1/'\nsecret='env:K'\n\
             [network]\nmode='enforce'\nallow=['s3://tables', 'https://api.x.test/', '{folder}']",
        ))
        .unwrap();
        assert_eq!(c.network.mode, NetworkMode::Enforce);
        assert_eq!(
            c.allowed(),
            [
                listed,
                "https://api.x.test/",
                "https://p.test/",
                "s3://ref-bucket/",
                "s3://tables/"
            ]
        );
        assert_eq!(Config::parse("").unwrap().network.mode, NetworkMode::Off);
        for bad in [
            "s3://bucket/some/path/",
            "relative/dir",
            "https://",
            "s3://b'x/",
            "*",
        ] {
            let text = format!("[network]\nallow=[\"{bad}\"]");
            assert!(Config::parse(&text).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn python_is_off_by_default_and_packages_are_plain_names() {
        assert!(!Config::parse("").unwrap().python.enabled);
        let c = Config::parse(
            "[python]\nenabled=true\npackages=['pandas>=2,<3', 'numpy', 'polars[numpy]']",
        )
        .unwrap();
        assert!(c.python.enabled && c.python.packages.len() == 3);
        assert_eq!(
            c.python.env_packages().len(),
            3,
            "no SQLFrame unless asked for"
        );
        let spark = Config::parse("[python]\nenabled=true\nspark=true").unwrap();
        assert!(spark.python.env_packages()[0].starts_with("sqlframe"));
        for bad in [
            "git+https://x.test/p.git",
            "--index-url=https://x.test",
            "/tmp/pkg",
            "pandas; import os",
            "",
            "p @ https://x.test/p.whl",
        ] {
            let text = format!("[python]\npackages=[\"{bad}\"]");
            assert!(Config::parse(&text).is_err(), "should reject: {bad}");
        }
        // A full path on this system: Windows wants a drive.
        let full = if cfg!(windows) {
            r"C:\ucnb\requirements.txt"
        } else {
            "/etc/ucnb/requirements.txt"
        };
        let pinned = Config::parse(&format!("[python]\nrequirements='{full}'")).unwrap();
        assert!(pinned.python.requirements.is_some());
        assert!(Config::parse("[python]\nrequirements='requirements.txt'").is_err());
        // Python is not covered by the network allowlist, so the two cannot be combined.
        assert!(Config::parse("[python]\nenabled=true\n[network]\nmode='enforce'").is_err());
    }

    #[test]
    fn postgres_sources_are_validated() {
        let ws = "[workspaces.prod]\nhost='https://x.cloud.databricks.com'\ncatalogs=['sales']\n";
        let pg = |extra: &str| {
            Config::parse(&format!(
                "{ws}[sources.orders_db]\nkind='postgres'\nscope='postgres://db.x.test:5433/orders'\n{extra}"
            ))
        };
        let c = pg("username='reader'\nsecret='env:PW'").unwrap();
        assert!(c.sources["orders_db"].kind.is_database());
        assert!(!c.sources["orders_db"].write, "read-only unless it says so");
        let glue = |scope: &str, extra: &str| {
            Config::parse(&format!(
                "{ws}[sources.lake]\nkind='glue'\nscope='{scope}'\nsecret='env:K'\n{extra}"
            ))
        };
        assert!(glue("glue://123456789012", "region='eu-west-1'\nwrite=true").is_ok());
        assert!(
            glue(
                "glue://123456789012:s3tablescatalog/b",
                "region='eu-west-1'"
            )
            .is_ok()
        );
        assert!(glue("glue://123456789012", "").is_err(), "needs a region");
        let aws = |kind: &str, scope: &str, extra: &str| {
            Config::parse(&format!(
                "{ws}[sources.x]\nkind='{kind}'\nscope='{scope}'\nsecret='env:K'\n{extra}"
            ))
        };
        let redshift = "redshift://wg.123456789012.eu-west-1.redshift-serverless.amazonaws.com/dev";
        assert!(aws("athena", "athena://eu-west-1/wg", "write=true").is_ok());
        assert!(aws("athena", "athena://eu-west-1", "").is_err());
        assert!(aws("redshift", redshift, "").is_ok());
        assert!(
            aws("redshift", redshift, "write=true").is_err(),
            "write means nothing there"
        );
        assert!(aws("redshift", "redshift://db.example.com/dev", "").is_err());
        let https = "https://sharing.x.test/delta-sharing/";
        assert!(aws("iceberg", https, "warehouse='my_share'\nwrite=true").is_ok());
        assert!(aws("iceberg", https, "").is_err(), "needs a warehouse");
        assert!(aws("iceberg", https, "warehouse='s3://bucket/wh'").is_ok());
        assert!(aws("delta_sharing", https, "share='s3://bucket/wh'").is_err());
        assert!(aws("iceberg", "http://sharing.x.test/", "warehouse='s'").is_err());
        let shared = aws("delta_sharing", https, "share='my_share'").unwrap();
        assert_eq!(shared.sources["x"].warehouse.as_deref(), Some("my_share"));
        assert!(aws("delta_sharing", https, "share='s'\nwrite=true").is_err());
        assert!(aws("delta_sharing", https, "share='a b'").is_err());
        assert!(aws("athena", "athena://eu-west-1/wg", "warehouse='x'").is_err());
        assert!(glue("glue://12345", "region='eu-west-1'").is_err());
        assert!(glue("glue://123456789012:x' OR", "region='eu-west-1'").is_err());
        let open = pg("username='reader'\nsecret='env:PW'\nwrite=true").unwrap();
        assert!(open.sources["orders_db"].write);
        assert!(
            Config::parse("[sources.a]\nkind='s3'\nscope='s3://b/'\nwrite=true").is_err(),
            "write is for database sources"
        );
        let lake =
            pg("username='me@x.test'\nsecret='lakebase:prod/projects/p/branches/b/endpoints/e'");
        assert!(lake.is_ok(), "{lake:?}");
        for (bad, why) in [
            ("secret='env:PW'", "needs a username"),
            ("username='u'", "needs a secret"),
            (
                "username='u'\nsecret='lakebase:other/projects/p'",
                "not configured",
            ),
            (
                "username='u'\nsecret='env:PW'\n[network]\nmode='enforce'",
                "enforce",
            ),
        ] {
            let err = pg(bad).unwrap_err().to_string();
            assert!(err.contains(why), "{bad}: {err}");
        }
        for scope in [
            "postgres://db.x.test/",
            "postgres:///orders",
            "https://db.x.test/orders",
            "postgres://db.x.test/a/b",
        ] {
            let text = format!(
                "[sources.a]\nkind='postgres'\nscope='{scope}'\nusername='u'\nsecret='env:PW'"
            );
            assert!(Config::parse(&text).is_err(), "{scope}");
        }
        let named = |name: &str| {
            Config::parse(&format!(
                "{ws}[sources.{name}]\nkind='postgres'\nscope='postgres://h/d'\nusername='u'\nsecret='env:PW'"
            ))
        };
        for name in ["memory", "Main", "TEMP", "system"] {
            let err = named(name).unwrap_err().to_string();
            assert!(err.contains("already uses"), "{name}: {err}");
        }
        // Not a workspace's catalog, in any case, nor another database source's name.
        assert!(
            named("Sales")
                .unwrap_err()
                .to_string()
                .contains("already called")
        );
        let twice = Config::parse(
            "[sources.db]\nkind='postgres'\nscope='postgres://h/d'\nusername='u'\nsecret='env:PW'\n\
             [sources.DB]\nkind='postgres'\nscope='postgres://h/e'\nusername='u'\nsecret='env:PW'",
        );
        assert!(twice.unwrap_err().to_string().contains("already called"));
        let wrong = Config::parse(&format!(
            "{ws}[sources.a]\nkind='http'\nscope='https://a.test/'\nsecret='lakebase:prod/projects/p'"
        ));
        assert!(wrong.unwrap_err().to_string().contains("postgres source"));
    }

    #[test]
    fn sources_are_validated() {
        let ws = "[workspaces.prod]\nhost='https://p.test'\ncatalogs=['sales']\n";
        let ok = format!(
            "{ws}[sources.ref]\nkind='s3'\nscope='s3://b/p/'\nsecret='aws-sm:ref/keys'\n\
             [sources.api]\nkind='http'\nscope='https://api.x.test/'\nsecret='databricks:prod/etl/token'\n\
             [sources.files]\nkind='sftp'\nscope='sshfs://files.x.test'\nusername='etl'\nkey_path='/k'"
        );
        let c = Config::parse(&ok).unwrap();
        assert_eq!(c.sources.len(), 3);
        // Scopes end at a boundary, whatever was typed.
        assert_eq!(c.sources["files"].scope, "sshfs://files.x.test/");
        let bare =
            Config::parse("[sources.a]\nkind='http'\nscope='https://api.x.test'\nsecret='env:K'")
                .unwrap();
        assert_eq!(bare.sources["a"].scope, "https://api.x.test/");
        assert!(
            Config::parse("[sources.a]\nkind='http'\nscope='http://127.0.0.1:9/'\nsecret='env:K'")
                .is_ok()
        );
        for lookalike in [
            "http://localhost.evil.test/",
            "http://127.0.0.1.evil.test/",
            "http://localhost@evil.test/",
        ] {
            let src = format!("[sources.a]\nkind='http'\nscope='{lookalike}'\nsecret='env:K'");
            assert!(Config::parse(&src).is_err(), "{lookalike}");
            let ws = format!("[workspaces.w]\nhost='{lookalike}'\ncatalogs=['c']");
            assert!(Config::parse(&ws).is_err(), "{lookalike}");
        }
        assert_eq!(c.sources["ref"].kind, SourceKind::S3);
        for bad in [
            "[sources.a]\nkind='s3'\nscope='https://b/'\nsecret='env:K'",
            "[sources.a]\nkind='http'\nscope='http://plain.test/'\nsecret='env:K'",
            "[sources.a]\nkind='http'\nscope='https://x.test/'",
            "[sources.a]\nkind='http'\nscope='https://x.test/'\nsecret='hunter2'",
            "[sources.a]\nkind='http'\nscope='https://x.test/'\nsecret='databricks:nope/s/k'",
            "[sources.a]\nkind='sftp'\nscope='sshfs://h'\nkey_path='/k'",
            "[sources.a]\nkind='ftp'\nscope='ftp://h'\nsecret='env:K'",
            "[sources.a]\nkind='s3'\nscope='s3://b/'\nsecret='env:K'\nendpoint=\"h'; DROP\"",
            "[sources.'a b']\nkind='s3'\nscope='s3://b/'\nsecret='env:K'",
            "[sources.a]\nkind='http'\nscope='https://'\nsecret='env:K'",
            "[sources.a]\nkind='s3'\nscope='s3://'\nsecret='env:K'",
            "[sources.a]\nkind='http'\nscope='https:///path/'\nsecret='env:K'",
        ] {
            assert!(Config::parse(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn names_duckdb_reserves_need_a_prefix() {
        for reserved in ["main", "Main", "temp", "system", "memory"] {
            let bare = format!("[workspace]\nhost='https://x.test'\ncatalogs=['{reserved}']");
            let err = Config::parse(&bare).unwrap_err().to_string();
            assert!(err.contains("reserves") && err.contains("prefix"), "{err}");
            let c = Config::parse(&format!("{bare}\nprefix='uc_'")).unwrap();
            assert_eq!(
                c.workspaces["default"].alias(reserved),
                format!("uc_{reserved}")
            );
        }
    }

    #[test]
    fn bad_values_are_rejected() {
        for bad in [
            "[workspace]\nhost='http://evil.test'\ncatalogs=['a']",
            "[workspace]\nhost='https://x.test'\ncatalogs=[]",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\nextensions=['a; DROP']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\nprefix='a\"b'",
            "[workspaces.'a b']\nhost='https://x.test'\ncatalogs=['a']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[workspaces.default]\nhost='https://y.test'\ncatalogs=['b']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[ai]\nendpoint='m'\nworkspace='nope'",
            "[server]\nmax_rows=0",
            "[server]\nnope=1",
            "[ai]\nendpoint='a/b'",
            "[genie.s]\nspace_id='abc'",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.s]\nspace_id='a/b'",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.s]\nspace_id='abc'\nworkspace='nope'",
        ] {
            assert!(Config::parse(bad).is_err(), "should reject: {bad}");
        }
    }
}
