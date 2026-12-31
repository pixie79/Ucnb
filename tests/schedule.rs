//! `ucnb jobs plan` and `apply` against a stand-in for EventBridge Scheduler.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

type Store = Arc<Mutex<BTreeMap<String, Value>>>;

/// Signed for the right service, or refused as AWS would.
fn signed(headers: &HeaderMap) -> Result<(), StatusCode> {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    match auth {
        Some(a)
            if a.contains("Credential=AKIDEXAMPLE/")
                && a.contains("/eu-west-1/scheduler/aws4_request") =>
        {
            Ok(())
        }
        _ => Err(StatusCode::FORBIDDEN),
    }
}

async fn list(
    State(store): State<Store>,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    signed(&headers)?;
    if q.get("ScheduleGroup").map(String::as_str) != Some("ucnb-jobs") {
        return Err(StatusCode::NOT_FOUND);
    }
    // Two to a page, so that paging is used.
    let names: Vec<String> = store.lock().unwrap().keys().cloned().collect();
    let from = q.get("NextToken").and_then(|t| t.parse().ok()).unwrap_or(0);
    let page: Vec<Value> = names
        .iter()
        .skip(from)
        .take(2)
        .map(|n| json!({"Name": n}))
        .collect();
    let mut reply = json!({"Schedules": page});
    if from + 2 < names.len() {
        reply["NextToken"] = json!((from + 2).to_string());
    }
    Ok(Json(reply))
}

async fn one(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    signed(&headers)?;
    assert_eq!(q["groupName"], "ucnb-jobs");
    let mut found = store
        .lock()
        .unwrap()
        .get(&name)
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)?;
    // As the service does: its own fields added, an empty description left out.
    found["Arn"] = json!(format!(
        "arn:aws:scheduler:eu-west-1:1:schedule/ucnb-jobs/{name}"
    ));
    found["Target"]["RetryPolicy"]["Extra"] = json!(1);
    if found["Description"] == "" {
        found.as_object_mut().unwrap().remove("Description");
    }
    Ok(Json(found))
}

async fn create(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    signed(&headers)?;
    assert_eq!(body["GroupName"], "ucnb-jobs");
    if store.lock().unwrap().insert(name, body).is_some() {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Json(json!({"ScheduleArn": "arn"})))
}

async fn update(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    signed(&headers)?;
    store
        .lock()
        .unwrap()
        .insert(name, body)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({"ScheduleArn": "arn"})))
}

async fn delete(
    State(store): State<Store>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    signed(&headers)?;
    store
        .lock()
        .unwrap()
        .remove(&name)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(json!({})))
}

fn ucnb(root: &std::path::Path, action: &str) -> (bool, String, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .args(["jobs", action, "--root"])
        .arg(root)
        .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
        .env(
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        )
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("AWS_PROFILE")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scheduler_is_made_to_match_the_job_files() {
    let store: Store = Default::default();
    // Someone's leftover in the group: no job file, so it goes.
    store
        .lock()
        .unwrap()
        .insert("old.gone".into(), json!({"State": "ENABLED"}));
    let app = Router::new()
        .route("/schedules", get(list))
        .route(
            "/schedules/{name}",
            get(one).post(create).put(update).delete(delete),
        )
        .with_state(store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().to_owned();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let platform = |group: &str| {
        format!(
            "region: eu-west-1\nschedule_group: {group}\nscheduler_role: arn:aws:iam::1:role/sched\njob_root: /work\nendpoint: http://127.0.0.1:{port}\n\
             lambda:\n  function: arn:aws:lambda:eu-west-1:1:function:ucnb\n  memory_mb: 2048\n  timeout: 900\n\
             fargate:\n  cluster: arn:aws:ecs:eu-west-1:1:cluster/jobs\n  task_definition: arn:aws:ecs:eu-west-1:1:task-definition/ucnb\n  container: ucnb\n  subnets: [subnet-1]\n"
        )
    };
    write("infra/platform.yaml", &platform("ucnb-jobs"));
    write("sql/prices.sql", "SELECT 1");
    write("nb/big.ipynb", r#"{"nbformat": 4, "cells": []}"#);
    write(
        "jobs/trading/prices.yaml",
        "sql: sql/prices.sql\nout: s3://b/prices.parquet\nschedule: \"15 6 * * 1-5\"\ntimezone: Europe/London\nplatform: lambda\ntimeout: 600\nmemory_mb: 1024\nparams: {day: today}\n",
    );
    write(
        "jobs/risk/big.yaml",
        "description: Nightly\nrun: nb/big.ipynb\nschedule: \"0 2 * * *\"\nplatform: fargate\ntimeout: 7200\nmemory_mb: 8192\npython: true\nwrite: true\n",
    );
    write(
        "jobs/risk/small.yaml",
        "sql: sql/prices.sql\nschedule: \"*/30 * * * *\"\nplatform: lambda\ntimeout: 60\nmemory_mb: 512\n",
    );
    let run = |action: &'static str| {
        let root = root.clone();
        async move {
            tokio::task::spawn_blocking(move || ucnb(&root, action))
                .await
                .unwrap()
        }
    };

    // A plan changes nothing.
    let (ok, out, err) = run("plan").await;
    assert!(ok, "{err}");
    assert!(
        out.contains("create  trading.prices  cron(15 6 ? * MON,TUE,WED,THU,FRI *) Europe/London"),
        "{out}"
    );
    assert!(
        out.contains("create  risk.big")
            && out.contains("create  risk.small")
            && out.contains("delete  old.gone"),
        "{out}"
    );
    assert!(
        err.contains("4 schedule(s) to change, 0 already right"),
        "{err}"
    );
    assert_eq!(store.lock().unwrap().len(), 1);

    let (ok, _, err) = run("apply").await;
    assert!(ok, "{err}");
    {
        let store = store.lock().unwrap();
        assert_eq!(
            store.keys().collect::<Vec<_>>(),
            ["risk.big", "risk.small", "trading.prices"]
        );
        let lambda = &store["trading.prices"]["Target"];
        assert_eq!(lambda["Arn"], "arn:aws:lambda:eu-west-1:1:function:ucnb");
        assert_eq!(lambda["RoleArn"], "arn:aws:iam::1:role/sched");
        let event: Value = serde_json::from_str(lambda["Input"].as_str().unwrap()).unwrap();
        assert_eq!(
            event,
            json!({"job": "trading/prices", "args": ["--job", "trading/prices", "--timeout", "600",
                "--memory-limit", "716MB", "--importance", "normal", "--param", "day=today", "sql", "--file", "/work/sql/prices.sql",
                "--out", "s3://b/prices.parquet"]})
        );
        let task = &store["risk.big"]["Target"];
        assert_eq!(task["Arn"], "arn:aws:ecs:eu-west-1:1:cluster/jobs");
        assert_eq!(task["EcsParameters"]["LaunchType"], "FARGATE");
        assert_eq!(
            task["EcsParameters"]["NetworkConfiguration"]["awsvpcConfiguration"]["AssignPublicIp"],
            "DISABLED"
        );
        let overrides: Value = serde_json::from_str(task["Input"].as_str().unwrap()).unwrap();
        assert_eq!(
            overrides,
            json!({"cpu": "1024", "memory": "8192", "containerOverrides": [{"name": "ucnb", "command":
                ["--job", "risk/big", "--timeout", "7200", "--memory-limit", "5734MB", "--importance", "normal", "--write",
                 "run", "/work/nb/big.ipynb", "--python"]}]})
        );
        assert_eq!(store["risk.big"]["Description"], "Nightly");
    }

    // Done once, there is nothing left to do.
    let (ok, out, err) = run("plan").await;
    assert!(ok && out.is_empty(), "{out}{err}");
    assert!(
        err.contains("0 schedule(s) to change, 3 already right"),
        "{err}"
    );

    // One job changed, one removed.
    write(
        "jobs/risk/small.yaml",
        "sql: sql/prices.sql\nschedule: \"*/10 * * * *\"\nplatform: lambda\ntimeout: 90\nmemory_mb: 512\n",
    );
    std::fs::remove_file(root.join("jobs/trading/prices.yaml")).unwrap();
    let (ok, out, err) = run("apply").await;
    assert!(ok, "{err}");
    assert!(
        out.contains("update  risk.small  (ScheduleExpression, Target.Input)"),
        "{out}"
    );
    assert!(out.contains("delete  trading.prices"), "{out}");
    assert!(
        err.contains("2 schedule(s) changed, 1 already right"),
        "{err}"
    );
    assert_eq!(
        store.lock().unwrap()["risk.small"]["ScheduleExpression"],
        "cron(0/10 * * * ? *)"
    );

    // What does not fit the platform is said before anything is asked of AWS.
    write(
        "jobs/risk/small.yaml",
        "sql: sql/prices.sql\nschedule: \"0 9 1 * 1\"\nplatform: lambda\ntimeout: 900\nmemory_mb: 4096\n",
    );
    for action in ["check", "plan", "apply"] {
        let (ok, _, err) = run(action).await;
        assert!(!ok, "{action}");
        assert!(
            err.contains(
                "jobs/risk/small.yaml: memory_mb 4096 is more than the Lambda function has (2048)"
            ),
            "{err}"
        );
        assert!(
            err.contains("at least 10 seconds under") && err.contains("one or the other"),
            "{err}"
        );
    }
    assert_eq!(
        store.lock().unwrap()["risk.small"]["ScheduleExpression"],
        "cron(0/10 * * * ? *)"
    );

    // A group that is not ucnb's alone is refused, and one that is not there is explained.
    write(
        "jobs/risk/small.yaml",
        "sql: sql/prices.sql\nschedule: \"0 9 * * *\"\nplatform: lambda\ntimeout: 60\nmemory_mb: 512\n",
    );
    write("infra/platform.yaml", &platform("default"));
    let (ok, _, err) = run("apply").await;
    assert!(!ok && err.contains("for ucnb's jobs alone"), "{err}");
    write("infra/platform.yaml", &platform("missing"));
    let (ok, _, err) = run("plan").await;
    assert!(
        !ok && err.contains("the schedule group \"missing\" does not exist"),
        "{err}"
    );

    // Asked to, the platform also gets the hourly schedule that folds the run history.
    write(
        "infra/platform.yaml",
        &format!("{}fold_history: lambda\n", platform("ucnb-jobs")),
    );
    let (ok, out, err) = run("apply").await;
    assert!(ok, "{err}");
    assert!(
        out.contains("create  fold-history  cron(7 * * * ? *) UTC"),
        "{out}"
    );
    {
        let store = store.lock().unwrap();
        let event: Value =
            serde_json::from_str(store["fold-history"]["Target"]["Input"].as_str().unwrap())
                .unwrap();
        assert_eq!(
            event,
            json!({"job": "fold-history", "args": ["--job", "fold-history", "--timeout", "600", "--importance", "high", "jobs", "fold"]})
        );
    }
    // On Fargate it gets a memory limit of its own, as any job does there.
    write(
        "infra/platform.yaml",
        &format!("{}fold_history: fargate\n", platform("ucnb-jobs")),
    );
    let (ok, out, err) = run("apply").await;
    assert!(ok && out.contains("update  fold-history"), "{out}{err}");
    let store = store.lock().unwrap();
    let task: Value =
        serde_json::from_str(store["fold-history"]["Target"]["Input"].as_str().unwrap()).unwrap();
    assert_eq!(
        task["containerOverrides"][0]["command"],
        json!([
            "--job",
            "fold-history",
            "--timeout",
            "600",
            "--importance",
            "high",
            "--memory-limit",
            "716MB",
            "jobs",
            "fold"
        ])
    );
}
