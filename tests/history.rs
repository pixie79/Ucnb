//! Run history: a record for every named run, folded into one Parquet file per day.
use std::path::Path;
use std::process::{Command, Output};

fn ucnb(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("--local")
        .arg("--config")
        .arg(config)
        .env_remove("UCNB_CONFIG")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
        .env(
            "AWS_SECRET_ACCESS_KEY",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        )
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("AWS_PROFILE")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Every record file under `runs/`, read.
fn records(history: &Path) -> Vec<serde_json::Value> {
    let mut found = Vec::new();
    let Ok(dates) = std::fs::read_dir(history.join("runs")) else {
        return found;
    };
    for date in dates.flatten() {
        for file in std::fs::read_dir(date.path()).unwrap().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            assert!(name.ends_with(".json"), "{name}");
            found.push(serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap());
        }
    }
    found.sort_by_key(|r: &serde_json::Value| r["job"].as_str().unwrap().to_owned());
    found
}

/// Three runs that end three ways, and a run with no name.
fn three_runs(config: &Path) {
    let lineage = "CREATE TABLE src AS SELECT 1 AS i; \
                   CREATE TABLE memory.main.prices AS SELECT * FROM src; \
                   SELECT * FROM memory.main.prices";
    let ok = ucnb(
        config,
        &["--write", "--job", "trading/prices", "sql", lineage],
    );
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    let failed = ucnb(
        config,
        &["--job", "risk/exposure", "sql", "SELECT * FROM nowhere"],
    );
    assert_eq!(failed.status.code(), Some(1));
    let slow = "SELECT count(*) FROM range(100000000000) a, range(1000) b";
    let late = ucnb(
        config,
        &["--job", "risk/slow", "--timeout", "1", "sql", slow],
    );
    assert_eq!(late.status.code(), Some(124), "{}", text(&late.stderr));
    // Not a job anyone named: nothing to record.
    assert!(ucnb(config, &["sql", "SELECT 2"]).status.success());
}

#[test]
fn every_named_run_leaves_a_record_and_they_fold_into_a_table() {
    let dir = tempfile::tempdir().unwrap();
    let history = dir.path().join("history");
    let config = dir.path().join("config.toml");
    let url = history.to_string_lossy().replace('\\', "/");
    std::fs::write(&config, format!("[history]\nurl = \"{url}\"\n")).unwrap();

    three_runs(&config);
    let found = records(&history);
    let told: Vec<_> = found
        .iter()
        .map(|r| (r["job"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        told,
        [
            ("risk/exposure", "error"),
            ("risk/slow", "timeout"),
            ("trading/prices", "ok")
        ]
    );
    // From the text of the SQL each ran, a failed one included.
    assert_eq!(found[0]["reads"], serde_json::json!(["nowhere"]));
    assert_eq!(found[0]["writes"], serde_json::json!([]));
    assert_eq!(
        found[2]["reads"],
        serde_json::json!(["memory.main.prices", "src"])
    );
    assert_eq!(
        found[2]["writes"],
        serde_json::json!(["memory.main.prices", "src"])
    );
    assert!(
        found[0]["message"].as_str().unwrap().contains("nowhere"),
        "{}",
        found[0]
    );
    assert!(
        found[1]["message"]
            .as_str()
            .unwrap()
            .contains("1 second limit")
    );
    assert!(found[1]["seconds"].as_f64().unwrap() >= 1.0);
    assert!(found[2]["message"].is_null() && found[2]["version"].is_string());

    // Folded: one file for the day, and the records gone. One record is kept aside to
    // be put back, as if a fold had failed before removing it.
    let aside = std::fs::read_dir(history.join("runs"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let again = std::fs::read_dir(&aside).unwrap().flatten().next().unwrap();
    let (again_path, again_bytes) = (again.path(), std::fs::read(again.path()).unwrap());
    let folded = ucnb(&config, &["jobs", "fold"]);
    assert!(folded.status.success(), "{}", text(&folded.stderr));
    assert!(
        text(&folded.stderr).contains("3 run(s) folded into 1 day file(s)"),
        "{}",
        text(&folded.stderr)
    );
    assert!(records(&history).is_empty());
    // The date's folder, and the Parquet files in it.
    let date = std::fs::read_dir(history.join("days"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let files = || -> Vec<std::path::PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir(&date)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        found.sort();
        found
    };
    let first = files();
    assert!(
        first.len() == 1 && first[0].extension().unwrap() == "parquet",
        "{first:?}"
    );

    // More runs; the stray record again; and a second copy of the day's file, as two
    // folds at once can leave behind. The next fold makes one file of it all, taking
    // the new runs and counting none twice.
    std::fs::write(&again_path, again_bytes).unwrap();
    std::fs::copy(&first[0], date.join("00000000000000-twin.parquet")).unwrap();
    let more = ucnb(&config, &["--job", "trading/prices", "sql", "SELECT 3"]);
    assert!(more.status.success());
    assert!(ucnb(&config, &["jobs", "fold"]).status.success());
    assert!(records(&history).is_empty());
    let now = files();
    assert!(now.len() == 1 && !first.contains(&now[0]), "{now:?}");
    let day = &now[0];
    let table = format!(
        "SELECT job, status, count(*) AS runs, count(DISTINCT run) AS distinct_runs, min(ended >= started) AS in_order FROM read_parquet('{}') GROUP BY ALL ORDER BY job, status",
        day.to_string_lossy().replace('\\', "/")
    );
    let read = ucnb(&config, &["sql", &table]);
    assert!(read.status.success(), "{}", text(&read.stderr));
    // One line per job and status; cells with the padding taken out.
    let rows: Vec<String> = text(&read.stdout)
        .lines()
        .filter(|l| l.contains('/'))
        .map(|l| {
            l.split('|')
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    assert_eq!(
        rows,
        [
            "risk/exposure,error,1,1,true",
            "risk/slow,timeout,1,1,true",
            "trading/prices,ok,2,2,true"
        ],
        "{}",
        text(&read.stdout)
    );

    // What each run read and wrote is a list in the table.
    let lineage = format!(
        "SELECT list_sort(reads)::VARCHAR || ' > ' || list_sort(writes)::VARCHAR AS lineage FROM read_parquet('{}') WHERE job = 'trading/prices' AND len(writes) > 0",
        day.to_string_lossy().replace('\\', "/")
    );
    let read = ucnb(&config, &["sql", &lineage]);
    assert!(
        text(&read.stdout).contains("[memory.main.prices, src] > [memory.main.prices, src]"),
        "{}{}",
        text(&read.stdout),
        text(&read.stderr)
    );

    // Two files for the date and no new record (two folds at once, then quiet): the
    // next fold still makes them one. A file under runs/ that is no record is left
    // there, and said.
    std::fs::copy(day, date.join("00000000000000-twin.parquet")).unwrap();
    let stray = again_path.with_file_name("notes.json");
    std::fs::write(&stray, "not a record").unwrap();
    let tidied = ucnb(&config, &["jobs", "fold"]);
    assert!(tidied.status.success(), "{}", text(&tidied.stderr));
    assert!(
        text(&tidied.stderr).contains("0 run(s) folded into 1 day file(s)"),
        "{}",
        text(&tidied.stderr)
    );
    assert!(
        text(&tidied.stderr).contains("1 file(s) under runs/ are not run records"),
        "{}",
        text(&tidied.stderr)
    );
    assert_eq!(files().len(), 1);
    assert!(stray.exists());
    std::fs::remove_file(&stray).unwrap();

    // Nothing waiting: nothing to do, and no error.
    let idle = ucnb(&config, &["jobs", "fold"]);
    assert!(
        idle.status.success() && text(&idle.stderr).contains("0 run(s) folded into 0 day file(s)")
    );
    // A named run of another `jobs` command leaves its record too.
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join("jobs")).unwrap();
    let checked = ucnb(
        &config,
        &[
            "--job",
            "ci/check",
            "jobs",
            "check",
            "--root",
            root.to_str().unwrap(),
        ],
    );
    assert!(checked.status.success(), "{}", text(&checked.stderr));
    let found = records(&history);
    assert_eq!(
        (found.len(), found[0]["job"].as_str()),
        (1, Some("ci/check"))
    );

    // Records that cannot be read are an error, not an empty history.
    let broken = dir.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("runs"), "not a folder").unwrap();
    std::fs::write(
        &config,
        format!(
            "[history]\nurl = \"{}\"\n",
            broken.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    let unreadable = ucnb(&config, &["jobs", "fold"]);
    assert!(
        !unreadable.status.success() && text(&unreadable.stderr).contains("cannot read"),
        "{}",
        text(&unreadable.stderr)
    );

    // A folder that an address would tidy away is refused, not written to in one
    // place and looked for in another.
    std::fs::write(
        &config,
        "[history]\nurl = \"s3://bucket/prod/../history\"\nregion = \"eu-west-1\"\n",
    )
    .unwrap();
    let dotted = ucnb(&config, &["jobs", "fold"]);
    assert!(
        !dotted.status.success() && text(&dotted.stderr).contains("no . or .. step"),
        "{}",
        text(&dotted.stderr)
    );

    // Without [history] there is nowhere to fold.
    std::fs::write(&config, "").unwrap();
    let nowhere = ucnb(&config, &["jobs", "fold"]);
    assert!(!nowhere.status.success() && text(&nowhere.stderr).contains("needs [history]"));
}

/// The same in a bucket, against a stand-in for the S3 API.
#[tokio::test(flavor = "multi_thread")]
async fn records_and_folds_work_in_a_bucket() {
    use axum::extract::{Path as P, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    type Bucket = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;
    // On for the last part: reading is slow, and so is taking a run's record.
    static SLOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    async fn slow(millis: u64) {
        if SLOW.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
        }
    }
    fn signed(headers: &HeaderMap) -> Result<(), StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        match auth.contains("/eu-west-1/s3/aws4_request")
            && headers.contains_key("x-amz-content-sha256")
        {
            true => Ok(()),
            false => Err(StatusCode::FORBIDDEN),
        }
    }
    async fn list(
        State(b): State<Bucket>,
        h: HeaderMap,
        Query(q): Query<BTreeMap<String, String>>,
    ) -> Result<String, StatusCode> {
        signed(&h)?;
        let keys: Vec<String> = b
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(&q["prefix"]))
            .cloned()
            .collect();
        // Two to a page.
        let from: usize = q
            .get("continuation-token")
            .map_or(0, |t| t.parse().unwrap());
        let mut xml = String::from("<ListBucketResult>");
        for key in keys.iter().skip(from).take(2) {
            xml += &format!("<Contents><Key>{key}</Key></Contents>");
        }
        if from + 2 < keys.len() {
            xml += &format!(
                "<NextContinuationToken>{}</NextContinuationToken>",
                from + 2
            );
        }
        Ok(xml + "</ListBucketResult>")
    }
    async fn get(
        State(b): State<Bucket>,
        h: HeaderMap,
        P(key): P<String>,
    ) -> Result<Vec<u8>, StatusCode> {
        signed(&h)?;
        slow(700).await;
        b.lock()
            .unwrap()
            .get(&key)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)
    }
    async fn put(
        State(b): State<Bucket>,
        h: HeaderMap,
        P(key): P<String>,
        body: axum::body::Bytes,
    ) -> Result<(), StatusCode> {
        signed(&h)?;
        if key.contains("/runs/") {
            slow(3000).await;
        }
        b.lock().unwrap().insert(key, body.to_vec());
        Ok(())
    }
    async fn delete(
        State(b): State<Bucket>,
        h: HeaderMap,
        P(key): P<String>,
    ) -> Result<StatusCode, StatusCode> {
        signed(&h)?;
        b.lock().unwrap().remove(&key);
        Ok(StatusCode::NO_CONTENT)
    }
    let bucket: Bucket = Default::default();
    let s3 = axum::Router::new()
        .route("/runs-bucket", axum::routing::get(list))
        .route("/runs-bucket/", axum::routing::get(list))
        .route(
            "/runs-bucket/{*key}",
            axum::routing::get(get).put(put).delete(delete),
        )
        .with_state(bucket.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, s3).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[history]\nurl = \"s3://runs-bucket/prod/history\"\nregion = \"eu-west-1\"\nendpoint = \"http://127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    let cfg = config.clone();
    tokio::task::spawn_blocking(move || three_runs(&cfg))
        .await
        .unwrap();
    {
        let bucket = bucket.lock().unwrap();
        let keys: Vec<&String> = bucket.keys().collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(
            keys.iter()
                .all(|k| k.starts_with("prod/history/runs/20") && k.ends_with(".json")),
            "{keys:?}"
        );
        assert!(keys.iter().any(|k| k.contains("/risk.slow__")), "{keys:?}");
    }
    // A name ucnb never gives a file, whose `#` would make a request for it reach the
    // other object here instead: neither is read as a record or removed.
    {
        let mut bucket = bucket.lock().unwrap();
        let first = bucket.keys().next().unwrap();
        let date = first[..=first.rfind('/').unwrap()].to_owned();
        assert!(date.ends_with('/') && date.contains("/runs/20"), "{date}");
        bucket.insert(format!("{date}notes#.json"), b"{}".to_vec());
        bucket.insert(format!("{date}notes"), br#"{"run":"not/ours"}"#.to_vec());
    }
    let cfg = config.clone();
    let folded =
        tokio::task::spawn_blocking(move || ucnb(&cfg, &["--job", "fold-history", "jobs", "fold"]))
            .await
            .unwrap();
    assert!(folded.status.success(), "{}", text(&folded.stderr));
    assert!(text(&folded.stderr).contains("3 run(s) folded into 1 day file(s)"));
    assert!(
        text(&folded.stderr).contains("1 file(s) under runs/ are not run records"),
        "{}",
        text(&folded.stderr)
    );
    // The day's file, the fold's own record waiting for the next fold, and the two
    // that were not ucnb's.
    let shared = bucket;
    let early = "prod/history/runs/2020-01-01/";
    {
        let mut bucket = shared.lock().unwrap();
        let odd: Vec<String> = bucket
            .keys()
            .filter(|k| k.contains("/notes"))
            .cloned()
            .collect();
        assert_eq!(odd.len(), 2, "{odd:?}");
        assert_eq!(bucket[&odd[0]], br#"{"run":"not/ours"}"#);
        bucket.retain(|k, _| !k.contains("/notes"));
        let keys: Vec<&String> = bucket.keys().collect();
        assert_eq!(keys.len(), 2, "{keys:?}");
        assert!(
            keys[0].starts_with("prod/history/days/20")
                && keys[0].ends_with(".parquet")
                && keys[0].matches('/').count() == 4,
            "{keys:?}"
        );
        assert!(
            keys[1].contains("/runs/") && keys[1].contains("/fold-history__"),
            "{keys:?}"
        );
        assert_eq!(&bucket[keys[0]][..4], b"PAR1");

        // A fold that passes its time limit while reading stops there: while its own
        // record is being written it publishes no day file and removes no record.
        for n in 0..3 {
            let record = format!(r#"{{"run":"old/job@{n}","job":"old/job"}}"#);
            bucket.insert(format!("{early}{n}.json"), record.into_bytes());
        }
    }
    SLOW.store(true, std::sync::atomic::Ordering::SeqCst);
    let late = tokio::task::spawn_blocking(move || {
        ucnb(
            &config,
            &["--job", "fold-history", "--timeout", "1", "jobs", "fold"],
        )
    })
    .await
    .unwrap();
    assert_eq!(late.status.code(), Some(124), "{}", text(&late.stderr));
    let bucket = shared.lock().unwrap();
    let keys: Vec<&String> = bucket.keys().collect();
    assert_eq!(
        keys.iter().filter(|k| k.starts_with(early)).count(),
        3,
        "{keys:?}"
    );
    assert!(
        !keys.iter().any(|k| k.contains("/days/2020-01-01/")),
        "{keys:?}"
    );
}

/// A job past its time limit does no more work while its record is being written,
/// however long that takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_past_its_limit_stops_before_its_record_is_written() {
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    let made = dir.path().join("made");
    std::fs::create_dir(&made).unwrap();
    let count = {
        let made = made.clone();
        move || std::fs::read_dir(&made).unwrap().count()
    };
    // A store that is slow to take the record, and notes how far the job had got.
    let seen: Arc<Mutex<Option<usize>>> = Default::default();
    let (noted, counted) = (seen.clone(), count.clone());
    let s3 = axum::Router::new().fallback(move || {
        let (noted, counted) = (noted.clone(), counted.clone());
        async move {
            *noted.lock().unwrap() = Some(counted());
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, s3).await.unwrap() });
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[history]\nurl = \"s3://runs-bucket/h\"\nregion = \"eu-west-1\"\nendpoint = \"http://127.0.0.1:{port}\"\n"),
    )
    .unwrap();
    // Far more short statements than fit in the limit, each leaving a file.
    let sql: String = (0..5000)
        .map(|n| {
            format!(
                "COPY (SELECT sum(i) FROM range(3000000) t(i)) TO '{}/{n}.csv';",
                made.display().to_string().replace('\\', "/")
            )
        })
        .collect();
    let file = dir.path().join("many.sql");
    std::fs::write(&file, sql).unwrap();
    let late = tokio::task::spawn_blocking(move || {
        let file = file.to_str().unwrap();
        ucnb(
            &config,
            &[
                "--write",
                "--job",
                "risk/many",
                "--timeout",
                "1",
                "sql",
                "--file",
                file,
            ],
        )
    })
    .await
    .unwrap();
    assert_eq!(late.status.code(), Some(124), "{}", text(&late.stderr));
    let at_limit = seen.lock().unwrap().expect("the record was sent");
    // One statement may have been under way as the limit passed.
    assert!(
        count() <= at_limit + 1,
        "{at_limit} file(s) at the limit, {} at the end",
        count()
    );
}

/// A job that needs another waits for that job's record of the day, wherever it is:
/// still a record, or already folded into the day's file.
#[test]
fn a_job_waits_for_the_jobs_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let history = dir.path().join("history");
    std::fs::write(
        &config,
        format!(
            "[history]\nurl = {:?}\n",
            history.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    let report = |needs: &'static str, timeout: &'static str| {
        let config = config.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let args = [
                "--job",
                "risk/report",
                "--needs",
                needs,
                "--timeout",
                timeout,
            ];
            let run = ucnb(
                &config,
                &[&args[..], &["sql", "SELECT 42 AS answer"]].concat(),
            );
            (run, started.elapsed())
        })
    };
    let run = |job: &str, sql: &str| ucnb(&config, &["--job", job, "sql", sql]);

    // Nothing has run: the wait lasts until the limit, and says what was missing.
    let (alone, _) = report("trading/positions,risk/exposure", "3")
        .join()
        .unwrap();
    assert_eq!(alone.status.code(), Some(124), "{}", text(&alone.stderr));
    assert!(
        text(&alone.stderr).contains("still waiting for risk/exposure, trading/positions"),
        "{}",
        text(&alone.stderr)
    );
    assert!(!text(&alone.stdout).contains("42"));

    // One needed job is done and folded away; the other fails, then succeeds while
    // the report waits. A job with a name that only starts the same does not count.
    assert!(run("trading/positions", "SELECT 1").status.success());
    let folded = ucnb(&config, &["jobs", "fold"]);
    assert!(folded.status.success(), "{}", text(&folded.stderr));
    assert!(run("risk/exposure-old", "SELECT 1").status.success());
    assert!(
        !run("risk/exposure", "SELECT * FROM nowhere")
            .status
            .success()
    );
    let waiting = report("trading/positions,risk/exposure", "120");
    std::thread::sleep(std::time::Duration::from_secs(8));
    assert!(!waiting.is_finished(), "it did not wait for risk/exposure");
    assert!(run("risk/exposure", "SELECT 1").status.success());
    let (done, took) = waiting.join().unwrap();
    assert!(done.status.success(), "{}", text(&done.stderr));
    assert!(text(&done.stdout).contains("42"));
    assert!(took.as_secs() >= 8, "{took:?}");

    // A record still waiting whose run began before the folded one, with a reason
    // over several lines; and a file that is nobody's record, beside them.
    let today = std::fs::read_dir(history.join("runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let date = today.file_name().unwrap().to_str().unwrap().to_owned();
    std::fs::write(
        today.join("early.job__000001-aaaaaaaa.json"),
        serde_json::json!({"job": "early/job", "run": "early/job@1", "status": "error",
            "message": "first line\n\tsecond line", "started": format!("{date}T00:00:01Z")})
        .to_string(),
    )
    .unwrap();
    std::fs::write(today.join("notes#.json"), "{}").unwrap();
    std::fs::create_dir(today.join("notes#")).unwrap();
    std::fs::write(today.join("notes#").join("deep.json"), "{}").unwrap();

    // The day's runs, wherever they are kept, each once and in order; then the rest.
    let status = ucnb(
        &config,
        &["jobs", "status", "--root", dir.path().to_str().unwrap()],
    );
    assert!(status.status.success(), "{}", text(&status.stderr));
    let shown = text(&status.stdout);
    let lines: Vec<&str> = shown.lines().collect();
    assert!(
        lines[0].starts_with("job") && lines[0].contains("peak MB"),
        "{shown}"
    );
    let of = |job: &str, status: &str| {
        let found = lines
            .iter()
            .filter(|l| l.starts_with(&format!("{job} ")) && l.contains(status));
        found.count()
    };
    assert!(
        lines[1].starts_with("early/job") && lines[1].ends_with("first line second line"),
        "{shown}"
    );
    assert_eq!(of("trading/positions", " ok "), 1, "{shown}");
    assert_eq!(
        (of("risk/exposure", " error "), of("risk/exposure", " ok ")),
        (1, 1),
        "{shown}"
    );
    assert_eq!(
        (of("risk/report", " timeout "), of("risk/report", " ok ")),
        (1, 1),
        "{shown}"
    );
    assert!(shown.contains("nowhere"), "{shown}");
    let failed = ucnb(&config, &["jobs", "status", "--failed"]);
    let failed = text(&failed.stdout);
    assert!(
        failed.contains("timeout") && failed.contains("error") && !failed.contains(" ok "),
        "{failed}"
    );
    // A day nothing ran: every job in the files is listed as not run, unless only
    // failures were asked for.
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/jobs-repo");
    let idle = ucnb(
        &config,
        &["jobs", "status", "--root", root, "--date", "2020-01-01"],
    );
    let idle = text(&idle.stdout);
    for job in ["trading/positions", "risk/exposure", "risk/report"] {
        assert!(
            idle.lines()
                .any(|l| l.starts_with(job) && l.contains("missed") && l.contains("06:")),
            "{idle}"
        );
    }
    let quiet = ucnb(
        &config,
        &[
            "jobs",
            "status",
            "--root",
            root,
            "--date",
            "2020-01-01",
            "--failed",
        ],
    );
    // A run that never happened is a failure; one to come, or not due, is not.
    assert_eq!(text(&quiet.stdout).matches("missed").count(), 3);
    for (date, status) in [("2099-01-01", "scheduled"), ("2020-01-04", "not due")] {
        for failed in [false, true] {
            let mut args = vec!["jobs", "status", "--root", root, "--date", date];
            args.extend(failed.then_some("--failed"));
            let shown = text(&ucnb(&config, &args).stdout);
            assert_eq!(
                shown.matches(status).count(),
                if failed { 0 } else { 3 },
                "{shown}"
            );
        }
    }
    let other = ucnb(&config, &["jobs", "status", "--date", "2020-01-01"]);
    assert_eq!(
        text(&other.stdout).lines().count(),
        1,
        "{}",
        text(&other.stdout)
    );
    for bad in [
        "yesterday",
        "2026-02-30",
        "2026-13-01",
        "----------",
        "2026-1-01",
    ] {
        let bad = ucnb(&config, &["jobs", "status", &format!("--date={bad}")]);
        assert!(
            text(&bad.stderr).contains("is not a date"),
            "{}",
            text(&bad.stderr)
        );
    }
    let leap = ucnb(&config, &["jobs", "status", "--date", "2028-02-29"]);
    assert!(leap.status.success(), "{}", text(&leap.stderr));
    // A job file that cannot be read is said, not passed over; the limit is taken.
    let broken = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(broken.path().join("jobs/risk")).unwrap();
    std::fs::write(broken.path().join("jobs/risk/bad.yaml"), "schedule: [").unwrap();
    let said = ucnb(
        &config,
        &[
            "--memory-limit",
            "1GB",
            "jobs",
            "status",
            "--root",
            broken.path().to_str().unwrap(),
        ],
    );
    assert!(said.status.success(), "{}", text(&said.stderr));
    assert!(
        text(&said.stderr).contains("bad.yaml"),
        "{}",
        text(&said.stderr)
    );

    // A named `jobs` command waits too, and says so when it cannot.
    let fold = ucnb(
        &config,
        &[
            "--job",
            "admin/fold",
            "--needs",
            "nobody/ran",
            "--timeout",
            "3",
            "jobs",
            "fold",
        ],
    );
    assert_eq!(fold.status.code(), Some(124), "{}", text(&fold.stderr));
    assert!(text(&fold.stderr).contains("still waiting for nobody/ran"));

    // Without a name or a place for records there is nothing to wait on.
    let nameless = ucnb(&config, &["--needs", "risk/exposure", "sql", "SELECT 1"]);
    assert!(text(&nameless.stderr).contains("--needs waits on run records"));
}
