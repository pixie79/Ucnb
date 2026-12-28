//! Hub: one address for many people. Each person gets a ucnb of their own (their own
//! engine, sign-ins, Python and memory), started on their first request and stopped when
//! idle; the hub only says who is asking and passes the request on.
//!
//! Who is asking is told by the proxy in front (a load balancer or sign-in proxy that
//! has logged the person in), in a header. The hub must be reachable from that proxy only.
//!
//! shortcut: sessions are processes on this machine, under the hub's own OS user, so
//! they are kept apart from each other only as far as one user's processes are. Fine for
//! a trusted team on one machine; a container per person (ECS) is PLAN.md phase 25.

use std::collections::BTreeMap;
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

/// One person's ucnb, or a spare waiting for its person.
struct Session {
    port: u16,
    /// The secret this ucnb wants on every call; only the hub knows it.
    token: String,
    child: tokio::process::Child,
    /// Its working folder and home: nothing of the hub's own sign-ins is in it.
    dir: PathBuf,
    used: Instant,
    /// Held by each request on its way through, so a running query is not "idle".
    busy: Arc<()>,
}

impl Session {
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        // shortcut: on Windows the folder can outlive this while the process ends.
        let _ = std::fs::remove_dir_all(&self.dir);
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
    client: Client<HttpConnector, Body>,
}

impl Hub {
    pub fn new(cfg: &Config, config_path: PathBuf) -> Result<Arc<Hub>> {
        let user_header = cfg
            .hub
            .user_header
            .clone()
            .filter(|h| !h.is_empty())
            .context("hub mode needs user_header under [hub]: the header in which the proxy in front names the signed-in person")?
            .to_ascii_lowercase();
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
            client: Client::builder(hyper_util::rt::TokioExecutor::new()).build_http(),
        }))
    }

    /// Start one ucnb and wait until it answers.
    async fn start(&self) -> Result<Session> {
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
        let mut session = Session {
            port,
            token,
            child: cmd.spawn().context("cannot start a session")?,
            dir,
            used: Instant::now(),
            busy: Arc::new(()),
        };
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
    async fn session(&self, user: &str) -> Result<(u16, String, Arc<()>)> {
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
        let mut slot = slot.lock().await;
        // One that died (out of memory, say) is replaced: its tables are gone with it.
        if !slot.as_mut().is_some_and(Session::alive) {
            let spare = self.spares.lock().await.pop();
            self.taken.notify_one();
            *slot = Some(match spare {
                Some(mut spare) => match spare.alive() {
                    true => spare,
                    false => self.start().await?,
                },
                None => self.start().await?,
            });
            tracing::info!(user, "session started");
        }
        let session = slot.as_mut().context("no session")?;
        session.used = Instant::now();
        Ok((
            session.port,
            session.token.clone(),
            Arc::clone(&session.busy),
        ))
    }

    /// Stop what has sat idle, and keep the spares topped up. Runs for as long as the hub.
    pub async fn keep(self: Arc<Self>) {
        let idle = Duration::from_secs(self.cfg.idle_seconds);
        let tick = (idle / 4).clamp(Duration::from_secs(1), Duration::from_secs(30));
        loop {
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
                if stop && slot.take().is_some() {
                    tracing::info!(user, "session stopped");
                }
                !stop
            });
            let running = people.len();
            drop(people);
            // Started outside the locks, so nobody waits behind a spare.
            let mut have = {
                let mut spares = self.spares.lock().await;
                spares.retain_mut(Session::alive);
                spares.len()
            };
            while have < self.cfg.spare && running + have < self.cfg.max_sessions {
                match self.start().await {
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
        if path.starts_with("/api/") || req.method() != Method::GET {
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
            Some(user) if !user.is_empty() && user.len() <= 256 => user.to_owned(),
            _ => {
                return refuse(
                    StatusCode::UNAUTHORIZED,
                    "not signed in: this address is reached through the sign-in proxy",
                );
            }
        }
    };
    if req.uri().path() == "/hub/status" {
        let sessions = hub.people.lock().await.len();
        let spares = hub.spares.lock().await.len();
        return axum::Json(serde_json::json!({"sessions": sessions, "spares": spares}))
            .into_response();
    }
    let (port, token, _busy) = match hub.session(&user).await {
        Ok(found) => found,
        Err(e) => return refuse(StatusCode::SERVICE_UNAVAILABLE, &format!("{e:#}")),
    };
    let rest = req.uri().path_and_query().map_or("/", |p| p.as_str());
    let (Ok(uri), Ok(bearer)) = (
        format!("http://127.0.0.1:{port}{rest}").parse(),
        HeaderValue::from_str(&format!("Bearer {token}")),
    ) else {
        return refuse(StatusCode::BAD_REQUEST, "bad request");
    };
    *req.uri_mut() = uri;
    // The session checks that it is addressed as itself: let the client fill that in.
    req.headers_mut().remove(header::HOST);
    req.headers_mut().insert(header::AUTHORIZATION, bearer);
    match hub.client.request(req).await {
        Ok(res) => res.map(Body::new).into_response(),
        Err(e) => {
            tracing::warn!(user, "session did not answer: {e}");
            refuse(
                StatusCode::BAD_GATEWAY,
                "your session did not answer: try again",
            )
        }
    }
}

pub async fn serve(cfg: &Config, config_path: PathBuf) -> Result<()> {
    let hub = Hub::new(cfg, config_path)?;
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
