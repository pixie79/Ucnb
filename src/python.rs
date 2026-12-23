//! Python cells. Code runs in a Python process ucnb starts from a `uv`
//! environment; its only route to data is `ucnb.sql()`, a loopback call
//! back into ucnb with a token made for that process.
//!
//! This is not a sandbox: the process can read the user's files and reach
//! the network. Hence the config switch, the per-notebook consent in the
//! UI, and the refusal to run while the network allowlist is on.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const RUNNER: &str = include_str!("runner.py");

/// What one cell produced.
#[derive(Debug, Serialize, Deserialize)]
pub struct Reply {
    pub stdout: String,
    pub error: Option<String>,
    /// `repr()` of the cell's last expression, when it is not a table.
    pub text: Option<String>,
    /// The cell's last expression as an Arrow IPC stream (base64), when it is a table.
    pub arrow: Option<String>,
    pub truncated: bool,
}

fn uv(args: &[&std::ffi::OsStr]) -> Command {
    let mut cmd = Command::new("uv");
    cmd.args(args).stdin(Stdio::null());
    cmd
}

async fn run_uv(what: &str, args: &[&std::ffi::OsStr]) -> Result<()> {
    let out = uv(args).output().await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            anyhow!("Python cells need `uv` on the PATH: https://docs.astral.sh/uv/")
        }
        _ => anyhow!("could not run uv: {e}"),
    })?;
    if !out.status.success() {
        bail!(
            "uv could not {what}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The Python of an environment that has pyarrow and `packages`, built
/// with uv on first use and kept under `cache` for later starts.
pub async fn prepare(cache: &Path, packages: &[String]) -> Result<PathBuf> {
    let mut hasher = DefaultHasher::new();
    packages.hash(&mut hasher);
    let dir = cache.join(format!("python-{:016x}", hasher.finish()));
    let python = match cfg!(windows) {
        true => dir.join("Scripts").join("python.exe"),
        false => dir.join("bin").join("python"),
    };
    if dir.join(".ready").exists() {
        return Ok(python);
    }
    std::fs::create_dir_all(cache)?;
    run_uv(
        "create a Python environment",
        &[
            "venv".as_ref(),
            "--quiet".as_ref(),
            "--allow-existing".as_ref(),
            dir.as_os_str(),
        ],
    )
    .await?;
    let mut args: Vec<&std::ffi::OsStr> = vec![
        "pip".as_ref(),
        "install".as_ref(),
        "--quiet".as_ref(),
        "--python".as_ref(),
        python.as_os_str(),
        "pyarrow".as_ref(),
    ];
    args.extend(packages.iter().map(|p| p.as_ref() as &std::ffi::OsStr));
    run_uv("install the Python packages", &args).await?;
    std::fs::write(dir.join(".ready"), "")?;
    Ok(python)
}

/// One running Python process and its private folder.
pub struct Kernel {
    child: Child,
    stdin: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
    dir: PathBuf,
    /// What the process must present to call back into ucnb.
    pub token: String,
}

impl Drop for Kernel {
    fn drop(&mut self) {
        // The process is ours directly (not a child of uv), so this ends it.
        self.child.start_kill().ok();
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn random() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no OS randomness: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl Kernel {
    /// Start `python` with nothing from ucnb's environment: no Databricks
    /// or cloud credentials, and a home folder of its own.
    pub fn start(python: &Path, callback: &str, max_rows: usize) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("ucnb-py-{}", &random()?[..16]));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::write(dir.join("runner.py"), RUNNER)?;
        let token = random()?;
        let mut cmd = Command::new(python);
        cmd.arg("-u")
            .arg(dir.join("runner.py"))
            .current_dir(&dir)
            .env_clear();
        // Only what Python needs to start, plus where to find ucnb.
        for keep in ["PATH", "SystemRoot", "LANG", "LC_ALL", "TZ"] {
            if let Some(value) = std::env::var_os(keep) {
                cmd.env(keep, value);
            }
        }
        cmd.env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .env("TMPDIR", &dir)
            .env("UCNB_PY_URL", callback)
            .env("UCNB_PY_TOKEN", &token)
            .env("UCNB_MAX_ROWS", max_rows.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = cmd.spawn().context("could not start Python")?;
        let stdin = child.stdin.take().context("no stdin")?;
        let replies = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        Ok(Self {
            child,
            stdin,
            replies,
            dir,
            token,
        })
    }

    /// Run one cell and wait for its reply.
    pub async fn run(&mut self, code: &str) -> Result<Reply> {
        let request = serde_json::json!({"code": code}).to_string();
        self.stdin
            .write_all(format!("{request}\n").as_bytes())
            .await?;
        self.stdin.flush().await?;
        let line = self
            .replies
            .next_line()
            .await?
            .context("Python stopped unexpectedly; see ucnb's terminal for why")?;
        serde_json::from_str(&line).context("Python sent an answer ucnb could not read")
    }
}
