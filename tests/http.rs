//! HTTP-level tests: the real router over a local DuckDB, plus a mock
//! Databricks workspace for the REST calls.

use std::sync::{Arc, Mutex};

use arrow::ipc::reader::StreamReader;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use tower::ServiceExt;
use ucnb::config::Config;
use ucnb::server::{App, router};

const SESSION: &str = "test-session";
const PORT: u16 = 8642;

fn app(toml: &str) -> Arc<App> {
    App::new(Config::parse(toml).unwrap(), SESSION.into(), PORT).unwrap()
}

struct Call<'a> {
    method: &'a str,
    path: &'a str,
    body: Option<Value>,
    host: &'a str,
    token: Option<&'a str>,
}

impl<'a> Call<'a> {
    fn new(method: &'a str, path: &'a str) -> Self {
        Self {
            method,
            path,
            body: None,
            host: "127.0.0.1:8642",
            token: Some(SESSION),
        }
    }
    fn body(mut self, b: Value) -> Self {
        self.body = Some(b);
        self
    }
    async fn send(self, app: &Arc<App>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(self.method)
            .uri(self.path)
            .header(header::HOST, self.host);
        if let Some(t) = self.token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let body = match self.body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = router(Arc::clone(app))
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let truncated = res
            .headers()
            .get("x-ucnb-truncated")
            .is_some_and(|v| v == "1");
        let arrow = res
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v == "application/vnd.apache.arrow.stream");
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        if !arrow {
            return (
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            );
        }
        // Decode the Arrow stream the way the browser does, into text cells.
        let reader = StreamReader::try_new(std::io::Cursor::new(bytes.to_vec()), None).unwrap();
        let names: Vec<_> = reader
            .schema()
            .fields()
            .iter()
            .map(|f| f.name().clone())
            .collect();
        let batches: Vec<_> = reader.collect::<Result<_, _>>().unwrap();
        let rows = ucnb::engine::text_rows(&batches).unwrap();
        (
            status,
            json!({"columns": names, "rows": rows, "truncated": truncated}),
        )
    }
}

#[tokio::test]
async fn api_needs_the_session_token_and_a_loopback_host() {
    let app = app("");
    let mut c = Call::new("GET", "/api/status");
    c.token = None;
    assert_eq!(c.send(&app).await.0, StatusCode::UNAUTHORIZED);
    let mut c = Call::new("GET", "/api/status");
    c.token = Some("test-sessioX");
    assert_eq!(c.send(&app).await.0, StatusCode::UNAUTHORIZED);
    // DNS rebinding: right token, foreign Host.
    for host in ["evil.test:8642", "127.0.0.1:9999", "127.0.0.1"] {
        let mut c = Call::new("GET", "/api/status");
        c.host = host;
        assert_eq!(c.send(&app).await.0, StatusCode::FORBIDDEN, "{host}");
    }
    let (status, body) = Call::new("GET", "/api/status").send(&app).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["workspaces"], json!([]));
    assert_eq!(body["read_only"], true);
    assert_eq!(body["ai"], Value::Null);
}

#[tokio::test]
async fn the_jobs_page_reads_a_day_from_the_run_history() {
    // Without a run history there is no page.
    let none = app("");
    assert_eq!(
        Call::new("GET", "/api/status").send(&none).await.1["jobs"],
        Value::Null
    );
    let (status, _) = Call::new("GET", "/api/jobs/status").send(&none).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("runs").join("2020-01-01");
    std::fs::create_dir_all(&day).unwrap();
    let run = json!({"job": "trading/positions", "run": "trading/positions@1", "status": "ok",
        "started": "2020-01-01T06:15:02Z", "seconds": 41.3});
    std::fs::write(
        day.join("trading.positions__061502-aaaaaaaa.json"),
        run.to_string(),
    )
    .unwrap();
    let app = app(&format!(
        "[history]\nurl = {:?}\n[jobs]\nroot = {:?}\nrefresh = 7\n",
        dir.path().to_str().unwrap(),
        concat!(env!("CARGO_MANIFEST_DIR"), "/examples/jobs-repo")
    ));
    assert_eq!(
        Call::new("GET", "/api/status").send(&app).await.1["jobs"]["refresh"],
        7
    );
    let (status, day) = Call::new("GET", "/api/jobs/status?date=2020-01-01")
        .send(&app)
        .await;
    assert_eq!(status, StatusCode::OK, "{day}");
    assert_eq!(day["runs"].as_array().unwrap().len(), 1, "{day}");
    assert_eq!(day["runs"][0]["status"], "ok");
    // The example jobs run on weekdays at 06:15, 06:20 and 06:25: one ran.
    let missed: Vec<&str> = day["expected"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["status"] == "missed")
        .map(|row| row["job"].as_str().unwrap())
        .collect();
    assert_eq!(missed, ["risk/exposure", "risk/report"], "{day}");
    let (status, bad) = Call::new("GET", "/api/jobs/status?date=yesterday")
        .send(&app)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        bad["error"].as_str().unwrap().contains("is not a date"),
        "{bad}"
    );
    // It needs the session like everything else.
    let mut c = Call::new("GET", "/api/jobs/status");
    c.token = None;
    assert_eq!(c.send(&app).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn ui_is_served_without_a_token_but_with_a_csp() {
    let app = app("");
    let req = Request::builder()
        .uri("/")
        .header(header::HOST, "localhost:8642")
        .body(Body::empty())
        .unwrap();
    let res = router(Arc::clone(&app)).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"));
    let mut c = Call::new("GET", "/assets/nope.js");
    c.token = None;
    assert_eq!(c.send(&app).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn query_respects_read_only_and_the_row_cap() {
    let ro = app("[server]\nmax_rows = 3");
    let (s, b) = Call::new("POST", "/api/query")
        .body(json!({"sql": "SELECT i, i * 2 AS d FROM range(10) t(i)"}))
        .send(&ro)
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["rows"], json!([["0", "0"], ["1", "2"], ["2", "4"]]));
    assert_eq!(b["truncated"], true);
    assert_eq!(b["columns"], json!(["i", "d"]));
    let (s, b) = Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE TABLE t(i INT)"}))
        .send(&ro)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(b["error"].as_str().unwrap().contains("read-only"));

    let rw = app("[server]\nread_only = false");
    let (s, _) = Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE TABLE t(i INT); INSERT INTO t VALUES (7); SELECT * FROM t"}))
        .send(&rw)
        .await;
    assert_eq!(s, StatusCode::OK);
    // Build and Ask cells stay read-only even when the config allows writes.
    for mode in ["build", "ask"] {
        let (s, _) = Call::new("POST", "/api/query")
            .body(json!({"sql": "DROP TABLE t", "mode": mode}))
            .send(&rw)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{mode}");
    }
    let (s, b) = Call::new("POST", "/api/query")
        .body(json!({"sql": "SELECT * FROM t", "mode": "sql"}))
        .send(&rw)
        .await;
    assert_eq!((s, &b["rows"]), (StatusCode::OK, &json!([["7"]])));
    let (s, b) = Call::new("POST", "/api/query")
        .body(json!({"sql": "SELEC nope"}))
        .send(&rw)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        b["error"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("syntax")
    );
}

#[tokio::test]
async fn builder_output_runs_and_tree_lists_it() {
    let app = app("[server]\nread_only = false");
    Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE SCHEMA shop; CREATE TABLE shop.orders AS SELECT * FROM (VALUES ('north', 10), ('north', 5), ('south', 7)) v(region, amount)"}))
        .send(&app)
        .await;
    let (_, cats) = Call::new("GET", "/api/tree").send(&app).await;
    assert!(cats.as_array().unwrap().contains(&json!(["memory"])));
    let (_, tables) = Call::new("GET", "/api/tree?catalog=memory&schema=shop")
        .send(&app)
        .await;
    assert_eq!(tables, json!([["orders", "BASE TABLE"]]));
    let (_, cols) = Call::new("GET", "/api/tree?catalog=memory&schema=shop&table=orders")
        .send(&app)
        .await;
    assert_eq!(cols, json!([["region", "VARCHAR"], ["amount", "INTEGER"]]));

    let spec = json!({
        "table": {"catalog": "memory", "schema": "shop", "table": "orders"},
        "dimensions": ["region"],
        "measures": [{"agg": "sum", "column": "amount"}],
        "filters": [{"column": "amount", "op": "gt", "value": 5}]
    });
    let (s, built) = Call::new("POST", "/api/build").body(spec).send(&app).await;
    assert_eq!(s, StatusCode::OK);
    let (s, res) = Call::new("POST", "/api/query")
        .body(json!({"sql": built["sql"], "mode": "build"}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{res}");
    assert_eq!(res["rows"], json!([["north", "10"], ["south", "7"]]));
}

#[tokio::test]
async fn notebooks_save_open_and_stay_in_their_directory() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(&format!("[server]\nnotebook_dir = {:?}", dir.path()));
    let nb = json!({"cells": [
        {"kind": "markdown", "source": "# Sales"},
        {"kind": "sql", "source": "SELECT 1", "ucnb": {"mode": "sql", "chart": {"mark": "bar", "x": "a", "y": "b"}, "junk": "<script>"}}
    ]});
    let (s, _) = Call::new("PUT", "/api/notebooks/sales.ipynb")
        .body(nb)
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK);
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("sales.ipynb")).unwrap()).unwrap();
    assert_eq!(on_disk["nbformat"], 4);
    assert_eq!(on_disk["cells"][1]["source"], json!(["%sql\n", "SELECT 1"]));
    assert!(
        on_disk["cells"][1]["metadata"]["ucnb"]
            .get("junk")
            .is_none()
    );
    assert!(!dir.path().join("sales.ipynb.tmp").exists());

    let (_, list) = Call::new("GET", "/api/notebooks").send(&app).await;
    assert_eq!(list, json!(["sales.ipynb"]));
    let (s, back) = Call::new("GET", "/api/notebooks/sales.ipynb")
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(back["cells"][1]["kind"], "sql");
    assert_eq!(back["cells"][1]["source"], "SELECT 1");
    assert_eq!(back["cells"][1]["ucnb"]["chart"]["mark"], "bar");

    for bad in [
        "/api/notebooks/..%2Fescape.ipynb",
        "/api/notebooks/x.txt",
        "/api/notebooks/.hidden.ipynb",
    ] {
        let (s, _) = Call::new("PUT", bad)
            .body(json!({"cells": []}))
            .send(&app)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert!(!dir.path().parent().unwrap().join("escape.ipynb").exists());

    let (s, parsed) = Call::new("POST", "/api/ipynb/parse")
        .body(on_disk.clone())
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, rendered) = Call::new("POST", "/api/ipynb/render")
        .body(parsed)
        .send(&app)
        .await;
    assert_eq!(rendered, on_disk);
}

/// A stand-in workspace that records what it was sent.
async fn mock_workspace(answer: u32) -> (String, Arc<Mutex<Vec<(String, String, Value)>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log =
        |seen: &Arc<Mutex<Vec<_>>>, what: &str, headers: &axum::http::HeaderMap, body: Value| {
            let auth = headers
                .get(header::AUTHORIZATION)
                .map(|h| h.to_str().unwrap().to_owned())
                .unwrap_or_default();
            seen.lock().unwrap().push((what.to_owned(), auth, body));
        };
    let nb = json!({"nbformat": 4, "nbformat_minor": 0, "metadata": {},
        "cells": [{"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": format!("%sql\nSELECT {answer}")}]});
    let (s1, s2, s3) = (seen.clone(), seen.clone(), seen.clone());
    let routes = Router::new()
        .route("/api/2.0/workspace/export", get(move |q: axum::extract::Query<Value>, h: axum::http::HeaderMap| async move {
            log(&s1, "export", &h, q.0);
            Json(json!({"content": B64.encode(nb.to_string()), "file_type": "ipynb"}))
        }))
        .route("/api/2.0/workspace/import", post(move |h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
            log(&s2, "import", &h, b);
            Json(json!({}))
        }))
        .route("/serving-endpoints/{name}/invocations", post(move |axum::extract::Path(name): axum::extract::Path<String>, h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
            log(&s3, &format!("ask:{name}"), &h, b);
            Json(json!({"choices": [{"message": {"role": "assistant", "content": "```sql\nSELECT count(*) AS n FROM \"memory\".\"main\".\"t\";\n```"}}]}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (host, seen)
}

#[tokio::test]
async fn databricks_round_trip_and_ask_use_the_bearer_token() {
    let (host, seen) = mock_workspace(42).await;
    let app = app(&format!(
        "[server]\nread_only = false\n[workspace]\nhost = '{host}'\ncatalogs = ['main']\nprefix = 'uc_'\n[ai]\nendpoint = 'my-model'"
    ));
    // Sign in only: attaching needs the real unity_catalog extension.
    let auth = &app.workspaces["default"].auth;
    assert_eq!(auth.login(Some("dapi-secret".into())).await.unwrap(), "pat");
    assert_eq!(auth.bearer().await.unwrap(), "dapi-secret");

    let (s, nb) = Call::new("POST", "/api/databricks/open")
        .body(json!({"path": "/Users/me/n"}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{nb}");
    assert_eq!(nb["cells"][0]["kind"], "sql");
    assert_eq!(nb["cells"][0]["source"], "SELECT 42");

    let (s, _) = Call::new("POST", "/api/databricks/save")
        .body(json!({"path": "/Users/me/n2", "notebook": nb, "overwrite": true}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK);

    Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE TABLE t(region VARCHAR, amount INT)"}))
        .send(&app)
        .await;
    let (s, asked) = Call::new("POST", "/api/ask")
        .body(json!({"prompt": "how many rows?", "tables": [{"catalog": "memory", "schema": "main", "table": "t"}]}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    assert_eq!(
        asked["sql"],
        "SELECT count(*) AS n FROM \"memory\".\"main\".\"t\""
    );
    let (s, _) = Call::new("POST", "/api/ask")
        .body(json!({"prompt": "x", "tables": []}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(_, auth, _)| auth == "Bearer dapi-secret"));
    let (_, _, export) = seen.iter().find(|c| c.0 == "export").unwrap();
    assert_eq!(export, &json!({"path": "/Users/me/n", "format": "JUPYTER"}));
    let (_, _, import) = seen.iter().find(|c| c.0 == "import").unwrap();
    assert_eq!(import["format"], "JUPYTER");
    assert_eq!(import["overwrite"], true);
    let sent: Value =
        serde_json::from_slice(&B64.decode(import["content"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(sent["cells"][0]["source"], json!(["%sql\n", "SELECT 42"]));
    let (_, _, ask) = seen.iter().find(|c| c.0 == "ask:my-model").unwrap();
    let user = ask["messages"][1]["content"].as_str().unwrap();
    assert!(user.contains("\"memory\".\"main\".\"t\" (\"region\" VARCHAR, \"amount\" INTEGER)"));
    assert!(user.contains("how many rows?"));
}

#[tokio::test]
async fn two_workspaces_keep_their_own_sign_ins() {
    let (prod, prod_seen) = mock_workspace(1).await;
    let (uat, uat_seen) = mock_workspace(2).await;
    let app = app(&format!(
        "[server]\nread_only = false\n[workspaces.prod]\nhost = '{prod}'\ncatalogs = ['main']\nprefix = 'prod_'\n\
         [workspaces.uat]\nhost = '{uat}'\ncatalogs = ['main']\nprefix = 'uat_'\n\
         [ai]\nendpoint = 'm'\nworkspace = 'uat'"
    ));
    app.workspaces["prod"]
        .auth
        .login(Some("prod-token".into()))
        .await
        .unwrap();
    app.workspaces["uat"]
        .auth
        .login(Some("uat-token".into()))
        .await
        .unwrap();

    let (_, status) = Call::new("GET", "/api/status").send(&app).await;
    assert_eq!(status["workspaces"][0]["name"], "prod");
    assert_eq!(status["workspaces"][0]["catalogs"], json!(["prod_main"]));
    assert_eq!(status["workspaces"][1]["catalogs"], json!(["uat_main"]));
    assert_eq!(status["workspaces"][1]["auth_type"], "pat");
    assert_eq!(status["ai"], "uat");

    for (ws, answer) in [("prod", "SELECT 1"), ("uat", "SELECT 2")] {
        let (s, nb) = Call::new("POST", "/api/databricks/open")
            .body(json!({"workspace": ws, "path": "/n"}))
            .send(&app)
            .await;
        assert_eq!(s, StatusCode::OK, "{nb}");
        assert_eq!(nb["cells"][0]["source"], answer);
    }
    // Each workspace only ever saw its own token.
    assert!(
        prod_seen
            .lock()
            .unwrap()
            .iter()
            .all(|c| c.1 == "Bearer prod-token")
    );
    assert!(
        uat_seen
            .lock()
            .unwrap()
            .iter()
            .all(|c| c.1 == "Bearer uat-token")
    );
    assert_eq!(prod_seen.lock().unwrap().len(), 1);

    // With two workspaces the caller has to choose.
    let (s, b) = Call::new("POST", "/api/databricks/open")
        .body(json!({"path": "/n"}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(b["error"].as_str().unwrap().contains("which workspace"));
    let (s, _) = Call::new("POST", "/api/databricks/open")
        .body(json!({"workspace": "nope", "path": "/n"}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Ask goes to the workspace named in [ai].
    Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE TABLE t(a INT)"}))
        .send(&app)
        .await;
    let (s, asked) = Call::new("POST", "/api/ask")
        .body(json!({"prompt": "q", "tables": [{"catalog": "memory", "schema": "main", "table": "t"}]}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    let _ = asked;
    assert_eq!(s, StatusCode::OK);
    assert!(uat_seen.lock().unwrap().iter().any(|c| c.0 == "ask:m"));
    assert!(
        !prod_seen
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.0.starts_with("ask"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_can_be_cancelled_over_http() {
    let app = app("");
    let (s, b) = Call::new("POST", "/api/cancel")
        .body(json!({"id": "q"}))
        .send(&app)
        .await;
    assert_eq!((s, &b["cancelled"]), (StatusCode::OK, &json!(false)));
    let slow = {
        let app = Arc::clone(&app);
        tokio::spawn(async move {
            Call::new("POST", "/api/query")
                .body(json!({"sql": "SELECT count(*) FROM range(100000000000) a, range(1000) b", "id": "q"}))
                .send(&app)
                .await
        })
    };
    // Stop it once it is running: how long that takes depends on the machine, so ask until it is.
    let mut cancelled = false;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (_, b) = Call::new("POST", "/api/cancel")
            .body(json!({"id": "q"}))
            .send(&app)
            .await;
        if b["cancelled"] == true {
            cancelled = true;
            break;
        }
    }
    assert!(cancelled, "the query should be running");
    let (s, b) = slow.await.unwrap();
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["error"], "Query cancelled.");
}

/// A stand-in Genie space. `m1` answers with inline JSON rows in two
/// chunks, `m2` (the follow-up) with a link to an Arrow file, `mfail` fails.
async fn mock_genie() -> (String, Arc<Mutex<Vec<String>>>) {
    use axum::extract::Path;
    use axum::http::HeaderMap;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let arrow_file = ucnb::engine::Engine::open(100)
        .unwrap()
        .run(
            "SELECT i AS n, (i * 1.5)::DECIMAL(9,2) AS amount FROM range(1, 4) t(i)",
            true,
            None,
        )
        .unwrap()
        .to_ipc()
        .unwrap();
    let note = |seen: &Arc<Mutex<Vec<String>>>, what: String, h: &HeaderMap| {
        let auth = h
            .get(header::AUTHORIZATION)
            .map(|v| v.to_str().unwrap())
            .unwrap_or("none");
        seen.lock().unwrap().push(format!("{what} [{auth}]"));
    };
    let s7 = seen.clone();
    let (s1, s2, s3, s4, s5, s6) = (
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
        seen.clone(),
    );
    let link = format!("{host}/files/chunk0");
    let polls = Arc::new(Mutex::new(0));
    let routes = Router::new()
        .route("/api/2.0/genie/spaces/sp1/start-conversation", post(move |h: HeaderMap, Json(b): Json<Value>| async move {
            note(&s1, format!("start: {}", b["content"].as_str().unwrap()), &h);
            let message = if b["content"].as_str().unwrap().contains("fail") { "mfail" } else { "m1" };
            Json(json!({"conversation_id": "c1", "message_id": message}))
        }))
        .route("/api/2.0/genie/spaces/sp1/conversations/{c}/messages", post(move |Path(c): Path<String>, h: HeaderMap, Json(b): Json<Value>| async move {
            note(&s2, format!("follow-up in {c}: {}", b["content"].as_str().unwrap()), &h);
            Json(json!({"conversation_id": c, "message_id": "m2"}))
        }))
        .route("/api/2.0/genie/spaces/sp1/conversations/c1/messages/{m}", get(move |Path(m): Path<String>, h: HeaderMap| async move {
            note(&s3, format!("poll {m}"), &h);
            let mut n = polls.lock().unwrap();
            *n += 1;
            Json(match (m.as_str(), *n) {
                ("mfail", _) => json!({"status": "FAILED", "error": {"error": "No tables to query"}}),
                // The first poll of the test finds Genie still working.
                (_, 1) => json!({"status": "EXECUTING_QUERY"}),
                ("m1", _) => json!({"status": "COMPLETED", "attachments": [
                    {"attachment_id": "a1", "query": {"query": "SELECT sport, sum(stake) AS stake, max(day) AS day FROM main.bets.settled GROUP BY ALL",
                        "description": "Total stake by sport", "statement_id": "s1"}},
                    {"attachment_id": "a2", "text": {"content": "Football leads."}}]}),
                _ => json!({"status": "COMPLETED", "attachments": [
                    {"attachment_id": "a3", "query": {"query": "SELECT n, amount FROM x", "statement_id": "s2"}}]}),
            })
        }))
        .route("/api/2.0/genie/spaces/sp1/conversations/c1/messages/{m}/attachments/{a}/query-result", get(move |Path((m, a)): Path<(String, String)>, h: HeaderMap| async move {
            note(&s4, format!("result {m}/{a}"), &h);
            Json(if a == "a1" {
                json!({"statement_response": {
                    "manifest": {"format": "JSON_ARRAY", "truncated": true, "schema": {"columns": [
                        {"name": "sport", "type_name": "STRING", "type_text": "STRING"},
                        {"name": "stake", "type_name": "DECIMAL", "type_text": "DECIMAL(12,2)"},
                        {"name": "day", "type_name": "DATE", "type_text": "DATE"}]}},
                    "result": {"data_array": [["football", "120.50", "2026-12-01"]],
                        "next_chunk_internal_link": "/api/2.0/sql/statements/s1/result/chunks/1"}}})
            } else {
                json!({"statement_response": {
                    "manifest": {"format": "ARROW_STREAM", "schema": {"columns": [
                        {"name": "n", "type_name": "LONG", "type_text": "BIGINT"},
                        {"name": "amount", "type_name": "DECIMAL", "type_text": "DECIMAL(9,2)"}]}},
                    "result": {"external_links": [{"external_link": link}]}}})
            })
        }))
        .route(
            "/api/2.0/genie/spaces/sp1/conversations/c1/messages/{m}/attachments/{a}/execute-query",
            post(move |Path((m, a)): Path<(String, String)>, h: HeaderMap| async move {
                note(&s7, format!("rerun {m}/{a}"), &h);
                // The warehouse is still working; the caller must poll.
                Json(json!({"statement_response": {"status": {"state": "RUNNING"}}}))
            }),
        )
        .route("/api/2.0/sql/statements/s1/result/chunks/1", get(move |h: HeaderMap| async move {
            note(&s5, "chunk 1".into(), &h);
            Json(json!({"data_array": [["tennis", null, "2026-12-02"]]}))
        }))
        .route("/files/chunk0", get(move |h: HeaderMap| async move {
            note(&s6, "file".into(), &h);
            arrow_file
        }));
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (host, seen)
}

#[tokio::test]
async fn genie_answers_are_cached_as_typed_local_tables() {
    let (host, seen) = mock_genie().await;
    let log = Arc::clone(&seen);
    let app = app(&format!(
        "[workspace]\nhost = '{host}'\ncatalogs = ['main']\nprefix = 'uc_'\n[genie.sales]\nspace_id = 'sp1'"
    ));
    app.workspaces["default"]
        .auth
        .login(Some("dbx-token".into()))
        .await
        .unwrap();
    let (_, status) = Call::new("GET", "/api/status").send(&app).await;
    assert_eq!(status["genie"], json!(["sales"]));

    let ask = |question: &str, table: &str, conversation: Value| {
        Call::new("POST", "/api/genie/ask").body(json!({"space": "sales", "question": question, "table": table, "conversation_id": conversation}))
    };
    let (s, a) = ask("stake by sport?", "genie_t1", Value::Null)
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{a}");
    assert_eq!(a["text"], "Football leads.");
    assert_eq!(a["description"], "Total stake by sport");
    assert!(
        a["sql"]
            .as_str()
            .unwrap()
            .starts_with("SELECT sport, sum(stake)")
    );
    assert_eq!(
        (&a["table"], &a["rows"], &a["truncated"], &a["typed"]),
        (&json!("genie_t1"), &json!(2), &json!(true), &json!(true))
    );
    assert_eq!(a["conversation_id"], "c1");

    // The cache is an ordinary local table: typed, and queryable read-only.
    let (s, r) = Call::new("POST", "/api/query")
        .body(json!({"sql": "SELECT sport, stake * 2 AS twice, day + 1 AS next FROM genie_t1 ORDER BY sport", "mode": "genie"}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["rows"],
        json!([
            ["football", "241.00", "2026-12-02"],
            ["tennis", null, "2026-12-03"]
        ])
    );

    // A follow-up stays in the conversation; its result arrives as an Arrow file.
    let (s, a) = ask("and by month?", "genie_t2", json!("c1"))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "{a}");
    assert_eq!(
        (&a["rows"], &a["typed"], &a["truncated"]),
        (&json!(3), &json!(true), &json!(false))
    );
    let (_, r) = Call::new("POST", "/api/query")
        .body(json!({"sql": "SELECT sum(n), sum(amount) FROM genie_t2"}))
        .send(&app)
        .await;
    assert_eq!(r["rows"], json!([["6", "9.00"]]));

    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.contains(&"follow-up in c1: and by month? [Bearer dbx-token]".to_owned()),
        "{seen:?}"
    );
    assert!(seen.contains(&"chunk 1 [Bearer dbx-token]".to_owned()));
    // The file link is cloud storage: the Databricks token must not go there.
    assert!(seen.contains(&"file [none]".to_owned()), "{seen:?}");
    assert!(
        seen.iter()
            .filter(|s| !s.starts_with("file"))
            .all(|s| s.ends_with("[Bearer dbx-token]"))
    );

    // Refresh runs the same SQL again on Databricks: no new question, the
    // local table is replaced, and a query still running is waited for.
    let refresh = |attachment: &str| {
        Call::new("POST", "/api/genie/refresh").body(json!({"space": "sales", "table": "genie_t1",
            "conversation_id": "c1", "message_id": "m1", "attachment_id": attachment}))
    };
    let asked_before = log
        .lock()
        .unwrap()
        .iter()
        .filter(|s| s.starts_with("start") || s.starts_with("follow-up"))
        .count();
    let (s, r) = refresh("a1").send(&app).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        (&r["table"], &r["rows"], &r["typed"]),
        (&json!("genie_t1"), &json!(2), &json!(true))
    );
    let now = log.lock().unwrap().clone();
    assert!(
        now.contains(&"rerun m1/a1 [Bearer dbx-token]".to_owned()),
        "{now:?}"
    );
    assert_eq!(
        now.iter()
            .filter(|s| s.starts_with("start") || s.starts_with("follow-up"))
            .count(),
        asked_before
    );
    // Ids come from a notebook file and go into a URL path.
    let (s, _) = refresh("../../../secrets").send(&app).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Failures and bad input are reported, not swallowed.
    let (s, a) = ask("please fail", "genie_t3", Value::Null).send(&app).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        a["error"].as_str().unwrap().contains("No tables to query"),
        "{a}"
    );
    for (space, question, table) in [
        ("nope", "q", "genie_x"),
        ("sales", " ", "genie_x"),
        ("sales", "q", "orders"),
    ] {
        let (s, _) = Call::new("POST", "/api/genie/ask")
            .body(json!({"space": space, "question": question, "table": table}))
            .send(&app)
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{space} {question} {table}");
    }
}

#[tokio::test]
async fn workspace_features_explain_themselves_when_not_configured() {
    let app = app("");
    for (path, body) in [
        ("/api/auth/connect", json!({"token": "x"})),
        ("/api/databricks/open", json!({"path": "/x"})),
        ("/api/ask", json!({"prompt": "x", "tables": []})),
    ] {
        let (s, b) = Call::new("POST", path).body(body).send(&app).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{path}");
        assert!(b["error"].as_str().is_some_and(|e| !e.is_empty()), "{path}");
    }
}

/// A stand-in for a model server: OpenAI's chat API and Bedrock's Converse on one port.
async fn mock_models() -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let (s1, s2) = (seen.clone(), seen.clone());
    let routes = Router::new()
        .route("/v1/chat/completions", post(move |h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
            let auth = h.get(header::AUTHORIZATION).map(|v| v.to_str().unwrap().to_owned());
            if auth.as_deref() == Some("Bearer wrong-key-999") {
                // A server that repeats the key it was sent.
                return (StatusCode::UNAUTHORIZED, Json(json!({"error": "bad key wrong-key-999"})));
            }
            // A model that gets a column wrong until it is told what DuckDB said.
            let asked = b["messages"][1]["content"].as_str().unwrap_or_default().to_owned();
            let wrong = asked.contains("refunds") && !asked.contains("DuckDB did not accept it");
            let stuck = asked.contains("stuck");
            s1.lock().unwrap().push((format!("openai auth={auth:?}"), b));
            if wrong || stuck {
                return (StatusCode::OK, Json(json!({"choices": [{"message": {"role": "assistant",
                    "content": "SELECT sum(refund) FROM \"memory\".\"main\".\"t\""}}]})));
            }
            (StatusCode::OK, Json(json!({"choices": [{"message": {"role": "assistant",
                "content": "```sql\nSELECT count(*) AS n FROM \"memory\".\"main\".\"t\";\n```"}}]})))
        }))
        .route("/model/{id}/converse", post(move |axum::extract::Path(id): axum::extract::Path<String>, h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
            let auth = h[header::AUTHORIZATION].to_str().unwrap().to_owned();
            let dated = h.contains_key("x-amz-date");
            let session = h.get("x-amz-security-token").is_some();
            s2.lock().unwrap().push((format!("bedrock model={id} dated={dated} session={session} auth={auth}"), b));
            Json(json!({"output": {"message": {"role": "assistant", "content": [
                {"text": "SELECT sum(amount) AS total FROM \"memory\".\"main\".\"t\""}]}}}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (host, seen)
}

#[tokio::test]
async fn ask_sends_back_what_duckdb_refuses_and_tables_can_be_summarised() {
    let (host, seen) = mock_models().await;
    let app = app(&format!(
        "[server]\nread_only = false\n[ai]\nprovider = 'openai'\nurl = '{host}/v1'\nmodel = 'local'"
    ));
    Call::new("POST", "/api/query")
        .body(json!({"sql": "CREATE TABLE t(region VARCHAR, amount INT); INSERT INTO t VALUES ('n', 5), ('s', NULL)"}))
        .send(&app)
        .await;
    let table = json!({"catalog": "memory", "schema": "main", "table": "t"});
    let ask = |prompt: &'static str| {
        Call::new("POST", "/api/ask")
            .body(json!({"prompt": prompt, "tables": [table.clone()]}))
            .send(&app)
    };

    // The first answer names a column that is not there; the model is told and corrects it.
    let (s, asked) = ask("total refunds?").await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    assert_eq!(asked["fixes"], 1);
    assert!(asked.get("problem").is_none(), "{asked}");
    assert_eq!(
        asked["sql"],
        "SELECT count(*) AS n FROM \"memory\".\"main\".\"t\""
    );
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    let second = sent[1].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        second.contains("total refunds?") && second.contains("SELECT sum(refund)"),
        "{second}"
    );
    assert!(
        second.contains("refund") && second.contains("DuckDB did not accept it"),
        "{second}"
    );
    // Only names went to the model: the row values never did.
    assert!(!format!("{sent:?}").contains("'n'"));

    // A model that never gets it right is asked three times, then its SQL comes back with the reason.
    seen.lock().unwrap().clear();
    let (s, asked) = ask("stuck").await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    assert_eq!(asked["fixes"], 2);
    assert!(
        asked["problem"].as_str().unwrap().contains("refund"),
        "{asked}"
    );
    assert_eq!(seen.lock().unwrap().len(), 3);

    // Column statistics come back as rows, one per column, in read-only mode too.
    let (s, _) = Call::new("POST", "/api/stats")
        .body(json!({"table": table}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, missing) = Call::new("POST", "/api/stats")
        .body(json!({"table": {"catalog": "memory", "schema": "main", "table": "t\" LIMIT 1; DROP TABLE t; --"}}))
        .send(&app)
        .await;
    assert_ne!(s, StatusCode::OK, "{missing}");
    let (s, _) = Call::new("POST", "/api/stats")
        .body(json!({"table": table}))
        .send(&app)
        .await;
    assert_eq!(s, StatusCode::OK, "the table is still there");
}

#[tokio::test]
async fn ask_goes_to_an_openai_style_server_or_bedrock_with_no_workspace() {
    let (host, seen) = mock_models().await;
    // SAFETY: set before these values are read; no other test uses these names.
    unsafe {
        std::env::set_var("UCNB_TEST_MODEL_KEY", "sk-test-123");
        std::env::set_var("UCNB_TEST_WRONG_KEY", "wrong-key-999");
        std::env::set_var(
            "UCNB_TEST_BEDROCK_KEYS",
            r#"{"access_key_id": "AKIDTEST", "secret_access_key": "bedrock-secret-456", "session_token": "tok"}"#,
        );
    }
    let ask = |app: Arc<App>| async move {
        Call::new("POST", "/api/query")
            .body(json!({"sql": "CREATE TABLE t(region VARCHAR, amount INT)"}))
            .send(&app)
            .await;
        let asked = Call::new("POST", "/api/ask")
            .body(json!({"prompt": "how many rows?", "tables": [{"catalog": "memory", "schema": "main", "table": "t"}]}))
            .send(&app)
            .await;
        let (_, status) = Call::new("GET", "/api/status").send(&app).await;
        (asked, status)
    };
    let open = "[server]\nread_only = false\n";

    // A keyed OpenAI-style server.
    let ((s, asked), status) = ask(app(&format!(
        "{open}[ai]\nprovider = 'openai'\nurl = '{host}/v1/'\nmodel = 'llama3.1'\nsecret = 'env:UCNB_TEST_MODEL_KEY'"
    )))
    .await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    assert_eq!(
        asked["sql"],
        "SELECT count(*) AS n FROM \"memory\".\"main\".\"t\""
    );
    assert_eq!(status["ai"], "openai: llama3.1");
    // A model on this machine, with no key at all.
    let ((s, asked), _) = ask(app(&format!(
        "{open}[ai]\nprovider = 'openai'\nurl = '{host}/v1'\nmodel = 'local'"
    )))
    .await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    // A refused key is not repeated in the error, though the server repeated it.
    let ((s, refused), _) = ask(app(&format!(
        "{open}[ai]\nprovider = 'openai'\nurl = '{host}/v1'\nmodel = 'm'\nsecret = 'env:UCNB_TEST_WRONG_KEY'"
    )))
    .await;
    assert_ne!(s, StatusCode::OK);
    let said = refused.to_string();
    assert!(
        said.contains("401") && !said.contains("wrong-key-999"),
        "{said}"
    );

    // Bedrock, at a stand-in address, signed with the keys from the secret.
    let ((s, asked), status) = ask(app(&format!(
        "{open}[ai]\nprovider = 'bedrock'\nregion = 'eu-west-1'\nurl = '{host}'\nmodel = 'eu.anthropic.claude-x-v1:0'\nsecret = 'env:UCNB_TEST_BEDROCK_KEYS'"
    )))
    .await;
    assert_eq!(s, StatusCode::OK, "{asked}");
    assert_eq!(
        asked["sql"],
        "SELECT sum(amount) AS total FROM \"memory\".\"main\".\"t\""
    );
    assert_eq!(status["ai"], "bedrock: eu.anthropic.claude-x-v1:0");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].0, "openai auth=Some(\"Bearer sk-test-123\")");
    assert_eq!(seen[0].1["model"], "llama3.1");
    assert_eq!(seen[1].0, "openai auth=None");
    for (_, body) in seen.iter().take(2) {
        // Column names and types, and the question: never rows.
        let said = body["messages"][1]["content"].as_str().unwrap();
        assert!(
            said.contains("\"region\" VARCHAR") && said.contains("how many rows?"),
            "{said}"
        );
    }
    let (how, body) = &seen[2];
    assert!(
        how.starts_with("bedrock model=eu.anthropic.claude-x-v1:0 dated=true session=true auth=AWS4-HMAC-SHA256 Credential=AKIDTEST/")
            && how.contains("/eu-west-1/bedrock/aws4_request")
            && !how.contains("bedrock-secret-456"),
        "{how}"
    );
    assert!(
        body["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"amount\" INTEGER")
    );
}

/// DuckDB only stops a statement that is running, so a cancel that lands in the
/// instant before the statement starts used to be lost, and the query ran on. Cancels
/// at many slightly different moments must each end it, asked for once.
#[test]
fn a_cancel_is_never_lost() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let engine = Arc::new(ucnb::engine::Engine::open(100).unwrap());
    for i in 0..200u64 {
        let (running, flag) = (Arc::clone(&engine), Arc::new(AtomicBool::new(false)));
        let stop = Arc::clone(&flag);
        let query = std::thread::spawn(move || {
            let sql = "SELECT count(*) FROM range(100000000000) a, range(1000) b";
            running
                .run_stoppable(sql, true, Some("q"), stop)
                .map(drop)
                .map_err(|e| e.to_string())
        });
        std::thread::sleep(std::time::Duration::from_micros(i * 7 % 900));
        // Every other time as Python's shutdown does it: the flag it shares with its
        // queries is set first, and only then is each one cancelled.
        let shared_first = i % 2 == 1;
        if shared_first {
            flag.store(true, Ordering::Relaxed);
        }
        let started = std::time::Instant::now();
        while !engine.cancel("q") && !(shared_first && query.is_finished()) {
            // A query that ended by itself, or never came to be listed, fails the test
            // here and does not hang it.
            assert!(
                !query.is_finished(),
                "run {i} ended before it could be cancelled"
            );
            assert!(started.elapsed().as_secs() < 10, "run {i} never started");
            std::thread::yield_now();
        }
        // Asked twice, as an impatient person does: still one thread seeing it through.
        engine.cancel("q");
        let asked = std::time::Instant::now();
        while !query.is_finished() {
            assert!(
                asked.elapsed().as_secs() < 10,
                "cancel {i} was lost: the query is still running"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(query.join().unwrap().unwrap_err(), "Query cancelled.");
    }
    // Each cancel's thread ended with its query: none of the 200 is left.
    #[cfg(target_os = "linux")]
    {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let threads: usize = status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .and_then(|n| n.trim().parse().ok())
            .unwrap();
        assert!(threads < 100, "{threads} threads are still running");
    }
}
