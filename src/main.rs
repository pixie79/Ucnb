use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ucnb::config::{self, Config};
use ucnb::job;
use ucnb::server::{self, App};

/// Notebook over Databricks Unity Catalog, powered by DuckDB.
///
/// With no command, starts the notebook server. `sql` and `run` are job
/// mode: no server, results to the terminal or to files, non-zero exit on
/// failure.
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
    /// Which workspace --profile and --token apply to (needed with more than one)
    #[arg(long, global = true)]
    workspace: Option<String>,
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
    /// Print an example config file and exit
    #[arg(long)]
    example_config: bool,
}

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
    /// Run a notebook's SQL cells in order
    Run {
        notebook: PathBuf,
        /// Save each cell's result as cell-NN.parquet in this folder
        #[arg(long)]
        out_dir: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if args.example_config {
        print!("{}", config::EXAMPLE);
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let mut cfg = Config::load(args.config.as_deref())?;
    if args.local {
        cfg.workspaces.clear();
    }
    let chosen = match (
        &args.workspace,
        args.profile.is_some() || args.token.is_some(),
    ) {
        (Some(w), _) => Some(w.clone()),
        (None, true) if cfg.workspaces.len() == 1 => cfg.workspaces.keys().next().cloned(),
        (None, true) => bail!("--profile and --token need --workspace <name> here"),
        (None, false) => None,
    };
    if let Some(name) = &chosen {
        let ws = cfg
            .workspaces
            .get_mut(name)
            .with_context(|| format!("no workspace named {name:?} in the config"))?;
        if let Some(p) = args.profile {
            ws.profile = Some(p);
        }
    }
    let job = args.command.is_some();

    // Loopback only: this server runs SQL with the user's credentials.
    let listener = match job {
        true => None,
        false => {
            let port = args.port.unwrap_or(cfg.server.port);
            let l = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
                .await
                .with_context(|| format!("cannot listen on 127.0.0.1:{port}"))?;
            Some(l)
        }
    };
    let port = match &listener {
        Some(l) => l.local_addr()?.port(),
        None => 0,
    };
    let session = server::new_session_token()?;
    let app = App::new(cfg, session.clone(), port)?;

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
        match app.connect(name, token).await {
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

    let Some(listener) = listener else {
        for p in &args.params {
            let (name, value) = p
                .split_once('=')
                .with_context(|| format!("--param {p:?} is not NAME=VALUE"))?;
            app.engine.set_var(name, value)?;
        }
        let read_only = app.cfg.server.read_only && !args.write;
        let command = args.command.expect("job mode has a command");
        return tokio::task::spawn_blocking(move || run_job(&app, command, read_only)).await?;
    };
    app.spawn_refresher();

    println!("ucnb is running. Open:\n\n  http://127.0.0.1:{port}/#token={session}\n");
    axum::serve(listener, server::router(app))
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c().await.ok();
        })
        .await?;
    Ok(())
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
        Command::Run { notebook, out_dir } => {
            let s = job::run_notebook(
                &app.engine,
                &notebook,
                read_only,
                out_dir.as_deref(),
                &mut stdout,
            )?;
            eprintln!(
                "ran {} cells, skipped {} (text, non-SQL or Genie)",
                s.ran, s.skipped
            );
            Ok(())
        }
    }
}
