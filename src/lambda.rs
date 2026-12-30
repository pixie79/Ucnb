//! AWS Lambda's runtime API: take an invocation, run the job it names as a
//! child ucnb, and tell Lambda how it ended.
//!
//! An event is `{"args": ["--job", "daily", "run", "/jobs/daily.ipynb"]}`:
//! one job's command line. Each job is its own process, so nothing (memory,
//! attached catalogs, a half-run query) carries from one invocation to the next.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use clap::Parser;
use serde_json::{Value, json};

use crate::{Args, Command, EXIT_OUT_OF_MEMORY, EXIT_TIMEOUT};

/// Kept back from Lambda's own deadline, so ucnb stops the job, records how it ended
/// (`history::WRITE_LIMIT`) and says why, all before Lambda would end it unheard.
const MARGIN: Duration = Duration::from_secs(ucnb::schedule::LAMBDA_MARGIN);
/// DuckDB's share of the function's memory; the rest is for ucnb and the system.
const MEMORY_SHARE: u64 = 70;

pub async fn serve() -> Result<()> {
    let api = std::env::var("AWS_LAMBDA_RUNTIME_API")
        .context("`ucnb lambda` runs inside AWS Lambda (AWS_LAMBDA_RUNTIME_API is not set)")?;
    let base = format!("http://{api}/2018-06-01/runtime/invocation");
    // No timeout: asking for the next invocation waits for as long as there is none.
    let http = reqwest::Client::new();
    let exe = std::env::current_exe()?;
    // Whatever a job leaves behind is handed to this process, not to whoever started it,
    // so that it can be cleared away (see `reap`) before the next event.
    #[cfg(target_os = "linux")]
    // SAFETY: sets a flag on this process and nothing else.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
    }
    loop {
        let next = http
            .get(format!("{base}/next"))
            .send()
            .await?
            .error_for_status()?;
        let header = |name: &str| {
            next.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let id = header("lambda-runtime-aws-request-id").context("invocation without an id")?;
        let deadline = header("lambda-runtime-deadline-ms").and_then(|ms| ms.parse::<u64>().ok());
        let event = next.bytes().await?;
        let (path, body) = match invoke(&exe, &event, deadline).await {
            Ok(()) => ("response", json!({"status": "ok"})),
            Err((kind, message)) => {
                eprintln!("Error: {message}");
                ("error", json!({"errorType": kind, "errorMessage": message}))
            }
        };
        http.post(format!("{base}/{id}/{path}"))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?
            .error_for_status()?;
    }
}

/// Processes whose parent is this one. Between events the loop has no children of its
/// own, so whatever is found then was left by a job and handed here.
#[cfg(target_os = "linux")]
fn leftovers() -> Vec<libc::pid_t> {
    let me = std::process::id().to_string();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
        .filter(|pid| {
            // "pid (name) state ppid ...": the name may itself hold spaces and brackets.
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let after = stat.rsplit_once(')')?.1.to_owned();
                    Some(after.split_whitespace().nth(1)? == me)
                })
                .unwrap_or(false)
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn leftovers() -> Vec<libc::pid_t> {
    Vec::new()
}

/// End and collect everything a job left behind, so that nothing of it, running or dead,
/// is still there for the next event in a warm container. The job's process group has been
/// killed already; this finds what had left that group (a process started detached), and
/// what such a process started in turn, which is handed here as its parent dies.
#[cfg(unix)]
async fn reap() {
    // Killed processes take a moment to end; a second of waiting is far more than they
    // need. Only waiting counts against it: however many have ended, all are collected.
    let mut waits = 0;
    while waits < 100 {
        for pid in leftovers() {
            // SAFETY: sends a signal to a process that is this one's own child.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        // SAFETY: waitpid with WNOHANG only reads process state. The job's own process has
        // been waited for already and no other child of this loop exists between events.
        match unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } {
            // No children left at all.
            -1 => return,
            // Some are still ending.
            0 => {
                waits += 1;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // One collected; look for more.
            _ => {}
        }
    }
}

/// Run one event's job. An error is the type and message Lambda records for the invocation.
async fn invoke(
    exe: &std::path::Path,
    event: &[u8],
    deadline_ms: Option<u64>,
) -> Result<(), (&'static str, String)> {
    let bad = |why: String| ("ucnb.bad_event", why);
    let event: Value =
        serde_json::from_slice(event).map_err(|e| bad(format!("the event is not JSON: {e}")))?;
    let args: Vec<String> = serde_json::from_value(event["args"].clone()).map_err(|_| {
        bad("the event needs \"args\": a list of strings, one job's command line".into())
    })?;
    // Only a job: never the notebook server, and never this loop again.
    let parsed =
        Args::try_parse_from(std::iter::once("ucnb").chain(args.iter().map(String::as_str)))
            .map_err(|e| bad(e.to_string()))?;
    // --example-config would print and stop, and the job would look done.
    let job = matches!(
        parsed.command,
        Some(
            Command::Sql { .. }
                | Command::Run { .. }
                | Command::Ask { .. }
                | Command::Genie { .. }
                // Housekeeping the platform schedules like any job.
                | Command::Jobs { action: crate::JobsAction::Fold }
        )
    );
    if !job || parsed.example_config {
        return Err(bad("\"args\" must be a job: sql, run, ask or genie".into()));
    }
    let mut child = tokio::process::Command::new(exe);
    child.args(&args).kill_on_drop(true);
    // Defaults a flag or the function's own environment overrides: stop inside Lambda's
    // limits, so the log says which one was hit.
    let unset = |name: &str| std::env::var_os(name).is_none();
    if let Some(job) = event["job"].as_str() {
        child.env("UCNB_JOB", job);
    }
    if let (true, Some(deadline)) = (unset("UCNB_TIMEOUT"), deadline_ms) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let left = Duration::from_millis(deadline).saturating_sub(now + MARGIN);
        if left.as_secs() == 0 {
            // No time to run anything and still say so before Lambda ends the function.
            return Err((
                "ucnb.timeout",
                "the function's timeout leaves no time for a job: raise it".into(),
            ));
        }
        child.env("UCNB_TIMEOUT", left.as_secs().to_string());
    }
    let memory = std::env::var("AWS_LAMBDA_FUNCTION_MEMORY_SIZE")
        .ok()
        .and_then(|mb| mb.parse::<u64>().ok());
    if let (true, Some(mb)) = (unset("UCNB_MEMORY_LIMIT"), memory) {
        child.env(
            "UCNB_MEMORY_LIMIT",
            format!("{}MB", mb * MEMORY_SHARE / 100),
        );
    }
    // Lambda keeps /tmp between invocations, and a job stopped for time does not tidy up:
    // each job gets a folder of its own, removed here however it ended.
    // One job runs at a time, so this process's id is name enough.
    let scratch = std::env::temp_dir().join(format!("ucnb-job-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).map_err(|e| {
        (
            "ucnb.error",
            format!("no temporary folder for the job: {e}"),
        )
    })?;
    child.env("TMPDIR", &scratch);
    // Its own process group, so that whatever the job started can be ended with it.
    #[cfg(unix)]
    child.process_group(0);
    let status = match child.spawn() {
        Ok(mut running) => {
            let group = running.id();
            let status = running.wait().await;
            // Lambda keeps this container for the next event: nothing a job started may
            // outlive it. ucnb's own Python ends itself, but what a cell started would not.
            #[cfg(unix)]
            if let Some(group) = group.and_then(|id| i32::try_from(id).ok()) {
                // SAFETY: killpg only sends a signal; the group is the one made above, which
                // nothing else joins, and a group with no members left is a harmless error.
                unsafe { libc::killpg(group, libc::SIGKILL) };
                reap().await;
            }
            #[cfg(not(unix))]
            let _ = group;
            status
        }
        Err(e) => Err(e),
    };
    std::fs::remove_dir_all(&scratch).ok();
    let status = status.map_err(|e| ("ucnb.error", format!("could not start the job: {e}")))?;
    match status.code().map(u8::try_from) {
        Some(Ok(0)) => Ok(()),
        Some(Ok(EXIT_TIMEOUT)) => Err((
            "ucnb.timeout",
            "the job ran past its time limit; its last log line says more".into(),
        )),
        Some(Ok(EXIT_OUT_OF_MEMORY)) => Err((
            "ucnb.out_of_memory",
            "the job needed more memory than its limit; its last log line says more".into(),
        )),
        _ => Err((
            "ucnb.error",
            format!("the job failed ({status}); its last log line says more"),
        )),
    }
}
