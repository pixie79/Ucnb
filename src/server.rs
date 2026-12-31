//! The local HTTP API and the embedded UI.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{Auth, REDIRECT_PORT, refresh_once};
use crate::config::{Config, Source, Workspace};
use crate::dbx;
use crate::engine::Engine;
use crate::ipynb::{self, Notebook};
use crate::python;
use crate::sources;
use crate::sql::{self, BuildSpec, TableRef};

const REFRESH_EVERY: Duration = Duration::from_secs(60);
const MAX_ASK_TABLES: usize = 20;
const SIGN_IN_NONE: u8 = 0;
const SIGN_IN_PENDING: u8 = 1;
const SIGN_IN_DONE: u8 = 2;
const SIGN_IN_FAILED: u8 = 3;
const SIGN_IN_NAMES: [&str; 4] = ["none", "pending", "done", "failed"];
const SOURCE_FAILED: &str =
    "its credential could not be read or was refused; the reason is in ucnb's log";
const ARROW_STREAM: &str = "application/vnd.apache.arrow.stream";
const CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-eval'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// One configured workspace: its own sign-in and its own DuckDB secret.
pub struct Ws {
    pub cfg: Workspace,
    pub auth: Auth,
    /// The token DuckDB currently holds for this workspace.
    applied: tokio::sync::Mutex<Option<String>>,
    error: Mutex<Option<String>>,
    /// The latest browser sign-in attempt: one of the `SIGN_IN_*` values.
    sign_in: std::sync::atomic::AtomicU8,
}

impl Ws {
    fn set_error(&self, e: Option<String>) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = e;
        }
    }
}

/// One external source and whether its credential is in place.
pub struct Src {
    pub cfg: Source,
    ready: AtomicBool,
    error: Mutex<Option<String>>,
    /// When its credential was last put in place, for ones that run out.
    connected: Mutex<Option<std::time::Instant>>,
    /// One connection of a source at a time: the notebook's reconnect and the refresher
    /// must not both work from the same picture of what is there.
    connecting: tokio::sync::Mutex<()>,
}

pub struct App {
    pub cfg: Config,
    pub sources: BTreeMap<String, Src>,
    pub engine: Arc<Engine>,
    pub workspaces: BTreeMap<String, Ws>,
    /// Secret the browser must present on every API call.
    pub session: String,
    /// Port actually bound, for the Host check.
    pub port: u16,
    /// Set for a session a hub reaches over the network: the Host check is for a
    /// browser on this computer, and the session token is still asked of every call.
    pub any_host: std::sync::atomic::AtomicBool,
    /// Set for a session a hub started, to the hub's public address if it has one:
    /// where a browser sign-in comes back to, in place of a listener on this computer.
    pub hub: std::sync::OnceLock<Option<String>>,
    /// A sign-in has come back and its code is being exchanged: nothing may start
    /// until it is done, or the older one could finish over the newer.
    finishing: AtomicBool,
    /// Held while a workspace's credentials are being put in place, by a pasted token or
    /// a returned browser sign-in, so that they land whole and in the order asked for.
    signing: tokio::sync::Mutex<()>,
    /// Counts sign-ins asked for, by either way. One that was still finding out where
    /// to sign in when a later one was asked for gives way to it.
    asked: std::sync::atomic::AtomicU64,
    /// How long a browser sign-in may take, in seconds.
    pub sign_in_seconds: std::sync::atomic::AtomicU64,
    /// The browser sign-in that is waiting to come back through the hub, and when it
    /// was started.
    returning: Mutex<Option<Waiting>>,
    /// For downloads from cloud storage: carries no Databricks credentials.
    http: reqwest::Client,
    py: Py,
}

/// The Python process behind Python cells: one at a time.
#[derive(Default)]
struct Py {
    kernel: tokio::sync::Mutex<Option<python::Kernel>>,
    /// The notebook session Python belongs to now. Kept outside `kernel`,
    /// which stays locked for as long as a cell runs.
    active: Mutex<Option<String>>,
    calls: Mutex<Calls>,
    last_sql: Mutex<LastSql>,
    stop: tokio::sync::Notify,
}

/// Each notebook's newest SQL cell result, for Python's `_sqldf`.
#[derive(Default)]
struct LastSql {
    /// Goes up with every SQL cell that runs, so Python knows to fetch again.
    rev: u64,
    /// Newest first: (notebook session, revision, result). No notebook
    /// reads another's, and one running SQL does not discard another's.
    kept: Vec<(String, u64, Option<Arc<python::SqlResult>>)>,
}

/// How many notebooks' last results are kept; older ones are dropped.
const KEPT_NOTEBOOKS: usize = 8;

/// The running kernel's `ucnb.sql()` calls, readable while a cell runs.
#[derive(Default)]
struct Calls {
    /// What the kernel must present; gone when it ends.
    token: Option<String>,
    /// The kernel's private folder and the notebook it runs for.
    dir: Option<(PathBuf, String)>,
    /// Set when the kernel ends, so a query admitted a moment earlier never starts.
    dead: Arc<AtomicBool>,
    /// Queries in flight: a cell's threads can make several at once.
    running: Vec<String>,
    next: u64,
}

pub fn new_session_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no OS randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl App {
    pub fn new(cfg: Config, session: String, port: u16) -> Result<Arc<Self>> {
        let engine = Arc::new(Engine::open(cfg.server.max_rows)?);
        let workspaces = cfg
            .workspaces
            .iter()
            .map(|(name, ws)| {
                let state = Ws {
                    cfg: ws.clone(),
                    auth: Auth::new(ws.clone()),
                    applied: tokio::sync::Mutex::new(None),
                    error: Mutex::new(None),
                    sign_in: std::sync::atomic::AtomicU8::new(SIGN_IN_NONE),
                };
                (name.clone(), state)
            })
            .collect();
        let sources = cfg
            .sources
            .iter()
            .map(|(name, src)| {
                let state = Src {
                    cfg: src.clone(),
                    ready: AtomicBool::new(false),
                    error: Mutex::new(None),
                    connecting: tokio::sync::Mutex::new(()),
                    connected: Mutex::new(None),
                };
                (name.clone(), state)
            })
            .collect();
        Ok(Arc::new(Self {
            cfg,
            sources,
            engine,
            workspaces,
            session,
            port,
            any_host: AtomicBool::new(false),
            hub: Default::default(),
            finishing: AtomicBool::new(false),
            sign_in_seconds: std::sync::atomic::AtomicU64::new(300),
            signing: Default::default(),
            asked: Default::default(),
            returning: Default::default(),
            http: reqwest::Client::new(),
            py: Py::default(),
        }))
    }

    fn sign_in_time(&self) -> Duration {
        Duration::from_secs(self.sign_in_seconds.load(Ordering::Relaxed))
    }

    /// Fetch one source's credential from its store and hand it to DuckDB.
    pub async fn connect_source(&self, name: &str) -> Result<()> {
        let src = self
            .sources
            .get(name)
            .with_context(|| format!("no source named {name:?}"))?;
        let _one_at_a_time = src.connecting.lock().await;
        let outcome = async {
            let secret = match &src.cfg.secret {
                Some(text) => {
                    let api = |w: &str| self.workspace(Some(w))?.1.auth.api();
                    Some(sources::fetch(&sources::SecretRef::parse(text)?, api).await?)
                }
                None => None,
            };
            let prepared = if src.cfg.kind == crate::config::SourceKind::DeltaSharing {
                // Views of tables no longer shared are dropped on a refresh.
                let (engine, catalog) = (Arc::clone(&self.engine), name.to_owned());
                let existing =
                    tokio::task::spawn_blocking(move || engine.views_in(&catalog)).await??;
                crate::sharing::prepare(name, &src.cfg, secret.as_deref(), &existing).await?
            } else {
                sources::prepare(
                    name,
                    &src.cfg,
                    secret.as_deref(),
                    !self.cfg.server.read_only && src.cfg.write,
                )?
            };
            let engine = Arc::clone(&self.engine);
            tokio::task::spawn_blocking(move || engine.apply_source(&prepared)).await?
        }
        .await;
        src.ready.store(outcome.is_ok(), Ordering::Relaxed);
        // Said at every connection, the first or a later one from the notebook.
        if outcome.is_ok() && src.cfg.kind == crate::config::SourceKind::Redshift {
            tracing::warn!(
                "source {name}: read-only mode does not apply to Redshift; redshift_query runs whatever SQL it is given with the Redshift permissions of this source's keys"
            );
        }
        if let (Ok(()), Ok(mut at)) = (&outcome, src.connected.lock()) {
            *at = Some(std::time::Instant::now());
        }
        if let Ok(mut slot) = src.error.lock() {
            // Status says only that it failed: where a credential is kept stays in the log.
            *slot = outcome.as_ref().err().map(|_| SOURCE_FAILED.to_owned());
        }
        outcome
    }

    /// The named workspace, or the only one when no name is given.
    pub fn workspace(&self, name: Option<&str>) -> Result<(&str, &Ws)> {
        let found = match name {
            Some(n) => self.workspaces.get_key_value(n),
            None if self.workspaces.len() == 1 => self.workspaces.iter().next(),
            None if self.workspaces.is_empty() => bail!("no workspace in the config"),
            None => bail!("say which workspace"),
        };
        let (name, ws) = found.with_context(|| format!("no workspace named {name:?}"))?;
        Ok((name, ws))
    }

    /// Hand DuckDB a workspace's current token if it changed. `Ok(true)` if applied.
    pub async fn sync_token(&self, name: &str) -> Result<bool> {
        let (name, ws) = self.workspace(Some(name))?;
        let token = ws.auth.bearer().await?;
        let mut applied = ws.applied.lock().await;
        let (engine, cfg, name, mut last) = (
            Arc::clone(&self.engine),
            ws.cfg.clone(),
            name.to_owned(),
            applied.take(),
        );
        let (result, last) = tokio::task::spawn_blocking(move || {
            let r = refresh_once(token, &mut last, |t, first| {
                engine.apply_token(&name, &cfg, t, first)
            });
            (r, last)
        })
        .await?;
        *applied = last;
        result
    }

    /// Sign in to one workspace (optionally with an explicit token) and
    /// attach its catalogs.
    pub async fn connect(&self, name: &str, token: Option<String>) -> Result<()> {
        let (name, ws) = self.workspace(Some(name))?;
        let outcome = async {
            ws.auth.login(token).await?;
            self.sync_token(name).await
        }
        .await;
        ws.set_error(outcome.as_ref().err().map(|e| format!("{e:#}")));
        outcome.map(|_| ())
    }

    /// Keep each DuckDB secret in step with its SDK token for the process lifetime.
    pub fn spawn_refresher(self: &Arc<Self>) {
        let app = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(REFRESH_EVERY);
            tick.tick().await;
            loop {
                tick.tick().await;
                for (name, ws) in &app.workspaces {
                    if ws.auth.kind().is_none() {
                        continue;
                    }
                    match app.sync_token(name).await {
                        Ok(true) => {
                            tracing::info!("{name}: token rotated; DuckDB secret replaced");
                            ws.set_error(None);
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!("{name}: token refresh failed: {e:#}");
                            ws.set_error(Some(format!("{e:#}")));
                        }
                    }
                }
                // A Lakebase password and a share's file addresses last about an hour: put
                // new ones in place well before.
                for (name, src) in &app.sources {
                    let connected = src.connected.lock().ok().and_then(|at| *at);
                    let now = std::time::Instant::now();
                    if sources::renewal_due(&src.cfg, connected, now) {
                        match app.connect_source(name).await {
                            Ok(()) => tracing::info!("source {name}: renewed"),
                            Err(e) => tracing::warn!("source {name}: not renewed: {e:#}"),
                        }
                    }
                }
            }
        });
    }

    fn notebook_path(&self, name: &str) -> Result<PathBuf> {
        Ok(self.cfg.server.notebook_dir.join(ipynb::safe_name(name)?))
    }
}

// ---- errors ---------------------------------------------------------------

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(StatusCode::BAD_REQUEST, format!("{:#}", e.into()))
    }
}

type Api<T = Value> = std::result::Result<Json<T>, ApiError>;
type S = State<Arc<App>>;

// ---- request guard --------------------------------------------------------

fn same(a: &[u8], b: &[u8]) -> bool {
    // Constant time, so the session token cannot be guessed byte by byte.
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(app): S, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    let loopback = ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|h| host == Some(format!("{h}:{}", app.port).as_str()));
    if !loopback && !app.any_host.load(Ordering::Relaxed) {
        // A page on another site resolving its name to 127.0.0.1 lands here.
        return ApiError(StatusCode::FORBIDDEN, "unexpected Host header".into()).into_response();
    }
    if req.uri().path().starts_with("/api/") {
        let given = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .unwrap_or("");
        if !same(given.as_bytes(), app.session.as_bytes()) {
            return ApiError(
                StatusCode::UNAUTHORIZED,
                "missing or wrong session token".into(),
            )
            .into_response();
        }
    }
    next.run(req).await
}

// ---- embedded UI ----------------------------------------------------------

macro_rules! asset {
    ($ty:literal, $path:literal) => {
        ($ty, include_bytes!(concat!("../ui/", $path)).as_slice())
    };
}

fn asset(name: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match name {
        "index.html" => asset!("text/html; charset=utf-8", "index.html"),
        "style.css" => asset!("text/css", "style.css"),
        "app.mjs" => asset!("text/javascript", "app.mjs"),
        "lib.mjs" => asset!("text/javascript", "lib.mjs"),
        "vega.min.js" => asset!("text/javascript", "vendor/vega.min.js"),
        "vega-lite.min.js" => asset!("text/javascript", "vendor/vega-lite.min.js"),
        "vega-embed.min.js" => asset!("text/javascript", "vendor/vega-embed.min.js"),
        "arrow.min.js" => asset!("text/javascript", "vendor/arrow.min.js"),
        "codemirror.js" => asset!("text/javascript", "vendor/codemirror.js"),
        "codemirror-sql.js" => asset!("text/javascript", "vendor/codemirror-sql.js"),
        "codemirror.css" => asset!("text/css", "vendor/codemirror.css"),
        "show-hint.js" => asset!("text/javascript", "vendor/show-hint.js"),
        "show-hint.css" => asset!("text/css", "vendor/show-hint.css"),
        _ => return None,
    })
}

fn serve(name: &str) -> Response {
    match asset(name) {
        Some((ty, body)) => (
            [
                (header::CONTENT_TYPE, HeaderValue::from_static(ty)),
                (
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(CSP),
                ),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
                (
                    header::REFERRER_POLICY,
                    HeaderValue::from_static("no-referrer"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            body,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

// ---- handlers -------------------------------------------------------------

async fn status(State(app): S) -> Json<Value> {
    let workspaces: Vec<Value> = app
        .workspaces
        .iter()
        .map(|(name, ws)| {
            json!({
                "name": name,
                "host": ws.cfg.host,
                "catalogs": ws.cfg.catalogs.iter().map(|c| ws.cfg.alias(c)).collect::<Vec<_>>(),
                "auth_type": ws.auth.kind(),
                "auth_error": ws.error.lock().ok().and_then(|e| e.clone()),
                // How the latest browser sign-in attempt ended, not whether an older session exists.
                "sign_in": SIGN_IN_NAMES[usize::from(ws.sign_in.load(Ordering::Relaxed).min(3))],
            })
        })
        .collect();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "workspaces": workspaces,
        "read_only": app.cfg.server.read_only,
        "max_rows": app.cfg.server.max_rows,
        // Shown beside Ask: the workspace that serves the model, or who else does.
        "ai": app.cfg.ai.as_ref().map(|a| match a.provider {
            crate::config::Provider::Databricks => a.workspace.clone().unwrap_or_default(),
            crate::config::Provider::Openai => format!("openai: {}", a.model.clone().unwrap_or_default()),
            crate::config::Provider::Bedrock => format!("bedrock: {}", a.model.clone().unwrap_or_default()),
        }),
        "genie": app.cfg.genie.keys().collect::<Vec<_>>(),
        "python": app.cfg.python.enabled,
        // The Jobs page: there only with a run history to read.
        "jobs": app.cfg.history.as_ref().map(|_| json!({"refresh": app.cfg.jobs.refresh})),
        "network": json!({"mode": app.cfg.network.mode, "allowed": app.cfg.allowed()}),
        // Never the credential or where it is kept: only what and whether.
        "sources": app.sources.iter().map(|(name, src)| json!({
            "name": name,
            "kind": src.cfg.kind,
            // Read as a catalog in the tree, not by its address.
            "database": src.cfg.kind.is_database(),
            "scope": src.cfg.scope,
            "ready": src.ready.load(Ordering::Relaxed),
            "error": src.error.lock().ok().and_then(|e| e.clone()),
        })).collect::<Vec<_>>(),
        // Extensions carried in the binary; an empty list means DuckDB downloads them.
        "embedded_extensions": app.engine.embedded_extensions(),
        // Rust functions compiled in, as [name, help].
        "functions": crate::udf::FUNCTIONS,
    }))
}

#[derive(Deserialize)]
struct ConnectBody {
    #[serde(default)]
    workspace: Option<String>,
    /// Absent: retry the normal sign-in chain.
    #[serde(default)]
    token: Option<String>,
}

async fn auth_connect(State(app): S, Json(b): Json<ConnectBody>) -> Api {
    let (name, _) = app.workspace(b.workspace.as_deref())?;
    let token = b.token.map(|t| t.trim().to_owned());
    if token.as_deref() == Some("") {
        return Err(anyhow!("paste a token first").into());
    }
    {
        // Before any waiting: a browser sign-in still out with its browser is given up,
        // whichever workspace it was for (it could no longer take effect), and said so.
        let mut waiting = app.returning.lock().map_err(|_| anyhow!("lock poisoned"))?;
        // From here every earlier sign-in is superseded: one coming back from the
        // browser finds a later number than its own and does not take effect. Counted
        // under the lock, so that what is cleared next is never a later one.
        app.asked.fetch_add(1, Ordering::Relaxed);
        if let Some((other, ..)) = waiting.take()
            && let Ok((_, was)) = app.workspace(Some(&other))
        {
            was.set_error(Some("another sign-in was started in its place".to_owned()));
            was.sign_in.store(SIGN_IN_FAILED, Ordering::Relaxed);
        }
    }
    let signing = app.signing.lock().await;
    app.connect(name, token).await?;
    drop(signing);
    Ok(status(State(app)).await)
}

/// Record how a browser sign-in ended, and attach the catalogs if it worked.
async fn signed_in(app: &Arc<App>, name: &str, outcome: Result<()>) {
    let Ok((_, ws)) = app.workspace(Some(name)) else {
        return;
    };
    match outcome {
        Ok(()) => {
            // Signed in even if attaching fails; that error shows in the UI.
            let attached = app.sync_token(name).await;
            ws.set_error(attached.as_ref().err().map(|e| format!("{e:#}")));
            ws.sign_in.store(SIGN_IN_DONE, Ordering::Relaxed);
            tracing::info!("{name}: signed in with the browser");
        }
        Err(e) => {
            tracing::info!("{name}: browser sign-in was not completed: {e:#}");
            ws.set_error(Some(format!("{e:#}")));
            ws.sign_in.store(SIGN_IN_FAILED, Ordering::Relaxed);
        }
    }
}

/// A browser sign-in that is out with the person's browser: its workspace, the SDK's
/// half of it, when it was started, and its number among the sign-ins asked for.
type Waiting = (
    String,
    community_databricks_core::auth::BrowserLogin,
    std::time::Instant,
    u64,
);

/// Start a browser sign-in. The answer is the address to open; the
/// browser comes back to a one-off listener on the redirect port, or,
/// behind a hub, to the hub's own address (`auth_callback`).
async fn auth_browser(State(app): S, Json(b): Json<ConnectBody>) -> Api {
    let (name, ws) = app.workspace(b.workspace.as_deref())?;
    match app.hub.get() {
        Some(Some(hub)) => {
            // Its place in the order is taken, and whatever was waiting retired, in one
            // step and before any waiting of its own.
            let mine = {
                let mut waiting = app.returning.lock().map_err(|_| anyhow!("lock poisoned"))?;
                // Refused before it takes a number, which would supersede the one
                // whose code is being exchanged this moment.
                if app.finishing.load(Ordering::Relaxed) {
                    return Err(
                        anyhow!("a sign-in is just being finished: try again in a moment").into(),
                    );
                }
                // Told at once, not left waiting for a browser that can no longer come
                // back. If it was for this workspace, this one says "pending" again below.
                if let Some((other, ..)) = waiting.take()
                    && let Ok((_, was)) = app.workspace(Some(&other))
                {
                    was.set_error(Some("another sign-in was started in its place".to_owned()));
                    was.sign_in.store(SIGN_IN_FAILED, Ordering::Relaxed);
                }
                app.asked.fetch_add(1, Ordering::Relaxed) + 1
            };
            let login = ws
                .auth
                .browser_start(Some(&format!("{hub}/api/auth/callback")))
                .await?;
            let url = login.authorize_url().to_owned();
            let state = login.state().to_owned();
            {
                let mut waiting = app.returning.lock().map_err(|_| anyhow!("lock poisoned"))?;
                // Asking the workspace where to sign in took a moment: if a token was
                // pasted or another sign-in asked for meanwhile, that one stands.
                if app.asked.load(Ordering::Relaxed) != mine {
                    return Err(anyhow!("another sign-in was started in its place").into());
                }
                *waiting = Some((name.to_owned(), login, std::time::Instant::now(), mine));
                ws.sign_in.store(SIGN_IN_PENDING, Ordering::Relaxed);
            }
            // Never finished (the tab was closed, say): given up on, as the listener on
            // this computer would. Only this attempt: a later one has another state.
            let (app2, name2) = (Arc::clone(&app), name.to_owned());
            tokio::spawn(async move {
                tokio::time::sleep(app2.sign_in_time()).await;
                let Ok(mut waiting) = app2.returning.lock() else {
                    return;
                };
                if waiting
                    .as_ref()
                    .is_some_and(|(_, login, ..)| login.state() == state)
                {
                    *waiting = None;
                    if let Ok((_, ws)) = app2.workspace(Some(&name2)) {
                        ws.set_error(Some("the sign-in was not finished in time".to_owned()));
                        ws.sign_in.store(SIGN_IN_FAILED, Ordering::Relaxed);
                    }
                }
            });
            return Ok(Json(json!({"url": url})));
        }
        // The browser is on another computer: it cannot come back to this one's port.
        Some(None) => {
            return Err(anyhow!(
                "browser sign-in is not set up on this hub (it needs public_url under [hub] and an OAuth app that allows it): paste a token instead"
            )
            .into());
        }
        None => {}
    }
    let login = ws.auth.browser_start(None).await?;
    // Loopback only, and only while a sign-in is in progress.
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, REDIRECT_PORT))
        .await
        .with_context(|| {
            format!("port {REDIRECT_PORT} is in use: another sign-in is in progress (ucnb or `databricks auth login`)")
        })?;
    let url = login.authorize_url().to_owned();
    ws.sign_in.store(SIGN_IN_PENDING, Ordering::Relaxed);
    let (app2, name) = (Arc::clone(&app), name.to_owned());
    tokio::spawn(async move {
        let Ok((_, ws)) = app2.workspace(Some(&name)) else {
            return;
        };
        let outcome = async {
            // The SDK serves the redirect and checks `state`.
            let code =
                tokio::time::timeout(app2.sign_in_time(), login.wait_for_redirect(&listener))
                    .await
                    .map_err(|_| anyhow!("the sign-in was not finished in time"))??;
            drop(listener);
            ws.auth.browser_finish(login, &code).await
        }
        .await;
        signed_in(&app2, &name, outcome).await;
    });
    Ok(Json(json!({"url": url})))
}

/// Where the browser comes back to after signing in to Databricks, behind a hub. The
/// request arrives from Databricks' page, so what proves it is ours is the `state`
/// that only the sign-in we started carries.
async fn auth_callback(State(app): S, Query(q): Query<BTreeMap<String, String>>) -> Response {
    // Nothing from the request is echoed back.
    let page = |status: StatusCode, text: &'static str| {
        (
            status,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            text,
        )
            .into_response()
    };
    let state = q.get("state").map(String::as_bytes).unwrap_or_default();
    let ours = {
        let Ok(mut waiting) = app.returning.lock() else {
            return page(StatusCode::INTERNAL_SERVER_ERROR, "Sign-in failed.");
        };
        // Left waiting if wrong: a guess must not end someone's sign-in.
        let matches = waiting
            .as_ref()
            .is_some_and(|(_, login, ..)| same(login.state().as_bytes(), state));
        if matches {
            app.finishing.store(true, Ordering::Relaxed);
            waiting.take()
        } else {
            None
        }
    };
    let Some((name, login, started, mine)) = ours else {
        return page(
            StatusCode::BAD_REQUEST,
            "This is not the sign-in that is being waited for.",
        );
    };
    // Lowered however this ends, even if the browser gives up waiting.
    struct Finishing<'a>(&'a AtomicBool);
    impl Drop for Finishing<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Relaxed);
        }
    }
    let _finishing = Finishing(&app.finishing);
    let _signing = app.signing.lock().await;
    let outcome = match q.get("code") {
        // A token was pasted, or another sign-in asked for, since this one set out.
        _ if app.asked.load(Ordering::Relaxed) != mine => {
            Err(anyhow!("another sign-in was started in its place"))
        }
        _ if started.elapsed() > app.sign_in_time() => {
            Err(anyhow!("the sign-in was not finished in time"))
        }
        Some(code) => match app.workspace(Some(&name)) {
            Ok((_, ws)) => ws.auth.browser_finish(login, code).await,
            Err(e) => Err(e),
        },
        // Refused on Databricks' page, or not allowed for this app.
        None => Err(anyhow!("Databricks did not sign you in")),
    };
    let ok = outcome.is_ok();
    signed_in(&app, &name, outcome).await;
    match ok {
        true => page(StatusCode::OK, "Signed in. You can close this tab."),
        false => page(
            StatusCode::BAD_REQUEST,
            "Sign-in failed. Return to the notebook.",
        ),
    }
}

#[derive(Deserialize)]
struct SourceBody {
    name: String,
}

/// Look a source's credential up again, for example after it was rotated.
async fn source_connect(State(app): S, Json(b): Json<SourceBody>) -> Api {
    if let Err(e) = app.connect_source(&b.name).await {
        tracing::warn!("source {}: not ready: {e:#}", b.name);
        return Err(anyhow!(SOURCE_FAILED).into());
    }
    Ok(status(State(app)).await)
}

#[derive(Deserialize)]
struct QueryBody {
    sql: String,
    /// `build` and `ask` cells are always read-only.
    #[serde(default)]
    mode: Option<String>,
    /// Lets the browser cancel this query later.
    #[serde(default)]
    id: Option<String>,
    /// The notebook this cell is in, so its Python can read the result as `_sqldf`.
    #[serde(default)]
    session: Option<String>,
}

/// Rows go back as an Arrow IPC stream; the extras ride in headers.
async fn query(State(app): S, Json(b): Json<QueryBody>) -> std::result::Result<Response, ApiError> {
    let read_only = app.cfg.server.read_only || b.mode.as_deref().is_some_and(|m| m != "sql");
    let engine = Arc::clone(&app.engine);
    let session = b.session.clone();
    let result =
        tokio::task::spawn_blocking(move || engine.run(&b.sql, read_only, b.id.as_deref()))
            .await??;
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static(ARROW_STREAM)),
        (
            HeaderName::from_static("x-ucnb-truncated"),
            HeaderValue::from(u16::from(result.truncated)),
        ),
        (
            HeaderName::from_static("x-ucnb-elapsed-ms"),
            HeaderValue::from(result.elapsed_ms as u64),
        ),
    ];
    let ipc = result.to_ipc()?;
    if let (true, Some(session)) = (app.cfg.python.enabled, session) {
        let kept = python::SqlResult::Rows {
            ipc: ipc.clone(),
            truncated: result.truncated,
        };
        app.remember_sql(&session, Some(kept));
    }
    Ok((headers, ipc).into_response())
}

#[derive(Deserialize)]
struct PyBody {
    code: String,
    /// The notebook as opened in this browser tab. A different one never
    /// reuses a Python process, so it never sees another notebook's variables.
    session: String,
    /// The user agreed, in this browser tab, to run Python for this notebook.
    #[serde(default)]
    consent: bool,
}

impl App {
    /// End the Python process and every query it was waiting for.
    fn end_python(&self, slot: &mut Option<python::Kernel>) {
        *slot = None;
        if let Ok(mut calls) = self.py.calls.lock() {
            calls.token = None;
            calls.dir = None;
            calls.dead.store(true, Ordering::Relaxed);
            for id in calls.running.drain(..) {
                self.engine.cancel(&id);
            }
        }
    }

    /// End Python at the end of a job, with any query it still had running.
    pub async fn stop_python(&self) {
        self.py.stop.notify_waiters();
        let mut slot = self.py.kernel.lock().await;
        self.end_python(&mut slot);
    }

    /// Keep what a notebook's SQL cell just produced, for `_sqldf`.
    pub fn remember_sql(&self, session: &str, result: Option<python::SqlResult>) {
        if let Ok(mut last) = self.py.last_sql.lock() {
            last.rev += 1;
            let rev = last.rev;
            last.kept.retain(|(s, ..)| s != session);
            last.kept
                .insert(0, (session.to_owned(), rev, result.map(Arc::new)));
            last.kept.truncate(KEPT_NOTEBOOKS);
        }
    }

    /// The revision and result of `session`'s last SQL cell, if it ran one.
    fn last_sql(&self, session: &str) -> Option<(u64, Option<Arc<python::SqlResult>>)> {
        let last = self.py.last_sql.lock().ok()?;
        let (_, rev, result) = last.kept.iter().find(|(s, ..)| s == session)?;
        Some((*rev, result.clone()))
    }

    fn python_owner(&self) -> Option<String> {
        self.py.active.lock().ok().and_then(|a| a.clone())
    }
}

const NOT_ALLOWED: &str = "Python has not been allowed for this notebook yet";

impl App {
    /// Run one Python cell for `session`, starting the Python process on
    /// first use. `consent` is a person's yes: the UI's prompt, or `--python`
    /// on the command line.
    pub async fn run_python(
        &self,
        code: &str,
        session: &str,
        consent: bool,
    ) -> Result<python::Reply> {
        if !self.cfg.python.enabled {
            bail!(
                "Python cells are off. Set enabled = true under [python] in the config to use them."
            );
        }
        {
            let mut active = self
                .py
                .active
                .lock()
                .map_err(|_| anyhow!("lock poisoned"))?;
            if active.as_deref() != Some(session) {
                if !consent {
                    bail!(NOT_ALLOWED);
                }
                // Another notebook's cell may be running or stuck: end it rather than wait behind it.
                self.py.stop.notify_waiters();
                *active = Some(session.to_owned());
            }
        }
        // Listening from before any work starts: a Stop during set-up is not lost.
        let stopped = self.py.stop.notified();
        tokio::pin!(stopped);
        stopped.as_mut().enable();
        let mut slot = self.py.kernel.lock().await;
        if self.python_owner().as_deref() != Some(session) {
            // Taken over while this cell waited its turn; the process is not this notebook's to touch.
            bail!(
                "Python is now running for another notebook. Run the cell again to bring it back here."
            );
        }
        if slot.as_ref().is_some_and(|k| k.session != session) {
            self.end_python(&mut slot);
        }
        let work = async {
            if slot.is_none() {
                // Nothing from a notebook file can start Python: only a person saying yes.
                if !consent {
                    bail!(NOT_ALLOWED);
                }
                let cache = python::env_root();
                let cfg = &self.cfg.python;
                let pinned = cfg.requirements.as_deref();
                let (python, spark) =
                    match python::prepare(&cache, &cfg.env_packages(), pinned).await {
                        Ok(python) => (
                            python,
                            if cfg.spark {
                                "1".to_owned()
                            } else {
                                String::new()
                            },
                        ),
                        // SQLFrame is ucnb's addition: if it cannot be installed (say, a clash with
                        // the user's own packages), plain Python cells must still work.
                        Err(e) if cfg.spark => (
                            python::prepare(&cache, &cfg.packages, pinned).await?,
                            format!("its package (sqlframe) could not be installed: {e:#}"),
                        ),
                        Err(e) => return Err(e),
                    };
                let callback = format!("http://127.0.0.1:{}/py/sql", self.port);
                let kernel = python::Kernel::start(
                    &python,
                    &callback,
                    self.cfg.server.max_rows,
                    session,
                    &spark,
                )?;
                let mut calls = self.py.calls.lock().map_err(|_| anyhow!("lock poisoned"))?;
                calls.token = Some(kernel.token.clone());
                calls.dir = Some((kernel.dir.clone(), session.to_owned()));
                calls.dead = Arc::default();
                *slot = Some(kernel);
            }
            let kernel = slot.as_mut().context("no Python process")?;
            // Read only now, with the kernel in hand: a SQL cell that ran while this
            // one waited its turn is the result Python must see as `_sqldf`.
            let sqldf = self.last_sql(session).map(|(rev, _)| rev);
            kernel.run(code, sqldf).await
        };
        let reply = tokio::select! {
            reply = work => reply,
            () = &mut stopped => Err(anyhow!("Python was stopped. Its variables are gone: run the earlier cells again.")),
        };
        if reply.is_err() {
            // Stopped, refused or broken: no process is left half-alive.
            self.end_python(&mut slot);
        }
        reply
    }
}

/// Run one Python cell from the notebook UI.
async fn py_run(State(app): S, Json(b): Json<PyBody>) -> Api {
    let started = std::time::Instant::now();
    let reply = app.run_python(&b.code, &b.session, b.consent).await?;
    let mut out = json!(reply);
    out["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
    Ok(Json(out))
}

#[derive(Deserialize)]
struct PyStopBody {
    /// Only stop this notebook's process; absent means whichever is running.
    #[serde(default)]
    session: Option<String>,
}

/// End the Python process, whether or not a cell is running.
async fn py_stop(State(app): S, Json(b): Json<PyStopBody>) -> Json<Value> {
    // Held until the decision is carried out, so Python cannot change hands in between.
    let Ok(active) = app.py.active.lock() else {
        return Json(json!({"stopped": false}));
    };
    // A Stop from a notebook that does not own Python touches nothing.
    if b.session.is_some() && b.session != *active {
        return Json(json!({"stopped": false}));
    }
    match app.py.kernel.try_lock() {
        Ok(mut slot) => app.end_python(&mut slot),
        // A cell is running or being set up: wake it, and it ends the process itself.
        Err(_) => app.py.stop.notify_waiters(),
    }
    Json(json!({"stopped": true}))
}

#[derive(Deserialize)]
struct PySqlBody {
    sql: String,
}

/// One call from the running Python process: checked against its token,
/// listed so that ending Python cancels it (or stops it starting), and run
/// off the async threads. `work` gets what was true of the kernel when the
/// call was admitted, so a takeover in between cannot change whose it is.
async fn python_call<T: Send + 'static>(
    app: &Arc<App>,
    headers: &axum::http::HeaderMap,
    work: impl FnOnce(&App, PythonCall) -> Result<T> + Send + 'static,
) -> std::result::Result<T, ApiError> {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    let admitted = {
        let mut calls = app.py.calls.lock().map_err(|_| anyhow!("lock poisoned"))?;
        let known = calls
            .token
            .as_ref()
            .is_some_and(|t| same(given.as_bytes(), t.as_bytes()));
        match (known, calls.dir.clone()) {
            (true, Some((dir, session))) => {
                calls.next += 1;
                let id = format!("python-cell-{}", calls.next);
                calls.running.push(id.clone());
                Some(PythonCall {
                    id,
                    stop: Arc::clone(&calls.dead),
                    dir,
                    session,
                })
            }
            _ => None,
        }
    };
    let Some(call) = admitted else {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "not the running Python process".into(),
        ));
    };
    let worker = Arc::clone(app);
    let done = tokio::task::spawn_blocking(move || {
        let id = call.id.clone();
        let done = work(&worker, call);
        if let Ok(mut calls) = worker.py.calls.lock() {
            calls.running.retain(|running| running != &id);
        }
        done
    })
    .await??;
    Ok(done)
}

/// One admitted call from Python, as the kernel stood when it was let in.
struct PythonCall {
    /// The query id DuckDB knows this call by, so ending Python can cancel it.
    id: String,
    /// Set when the kernel ends.
    stop: Arc<AtomicBool>,
    /// The kernel's private folder.
    dir: PathBuf,
    /// The notebook the kernel runs for.
    session: String,
}

fn arrow_reply(ipc: Vec<u8>) -> Response {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static(ARROW_STREAM))],
        ipc,
    )
        .into_response()
}

/// A cut-off table would make every sum and count in Python quietly wrong.
fn whole(result: crate::engine::QueryResult, max_rows: usize, what: &str) -> Result<Vec<u8>> {
    if result.truncated {
        bail!(
            "{what} more than {max_rows} rows; aggregate or filter in SQL, add a LIMIT, or raise max_rows in the config"
        );
    }
    result.to_ipc()
}

/// `ucnb.sql()` from a Python cell. Not under `/api/`: it is authorised by
/// the running kernel's own token, never the browser's, and is read-only.
async fn py_sql(
    State(app): S,
    headers: axum::http::HeaderMap,
    Json(b): Json<PySqlBody>,
) -> std::result::Result<Response, ApiError> {
    let ipc = python_call(&app, &headers, move |app, call| {
        let result = app
            .engine
            .run_stoppable(&b.sql, true, Some(&call.id), call.stop)?;
        whole(result, app.cfg.server.max_rows, "this query returns")
    })
    .await?;
    Ok(arrow_reply(ipc))
}

/// A result that is only going to be looked at (a DataFrame shown in the
/// grid): the first `max_rows` rows, with a header saying whether there
/// were more. Separate from `/py/sql`, which never returns part of a result.
async fn py_preview(
    State(app): S,
    headers: axum::http::HeaderMap,
    Json(b): Json<PySqlBody>,
) -> std::result::Result<Response, ApiError> {
    let (ipc, truncated) = python_call(&app, &headers, move |app, call| {
        let result = app
            .engine
            .run_stoppable(&b.sql, true, Some(&call.id), call.stop)?;
        Ok((result.to_ipc()?, result.truncated))
    })
    .await?;
    let cut = [(
        HeaderName::from_static("x-ucnb-truncated"),
        HeaderValue::from(u16::from(truncated)),
    )];
    Ok((cut, arrow_reply(ipc)).into_response())
}

/// `_sqldf` for a Python cell: what the last SQL cell of its notebook produced.
async fn py_sqldf(
    State(app): S,
    headers: axum::http::HeaderMap,
) -> std::result::Result<Response, ApiError> {
    let ipc = python_call(&app, &headers, |app, call| {
        // The asking kernel's own notebook, as admitted: never whoever owns Python now.
        let kept = app.last_sql(&call.session).and_then(|(_, result)| result);
        if call.stop.load(Ordering::Relaxed) {
            bail!("Python was stopped");
        }
        let max = app.cfg.server.max_rows;
        match kept.as_deref() {
            None => bail!("the last SQL cell left no result"),
            Some(python::SqlResult::Rows {
                truncated: true, ..
            }) => {
                bail!(
                    "the last SQL cell returned more than {max} rows, so its result here would be incomplete; use ucnb.sql() with a filter or an aggregate"
                )
            }
            Some(python::SqlResult::Rows { ipc, .. }) => Ok(ipc.clone()),
            Some(python::SqlResult::Parquet(file)) => {
                let file = file.to_str().context("the file's path is not text")?;
                let text = format!("FROM read_parquet({})", sql::quote_lit(file));
                let result = app
                    .engine
                    .run_stoppable(&text, true, Some(&call.id), call.stop)?;
                whole(result, max, "the last SQL cell returned")
            }
        }
    })
    .await?;
    Ok(arrow_reply(ipc))
}

#[derive(Deserialize)]
struct PyTableBody {
    name: String,
}

/// `ucnb.table()` from a Python cell: load the Parquet file the kernel
/// left in its own folder as a local table that SQL cells can read.
async fn py_table(
    State(app): S,
    headers: axum::http::HeaderMap,
    Json(b): Json<PyTableBody>,
) -> Api {
    // The name becomes a file name and a table name, so it is checked here too, not only in Python.
    let plain = !b.name.is_empty()
        && b.name.len() <= 63
        && !b.name.starts_with(|c: char| c.is_ascii_digit())
        && b.name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    // DuckDB names ignore case, so a Genie answer's table is protected in any case.
    if !plain || sql::is_genie_table(&b.name.to_lowercase()) {
        return Err(anyhow!("{:?} cannot be used as a table name here", b.name).into());
    }
    python_call(&app, &headers, move |app, call| {
        let file = call.dir.join(format!("{}.parquet", b.name));
        app.engine.load_parquet(&b.name, &file, &call.id, call.stop)
    })
    .await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct CancelBody {
    id: String,
}

async fn cancel(State(app): S, Json(b): Json<CancelBody>) -> Json<Value> {
    Json(json!({"cancelled": app.engine.cancel(&b.id)}))
}

async fn build(Json(spec): Json<BuildSpec>) -> Api {
    Ok(Json(json!({"sql": sql::build_sql(&spec)?})))
}

#[derive(Deserialize)]
struct AskBody {
    prompt: String,
    tables: Vec<TableRef>,
}

async fn ask(State(app): S, Json(b): Json<AskBody>) -> Api {
    Ok(Json(json!(app.ask_sql(&b.prompt, b.tables).await?)))
}

/// How many times Ask sends the model's SQL back to it with DuckDB's objection.
const ASK_FIXES: usize = 2;

/// What Ask came back with.
#[derive(Serialize)]
pub struct Asked {
    pub sql: String,
    /// What DuckDB still objects to after the model's corrections, if anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// How many corrections the model made.
    pub fixes: usize,
}

impl App {
    /// Ask the configured model for SQL that answers `prompt` from `tables`. The model is
    /// sent the question and the tables' column names and types, never rows. Its SQL is
    /// planned here, not run, and what DuckDB objects to goes back to it to correct.
    pub async fn ask_sql(&self, prompt: &str, tables: Vec<TableRef>) -> Result<Asked> {
        let ai = self
            .cfg
            .ai
            .as_ref()
            .context("no [ai] model in the config")?;
        let prompt = prompt.trim();
        if prompt.is_empty() {
            bail!("type a question first");
        }
        if tables.is_empty() || tables.len() > MAX_ASK_TABLES {
            bail!("choose between 1 and {MAX_ASK_TABLES} tables to ask about");
        }
        let engine = Arc::clone(&self.engine);
        let schema = tokio::task::spawn_blocking(move || -> Result<String> {
            let mut out = String::new();
            for t in &tables {
                let cols = engine.columns(t)?;
                if cols.is_empty() {
                    bail!("table {} was not found", t.sql());
                }
                let cols: Vec<_> = cols
                    .iter()
                    .map(|c| format!("{} {}", sql::quote_ident(&c[0]), c[1]))
                    .collect();
                out.push_str(&format!("{} ({})\n", t.sql(), cols.join(", ")));
            }
            Ok(out)
        })
        .await??;
        let secret = match (&ai.provider, &ai.secret) {
            (crate::config::Provider::Databricks, _) | (_, None) => None,
            (_, Some(text)) => {
                let api = |w: &str| self.workspace(Some(w))?.1.auth.api();
                Some(sources::fetch(&sources::SecretRef::parse(text)?, api).await?)
            }
        };
        let mut question = prompt.to_owned();
        let mut fixes = 0;
        loop {
            let sql = match ai.provider {
                crate::config::Provider::Databricks => {
                    let (_, ws) = self
                        .workspace(ai.workspace.as_deref())
                        .context("Ask needs a workspace")?;
                    let endpoint = ai.endpoint.as_deref().context("ai.endpoint")?;
                    dbx::ask(&ws.auth.api()?, endpoint, &question, &schema).await?
                }
                _ => crate::ai::ask(ai, secret.as_deref(), &question, &schema).await?,
            };
            let (engine, text) = (Arc::clone(&self.engine), sql.clone());
            let problem = tokio::task::spawn_blocking(move || engine.dry_run(&text)).await?;
            let problem = match problem {
                // Only an objection that names tables and columns goes back to the model.
                Some(p) if p.names_only && fixes < ASK_FIXES => {
                    p.text.chars().take(600).collect::<String>()
                }
                problem => {
                    return Ok(Asked {
                        sql,
                        problem: problem.map(|p| p.text),
                        fixes,
                    });
                }
            };
            fixes += 1;
            question = format!(
                "{prompt}\n\nYour last answer was:\n{sql}\n\nDuckDB did not accept it:\n{problem}\n\nReply with a corrected query."
            );
        }
    }
}

#[derive(Deserialize)]
struct GenieBody {
    space: String,
    question: String,
    /// Continue this conversation instead of starting a new one.
    #[serde(default)]
    conversation_id: Option<String>,
    /// Local table to hold the answer; must be a `genie_...` name.
    table: String,
}

/// Ask a Genie space, then copy its result into a local table so that
/// everything done with it afterwards costs nothing on Databricks.
async fn genie_ask(State(app): S, Json(b): Json<GenieBody>) -> Api {
    let space = app
        .cfg
        .genie
        .get(&b.space)
        .with_context(|| format!("no Genie space named {:?} in the config", b.space))?;
    let (_, ws) = app.workspace(space.workspace.as_deref())?;
    let api = ws.auth.api()?;
    if b.question.trim().is_empty() {
        return Err(anyhow!("type a question first").into());
    }
    if !sql::is_genie_table(&b.table) {
        return Err(anyhow!("Genie answers are kept in tables named genie_...").into());
    }
    let answer = dbx::genie_ask(
        &api,
        &space.space_id,
        b.question.trim(),
        b.conversation_id.as_deref(),
    )
    .await?;
    let mut out = json!(answer);
    if answer.attachment_id.is_some() {
        let result = dbx::genie_result(&api, &app.http, &space.space_id, &answer).await?;
        let (engine, table) = (Arc::clone(&app.engine), b.table.clone());
        let rows = result.rows.len();
        let typed = tokio::task::spawn_blocking(move || {
            engine.load_rows(&table, &result.columns, &result.rows)
        })
        .await??;
        out["table"] = json!(b.table);
        out["rows"] = json!(rows);
        out["truncated"] = json!(result.truncated);
        out["typed"] = json!(typed);
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
struct GenieRefresh {
    space: String,
    conversation_id: String,
    message_id: String,
    attachment_id: String,
    table: String,
}

/// Run a Genie cell's SQL again on Databricks and replace the local copy.
/// Unlike asking again, the SQL is not rewritten.
async fn genie_refresh(State(app): S, Json(b): Json<GenieRefresh>) -> Api {
    let space = app
        .cfg
        .genie
        .get(&b.space)
        .with_context(|| format!("no Genie space named {:?} in the config", b.space))?;
    let (_, ws) = app.workspace(space.workspace.as_deref())?;
    let api = ws.auth.api()?;
    if !sql::is_genie_table(&b.table) {
        return Err(anyhow!("Genie answers are kept in tables named genie_...").into());
    }
    let result = dbx::genie_rerun(
        &api,
        &app.http,
        &space.space_id,
        &b.conversation_id,
        &b.message_id,
        &b.attachment_id,
    )
    .await?;
    let engine = Arc::clone(&app.engine);
    let (rows, truncated, table) = (result.rows.len(), result.truncated, b.table.clone());
    let typed = tokio::task::spawn_blocking(move || {
        engine.load_rows(&table, &result.columns, &result.rows)
    })
    .await??;
    Ok(Json(
        json!({"table": b.table, "rows": rows, "truncated": truncated, "typed": typed}),
    ))
}

#[derive(Deserialize)]
struct Where {
    catalog: Option<String>,
    schema: Option<String>,
    table: Option<String>,
}

/// One endpoint for the lazy tree: the deepest parameter given decides the level.
async fn tree(State(app): S, Query(w): Query<Where>) -> Api {
    let engine = Arc::clone(&app.engine);
    let rows = tokio::task::spawn_blocking(move || match (w.catalog, w.schema, w.table) {
        (None, ..) => engine.catalogs(),
        (Some(c), None, _) => engine.schemas(&c),
        (Some(c), Some(s), None) => engine.tables(&c, &s),
        (Some(catalog), Some(schema), Some(table)) => engine.columns(&TableRef {
            catalog,
            schema,
            table,
        }),
    })
    .await??;
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
struct StatsBody {
    table: TableRef,
    /// Lets the browser cancel the summary.
    #[serde(default)]
    id: Option<String>,
}

/// A summary of each column of a table, as an Arrow stream like a query's.
async fn stats(State(app): S, Json(b): Json<StatsBody>) -> std::result::Result<Response, ApiError> {
    let engine = Arc::clone(&app.engine);
    let result =
        tokio::task::spawn_blocking(move || engine.summarize(&b.table, b.id.as_deref())).await??;
    let headers = [(header::CONTENT_TYPE, HeaderValue::from_static(ARROW_STREAM))];
    Ok((headers, result.to_ipc()?).into_response())
}

/// A UTC date's job runs from the run history, for the Jobs page.
async fn jobs_status(State(app): S, Query(q): Query<BTreeMap<String, String>>) -> Api {
    let Some(history) = app.cfg.history.clone() else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "there is no [history] in the config".into(),
        ));
    };
    let date = match q.get("date") {
        Some(date) => date.clone(),
        None => crate::history::date_of(std::time::SystemTime::now()),
    };
    let root = app.cfg.jobs.root.clone();
    let (runs, expected, problems) = {
        let date = date.clone();
        // On a thread of its own: DuckDB reads the day's files.
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            handle.block_on(async {
                let place = crate::history::Place::open(&history).await?;
                crate::jobs::day(&place, root.as_deref(), &date, None).await
            })
        })
        .await??
    };
    Ok(Json(
        json!({"date": date, "runs": runs, "expected": expected, "problems": problems}),
    ))
}

async fn notebooks(State(app): S) -> Api {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&app.cfg.server.notebook_dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if ipynb::safe_name(&name).is_ok() {
            names.push(name);
        }
    }
    names.sort();
    Ok(Json(json!(names)))
}

async fn notebook_get(State(app): S, Path(name): Path<String>) -> Api<Notebook> {
    let text = std::fs::read(app.notebook_path(&name)?)?;
    Ok(Json(ipynb::from_ipynb(serde_json::from_slice(&text)?)?))
}

async fn notebook_put(State(app): S, Path(name): Path<String>, Json(nb): Json<Notebook>) -> Api {
    let path = app.notebook_path(&name)?;
    // Write beside the target, then rename, so a crash never leaves half a notebook.
    let tmp = path.with_extension("ipynb.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&ipynb::to_ipynb(&nb))?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(Json(json!({"saved": name})))
}

async fn ipynb_parse(Json(doc): Json<Value>) -> Api<Notebook> {
    Ok(Json(ipynb::from_ipynb(doc)?))
}

async fn ipynb_render(Json(nb): Json<Notebook>) -> Api {
    Ok(Json(ipynb::to_ipynb(&nb)))
}

#[derive(Deserialize)]
struct DbxOpen {
    #[serde(default)]
    workspace: Option<String>,
    path: String,
}

async fn dbx_open(State(app): S, Json(b): Json<DbxOpen>) -> Api<Notebook> {
    let api = app.workspace(b.workspace.as_deref())?.1.auth.api()?;
    Ok(Json(ipynb::from_ipynb(
        dbx::export_notebook(&api, &b.path).await?,
    )?))
}

#[derive(Deserialize)]
struct DbxSave {
    #[serde(default)]
    workspace: Option<String>,
    path: String,
    notebook: Notebook,
    #[serde(default)]
    overwrite: bool,
}

async fn dbx_save(State(app): S, Json(b): Json<DbxSave>) -> Api {
    let api = app.workspace(b.workspace.as_deref())?.1.auth.api()?;
    dbx::import_notebook(&api, &b.path, &ipynb::to_ipynb(&b.notebook), b.overwrite).await?;
    Ok(Json(json!({"saved": b.path})))
}

/// Large enough for a notebook with long generated SQL.
pub(crate) const BODY_LIMIT: usize = 32 * 1024 * 1024;

/// Job mode's whole server: the callback a Python cell reaches data by.
pub fn python_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/py/sql", post(py_sql))
        .route("/py/table", post(py_table))
        .route("/py/sqldf", post(py_sqldf))
        .route("/py/preview", post(py_preview))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(Arc::clone(&app), guard))
        .with_state(app)
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(|| async { serve("index.html") }))
        .route(
            "/assets/{name}",
            get(|Path(name): Path<String>| async move { serve(&name) }),
        )
        .route("/api/status", get(status))
        .route("/api/auth/connect", post(auth_connect))
        .route("/api/auth/browser", post(auth_browser))
        .route("/api/auth/callback", get(auth_callback))
        .route("/api/py/run", post(py_run))
        .route("/api/py/stop", post(py_stop))
        .route("/py/sql", post(py_sql))
        .route("/py/table", post(py_table))
        .route("/py/sqldf", post(py_sqldf))
        .route("/py/preview", post(py_preview))
        .route("/api/sources/connect", post(source_connect))
        .route("/api/query", post(query))
        .route("/api/cancel", post(cancel))
        .route("/api/build", post(build))
        .route("/api/ask", post(ask))
        .route("/api/genie/ask", post(genie_ask))
        .route("/api/genie/refresh", post(genie_refresh))
        .route("/api/tree", get(tree))
        .route("/api/stats", post(stats))
        .route("/api/jobs/status", get(jobs_status))
        .route("/api/notebooks", get(notebooks))
        .route("/api/notebooks/{name}", get(notebook_get).put(notebook_put))
        .route("/api/ipynb/parse", post(ipynb_parse))
        .route("/api/ipynb/render", post(ipynb_render))
        .route("/api/databricks/open", post(dbx_open))
        .route("/api/databricks/save", post(dbx_save))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(Arc::clone(&app), guard))
        .with_state(app)
}
