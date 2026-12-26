//! `ucnb ask` through the real binary: a stand-in model writes the SQL, and the table it is
//! asked about comes from a stand-in Delta Sharing share (the simplest table a fresh process
//! can have without a workspace).

use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_prints_the_models_sql_and_runs_it_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let run = |config: Option<&std::path::Path>, args: &[&str]| -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ucnb"));
        // No user config or Databricks profile may leak into the test.
        c.arg("--local")
            .env_remove("UCNB_CONFIG")
            .env("XDG_CONFIG_HOME", "/nonexistent")
            .env("XDG_CACHE_HOME", dir.path());
        if let Some(config) = config {
            c.args(["--config", config.to_str().unwrap()]);
        }
        c.args(args).output().unwrap()
    };
    let file = dir.path().join("orders.parquet");
    let made = run(
        None,
        &[
            "--write",
            "sql",
            &format!(
                "COPY (SELECT * FROM (VALUES (1, 'football', 10.5), (2, 'tennis', 7.25), (3, 'football', 5.0)) t(id, sport, stake)) TO '{}' (FORMAT PARQUET)",
                file.display()
            ),
        ],
    );
    assert!(made.status.success(), "{}", text(&made.stderr));

    let asked: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = Arc::clone(&asked);
    let reply = Arc::new(Mutex::new(String::from(
        "```sql\nSELECT sport, count(*) AS n FROM \"partner\".\"sales\".\"orders\" GROUP BY sport ORDER BY sport\n```",
    )));
    let next = Arc::clone(&reply);
    let listing =
        json!({"file": {"url": file.to_str().unwrap(), "id": "a", "partitionValues": {}}})
            .to_string();
    let routes = Router::new()
        .route(
            "/shares/s/all-tables",
            get(|| async {
                json!({"items": [{"name": "orders", "schema": "sales", "share": "s"}]}).to_string()
            }),
        )
        .route(
            "/shares/s/schemas/sales/tables/orders/query",
            post(move || {
                let listing = listing.clone();
                async move { listing }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let (seen, next) = (Arc::clone(&seen), Arc::clone(&next));
                async move {
                    seen.lock().unwrap().push(body);
                    let sql = next.lock().unwrap().clone();
                    Json(json!({"choices": [{"message": {"content": sql}}]}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

    let config = dir.path().join("ucnb.toml");
    std::fs::write(
        &config,
        format!(
            "[sources.partner]\nkind = 'delta_sharing'\nscope = '{server}/'\nshare = 's'\nsecret = 'env:PATH'\n\
             [ai]\nprovider = 'openai'\nurl = '{server}/v1'\nmodel = 'local'\n"
        ),
    )
    .unwrap();
    let config = Some(config.as_path());
    let ask = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let config = config.map(std::path::Path::to_owned);
        let dir = dir.path().to_owned();
        // The binary talks to the stand-in on this runtime, so it must not block it.
        tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_ucnb"))
                .arg("--local")
                .env_remove("UCNB_CONFIG")
                .env("XDG_CONFIG_HOME", "/nonexistent")
                .env("XDG_CACHE_HOME", dir)
                .args(["--config", config.unwrap().to_str().unwrap()])
                .args(args)
                .output()
                .unwrap()
        })
    };

    // The rows on stdout, the model's SQL on stderr.
    let out = ask(&[
        "ask",
        "how many orders per sport?",
        "--table",
        "partner.sales.orders",
    ])
    .await
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let rows = text(&out.stdout);
    assert!(
        rows.contains("football") && rows.contains("| 2 ") && rows.contains("tennis"),
        "{rows}"
    );
    assert!(!rows.contains("SELECT"), "{rows}");
    assert!(
        text(&out.stderr).contains("GROUP BY sport"),
        "{}",
        text(&out.stderr)
    );
    {
        // The model was sent the question and the column names and types, not rows.
        let asked = asked.lock().unwrap();
        let said = asked[0]["messages"][1]["content"].as_str().unwrap();
        assert!(
            said.contains("how many orders per sport?")
                && said.contains("\"partner\".\"sales\".\"orders\"")
                && said.contains("\"stake\" DECIMAL")
                && !said.contains("football"),
            "{said}"
        );
    }

    // --out takes the whole result.
    let saved = dir.path().join("answer.csv");
    let out = ask(&[
        "ask",
        "per sport?",
        "-t",
        "partner.sales.orders",
        "--out",
        saved.to_str().unwrap(),
    ])
    .await
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .contains("football,2")
    );

    // --sql-only prints the SQL and runs nothing.
    // A table name is found in any case, as DuckDB finds it.
    let out = ask(&["ask", "x", "-t", "PARTNER.sales.Orders", "--sql-only"])
        .await
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("SELECT sport, count(*)"),
        "{}",
        text(&out.stdout)
    );
    assert!(!text(&out.stdout).contains("football"));

    // Whatever the model writes runs read-only, even with --write.
    *reply.lock().unwrap() = "CREATE TABLE memory.main.made AS SELECT 1".into();
    let out = ask(&[
        "--write",
        "ask",
        "make a table",
        "-t",
        "partner.sales.orders",
    ])
    .await
    .unwrap();
    assert!(!out.status.success(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("read-only"),
        "{}",
        text(&out.stderr)
    );

    // SQL that DuckDB refuses when planning is shown and never run: the first statement
    // here would otherwise run before the second failed.
    *reply.lock().unwrap() =
        "SELECT count(*) AS ran_anyway FROM partner.sales.orders; SELECT nope FROM partner.sales.orders".into();
    asked.lock().unwrap().clear();
    let out = ask(&["ask", "two steps", "-t", "partner.sales.orders"])
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("DuckDB does not accept this SQL"),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
    // The model was asked, then told twice what DuckDB said.
    assert_eq!(asked.lock().unwrap().len(), 3);

    // Mistakes in what was typed are said plainly.
    let out = ask(&["ask", "x", "-t", "orders"]).await.unwrap();
    assert!(
        text(&out.stderr).contains("must be catalog.schema.table"),
        "{}",
        text(&out.stderr)
    );
    let out = ask(&["ask", "x", "-t", "partner.sales.nope"])
        .await
        .unwrap();
    assert!(
        text(&out.stderr).contains("was not found"),
        "{}",
        text(&out.stderr)
    );
    let _ = run;
}
