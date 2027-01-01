//! Hub: one address for many people. Each person gets a ucnb of their own (their own
//! engine, sign-ins, Python and memory), started on their first request and stopped when
//! idle; the hub only says who is asking and passes the request on.
//!
//! Who is asking is told by the proxy in front (a load balancer or sign-in proxy that
//! has logged the person in), in a header. The hub must be reachable from that proxy only.
//!
//! Where a session runs is a setting: a process on the hub's own machine (one trusted
//! team, or a test), or an ECS task each (`[hub.ecs]`), which is the one to use when
//! people must be kept apart.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use tokio::sync::Mutex;

use crate::config::Config;

/// Where a session runs.
enum Home {
    /// A process on this machine, with its working folder and home: nothing of the
    /// hub's own sign-ins is in it.
    Process {
        child: tokio::process::Child,
        dir: PathBuf,
    },
    /// An ECS task, by its ARN.
    Task(String),
}

/// One person's ucnb, or a spare waiting for its person.
struct Session {
    addr: SocketAddr,
    /// The secret this ucnb wants on every call; only the hub knows it (and, for a
    /// task, whoever may describe tasks in the cluster).
    token: String,
    home: Home,
    used: Instant,
    /// Held by each request on its way through, so a running query is not "idle".
    busy: Arc<()>,
    /// A task that ECS says has stopped.
    gone: bool,
}

impl Session {
    fn new(addr: SocketAddr, token: String, home: Home) -> Session {
        Session {
            addr,
            token,
            home,
            used: Instant::now(),
            busy: Arc::new(()),
            gone: false,
        }
    }

    fn alive(&mut self) -> bool {
        !self.gone
            && match &mut self.home {
                Home::Process { child, .. } => matches!(child.try_wait(), Ok(None)),
                Home::Task(_) => true,
            }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A task is stopped by asking ECS (`Hub::stop`), and is left running when the
        // hub itself stops: the next hub finds it again.
        if let Home::Process { child, dir } = &mut self.home {
            let _ = child.start_kill();
            // shortcut: on Windows the folder can outlive this while the process ends.
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// A person's place: locked while their session starts, so two requests start one.
type Slot = Arc<Mutex<Option<Session>>>;

pub struct Hub {
    cfg: crate::config::Hub,
    user_header: String,
    config_path: PathBuf,
    people: Mutex<BTreeMap<String, Slot>>,
    spares: Mutex<Vec<Session>>,
    /// Wakes the keeper: a spare was taken.
    taken: tokio::sync::Notify,
    started: AtomicU64,
    ecs: Option<crate::ecs::Ecs>,
    alb: Option<crate::alb::Alb>,
    store: Option<crate::store::Store>,
    client: Client<HttpConnector, Body>,
}

impl Hub {
    pub async fn new(cfg: &Config, config_path: PathBuf) -> Result<Arc<Hub>> {
        let named = cfg.hub.user_header.clone().filter(|h| !h.is_empty());
        let user_header = match (&cfg.hub.alb, named) {
            (Some(_), None) => crate::alb::HEADER.to_owned(),
            (None, Some(header)) => header.to_ascii_lowercase(),
            (Some(_), Some(_)) => bail!("hub mode: give user_header or [hub.alb], not both"),
            (None, None) => bail!(
                "hub mode needs to know who is asking: [hub.alb] behind an AWS load balancer, or user_header under [hub], the header in which the proxy in front names the signed-in person"
            ),
        };
        // Read as an address, not as text: "http://localhost.example.com" is not local.
        if let Some(url) = &cfg.hub.public_url
            && !reqwest::Url::parse(url).is_ok_and(|u| {
                let local = matches!(u.host_str(), Some("127.0.0.1" | "localhost"));
                u.scheme() == "https" || (u.scheme() == "http" && local)
            })
        {
            bail!("hub mode: public_url must be an https address: sign-in codes come back to it");
        }
        // One shared sign-in would give everyone that person's access to the data.
        if let Some((name, _)) = cfg.workspaces.iter().find(|(_, w)| w.profile.is_some()) {
            bail!(
                "hub mode: remove profile from [workspaces.{name}]. Each person signs in to Databricks as themselves"
            );
        }
        Ok(Arc::new(Hub {
            cfg: cfg.hub.clone(),
            user_header,
            config_path,
            people: Default::default(),
            spares: Default::default(),
            taken: Default::default(),
            started: Default::default(),
            alb: cfg.hub.alb.as_ref().map(crate::alb::Alb::new).transpose()?,
            store: match &cfg.hub.notebooks {
                Some(notebooks) => Some(crate::store::Store::new(notebooks).await?),
                None => None,
            },
            ecs: match &cfg.hub.ecs {
                Some(ecs) => Some(crate::ecs::Ecs::new(ecs).await?),
                None => None,
            },
            client: Client::builder(hyper_util::rt::TokioExecutor::new()).build_http(),
        }))
    }

    /// Start a session for `user`, or a spare, and wait until it answers.
    async fn start(&self, user: Option<&str>) -> Result<Session> {
        let Some(ecs) = &self.ecs else {
            return self.start_process().await;
        };
        let token = crate::server::new_session_token()?;
        let arn = ecs.run(&token, user).await?;
        let up = async {
            let addr = SocketAddr::new(ecs.wait(&arn).await?, ecs.port());
            // Running is not yet listening.
            for _ in 0..600 {
                if tokio::net::TcpStream::connect(addr).await.is_ok() {
                    return Ok(addr);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            bail!(
                "the session's task runs but does not answer on {addr}: check that its security group lets the hub in"
            )
        };
        match up.await {
            Ok(addr) => Ok(Session::new(addr, token, Home::Task(arn))),
            Err(e) => {
                // Not left running, and paid for, with nobody able to use it.
                let _ = ecs.stop(&arn, "did not start").await;
                Err(e)
            }
        }
    }

    /// End a session for good.
    async fn stop(&self, session: Session, why: &str) {
        if let (Some(ecs), Home::Task(arn)) = (&self.ecs, &session.home)
            && !session.gone
            && let Err(e) = ecs.stop(arn, why).await
        {
            tracing::warn!("cannot stop {arn}: {e:#}");
        }
    }

    /// Find the sessions an earlier hub left running, so that a restart loses nobody's
    /// work and no task is left running unseen.
    async fn adopt(&self) -> Result<()> {
        let Some(ecs) = &self.ecs else {
            return Ok(());
        };
        for task in ecs.mine().await? {
            match (task.running, task.ip, task.token) {
                (true, Some(ip), Some(token)) => {
                    let session =
                        Session::new(SocketAddr::new(ip, ecs.port()), token, Home::Task(task.arn));
                    match task.user {
                        Some(user) => {
                            tracing::info!(user, "session found again");
                            self.people
                                .lock()
                                .await
                                .insert(user, Arc::new(Mutex::new(Some(session))));
                        }
                        None => self.spares.lock().await.push(session),
                    }
                }
                // Caught half started: nothing would ever use it.
                _ => {
                    ecs.stop(&task.arn, "left half started by an earlier hub")
                        .await?
                }
            }
        }
        Ok(())
    }

    /// Start one ucnb on this machine and wait until it answers.
    async fn start_process(&self) -> Result<Session> {
        // shortcut: the port is free now and could be taken before ucnb binds it; the
        // session then ends at once and the request fails with a plain message.
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
            .local_addr()?
            .port();
        let token = crate::server::new_session_token()?;
        let dir = std::env::temp_dir().join(format!(
            "ucnb-hub-{}-{}",
            std::process::id(),
            self.started.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).with_context(|| format!("cannot make {}", dir.display()))?;
        let mut cmd = tokio::process::Command::new(std::env::current_exe()?);
        cmd.arg("--config")
            .arg(&self.config_path)
            .args(["--port", &port.to_string()])
            .current_dir(&dir)
            .env("UCNB_SESSION_TOKEN", &token)
            // A home of its own: the hub's Databricks profiles and CLI logins are not
            // there to be picked up, so a session starts signed out.
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            // But the unpacked extensions and the Python environment are shared.
            .env(
                "XDG_CACHE_HOME",
                crate::extensions::cache_root().join("../.."),
            )
            .stdin(Stdio::null())
            // It prints its address with the token in it.
            .stdout(Stdio::null())
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("DATABRICKS_") {
                cmd.env_remove(name);
            }
        }
        // If the hub is killed outright, nothing above gets to run: on Linux the kernel
        // ends the session with it. shortcut: elsewhere such a session lives on until it
        // is stopped by hand; give sessions a watcher if hubs ever run off Linux.
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id() as libc::pid_t;
            // SAFETY: runs in the new process before ucnb is loaded and calls only
            // prctl, getppid and _exit, which are safe there.
            unsafe {
                cmd.pre_exec(move || {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let child = cmd.spawn().context("cannot start a session")?;
        let mut session = Session::new(
            ([127, 0, 0, 1], port).into(),
            token,
            Home::Process { child, dir },
        );
        for _ in 0..600 {
            if !session.alive() {
                bail!("a session ended as it started: see the hub's log");
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                return Ok(session);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("a session did not start within a minute")
    }

    /// Where this person's ucnb is, starting one (or handing them a spare) if need be.
    /// `None` while it is still starting.
    async fn session(
        self: &Arc<Self>,
        user: &str,
    ) -> Result<Option<(SocketAddr, String, Arc<()>)>> {
        if self.ecs.is_some() && !crate::ecs::tag_ok(user) {
            bail!(
                "the name {user:?} cannot be used: a session is labelled with it, and labels take letters, digits and + - = . _ : / @"
            );
        }
        let slot = {
            let mut people = self.people.lock().await;
            if !people.contains_key(user) && people.len() >= self.cfg.max_sessions {
                bail!(
                    "every session is in use ({}): try again when someone has finished",
                    self.cfg.max_sessions
                );
            }
            Arc::clone(people.entry(user.to_owned()).or_default())
        };
        let wait = Duration::from_secs(self.cfg.wait_seconds);
        // Held elsewhere for this long, it is being started.
        let Ok(mut place) = tokio::time::timeout(wait, Arc::clone(&slot).lock_owned()).await else {
            return Ok(None);
        };
        // One that died (out of memory, say) is replaced: its tables are gone with it.
        if !place.as_mut().is_some_and(Session::alive) {
            if let Some(dead) = place.take() {
                self.stop(dead, "ended").await;
            }
            let spare = {
                let mut spares = self.spares.lock().await;
                spares.retain_mut(Session::alive);
                spares.pop()
            };
            match spare {
                Some(spare) => {
                    // So that a later hub knows whose it is.
                    if let (Some(ecs), Home::Task(arn)) = (&self.ecs, &spare.home)
                        && let Err(e) = ecs.tag(arn, user).await
                    {
                        self.spares.lock().await.push(spare);
                        return Err(e);
                    }
                    self.taken.notify_one();
                    *place = Some(spare);
                }
                None => {
                    // Started apart from this request, which may give up waiting (a
                    // container takes a minute or more) while the start carries on.
                    let (hub, name) = (Arc::clone(self), user.to_owned());
                    let starting = tokio::spawn(async move {
                        let started = hub.start(Some(&name)).await;
                        if let Err(e) = &started {
                            tracing::warn!(user = name, "session did not start: {e:#}");
                        }
                        *place = Some(started?);
                        anyhow::Ok(())
                    });
                    match tokio::time::timeout(wait, starting).await {
                        Ok(done) => done??,
                        Err(_) => return Ok(None),
                    }
                    place = slot.lock_owned().await;
                }
            }
            tracing::info!(user, "session started");
        }
        let session = place.as_mut().context("no session")?;
        session.used = Instant::now();
        Ok(Some((
            session.addr,
            session.token.clone(),
            Arc::clone(&session.busy),
        )))
    }

    /// A task can stop on its own (out of memory, its machine reclaimed): ask ECS which
    /// have, so that they are replaced and not waited on.
    async fn mark_stopped_tasks(&self) {
        let Some(ecs) = &self.ecs else {
            return;
        };
        let arn = |s: &Session| match &s.home {
            Home::Task(arn) => Some(arn.clone()),
            Home::Process { .. } => None,
        };
        let mut asked: Vec<String> = self.spares.lock().await.iter().filter_map(arn).collect();
        for slot in self.people.lock().await.values() {
            if let Ok(place) = slot.try_lock() {
                asked.extend(place.as_ref().and_then(arn));
            }
        }
        let up: Vec<String> = match ecs.describe(&asked).await {
            Ok(tasks) => tasks
                .into_iter()
                .filter(|t| !t.stopped)
                .map(|t| t.arn)
                .collect(),
            Err(e) => return tracing::warn!("cannot ask ECS about the sessions: {e:#}"),
        };
        // Only those asked about: one started since is not in the answer either.
        let gone = |s: &mut Session| {
            if arn(s).is_some_and(|a| asked.contains(&a) && !up.contains(&a)) {
                s.gone = true;
            }
        };
        self.spares.lock().await.iter_mut().for_each(gone);
        for slot in self.people.lock().await.values() {
            if let Ok(mut place) = slot.try_lock() {
                place.as_mut().map(gone);
            }
        }
    }

    /// Stop what has sat idle, and keep the spares topped up. Runs for as long as the hub.
    pub async fn keep(self: Arc<Self>) {
        let idle = Duration::from_secs(self.cfg.idle_seconds);
        let tick = (idle / 4).clamp(Duration::from_secs(1), Duration::from_secs(30));
        loop {
            self.mark_stopped_tasks().await;
            let mut stopped = Vec::new();
            let mut people = self.people.lock().await;
            people.retain(|user, slot| {
                // Locked means starting or in use this instant: leave it.
                let Ok(mut slot) = slot.try_lock() else {
                    return true;
                };
                let stop = match slot.as_mut() {
                    Some(s) => {
                        !s.alive() || s.used.elapsed() >= idle && Arc::strong_count(&s.busy) == 1
                    }
                    None => true,
                };
                if stop && let Some(session) = slot.take() {
                    tracing::info!(user, "session stopped");
                    stopped.push(session);
                }
                !stop
            });
            let running = people.len();
            drop(people);
            for session in stopped {
                self.stop(session, "idle").await;
            }
            // Started outside the locks, so nobody waits behind a spare.
            let mut have = {
                let mut spares = self.spares.lock().await;
                spares.retain_mut(Session::alive);
                spares.len()
            };
            while have < self.cfg.spare && running + have < self.cfg.max_sessions {
                match self.start(None).await {
                    Ok(spare) => self.spares.lock().await.push(spare),
                    Err(e) => {
                        tracing::warn!("cannot start a spare session: {e:#}");
                        break;
                    }
                }
                have += 1;
            }
            tokio::select! {
                _ = tokio::time::sleep(tick) => {}
                _ = self.taken.notified() => {}
            }
        }
    }
}

fn refuse(status: StatusCode, why: &str) -> Response {
    (status, why.to_owned()).into_response()
}

async fn pass(State(hub): State<Arc<Hub>>, mut req: Request) -> Response {
    // Decided before anything is awaited: a borrowed request cannot wait.
    let user = {
        let text = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok());
        let path = req.uri().path();
        // The browser sends the person's sign-in with every request, whichever site
        // asked for it, so a request that another site caused must not act as them.
        // Coming back from Databricks' sign-in page is the one call another site is
        // meant to cause; the session checks it is the sign-in it started.
        let returning = path == "/api/auth/callback" && req.method() == Method::GET;
        if !returning && (path.starts_with("/api/") || req.method() != Method::GET) {
            let other_site = text("sec-fetch-site")
                .is_some_and(|s| s != "same-origin" && s != "none")
                || text("origin")
                    .is_some_and(|o| o.split_once("://").map(|(_, host)| host) != text("host"));
            if other_site {
                return refuse(StatusCode::FORBIDDEN, "request from another site");
            }
        }
        // Python's own way in to its ucnb: never from outside.
        if path.starts_with("/py/") {
            return refuse(StatusCode::NOT_FOUND, "not found");
        }
        match text(&hub.user_header).map(str::trim) {
            Some(user) if !user.is_empty() && (hub.alb.is_some() || user.len() <= 256) => {
                user.to_owned()
            }
            _ => {
                return refuse(
                    StatusCode::UNAUTHORIZED,
                    "not signed in: this address is reached through the sign-in proxy",
                );
            }
        }
    };
    // With a load balancer in front, what the header held is its token, to be checked.
    let user = match &hub.alb {
        Some(alb) => match alb.user(&user).await {
            Ok(user) => user,
            Err(e) => {
                tracing::warn!("sign-in refused: {e:#}");
                return refuse(StatusCode::UNAUTHORIZED, &format!("not signed in: {e:#}"));
            }
        },
        None => user,
    };
    if req.uri().path() == "/hub/status" {
        let sessions = hub.people.lock().await.len();
        let spares = hub.spares.lock().await.len();
        return axum::Json(serde_json::json!({"sessions": sessions, "spares": spares}))
            .into_response();
    }
    // Notebooks kept by the hub are answered here: the person's session is not asked,
    // and not even started for it.
    if let Some(store) = &hub.store
        && let Some(rest) = req.uri().path().strip_prefix("/api/notebooks")
    {
        let name = rest.strip_prefix('/').map(|n| {
            percent_encoding::percent_decode_str(n)
                .decode_utf8_lossy()
                .into_owned()
        });
        let method = req.method().clone();
        return match notebooks(store, &user, method, name, req).await {
            Ok(done) => done,
            Err(e) => (
                StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({"error": format!("{e:#}")})),
            )
                .into_response(),
        };
    }
    let (addr, token, _busy) = match hub.session(&user).await {
        Ok(Some(found)) => found,
        // The page asks again by itself; a call from the page is told to.
        Ok(None) if req.method() == Method::GET && !req.uri().path().starts_with("/api/") => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                "<!doctype html><meta http-equiv=refresh content=3><title>ucnb</title><p>Your session is starting. This page will open it when it is ready.",
            )
                .into_response();
        }
        Ok(None) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "5")],
                axum::Json(serde_json::json!({"error": "your session is starting: try again in a few seconds"})),
            )
                .into_response();
        }
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("{e:#}")),
    };
    let rest = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let (Ok(uri), Ok(bearer)) = (
        format!("http://{addr}{rest}").parse(),
        HeaderValue::from_str(&format!("Bearer {token}")),
    ) else {
        return refuse(StatusCode::BAD_REQUEST, "bad request");
    };
    *req.uri_mut() = uri;
    for_session(req.headers_mut(), bearer);
    match hub.client.request(req).await {
        Ok(res) => res.map(Body::new).into_response(),
        Err(e) => {
            tracing::warn!(user, "session did not answer: {e}");
            // Ended, perhaps: look now, not at the next round.
            hub.taken.notify_one();
            refuse(
                StatusCode::BAD_GATEWAY,
                "your session did not answer: try again",
            )
        }
    }
}

/// The three notebook calls the page makes, answered from the store as a session
/// would answer them from its folder.
async fn notebooks(
    store: &crate::store::Store,
    user: &str,
    method: Method,
    name: Option<String>,
    req: Request,
) -> Result<Response> {
    use crate::ipynb;
    Ok(match (method, name) {
        (Method::GET, None) => axum::Json(store.list(user).await?).into_response(),
        (Method::GET, Some(name)) => {
            let text = store
                .get(user, &name)
                .await?
                .with_context(|| format!("there is no notebook called {name:?}"))?;
            axum::Json(ipynb::from_ipynb(serde_json::from_str(&text)?)?).into_response()
        }
        (Method::PUT, Some(name)) => {
            // As large as the page may send a session.
            let body = axum::body::to_bytes(req.into_body(), crate::server::BODY_LIMIT)
                .await
                .map_err(|_| anyhow::anyhow!("the notebook is too large to save"))?;
            let notebook: ipynb::Notebook = serde_json::from_slice(&body)?;
            let file = serde_json::to_vec_pretty(&ipynb::to_ipynb(&notebook))?;
            store.put(user, &name, file).await?;
            axum::Json(serde_json::json!({"saved": name})).into_response()
        }
        _ => refuse(StatusCode::METHOD_NOT_ALLOWED, "not allowed"),
    })
}

pub async fn serve(cfg: &Config, config_path: PathBuf) -> Result<()> {
    let hub = Hub::new(cfg, config_path).await?;
    hub.adopt().await?;
    let listener = tokio::net::TcpListener::bind(cfg.hub.listen)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.hub.listen))?;
    tracing::info!("ucnb hub is listening on {}", listener.local_addr()?);
    tokio::spawn(Arc::clone(&hub).keep());
    // Ended either way, the sessions end with the hub.
    let stop = async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut term = signal(SignalKind::terminate()).expect("signal handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        tokio::signal::ctrl_c().await.ok();
    };
    axum::serve(
        listener,
        Router::new().fallback(pass).with_state(Arc::clone(&hub)),
    )
    .with_graceful_shutdown(stop)
    .await?;
    hub.people.lock().await.clear();
    hub.spares.lock().await.clear();
    Ok(())
}

/// A request's headers as its session is to see them.
fn for_session(headers: &mut axum::http::HeaderMap, bearer: HeaderValue) {
    // The session checks that it is addressed as itself: let the client fill that in.
    headers.remove(header::HOST);
    headers.insert(header::AUTHORIZATION, bearer);
    // What a load balancer adds when it signs someone in is for the hub alone: the
    // person's access token at the sign-in provider is not for their Python to read.
    // Nor the browser's cookies: ucnb uses none, and the load balancer's own sign-in
    // cookie is among them.
    for name in [
        "cookie",
        "x-amzn-oidc-accesstoken",
        "x-amzn-oidc-data",
        "x-amzn-oidc-identity",
    ] {
        headers.remove(name);
    }
}

#[cfg(test)]
mod session_headers {
    use super::*;

    #[test]
    fn a_session_is_not_sent_what_the_load_balancer_added() {
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in [
            ("host", "ucnb.example.com"),
            ("authorization", "Bearer theirs"),
            ("x-amzn-oidc-accesstoken", "a token"),
            ("x-amzn-oidc-data", "a.signed.token"),
            ("x-amzn-oidc-identity", "1"),
            ("cookie", "AWSELBAuthSessionCookie-0=theirs"),
            ("content-type", "application/json"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        for_session(
            &mut headers,
            HeaderValue::from_static("Bearer the-session's"),
        );
        let mut left: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
        left.sort();
        assert_eq!(left, ["authorization", "content-type"]);
        assert_eq!(headers["authorization"], "Bearer the-session's");
    }
}
