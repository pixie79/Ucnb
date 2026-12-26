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
const SPARK: &str = include_str!("spark.py");

/// What a SQL cell produced, kept so Python can read it as `_sqldf`.
pub enum SqlResult {
    /// The rows the user saw, as an Arrow IPC stream; `truncated` if cut at `max_rows`.
    Rows { ipc: Vec<u8>, truncated: bool },
    /// A job wrote the whole result to this Parquet file instead.
    Parquet(PathBuf),
}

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

/// What uv needs to find its cache, its settings, a proxy and the package
/// index. Nothing else of ucnb's environment is passed on, so no
/// Databricks or cloud credential can reach code that runs during setup.
fn passed_to_uv(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "LANG",
    ];
    let upper = name.to_ascii_uppercase();
    EXACT.contains(&upper.as_str()) || upper.starts_with("UV_") || upper.starts_with("XDG_")
}

fn uv(args: &[&std::ffi::OsStr]) -> Command {
    let mut cmd = Command::new("uv");
    cmd.args(args)
        .stdin(Stdio::null())
        .env_clear()
        .kill_on_drop(true);
    for (name, value) in std::env::vars_os() {
        if name.to_str().is_some_and(passed_to_uv) {
            cmd.env(name, value);
        }
    }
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

/// Where Python environments are kept: beside ucnb's other caches, or wherever
/// `UCNB_PYTHON_ENV` says (a container image keeps a ready one outside /tmp).
pub fn env_root() -> PathBuf {
    std::env::var_os("UCNB_PYTHON_ENV")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::extensions::cache_root().with_file_name("python"))
}

/// The Python of an environment that has pyarrow, `packages` and what the
/// `requirements` file lists, built with uv on first use and kept under `cache`
/// for later starts. A change to the packages or to the file makes a new one.
pub async fn prepare(
    cache: &Path,
    packages: &[String],
    requirements: Option<&Path>,
) -> Result<PathBuf> {
    let mut hasher = DefaultHasher::new();
    packages.hash(&mut hasher);
    if let Some(file) = requirements {
        let text = std::fs::read_to_string(file)
            .with_context(|| format!("python.requirements: cannot read {}", file.display()))?;
        let starts = |line: &str, options: &[&str]| {
            options
                .iter()
                .any(|option| line.trim_start().starts_with(option))
        };
        for line in text.lines() {
            // The environment is rebuilt when this file changes, and only this file is
            // watched: a list kept in another file would change without anyone noticing.
            if starts(line, &["-r", "--requirement", "-c", "--constraint"]) {
                bail!(
                    "python.requirements: {} pulls in another file ({}); put every requirement in the one file",
                    file.display(),
                    line.trim()
                );
            }
            // An editable install is built from source, which runs the project's own build
            // code: uv allows it even when told to take wheels only.
            if starts(line, &["-e", "--editable"]) {
                bail!(
                    "python.requirements: {} asks for an editable install ({}); only ready-built wheels are installed",
                    file.display(),
                    line.trim()
                );
            }
        }
        text.hash(&mut hasher);
    }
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
        // Wheels only: installing from source would run a package's own build code.
        "--only-binary".as_ref(),
        ":all:".as_ref(),
        "--python".as_ref(),
        python.as_os_str(),
        "pyarrow".as_ref(),
    ];
    args.extend(packages.iter().map(|p| p.as_ref() as &std::ffi::OsStr));
    if let Some(file) = requirements {
        args.extend(["--requirement".as_ref(), file.as_os_str()]);
    }
    run_uv("install the Python packages", &args).await?;
    std::fs::write(dir.join(".ready"), "")?;
    Ok(python)
}

/// One running Python process and its private folder.
pub struct Kernel {
    child: Child,
    stdin: ChildStdin,
    replies: Lines<BufReader<ChildStdout>>,
    /// The process's private folder, where it leaves tables for ucnb to load.
    pub dir: PathBuf,
    /// What the process must present to call back into ucnb.
    pub token: String,
    /// The notebook (as opened in one browser tab) this process belongs to.
    pub session: String,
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
    /// `spark`: `"1"` to give cells a PySpark-style `spark` (the environment must
    /// have SQLFrame), empty for none, or the reason it could not be set up.
    pub fn start(
        python: &Path,
        callback: &str,
        max_rows: usize,
        session: &str,
        spark: &str,
    ) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("ucnb-py-{}", &random()?[..16]));
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        std::fs::write(dir.join("runner.py"), RUNNER)?;
        std::fs::write(dir.join("ucnb_spark.py"), SPARK)?;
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
            .env("UCNB_SPARK", spark)
            // So Python can tell when ucnb has gone, even if that happens while it starts.
            .env("UCNB_PID", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        // ucnb ends Python when it stops normally, but a job that hits its time limit ends at
        // once and cannot. On Linux the kernel does it instead, whatever Python is busy with
        // (a watcher inside Python cannot run while native code holds the interpreter lock).
        // The signal is tied to the thread that starts the process: this is always one of the
        // async runtime's own threads, which live as long as ucnb does.
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id() as libc::pid_t;
            // SAFETY: runs in the new process before Python is loaded and calls only
            // prctl, getppid and _exit, which are safe there.
            unsafe {
                cmd.pre_exec(move || {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    // ucnb may have gone between the fork and the line above.
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let mut child = cmd.spawn().context("could not start Python")?;
        let stdin = child.stdin.take().context("no stdin")?;
        let replies = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        Ok(Self {
            child,
            stdin,
            replies,
            dir,
            token,
            session: session.to_owned(),
        })
    }

    /// Run one cell and wait for its reply.
    /// Run one cell. `sqldf` changes whenever a SQL cell has run since, so
    /// Python fetches that cell's result as `_sqldf` before running.
    pub async fn run(&mut self, code: &str, sqldf: Option<u64>) -> Result<Reply> {
        let request = serde_json::json!({"code": code, "sqldf": sqldf}).to_string();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uv_is_given_its_own_settings_and_no_credentials() {
        for keep in [
            "PATH",
            "HOME",
            "https_proxy",
            "UV_INDEX_URL",
            "XDG_CACHE_HOME",
            "SystemRoot",
        ] {
            assert!(passed_to_uv(keep), "{keep}");
        }
        for drop in [
            "DATABRICKS_TOKEN",
            "DATABRICKS_CLIENT_SECRET",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AZURE_CLIENT_SECRET",
            "GITHUB_TOKEN",
            "PIP_INDEX_URL",
        ] {
            assert!(!passed_to_uv(drop), "{drop}");
        }
    }
}
