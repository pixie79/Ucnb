//! Python cells end to end, with a real Python from `uv`. Skipped (with a
//! note) where `uv` is not installed; CI installs it.

use std::sync::Arc;

use serde_json::{Value, json};
use ucnb::config::Config;
use ucnb::server::{App, router};

/// One test at a time: a test here sets an environment variable for the whole
/// test process, and starting Python reads the environment.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    let _alone = ONE_AT_A_TIME.lock().await;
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
    let _alone = ONE_AT_A_TIME.lock().await;
    if std::process::Command::new("uv")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: uv is not installed");
        return;
    }
    // A secret in ucnb's environment that Python must not inherit.
    // SAFETY: the tests in this file run one at a time (`ONE_AT_A_TIME`), so nothing else
    // is reading the environment or starting Python while this is set.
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

    // _sqldf is what the last SQL cell of this notebook produced: the result itself, not a re-run.
    let before = s.run("'_sqldf' in globals()").await;
    assert_eq!(before["text"], "False", "no SQL cell has run yet");
    let cell = |sql: &str, session: &str| json!({"sql": sql, "mode": "sql", "session": session});
    assert_eq!(
        s.post(
            "/api/query",
            cell("SELECT n * 2 AS d FROM py_made ORDER BY d", "nb-1")
        )
        .await
        .0,
        200
    );
    // (The whole reply is printed on failure: this step failed once on Windows with no reason shown.)
    let first = s
        .run("def later():\n    return _sqldf.column('d').to_pylist()\nlater()")
        .await;
    assert_eq!(first["text"], "[20, 40]", "{first}");
    // The same SQL run again over new data is a new result, even through an old function.
    s.run("ucnb.table('py_made', pa.table({'n': [5]}))").await;
    assert_eq!(
        s.post(
            "/api/query",
            cell("SELECT n * 2 AS d FROM py_made ORDER BY d", "nb-1")
        )
        .await
        .0,
        200
    );
    assert_eq!(s.run("later()").await["text"], "[10]");
    // Naming it in a string fetches nothing and fails nothing.
    assert_eq!(s.run("print('_sqldf')").await["stdout"], "_sqldf\n");
    // A Python cell that waits behind another sees SQL that ran while it waited.
    let busy = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let body =
                json!({"code": "import time\ntime.sleep(1.5)", "session": "nb-1", "consent": true});
            http.post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap();
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let waiting = {
        let (base, http) = (s.base.clone(), s.http.clone());
        tokio::spawn(async move {
            let body = json!({"code": "later()", "session": "nb-1", "consent": true});
            let res = http
                .post(format!("{base}/api/py/run"))
                .bearer_auth("session")
                .json(&body)
                .send()
                .await
                .unwrap();
            res.json::<Value>().await.unwrap()
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        s.post("/api/query", cell("SELECT 55 AS d", "nb-1")).await.0,
        200
    );
    busy.await.unwrap();
    assert_eq!(waiting.await.unwrap()["text"], "[55]");
    // Another notebook's SQL is not this notebook's _sqldf, and does not discard it either:
    // a new result of this notebook's, made before the other ran, is still the one fetched.
    assert_eq!(
        s.post("/api/query", cell("SELECT 77 AS d", "nb-1")).await.0,
        200
    );
    assert_eq!(
        s.post("/api/query", cell("SELECT 99 AS d", "nb-2")).await.0,
        200
    );
    assert_eq!(s.run("later()").await["text"], "[77]");
    // Two threads giving the same table name do not trip over each other's file.
    let both = s.run("import threading\nts = [threading.Thread(target=ucnb.table, args=('twice', pa.table({'n': [i] * 1000}))) for i in range(4)]\n[t.start() for t in ts]\n[t.join() for t in ts]\nucnb.sql('SELECT count(*)::INT AS c, count(DISTINCT n)::INT AS k FROM twice').to_pylist()").await;
    assert_eq!(both["text"], "[{'c': 1000, 'k': 1}]", "{both}");
    // Only the newest few notebooks' results are kept. One that has been dropped is
    // said to be gone, not quietly served from Python's old copy.
    for other in 0..8 {
        let q = cell("SELECT 1", &format!("other-{other}"));
        assert_eq!(s.post("/api/query", q).await.0, 200);
    }
    let gone = s.run("_sqldf.num_rows").await;
    assert!(
        gone["error"]
            .as_str()
            .is_some_and(|e| e.contains("no longer kept")),
        "{gone}"
    );
    // A result cut at max_rows is refused when used, with the reason, and other cells still run.
    assert_eq!(
        s.post("/api/query", cell("SELECT * FROM range(1000)", "nb-1"))
            .await
            .0,
        200
    );
    assert_eq!(s.run("1 + 1").await["text"], "2");
    let cut = s.run("_sqldf.num_rows").await;
    assert!(
        cut["error"]
            .as_str()
            .is_some_and(|e| e.contains("_sqldf: the last SQL cell returned more than 50 rows")),
        "{cut}"
    );
    // A Genie answer's table cannot be replaced from Python, whatever the case.
    let genie = s.run("ucnb.table('GENIE_abc', pa.table({'n': [1]}))").await;
    assert!(
        genie["error"]
            .as_str()
            .is_some_and(|e| e.contains("cannot be used as a table name")),
        "{genie}"
    );
    for path in ["/py/table", "/py/sqldf"] {
        let res = s
            .http
            .post(format!("{}{path}", s.base))
            .bearer_auth("session")
            .json(&json!({"name": "x"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 401, "{path}");
    }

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

/// PySpark-style code, translated by SQLFrame and run as SQL through ucnb.
#[tokio::test(flavor = "multi_thread")]
async fn spark_code_runs_as_sql_through_ucnb() {
    let _alone = ONE_AT_A_TIME.lock().await;
    if std::process::Command::new("uv")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: uv is not installed");
        return;
    }
    // Without the switch, `spark` says how to get it instead of being a NameError.
    let plain = Server::start("[python]\nenabled = true").await;
    let off = plain.run("spark.table('x')").await;
    assert!(
        off["error"]
            .as_str()
            .is_some_and(|e| e.contains("spark = true")),
        "{off}"
    );

    let s = Server::start(
        "[server]\nmax_rows = 50\nread_only = false\n[python]\nenabled = true\nspark = true",
    )
    .await;
    let q = json!({"sql": "CREATE TABLE bets AS SELECT * FROM (VALUES ('football', 10, DATE '2026-12-01'), ('football', 5, DATE '2026-12-02'), ('tennis', 7, DATE '2026-12-02')) v(sport, stake, day)", "mode": "sql"});
    assert_eq!(s.post("/api/query", q).await.0, 200);

    // DataFrame calls: a table, a filter, a grouping, an ordering.
    let grouped = s
        .run("from sqlframe.duckdb import functions as F\ndf = spark.table('bets')\n[tuple(r) for r in df.filter(F.col('stake') > 4).groupBy('sport').agg(F.sum('stake').alias('total'), F.count('*').alias('n')).orderBy(F.col('total').desc()).collect()]")
        .await;
    assert_eq!(
        grouped["text"], "[('football', 15, 2), ('tennis', 7, 1)]",
        "{grouped}"
    );
    assert_eq!(
        s.run("df.columns, df.count()").await["text"],
        "(['sport', 'stake', 'day'], 3)"
    );

    // Spark SQL is rewritten for DuckDB, and a temp view is usable from it.
    let sql = s
        .run("df.filter(\"sport = 'football'\").createOrReplaceTempView('fb')\n[tuple(r) for r in spark.sql(\"SELECT date_format(day, 'yyyy-MM') AS m, collect_list(stake) AS s FROM fb GROUP BY 1\").collect()]")
        .await;
    assert_eq!(sql["text"], "[('2026-12', [10, 5])]", "{sql}");

    // A DataFrame as the cell's last line, or passed to display(), is the cell's table.
    let shown = s.run("df.select('sport', 'stake').orderBy('stake')").await;
    assert!(
        shown["arrow"].as_str().is_some_and(|a| a.len() > 100),
        "{shown}"
    );
    let displayed = s.run("display(df.limit(1))\nprint('after')").await;
    assert!(displayed["arrow"].as_str().is_some(), "{displayed}");
    assert_eq!(displayed["stdout"], "after\n");
    assert_eq!(s.run("display('just text')").await["stdout"], "just text\n");

    // The result goes back to SQL cells whole, and there is still no way to write.
    let back = s
        .run("ucnb.table('totals', df.groupBy('sport').agg(F.sum('stake').alias('total')))\nucnb.sql('SELECT count(*)::INT AS c FROM totals').to_pylist()")
        .await;
    assert_eq!(back["text"], "[{'c': 2}]", "{back}");
    // A write through spark creates nothing, whether it is refused or ignored.
    s.run("df.write.mode('overwrite').saveAsTable('copy')")
        .await;
    let made = s
        .run("ucnb.sql(\"SELECT count(*)::INT AS n FROM information_schema.tables WHERE table_name = 'copy'\").to_pylist()")
        .await;
    assert_eq!(
        made["text"], "[{'n': 0}]",
        "writing through spark must not work: {made}"
    );
    // More rows than max_rows is refused loudly when collected. When only shown it is cut,
    // and says so: that flag is what stops a job saving a short file.
    let big = s
        .run("spark.sql('SELECT * FROM range(1000)').collect()")
        .await;
    assert!(
        big["error"]
            .as_str()
            .is_some_and(|e| e.contains("more than 50 rows")),
        "{big}"
    );
    for (code, cut) in [
        ("spark.sql('SELECT * FROM range(1000)')", true),
        ("display(spark.sql('SELECT * FROM range(1000)'))", true),
        ("spark.sql('SELECT * FROM range(50)')", false),
        ("display(spark.sql('SELECT * FROM range(50)'))", false),
    ] {
        let shown = s.run(code).await;
        assert!(
            shown["error"].is_null() && shown["arrow"].is_string(),
            "{code}: {shown}"
        );
        assert_eq!(shown["truncated"], cut, "{code}");
    }

    // A table wider than max_rows columns can still be opened, and one that has been
    // replaced is described again rather than remembered.
    let wide = (0..120)
        .map(|i| format!("{i} AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let q = json!({"sql": format!("CREATE TABLE wide AS SELECT {wide}"), "mode": "sql"});
    assert_eq!(s.post("/api/query", q).await.0, 200);
    assert_eq!(
        s.run(
            "len(spark.table('wide').columns), spark.table('wide').select('c119').collect()[0][0]"
        )
        .await["text"],
        "(120, 119)"
    );
    let replaced = s
        .run("import pyarrow as pa\nucnb.table('totals', pa.table({'z': [1], 'y': [2]}))\nspark.table('totals').columns")
        .await;
    assert_eq!(replaced["text"], "['z', 'y']", "{replaced}");
    // Results belong to the thread that asked: overlapping calls each get their own rows.
    let own = s
        .run("import threading\ngot = {}\ndef ask(n):\n    for _ in range(20):\n        rows = spark.sql(f'SELECT {n} AS n FROM range({n})').collect()\n        got.setdefault(n, set()).add((len(rows), rows[0][0]))\nts = [threading.Thread(target=ask, args=(n,)) for n in (3, 7, 11, 19)]\n[t.start() for t in ts]\n[t.join() for t in ts]\nsorted((n, sorted(v)) for n, v in got.items())")
        .await;
    assert_eq!(
        own["text"], "[(3, [(3, 3)]), (7, [(7, 7)]), (11, [(11, 11)]), (19, [(19, 19)])]",
        "{own}"
    );
    // The preview route is the kernel's alone, like the others, and cannot write even
    // where SQL cells may (this server allows writes).
    let res = s
        .http
        .post(format!("{}/py/preview", s.base))
        .bearer_auth("session")
        .json(&json!({"sql": "SELECT 1"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401, "the browser's token is not the kernel's");
    let sneaky = s
        .run(
            "ucnb.sql.__globals__['_call']('/preview', {'sql': 'CREATE TABLE sneaky AS SELECT 1'})",
        )
        .await;
    assert!(
        sneaky["error"]
            .as_str()
            .is_some_and(|e| e.contains("read-only")),
        "{sneaky}"
    );
    let made = s
        .run("ucnb.sql(\"SELECT count(*)::INT AS n FROM information_schema.tables WHERE table_name = 'sneaky'\").to_pylist()")
        .await;
    assert_eq!(made["text"], "[{'n': 0}]", "{made}");
    // A catalog is found whatever case it is written in, as DuckDB finds it.
    assert_eq!(
        s.run("spark.table('MEMORY.bets').count(), spark.table('Memory.Main.bets').count()")
            .await["text"],
        "(3, 3)"
    );
    // Whole numbers stay exact past 2**53, maps come back as dictionaries, show() never asks
    // for more than max_rows, and spark.sql sees a table replaced since it was last looked up.
    let exact = s
        .run("spark.sql('SELECT sum(v) AS total FROM (VALUES (9007199254740992), (1)) t(v)').collect()[0][0]")
        .await;
    assert_eq!(exact["text"], "9007199254740993", "{exact}");
    let cents = s
        .run("spark.sql('SELECT CAST(9007199254740992.01 AS DECIMAL(20, 2)) + 1 AS amount').collect()[0][0]")
        .await;
    assert_eq!(cents["text"], "Decimal('9007199254740993.01')", "{cents}");
    let map = s.run("spark.sql(\"SELECT map('key', 7) AS attributes, map(array(1), 2) AS odd\").collect()[0]['attributes']['key']").await;
    assert_eq!(map["text"], "7", "{map}");
    let shown = s.run("spark.range(200).show(100)").await;
    assert!(
        shown["error"].is_null()
            && shown["stdout"]
                .as_str()
                .is_some_and(|o| o.contains("| 49 |") && !o.contains("| 50 |")),
        "{shown}"
    );
    let star = s
        .run("spark.table('memory.main.totals').columns\nucnb.table('totals', pa.table({'k': [1], 'm': [2], 'n': [3]}))\nspark.sql('SELECT * FROM memory.main.totals').columns")
        .await;
    assert_eq!(star["text"], "['k', 'm', 'n']", "{star}");
    // The same when a subquery has a CTE of that name, and the CTE's own columns still win inside it.
    let scoped = s
        .run("ucnb.table('totals', pa.table({'p': [5]}))\nspark.sql('SELECT * FROM totals CROSS JOIN (WITH totals AS (SELECT 9 AS inner_only) SELECT inner_only FROM totals) i').collect()[0].asDict()")
        .await;
    assert_eq!(scoped["text"], "{'p': 5, 'inner_only': 9}", "{scoped}");
    s.run("ucnb.table('totals', pa.table({'z': [1], 'y': [2]}))")
        .await;
    // spark.range is a query, so a limit applies before any row exists.
    assert_eq!(
        s.run(
            "[r[0] for r in spark.range(2, 10, 3).collect()], spark.range(10**12).limit(2).count()"
        )
        .await["text"],
        "([2, 5, 8], 2)"
    );
    // Only the cell itself sets its result: a thread's display() is printed, not kept for later.
    let stray = s
        .run("t = threading.Thread(target=display, args=(pa.table({'stray': [1]}),))\nt.start()\nt.join()\n'done'")
        .await;
    assert!(
        stray["arrow"].is_null() && stray["text"] == "'done'",
        "{stray}"
    );
    assert!(s.run("1").await["arrow"].is_null());
    // A catalog and a schema whose names differ only by a non-ASCII letter's case are different
    // names to DuckDB, so `étage.orders` is the schema here, not the catalog `Étage`.
    let q = json!({"sql": "ATTACH ':memory:' AS \"Étage\"; CREATE TABLE \"Étage\".main.orders AS SELECT 'catalog' AS src; CREATE SCHEMA \"étage\"; CREATE TABLE \"étage\".orders AS SELECT 'schema' AS src", "mode": "sql"});
    let (status, attached) = s.post("/api/query", q).await;
    assert_eq!(status, 200, "{attached}");
    assert_eq!(
        s.run("spark.table('`étage`.orders').collect()[0][0]").await["text"],
        "'schema'"
    );
    // Short and full names mix in either order and are the same table; a column whose
    // name has a dot in it is one column.
    let q = json!({"sql": "CREATE TABLE odd AS SELECT 3 AS \"a.b\", 4 AS plain", "mode": "sql"});
    assert_eq!(s.post("/api/query", q).await.0, 200);
    let names = s
        .run("[spark.table(n).count() for n in ('memory.main.totals', 'bets', 'memory.main.bets', 'totals', 'main.odd')], spark.table('odd').columns, spark.table('odd').select('`a.b`').collect()[0][0]")
        .await;
    assert_eq!(
        names["text"], "([1, 3, 3, 1, 1], ['a.b', 'plain'], 3)",
        "{names}"
    );
    // A plain table displayed after an oversized spark result is not marked as cut.
    let after = s
        .run("display(spark.sql('SELECT * FROM range(1000)'))\ndisplay(pa.table({'n': [1]}))")
        .await;
    assert_eq!(after["truncated"], false, "{after}");
    // Showing one result does not change what another thread computing at the same time gets.
    let threads = s
        .run("import threading\nseen = []\ndef compute():\n    try:\n        seen.append(len(spark.sql('SELECT * FROM range(1000)').collect()))\n    except Exception as e:\n        seen.append(str(e)[:40])\nts = [threading.Thread(target=compute) for _ in range(4)]\n[t.start() for t in ts]\ndisplay(spark.sql('SELECT * FROM range(1000)'))\n[t.join() for t in ts]\nprint(sorted(set(map(str, seen))))")
        .await;
    assert_eq!(
        threads["stdout"], "['this query returns more than 50 rows; ag']\n",
        "{threads}"
    );
    let batches = s
        .run("sum(b.num_rows for b in df.toArrow(batch_size=2))")
        .await;
    assert_eq!(batches["text"], "3", "{batches}");

    // If SQLFrame cannot be installed alongside the user's packages, Python cells still
    // work and `spark` says why it is missing.
    let clash =
        Server::start("[python]\nenabled = true\nspark = true\npackages = ['sqlframe<4.13']").await;
    assert_eq!(clash.run("1 + 1").await["text"], "2");
    let why = clash.run("spark.table('x')").await;
    assert!(
        why["error"]
            .as_str()
            .is_some_and(|e| e.contains("could not be installed")),
        "{why}"
    );
}
