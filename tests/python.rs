//! Python cells end to end, with a real Python from `uv`. Skipped (with a
//! note) where `uv` is not installed; CI installs it.

use std::sync::Arc;

use serde_json::{Value, json};
use ucnb::config::Config;
use ucnb::server::{App, router};

struct Server {
    base: String,
    http: reqwest::Client,
}

impl Server {
    async fn start(config: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::new(Config::parse(config).unwrap(), "session".into(), port).unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router(Arc::clone(&app)))
                .await
                .unwrap()
        });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::new(),
        }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let res = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth("session")
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn run(&self, code: &str) -> Value {
        let (status, body) = self
            .post(
                "/api/py/run",
                json!({"code": code, "session": "nb-1", "consent": true}),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn python_is_off_unless_configured_and_needs_consent() {
    let off = Server::start("").await;
    let (status, body) = off
        .post(
            "/api/py/run",
            json!({"code": "1", "session": "nb-1", "consent": true}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Python cells are off"),
        "{body}"
    );

    // Switched on, but nobody has said yes: nothing is started.
    let on = Server::start("[python]\nenabled = true").await;
    let (status, body) = on
        .post("/api/py/run", json!({"code": "1", "session": "nb-1"}))
        .await;
    assert_eq!(status, 400);
    assert!(
        body["error"].as_str().unwrap().contains("not been allowed"),
        "{body}"
    );

    // The callback is closed to anything that is not the running Python process.
    for token in ["session", "guess", ""] {
        let res = on
            .http
            .post(format!("{}/py/sql", on.base))
            .bearer_auth(token)
            .json(&json!({"sql": "SELECT 1"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 401, "token {token:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn python_cells_run_keep_state_and_reach_data_only_through_ucnb() {
    if std::process::Command::new("uv")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: uv is not installed");
        return;
    }
    // A secret in ucnb's environment that Python must not inherit.
    // SAFETY: set before any Python is started; the other test in this file starts none.
    unsafe { std::env::set_var("DATABRICKS_TOKEN", "dapi-must-not-leak") };
    let s = Server::start("[server]\nmax_rows = 50\n[python]\nenabled = true").await;

    // State carries from cell to cell; print output and the last value come back.
    let first = s.run("x = 20\nprint('hello')\nx + 1").await;
    assert_eq!(
        (
            first["stdout"].as_str(),
            first["text"].as_str(),
            &first["error"]
        ),
        (Some("hello\n"), Some("21"), &Value::Null)
    );
    assert_eq!(
        s.run("def double(n):\n    return n * 2\ndouble(x + 1)")
            .await["text"],
        "42"
    );

    // Data comes through ucnb.sql() as Arrow, and a table result goes back as Arrow.
    let table = s.run("import ucnb\nt = ucnb.sql('SELECT range AS n, range * 2 AS d FROM range(5)')\nprint(t.num_rows, t.column_names)\nt").await;
    assert_eq!(table["stdout"], "5 ['n', 'd']\n");
    assert!(
        table["arrow"].as_str().is_some_and(|a| a.len() > 100),
        "{table}"
    );
    assert_eq!(table["truncated"], false);

    // Loops and functions over the data, the thing SQL translation could not do.
    let total = s
        .run("total = 0\nfor value in t.column('d').to_pylist():\n    total += value\ntotal")
        .await;
    assert_eq!(total["text"], "20");

    // The callback is read-only, and never hands over a silently cut-off table.
    let write = s.run("ucnb.sql('CREATE TABLE t AS SELECT 1')").await;
    assert!(
        write["error"]
            .as_str()
            .is_some_and(|e| e.contains("RuntimeError")),
        "{write}"
    );
    let big = s.run("ucnb.sql('SELECT * FROM range(1000)')").await;
    assert!(
        big["error"]
            .as_str()
            .is_some_and(|e| e.contains("more than 50 rows")),
        "{big}"
    );
    // A big table made in Python is cut for display, and says so.
    let shown = s
        .run("import pyarrow as pa\npa.table({'n': list(range(500))})")
        .await;
    assert_eq!(shown["truncated"], true);

    // Errors are the cell's, and the process survives them.
    let oops = s.run("1 / 0").await;
    assert!(
        oops["error"]
            .as_str()
            .is_some_and(|e| e.contains("ZeroDivisionError") && !e.contains("runner.py")),
        "{oops}"
    );
    assert_eq!(s.run("x").await["text"], "20");

    // ucnb's credentials and its callback token are not in Python's environment.
    let env = s.run("import os\nsorted(k for k in os.environ if 'DATABRICKS' in k or 'AWS' in k or 'UCNB' in k)").await;
    assert_eq!(env["text"], "[]");
    let home = s
        .run("os.path.basename(os.path.expanduser('~')).startswith('ucnb-py-')")
        .await;
    assert_eq!(home["text"], "True");

    // Text survives the pipe whatever the platform's encoding, and what a cell defines can be pickled.
    assert_eq!(
        s.run("'caf\u{e9} \u{2713}'").await["text"],
        "'caf\u{e9} \u{2713}'"
    );
    let pickled = s
        .run("import pickle\nclass Point:\n    pass\ntype(pickle.loads(pickle.dumps(Point()))).__name__")
        .await;
    assert_eq!(pickled["text"], "'Point'", "{pickled}");

    // A table made in Python becomes a local table that SQL can read, and can be replaced.
    let made = s
        .run("import pyarrow as pa\nucnb.table('py_made', pa.table({'n': [1, 2, 3]}))\nucnb.table('py_made', pa.table({'n': [10, 20]}))\nucnb.sql('SELECT sum(n)::BIGINT AS s, count(*) AS c FROM py_made').to_pylist()")
        .await;
    assert_eq!(made["text"], "[{'s': 30, 'c': 2}]", "{made}");
    assert_eq!(
        s.post(
            "/api/query",
            json!({"sql": "SELECT * FROM memory.main.py_made"})
        )
        .await
        .0,
        200,
        "a SQL cell reads it too"
    );
    // The name is a plain identifier, the value a table, and nothing is left behind on disk.
    for bad in [
        "ucnb.table('a b', t)",
        "ucnb.table('../x', t)",
        "ucnb.table('ok', 42)",
    ] {
        let refused = s.run(bad).await;
        assert!(
            refused["error"]
                .as_str()
                .is_some_and(|e| e.contains("Error")),
            "{bad}: {refused}"
        );
    }
    let left = s
        .run("[f for f in os.listdir(os.path.expanduser('~')) if f.endswith('.parquet')]")
        .await;
    assert_eq!(left["text"], "[]");
    // The endpoint behind it is closed to anything but the running process.
    let res = s
        .http
        .post(format!("{}/py/table", s.base))
        .bearer_auth("session")
        .json(&json!({"name": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    // _sqldf is the last SQL cell's result: its final statement, fetched when a cell names it.
    let last = "CREATE TABLE ignored_here AS SELECT 1; SELECT n * 2 AS d FROM py_made ORDER BY d";
    let body = json!({"code": "_sqldf.column('d').to_pylist()", "session": "nb-1", "consent": true, "last_sql": last});
    let (_, sqldf) = s.post("/api/py/run", body).await;
    assert_eq!(sqldf["text"], "[20, 40]", "{sqldf}");
    // A cell that does not name it costs no query, and without a SQL cell there is none.
    let body = json!({"code": "1 + 1", "session": "nb-1", "consent": true, "last_sql": "SELECT broken syntax here"});
    assert_eq!(s.post("/api/py/run", body).await.1["text"], "2");
    // A last SQL cell that is not a query says so instead of running it again.
    let body = json!({"code": "_sqldf", "session": "nb-1", "consent": true, "last_sql": "CREATE TABLE nope AS SELECT 1"});
    let (_, not_query) = s.post("/api/py/run", body).await;
    assert!(
        not_query["error"]
            .as_str()
            .is_some_and(|e| e.contains("_sqldf: the last SQL cell")),
        "{not_query}"
    );

    // Another notebook never reuses this process: it needs its own consent and starts empty.
    let (status, other) = s
        .post("/api/py/run", json!({"code": "x", "session": "nb-2"}))
        .await;
    assert_eq!(status, 400);
    assert!(
        other["error"]
            .as_str()
            .unwrap()
            .contains("not been allowed"),
        "{other}"
    );
    let (_, other) = s
        .post(
            "/api/py/run",
            json!({"code": "x", "session": "nb-2", "consent": true}),
        )
        .await;
    assert!(
        other["error"]
            .as_str()
            .is_some_and(|e| e.contains("NameError")),
        "{other}"
    );
    // Stopping some other notebook's session leaves this one alone.
    s.post("/api/py/stop", json!({"session": "nb-1"})).await;
    assert_eq!(
        s.post(
            "/api/py/run",
            json!({"code": "y = 5\ny", "session": "nb-2"})
        )
        .await
        .1["text"],
        "5"
    );
    s.run("x = 20").await;

    // A slow query from Python is cancelled by Stop, not left running.
    let slow = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let code = "import ucnb\nucnb.sql('SELECT count(*) FROM range(100000000000) t(i) WHERE i % 7 = 3')";
            let body = json!({"code": code, "session": "nb-1", "consent": true});
            http.post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(900)).await;
    s.post("/api/py/stop", json!({"session": "nb-1"})).await;
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(10), slow)
        .await
        .unwrap()
        .unwrap();
    assert!(
        cancelled["error"]
            .as_str()
            .is_some_and(|e| e.contains("Python was stopped")),
        "{cancelled}"
    );
    let quick = std::time::Instant::now();
    s.run("x = 20").await;
    assert!(
        quick.elapsed() < std::time::Duration::from_secs(8),
        "the engine is free again"
    );

    // Several queries at once, from a cell's threads, are all cancelled by one Stop.
    let threads = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let code = "import threading, ucnb\nq = 'SELECT count(*) FROM range(100000000000) t(i) WHERE i % 7 = 3'\nts = [threading.Thread(target=ucnb.sql, args=(q,)) for _ in range(3)]\n[t.start() for t in ts]\n[t.join() for t in ts]";
            let body = json!({"code": code, "session": "nb-1", "consent": true});
            http.post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    // A Stop from a notebook that does not own Python changes nothing.
    let (_, ignored) = s.post("/api/py/stop", json!({"session": "nb-2"})).await;
    assert_eq!(ignored["stopped"], false);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !threads.is_finished(),
        "another notebook's Stop was ignored"
    );
    s.post("/api/py/stop", json!({"session": "nb-1"})).await;
    tokio::time::timeout(std::time::Duration::from_secs(10), threads)
        .await
        .unwrap()
        .unwrap();
    // The three queries are gone: with them running, this one would crawl on two cores.
    let free = std::time::Instant::now();
    let (status, light) = s
        .post(
            "/api/query",
            json!({"sql": "SELECT sum(i) FROM range(20000000) t(i)"}),
        )
        .await;
    assert_eq!(status, 200, "{light}");
    assert!(
        free.elapsed() < std::time::Duration::from_secs(5),
        "cancelled queries are not still running: {:?}",
        free.elapsed()
    );

    // A notebook stuck in a loop does not hold up another one: the newcomer takes over.
    let hung = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let body = json!({"code": "while True:\n    pass", "session": "nb-1", "consent": true});
            http.post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    let taken = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        s.post(
            "/api/py/run",
            json!({"code": "6 * 7", "session": "nb-3", "consent": true}),
        ),
    )
    .await
    .expect("the new notebook did not wait behind the stuck one");
    assert_eq!(taken.1["text"], "42", "{}", taken.1);
    let hung = hung.await.unwrap();
    assert!(
        hung["error"]
            .as_str()
            .is_some_and(|e| e.contains("Python was stopped")),
        "{hung}"
    );
    s.run("x = 20").await;

    // Stop ends a cell that would never finish, and the variables go with it.
    let stuck = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let body = json!({"code": "while True:\n    pass", "session": "nb-1", "consent": true});
            http.post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert_eq!(
        s.post("/api/py/stop", json!({"session": "nb-1"})).await.0,
        200
    );
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), stuck)
        .await
        .unwrap()
        .unwrap();
    assert!(
        stopped["error"]
            .as_str()
            .is_some_and(|e| e.contains("Python was stopped")),
        "{stopped}"
    );
    // The old process's token died with it; a fresh process has no `x`.
    let fresh = s.run("x").await;
    assert!(
        fresh["error"]
            .as_str()
            .is_some_and(|e| e.contains("NameError")),
        "{fresh}"
    );
}
