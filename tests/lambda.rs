//! `ucnb lambda` against a stand-in for AWS Lambda's runtime API.
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::Path;
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

#[tokio::test]
async fn each_event_runs_one_job_and_lambda_is_told_how_it_ended() {
    let slow = "SELECT count(*) FROM range(100000000000) a, range(1000) b";
    let events = vec![
        json!({"job": "first", "args": ["--local", "sql", "SELECT 42 AS answer"]}),
        json!({"args": ["--local", "sql", "SELECT nope"]}),
        json!({"args": ["--local", "--timeout", "1", "sql", slow]}),
        // No --timeout: Lambda's own deadline, less a margin, is the limit.
        json!({"args": ["--local", "sql", slow]}),
        json!({"args": ["--local", "--memory-limit", "20MB", "sql",
            "SELECT list(i::VARCHAR || repeat('x', 200)) FROM range(2000000) t(i)"]}),
        // Not jobs: the notebook server, this loop again, and nonsense.
        json!({"args": ["--local"]}),
        json!({"args": ["lambda"]}),
        // Would print the example config and stop, with the job never run.
        json!({"args": ["--example-config", "sql", "SELECT 42"]}),
        json!({"args": "sql"}),
    ];
    // A job that leaves something running behind it: a Python cell starts a long sleep,
    // detached into a session of its own so that ending the job's process group misses it,
    // then the job runs out of time. Needs uv, and /proc to look for the sleep afterwards.
    let stray = tempfile::tempdir().unwrap();
    let mark = stray.path().join("pid");
    let with_python = cfg!(target_os = "linux")
        && std::process::Command::new("uv")
            .arg("--version")
            .output()
            .is_ok();
    let mut events = events;
    if with_python {
        let config = stray.path().join("c.toml");
        std::fs::write(&config, "[python]\nenabled = true\n").unwrap();
        let nb = stray.path().join("nb.ipynb");
        let source = format!(
            "import subprocess, time\np = subprocess.Popen(['sleep', '300'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)\nopen({:?}, 'w').write(str(p.pid))\ntime.sleep(600)",
            mark.to_str().unwrap()
        );
        std::fs::write(&nb, json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {"language_info": {"name": "python"}},
            "cells": [{"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": source}]}).to_string()).unwrap();
        events.push(
            json!({"args": ["--local", "--config", config.to_str().unwrap(), "--timeout", "8",
            "run", nb.to_str().unwrap(), "--python"]}),
        );
    }
    let count = events.len();
    let queue = Arc::new(Mutex::new((0usize, events)));
    let told: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::default();
    let record = Arc::clone(&told);
    let routes = Router::new()
        .route(
            "/2018-06-01/runtime/invocation/next",
            get(move || {
                let queue = Arc::clone(&queue);
                async move {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        let n = q.0;
                        q.0 += 1;
                        q.1.get(n).cloned().map(|e| (n, e))
                    };
                    let Some((n, event)) = next else {
                        // Nothing more to do: wait, as Lambda does between invocations.
                        return std::future::pending().await;
                    };
                    let deadline = SystemTime::now().duration_since(UNIX_EPOCH).unwrap()
                        + Duration::from_secs(12);
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        "lambda-runtime-aws-request-id",
                        format!("req-{n}").parse().unwrap(),
                    );
                    headers.insert(
                        "lambda-runtime-deadline-ms",
                        deadline.as_millis().to_string().parse().unwrap(),
                    );
                    (headers, Json(event))
                }
            }),
        )
        .route(
            "/2018-06-01/runtime/invocation/{id}/{outcome}",
            post(
                move |Path((id, outcome)): Path<(String, String)>, Json(body): Json<Value>| {
                    let record = Arc::clone(&record);
                    async move {
                        record.lock().unwrap().push((id, outcome, body));
                        axum::http::StatusCode::ACCEPTED
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

    // Stands in for Lambda's /tmp, which outlives each invocation.
    let scratch = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("lambda")
        .env("AWS_LAMBDA_RUNTIME_API", &api)
        .env("TMPDIR", scratch.path())
        .env_remove("UCNB_CONFIG")
        .env_remove("UCNB_TIMEOUT")
        .env_remove("UCNB_MEMORY_LIMIT")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..600 {
        if told.lock().unwrap().len() == count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Looked for while the loop is still alive: once it ends, the system would clear away
    // anything it had left, alive or dead, and hide the difference.
    if with_python {
        let pid = std::fs::read_to_string(&mark).expect("the Python cell started");
        // The signal has been sent by now; give the system a moment to act on it.
        let gone = || !std::path::Path::new(&format!("/proc/{pid}")).exists();
        for _ in 0..30 {
            if gone() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(gone(), "what the job started (sleep {pid}) outlived it");
    }
    child.kill().await.unwrap();
    let out = child.wait_with_output().await.unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let told = told.lock().unwrap().clone();
    let got: Vec<(&str, &str, &str)> = told
        .iter()
        .map(|(id, outcome, body)| {
            (
                id.as_str(),
                outcome.as_str(),
                body["errorType"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        got[..9],
        [
            ("req-0", "response", ""),
            ("req-1", "error", "ucnb.error"),
            ("req-2", "error", "ucnb.timeout"),
            ("req-3", "error", "ucnb.timeout"),
            ("req-4", "error", "ucnb.out_of_memory"),
            ("req-5", "error", "ucnb.bad_event"),
            ("req-6", "error", "ucnb.bad_event"),
            ("req-7", "error", "ucnb.bad_event"),
            ("req-8", "error", "ucnb.bad_event"),
        ],
        "{stderr}"
    );
    if with_python {
        assert_eq!(told[9].2["errorType"], "ucnb.timeout", "{stderr}");
    }
    // Jobs stopped for time or memory tidied nothing themselves; nothing of theirs is left.
    let left: Vec<_> = std::fs::read_dir(scratch.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // The job's own output and status line reach the function's log.
    assert!(stdout.contains("42"), "{stdout}");
    assert!(
        stderr.contains(r#""ucnb_job":"first""#) && stderr.contains(r#""status":"ok""#),
        "{stderr}"
    );
}

#[test]
fn outside_lambda_it_says_so() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("lambda")
        .env_remove("AWS_LAMBDA_RUNTIME_API")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("AWS_LAMBDA_RUNTIME_API"));
}
