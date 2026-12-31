use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::sync::Arc;

use ucnb::config::{self, Config, Genie, NetworkMode, SourceKind};
use ucnb::dbx;
use ucnb::job;
use ucnb::server::{self, App};
use ucnb::sources::SecretRef;

mod lambda;

/// Notebook over Databricks Unity Catalog, powered by DuckDB.
///
/// With no command, starts the notebook server. `sql`, `run` and `genie`
/// are job mode: no server, results to the terminal or to files, non-zero
/// exit on failure.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Config file [default: ~/.config/ucnb/config.toml]
    #[arg(long, env = "UCNB_CONFIG", global = true)]
    config: Option<PathBuf>,
    /// Port to listen on (overrides the config)
    #[arg(long)]
    port: Option<u16>,
    /// Listen on this address instead of this computer only (0.0.0.0 for all). For a
    /// session a hub starts in a container: it needs UCNB_SESSION_TOKEN, and a network
    /// that lets only the hub in
    #[arg(long, env = "UCNB_LISTEN", value_name = "IP")]
    listen: Option<std::net::IpAddr>,
    /// Use only these workspaces from the config (repeat, or separate with
    /// commas). --profile and --token need exactly one.
    #[arg(long, env = "UCNB_WORKSPACE", global = true, value_delimiter = ',')]
    workspace: Vec<String>,
    /// Databricks profile from ~/.databrickscfg (overrides the config)
    #[arg(long, global = true)]
    profile: Option<String>,
    /// Databricks token. Prefer DATABRICKS_TOKEN or `databricks auth login`:
    /// a flag is visible to other users in the process list.
    #[arg(long, global = true)]
    token: Option<String>,
    /// Ignore the configured workspaces and run on local DuckDB only
    #[arg(long, global = true)]
    local: bool,
    /// Job mode: allow statements that change data (overrides read_only)
    #[arg(long, global = true)]
    write: bool,
    /// Job mode: NAME=VALUE, read in SQL as getvariable('NAME'). Repeatable.
    #[arg(long = "param", value_name = "NAME=VALUE", global = true)]
    params: Vec<String>,
    /// Job mode: name this run and end it with one JSON status line on stderr
    /// (status, seconds, peak memory), for log-based monitoring
    #[arg(long, env = "UCNB_JOB", global = true)]
    job: Option<String>,
    /// Job mode: first wait for these jobs (domain/job, comma-separated) to have
    /// succeeded today (UTC), by their run records. Needs --job and [history]; the
    /// wait counts toward --timeout
    #[arg(long, global = true, value_name = "JOBS", value_delimiter = ',')]
    needs: Vec<String>,
    /// Job mode: the job's importance (critical, high, normal or low), put in the
    /// status line so that an alert can be sent by it
    #[arg(long, global = true, value_name = "LEVEL")]
    importance: Option<String>,
    /// Job mode: stop after this many seconds, with exit code 124
    #[arg(long, env = "UCNB_TIMEOUT", global = true, value_name = "SECONDS")]
    timeout: Option<u64>,
    /// Cap DuckDB's memory, such as 800MB or 3GB. A query that needs more
    /// fails with exit code 125 instead of being killed from outside
    #[arg(long, env = "UCNB_MEMORY_LIMIT", global = true, value_name = "SIZE")]
    memory_limit: Option<String>,
    /// Print an example config file and exit
    #[arg(long)]
    example_config: bool,
}

#[derive(Subcommand)]
enum JobsAction {
    /// Check every job file and list the jobs; for CI, before anything is deployed
    Check {
        /// The repository's top folder, which holds jobs/
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Show what `apply` would change in the scheduler, and change nothing
    Plan {
        /// The repository's top folder, which holds jobs/ and infra/platform.yaml
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Make the scheduler match the job files: add, change and remove schedules
    Apply {
        /// The repository's top folder, which holds jobs/ and infra/platform.yaml
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Print a CloudFormation template for everything the jobs run on and for who is
    /// told when one fails, from the stack section of infra/platform.yaml
    Infra {
        /// The repository's top folder, which holds jobs/ and infra/
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// Print the template for the image repository alone: make it and push the
        /// image before the rest
        #[arg(long)]
        repository: bool,
    },
    /// Print the jobs and what each waits for, as a Mermaid flowchart
    Graph {
        /// The repository's top folder, which holds jobs/
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Gather the run records into one Parquet file per day (run this hourly). Needs
    /// [history] in the config
    Fold,
    /// Show a day's runs and how each ended, from the run history. Needs [history]
    /// in the config
    Status {
        /// The repository's top folder: if it holds jobs/, what the schedules say is added (missed, awaited, scheduled, not due)
        #[arg(long, default_value = ".")]
        root: PathBuf,
        /// The day to show, as YYYY-MM-DD in UTC. Default: today
        #[arg(long)]
        date: Option<String>,
        /// Show only runs that did not end ok
        #[arg(long)]
        failed: bool,
    },
}

/// Exit codes a scheduler can tell apart; any other failure is 1.
const EXIT_TIMEOUT: u8 = 124;
const EXIT_OUT_OF_MEMORY: u8 = 125;

#[derive(Subcommand)]
enum Command {
    /// Run SQL and print the result, or save all of it with --out
    Sql {
        /// The SQL to run (or use --file)
        query: Option<String>,
        /// Read the SQL from a file
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Write the whole result to a .csv, .parquet or .json file
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Ask a Genie space one question; print its answer and the rows
    Genie {
        question: String,
        /// Which [genie.<name>] space to ask (needed when more than one fits)
        #[arg(long)]
        space: Option<String>,
        /// Write the whole result to a .csv, .parquet or .json file
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Ask the [ai] model a question about some tables; print its SQL and the rows
    Ask {
        question: String,
        /// A table the question is about, as catalog.schema.table (repeat for more)
        #[arg(short, long = "table", required = true)]
        tables: Vec<String>,
        /// Print the SQL and stop, without running it
        #[arg(long)]
        sql_only: bool,
        /// Write the whole result to a .csv, .parquet or .json file
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Work with the job files under jobs/<domain>/<job>.yaml
    Jobs {
        #[command(subcommand)]
        action: JobsAction,
    },
    /// Build the Python environment the config asks for, now, and print where it
    /// is: for a container image, so nothing is downloaded when a job runs
    PythonEnv,
    /// One address for a team: a ucnb for each signed-in person, started when they
    /// arrive and stopped when idle. Needs --config with a [hub] section
    Hub,
    /// Serve AWS Lambda invocations: each event's `args` is one job's command line
    Lambda,
    /// Run a notebook's SQL cells in order
    Run {
        notebook: PathBuf,
        /// Save each cell's result as cell-NN.parquet in this folder
        #[arg(long)]
        out_dir: Option<PathBuf>,
        /// Also run the notebook's Python cells. They are not sandboxed:
        /// only for notebooks you trust. Needs [python] enabled in the config
        #[arg(long)]
        python: bool,
    },
}

/// With `--needs`, wait until each of those jobs has succeeded today.
async fn wait_for_needs(
    args: &Args,
    history: Option<&config::History>,
    began: std::time::SystemTime,
) -> Result<()> {
    if args.needs.is_empty() {
        return Ok(());
    }
    let history = history
        .filter(|_| args.job.is_some())
        .context("--needs waits on run records: it needs --job and [history] in the config")?;
    let place = ucnb::history::Place::open(history).await?;
    ucnb::history::wait(&place, &args.needs, began, args.memory_limit.as_deref()).await
}

/// `ucnb jobs ...`: the job files, checked, and the scheduler made to match them.
async fn jobs(
    action: &JobsAction,
    config: Option<&std::path::Path>,
    memory_limit: Option<&str>,
) -> Result<()> {
    use ucnb::schedule::{Infra, Scheduler};
    if let JobsAction::Status { root, date, failed } = action {
        let history = Config::load(config)?
            .history
            .context("ucnb jobs status needs [history] in the config: where the run records are")?;
        let place = ucnb::history::Place::open(&history).await?;
        let date = date
            .clone()
            .unwrap_or_else(|| ucnb::history::date_of(std::time::SystemTime::now()));
        let (mut runs, mut extra, problems) =
            ucnb::jobs::day(&place, Some(root), &date, memory_limit).await?;
        for problem in &problems {
            eprintln!("{problem}");
        }
        if *failed {
            runs.retain(|run| run["status"] != "ok");
            extra.retain(|row| row["status"] == "missed");
        }
        eprintln!("runs on {date} (UTC)");
        println!("{}", ucnb::jobs::status(&runs, &extra));
        return Ok(());
    }
    if let JobsAction::Graph { root } = action {
        print!("{}", ucnb::jobs::graph(&ucnb::jobs::load(root)?.0));
        return Ok(());
    }
    let (JobsAction::Check { root }
    | JobsAction::Plan { root }
    | JobsAction::Apply { root }
    | JobsAction::Infra { root, .. }) = action
    else {
        let cfg = Config::load(config)?;
        let history = cfg
            .history
            .context("ucnb jobs fold needs [history] in the config: where the run records are")?;
        // So that this run, too, leaves its record.
        let _ = HISTORY.set(history.clone());
        let place = ucnb::history::Place::open(&history).await?;
        let folded = ucnb::history::fold(&place, memory_limit).await?;
        eprintln!(
            "{} run(s) folded into {} day file(s)",
            folded.runs, folded.days
        );
        if folded.left > 0 {
            eprintln!(
                "Warning: {} file(s) under runs/ are not run records and were left in place",
                folded.left
            );
        }
        return Ok(());
    };
    let (jobs, mut problems) = ucnb::jobs::load(root)?;
    // The platform's settings are checked with the jobs whenever they are there, so a
    // job that does not fit is caught in review and not on deployment.
    let platform = root.join("infra").join("platform.yaml");
    let infra = match action {
        JobsAction::Check { .. } if !platform.is_file() => None,
        _ => Some(Infra::load(&platform)?),
    };
    if let Some(infra) = &infra {
        problems.extend(ucnb::schedule::problems(infra, &jobs));
    }
    for problem in &problems {
        eprintln!("{problem}");
    }
    if !problems.is_empty() {
        bail!("{} problem(s) in the job files", problems.len());
    }
    if let (JobsAction::Infra { repository, .. }, Some(infra)) = (action, &infra) {
        let template = match repository {
            true => ucnb::infra::repository(infra)?,
            false => ucnb::infra::template(infra)?,
        };
        println!("{}", serde_json::to_string_pretty(&template)?);
        return Ok(());
    }
    let (JobsAction::Plan { .. } | JobsAction::Apply { .. }, Some(infra)) = (action, &infra) else {
        println!("{}", ucnb::jobs::table(&jobs));
        eprintln!("{} job(s), no problems", jobs.len());
        return Ok(());
    };
    let scheduler = Scheduler::new(infra).await?;
    let (steps, same) = scheduler.plan(infra, &jobs).await?;
    let apply = matches!(action, JobsAction::Apply { .. });
    for step in &steps {
        println!("{step}");
        if apply {
            // Stops at the first refusal: what is printed above it has been done.
            scheduler.apply(step).await?;
        }
    }
    eprintln!(
        "{} schedule(s) {}, {same} already right",
        steps.len(),
        if apply { "changed" } else { "to change" }
    );
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let args = Args::parse();
    // A job is one command that ends; the Lambda loop serves many and has no end.
    let job = !matches!(args.command, None | Some(Command::Lambda | Command::Hub));
    let report = Arc::new(Report {
        job: args.job.clone().filter(|_| job),
        importance: args.importance.clone(),
        started: std::time::Instant::now(),
        began: std::time::SystemTime::now(),
        said: std::sync::atomic::AtomicBool::new(false),
    });
    if let Some(seconds) = args.timeout.filter(|_| job) {
        // Its own thread, so the limit holds whatever the job is doing: opening the engine
        // and signing in never yield to the async runtime, and a query runs on a thread
        // that would keep the process alive.
        // shortcut: this ends the process without removing the engine's temporary folder.
        // A container is thrown away, and `ucnb lambda` gives each job a folder it removes;
        // cancel the query and unwind if timed jobs ever run on a shared disk.
        let report = Arc::clone(&report);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            let mut message = format!("stopped: the job ran past its {seconds} second limit");
            let waiting = ucnb::history::waiting();
            if !waiting.is_empty() {
                message += &format!(", still waiting for {}", waiting.join(", "));
            }
            // Claimed first, so the error the stopped job returns cannot be reported in
            // place of the timeout. Then stopped before the record is written, which can
            // take seconds: a job reported as stopped must not carry on meanwhile.
            if report.claim() {
                ucnb::engine::halt();
                report.tell("timeout", Some(&message));
                // Without the usual end-of-process tidying where there is another way:
                // that would take DuckDB apart under the threads still stopping their
                // queries, and the process dies of that ("pure virtual method called")
                // in place of its exit code. Windows ends the other threads first.
                // Nothing is flushed first: the job's own thread may hold standard
                // output for good, and the status line went to standard error, unbuffered.
                // SAFETY: `_exit` only ends the process.
                #[cfg(unix)]
                unsafe {
                    libc::_exit(EXIT_TIMEOUT.into())
                }
                #[cfg(not(unix))]
                std::process::exit(EXIT_TIMEOUT.into());
            }
        });
    }
    let outcome = run(args, report.began).await;
    let (status, code) = match &outcome {
        Ok(()) => ("ok", 0),
        // DuckDB's own category for a query that did not fit under --memory-limit: the
        // start of an error in the chain, not any text that happens to contain the words.
        Err(e)
            if e.chain()
                .any(|cause| cause.to_string().starts_with("Out of Memory Error")) =>
        {
            ("out_of_memory", EXIT_OUT_OF_MEMORY)
        }
        Err(_) => ("error", 1),
    };
    let message = outcome.as_ref().err().map(|e| format!("{e:#}"));
    if !report.say(status, message.as_deref()) {
        // The time limit spoke first and is ending the process.
        std::thread::park();
    }
    code.into()
}

/// Where run records go, once the config has been read. Set apart from `Report`, which
/// exists before there is a config: the time limit must hold while the config loads.
static HISTORY: std::sync::OnceLock<config::History> = std::sync::OnceLock::new();

/// How a job ended, said once: by the job itself or by its time limit, whichever is first.
struct Report {
    /// The name given with --job; without one there is no status line and no record.
    job: Option<String>,
    /// The job's importance, for whoever alerts on the status line.
    importance: Option<String>,
    started: std::time::Instant,
    /// The same moment by the calendar, for the record.
    began: std::time::SystemTime,
    said: std::sync::atomic::AtomicBool,
}

impl Report {
    /// Print the error and the status line. False if the other side already has.
    fn say(&self, status: &str, message: Option<&str>) -> bool {
        self.claim() && {
            self.tell(status, message);
            true
        }
    }

    /// Take the right to report how the run ended. False if the other side has it.
    fn claim(&self) -> bool {
        !self.said.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    fn tell(&self, status: &str, message: Option<&str>) {
        if let Some(message) = message {
            eprintln!("Error: {message}");
        }
        if let Some(name) = &self.job {
            let mut line = serde_json::json!({
                "ucnb_job": name, "status": status,
                "seconds": (self.started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            });
            if let Some(message) = message {
                line["message"] = message.chars().take(500).collect::<String>().into();
            }
            if let Some(importance) = &self.importance {
                line["importance"] = importance.as_str().into();
            }
            if let Some(mb) = peak_memory_mb() {
                line["peak_memory_mb"] = mb.into();
            }
            eprintln!("{line}");
            // Last, and never in the way: the run has ended as it has, recorded or not.
            if let Some(history) = HISTORY.get() {
                let written =
                    ucnb::history::record(name, status, message, self.began, peak_memory_mb())
                        .and_then(|(file, record)| ucnb::history::write(history, file, &record));
                if let Err(e) = written {
                    eprintln!("Warning: this run's record was not written: {e:#}");
                }
            }
        }
    }
}

/// The most memory this process has held, where the system says (Linux).
fn peak_memory_mb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb: u64 = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(kb / 1024)
}

async fn run(args: Args, began: std::time::SystemTime) -> Result<()> {
    if let Some(Command::Lambda) = args.command {
        return lambda::serve().await;
    }
    if args.example_config {
        print!("{}", config::EXAMPLE);
        return Ok(());
    }
    if let Some(Command::Jobs { action }) = &args.command {
        // A named run of any of these leaves its record like any other job, if the
        // config says where. (Checking job files needs no config, so none is no error.)
        if args.job.is_some()
            && let Ok(cfg) = Config::load(args.config.as_deref())
            && let Some(history) = cfg.history
        {
            let _ = HISTORY.set(history);
        }
        // A named `jobs` command (the hourly fold, say) waits like any other job.
        wait_for_needs(&args, HISTORY.get(), began).await?;
        return jobs(action, args.config.as_deref(), args.memory_limit.as_deref()).await;
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let mut cfg = Config::load(args.config.as_deref())?;
    if let Some(history) = &cfg.history {
        let _ = HISTORY.set(history.clone());
        // Only a named job leaves a record, so only it gathers what goes in one.
        let job = !matches!(args.command, None | Some(Command::Lambda | Command::Hub));
        if job && args.job.is_some() {
            ucnb::lineage::record();
        }
    }
    wait_for_needs(&args, cfg.history.as_ref(), began).await?;
    if let Some(Command::Hub) = args.command {
        let path = args
            .config
            .context("ucnb hub needs --config: every session is started with the same file")?;
        return ucnb::hub::serve(&cfg, std::path::absolute(path)?).await;
    }
    if let Some(Command::PythonEnv) = args.command {
        let python = ucnb::python::prepare(
            &ucnb::python::env_root(),
            &cfg.python.env_packages(),
            cfg.python.requirements.as_deref(),
        )
        .await?;
        println!("{}", python.display());
        return Ok(());
    }
    if args.write && args.command.is_some() {
        // Before sources are attached: for a job, --write is the one switch for every source.
        cfg.server.read_only = false;
        cfg.sources.values_mut().for_each(|s| s.write = true);
    }
    if args.local {
        cfg.workspaces.clear();
    }
    let mut only = args.workspace.clone();
    let genie = match &args.command {
        Some(Command::Genie { space, .. }) => {
            let (name, g) = pick_space(&cfg, space.as_deref(), &only)?;
            // A question needs a sign-in to the space's workspace and nothing else.
            only = g.workspace.iter().cloned().collect();
            cfg.sources.clear();
            Some((name, g))
        }
        _ => None,
    };
    if let Some(missing) = only.iter().find(|w| !cfg.workspaces.contains_key(*w)) {
        bail!("no workspace named {missing:?} in the config");
    }
    if !only.is_empty() {
        cfg.workspaces.retain(|name, _| only.contains(name));
        // Whatever belongs to a workspace left out goes with it.
        let workspaces = &cfg.workspaces;
        cfg.genie.retain(|_, g| {
            g.workspace
                .as_ref()
                .is_none_or(|w| workspaces.contains_key(w))
        });
        cfg.ai = cfg.ai.take().filter(|ai| {
            ai.workspace
                .as_ref()
                .is_none_or(|w| workspaces.contains_key(w))
        });
        cfg.sources.retain(|name, src| {
            let keep = match src.secret.as_deref().map(SecretRef::parse) {
                Some(Ok(
                    SecretRef::Databricks { workspace, .. } | SecretRef::Lakebase { workspace, .. },
                )) => workspaces.contains_key(&workspace),
                _ => true,
            };
            if !keep {
                tracing::warn!("source {name}: left out, its secret is in a workspace not in use");
            }
            keep
        });
    }
    let chosen = match args.profile.is_some() || args.token.is_some() {
        true if cfg.workspaces.len() == 1 => cfg.workspaces.keys().next().cloned(),
        true => bail!("--profile and --token need --workspace <name> here"),
        false => None,
    };
    if let Some(name) = &chosen
        && let (Some(ws), Some(p)) = (cfg.workspaces.get_mut(name), args.profile)
    {
        ws.profile = Some(p);
    }
    let job = args.command.is_some();

    // A hub gives each session the secret it will call it with.
    let given = std::env::var("UCNB_SESSION_TOKEN").ok();
    if given.as_ref().is_some_and(|t| t.len() < 32) {
        bail!("UCNB_SESSION_TOKEN must be at least 32 characters");
    }
    if args.listen.is_some() && given.is_none() {
        // The link with the secret in it is printed, and in a container that is a log.
        bail!("--listen needs UCNB_SESSION_TOKEN: the secret every call must carry");
    }
    // Loopback only, unless a hub asks otherwise: this server runs SQL with the
    // user's credentials.
    let listener = match job {
        true => None,
        false => {
            let port = args.port.unwrap_or(cfg.server.port);
            let at = SocketAddr::new(args.listen.unwrap_or(Ipv4Addr::LOCALHOST.into()), port);
            let l = tokio::net::TcpListener::bind(at)
                .await
                .with_context(|| format!("cannot listen on {at}"))?;
            Some(l)
        }
    };
    // A job that runs Python listens too, on a free port, for `ucnb.sql()` and nothing else.
    let python_listener = match &args.command {
        Some(Command::Run { python: true, .. }) => {
            if !cfg.python.enabled {
                bail!("--python needs enabled = true under [python] in the config");
            }
            Some(tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?)
        }
        _ => None,
    };
    let port = match listener.as_ref().or(python_listener.as_ref()) {
        Some(l) => l.local_addr()?.port(),
        None => 0,
    };
    let from_hub = given.is_some();
    let session = match given {
        Some(given) => given,
        None => server::new_session_token()?,
    };
    let app = App::new(cfg, session.clone(), port)?;
    // Started by a hub: browser sign-ins return to the hub's address, if it has one.
    if from_hub {
        let url = app.cfg.hub.public_url.as_ref();
        let _ = app.hub.set(url.map(|u| u.trim_end_matches('/').to_owned()));
    }
    if args.listen.is_some() {
        // Reached by its address in the network, not as 127.0.0.1.
        app.any_host
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(limit) = &args.memory_limit {
        app.engine.limit_memory(limit)?;
    }

    if app.workspaces.is_empty() && !job {
        tracing::warn!("no workspace configured: local DuckDB only");
    }
    let mut token = args.token;
    for (name, ws) in &app.workspaces {
        let token = if chosen.as_deref() == Some(name) {
            token.take()
        } else {
            None
        };
        // Genie answers come over REST: no catalogs to attach.
        let connected = match &genie {
            Some(_) => ws.auth.login(token).await.map(|_| ()),
            None => app.connect(name, token).await,
        };
        match connected {
            Ok(()) => tracing::info!(
                "{name}: attached {:?} from {}",
                ws.cfg.catalogs,
                ws.cfg.host
            ),
            // A job must not run against half its data.
            Err(e) if job => return Err(e.context(format!("workspace {name} is not connected"))),
            // The server still starts: the UI shows the error and can take a token.
            Err(e) => tracing::warn!("{name}: not connected yet: {e:#}"),
        }
    }

    // After the workspaces: a source's secret may live in Databricks.
    for name in app.sources.keys() {
        match app.connect_source(name).await {
            Ok(()) => tracing::info!("source {name}: ready"),
            Err(e) if job => return Err(e.context(format!("source {name} is not ready"))),
            Err(e) => tracing::warn!("source {name}: not ready: {e:#}"),
        }
    }

    if app.cfg.network.mode == NetworkMode::Enforce && genie.is_none() {
        let mut dirs = app.cfg.allowed();
        let mut files = Vec::new();
        // A job may write where it was told to, and nowhere else.
        match &args.command {
            Some(Command::Sql { out: Some(out), .. } | Command::Ask { out: Some(out), .. }) => {
                files.push(out.display().to_string())
            }
            Some(Command::Run {
                out_dir: Some(dir), ..
            }) => {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("cannot create {}", dir.display()))?;
                dirs.push(format!(
                    "{}{}",
                    dir.canonicalize()?.display(),
                    std::path::MAIN_SEPARATOR
                ));
            }
            _ => {}
        }
        let mut extensions: Vec<String> = ["httpfs", "delta", "unity_catalog"]
            .map(String::from)
            .into();
        extensions.extend(
            app.cfg
                .workspaces
                .values()
                .flat_map(|w| w.extensions.iter().cloned()),
        );
        if app.cfg.sources.values().any(|s| s.kind == SourceKind::Sftp) {
            extensions.push("sshfs".into());
        }
        if app.cfg.workspaces.is_empty() {
            extensions.retain(|e| e == "httpfs" || e == "sshfs");
        }
        // Fail closed: never run with the allowlist asked for but not on.
        app.engine.enforce(&extensions, &dirs, &files)?;
        tracing::info!("network allowlist on: SQL can reach {}", dirs.join(", "));
    }

    let Some(listener) = listener else {
        for p in &args.params {
            let (name, value) = p
                .split_once('=')
                .with_context(|| format!("--param {p:?} is not NAME=VALUE"))?;
            app.engine.set_var(name, value)?;
        }
        let read_only = app.cfg.server.read_only && !args.write;
        let command = args.command.expect("job mode has a command");
        if let (Some((name, g)), Command::Genie { question, out, .. }) = (genie, &command) {
            return ask_genie(&app, &name, &g, question, out.clone()).await;
        }
        let python = python_listener.is_some();
        if let Some(l) = python_listener {
            let router = server::python_router(Arc::clone(&app));
            tokio::spawn(async move { axum::serve(l, router).await });
        }
        let runs_out = app.cfg.sources.values().any(|s| {
            s.kind == SourceKind::DeltaSharing
                || s.secret
                    .as_deref()
                    .is_some_and(|s| s.starts_with("lakebase:"))
        });
        if python || runs_out {
            // Python can run long past a token's life, and a Lakebase password or a share's
            // file addresses last about an hour: keep them fresh as the UI does.
            app.spawn_refresher();
        }
        if let Command::Ask {
            question,
            tables,
            sql_only,
            out,
        } = &command
        {
            let tables = tables
                .iter()
                .map(|t| {
                    ucnb::sql::TableRef::parse(t)
                        .with_context(|| format!("--table {t:?} must be catalog.schema.table"))
                })
                .collect::<Result<Vec<_>>>()?;
            let asked = app.ask_sql(question, tables).await?;
            let sql = asked.sql;
            if asked.fixes > 0 {
                eprintln!("The model corrected its SQL {} time(s).", asked.fixes);
            }
            if *sql_only {
                println!("{sql}");
            } else {
                // On stderr, so the rows can be piped.
                eprintln!("The model wrote:\n{sql}\n");
            }
            // SQL that DuckDB has already refused is shown, never run.
            if let Some(problem) = asked.problem {
                bail!("DuckDB does not accept this SQL: {problem}");
            }
            if *sql_only {
                return Ok(());
            }
            let (job, out) = (Arc::clone(&app), out.clone());
            // Whatever the model wrote runs read-only, --write or not.
            return tokio::task::spawn_blocking(move || {
                job::run_sql(
                    &job.engine,
                    &sql,
                    true,
                    out.as_deref(),
                    &mut std::io::stdout().lock(),
                )
            })
            .await?;
        }
        let job = Arc::clone(&app);
        let done = tokio::task::spawn_blocking(move || run_job(&job, command, read_only)).await;
        if python {
            // Whatever a cell left running (a thread still in ucnb.sql()) ends with the job.
            app.stop_python().await;
        }
        return done?;
    };
    app.spawn_refresher();

    match from_hub {
        // The hub holds the secret; printed here it would sit in a log.
        true => println!("ucnb session is listening on port {port}"),
        false => println!("ucnb is running. Open:\n\n  http://127.0.0.1:{port}/#token={session}\n"),
    }
    axum::serve(listener, server::router(app))
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c().await.ok();
        })
        .await?;
    Ok(())
}

/// The Genie space a one-off question goes to: the named one, or the only
/// one in the workspaces in use.
fn pick_space(cfg: &Config, space: Option<&str>, only: &[String]) -> Result<(String, Genie)> {
    let fits =
        |g: &Genie| only.is_empty() || g.workspace.as_ref().is_some_and(|w| only.contains(w));
    let names = |it: Vec<&String>| it.into_iter().cloned().collect::<Vec<_>>().join(", ");
    match space {
        Some(name) => {
            let g = cfg.genie.get(name).with_context(|| {
                format!(
                    "no Genie space named {name:?} in the config (there: {})",
                    names(cfg.genie.keys().collect())
                )
            })?;
            if !fits(g) {
                bail!("Genie space {name} is not in workspace {}", only.join(", "));
            }
            Ok((name.to_owned(), g.clone()))
        }
        None => {
            let found: Vec<_> = cfg.genie.iter().filter(|(_, g)| fits(g)).collect();
            match found[..] {
                [(name, g)] => Ok((name.clone(), g.clone())),
                [] => bail!("no Genie space is configured here: add [genie.<name>] to the config"),
                _ => bail!(
                    "say which Genie space with --space: {}",
                    names(found.iter().map(|(n, _)| *n).collect())
                ),
            }
        }
    }
}

/// One question to Genie: its words and SQL to stderr, the rows to stdout
/// or a file. Costs one warehouse query on Databricks.
async fn ask_genie(
    app: &Arc<App>,
    name: &str,
    space: &Genie,
    question: &str,
    out: Option<PathBuf>,
) -> Result<()> {
    if question.trim().is_empty() {
        bail!("the question is empty");
    }
    let (_, ws) = app.workspace(space.workspace.as_deref())?;
    let api = ws.auth.api()?;
    let answer = dbx::genie_ask(&api, &space.space_id, question.trim(), None).await?;
    if let Some(text) = &answer.text {
        eprintln!("{text}");
    }
    let Some(sql) = &answer.sql else {
        if answer.text.is_none() {
            bail!("Genie space {name} gave no answer");
        }
        return Ok(());
    };
    eprintln!("\nGenie ran this on Databricks:\n{sql}\n");
    // For the run's record: the tables are Genie's, not the local copy of its answer.
    ucnb::lineage::note_elsewhere(sql);
    let result = dbx::genie_result(&api, &reqwest::Client::new(), &space.space_id, &answer).await?;
    if result.truncated {
        tracing::warn!("the result was cut short at {} rows", result.rows.len());
    }
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        app.engine
            .load_rows("genie_answer", &result.columns, &result.rows)?;
        job::run_sql(
            &app.engine,
            "SELECT * FROM genie_answer",
            true,
            out.as_deref(),
            &mut std::io::stdout().lock(),
        )
    })
    .await?
}

/// Python cells in a job: the same process and callbacks as the notebook UI.
struct JobPython<'a> {
    app: &'a App,
    runtime: tokio::runtime::Handle,
}

impl job::PythonCells for JobPython<'_> {
    fn sql_ran(&mut self, result: Option<ucnb::python::SqlResult>) {
        self.app.remember_sql("job", result);
    }

    fn run(&mut self, code: &str) -> Result<ucnb::python::Reply> {
        self.runtime
            .block_on(self.app.run_python(code, "job", true))
    }
}

fn run_job(app: &App, command: Command, read_only: bool) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    match command {
        Command::Sql { query, file, out } => {
            let text = match (query, file) {
                (Some(q), None) => q,
                (None, Some(f)) => std::fs::read_to_string(&f)
                    .with_context(|| format!("cannot read {}", f.display()))?,
                _ => bail!("give the SQL as an argument or with --file, not both"),
            };
            job::run_sql(&app.engine, &text, read_only, out.as_deref(), &mut stdout)
        }
        Command::Genie { .. }
        | Command::Ask { .. }
        | Command::Lambda
        | Command::Hub
        | Command::PythonEnv
        | Command::Jobs { .. } => {
            unreachable!("handled before run_job")
        }
        Command::Run {
            notebook,
            out_dir,
            python,
        } => {
            // `--python` on the command line is the person's yes for this notebook.
            let mut cells = JobPython {
                app,
                runtime: tokio::runtime::Handle::current(),
            };
            let s = job::run_notebook(
                &app.engine,
                &notebook,
                read_only,
                out_dir.as_deref(),
                python.then_some(&mut cells as &mut dyn job::PythonCells),
                &mut stdout,
            )?;
            let unasked = if python {
                ""
            } else {
                ", Python without --python"
            };
            eprintln!(
                "ran {} cells, skipped {} (text, Genie, other languages{unasked})",
                s.ran, s.skipped
            );
            Ok(())
        }
    }
}
