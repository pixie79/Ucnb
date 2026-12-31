//! Job mode through the real binary: output, files and exit codes.

use std::process::{Command, Output};

fn ucnb(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("--local")
        // No user config or Databricks profile may leak into the test.
        .env_remove("UCNB_CONFIG")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn sql_prints_and_exit_codes_tell_the_truth() {
    let ok = ucnb(&[
        "sql",
        "SELECT 42 AS answer, getvariable('who') AS who",
        "--param",
        "who=mark",
    ]);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    let out = text(&ok.stdout);
    assert!(
        out.contains("| 42     | mark |") && out.contains("1 rows"),
        "{out}"
    );

    let broken = ucnb(&["sql", "SELEC nope"]);
    assert_eq!(broken.status.code(), Some(1));
    assert!(text(&broken.stderr).to_lowercase().contains("syntax"));

    // Read-only unless --write is given.
    let refused = ucnb(&["sql", "CREATE TABLE t(i INT)"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(text(&refused.stderr).contains("read-only"));
    assert!(
        ucnb(&[
            "--write",
            "sql",
            "CREATE TABLE t(i INT); SELECT count(*) FROM t"
        ])
        .status
        .success()
    );

    assert_eq!(ucnb(&["sql"]).status.code(), Some(1), "no SQL given");
    assert_eq!(
        ucnb(&["sql", "SELECT 1", "--param", "oops"]).status.code(),
        Some(1)
    );
}

#[test]
fn run_executes_a_notebook_and_writes_results() {
    let dir = tempfile::tempdir().unwrap();
    let nb = dir.path().join("report.ipynb");
    let cell = |src: &str| serde_json::json!({"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": src});
    let doc = serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
        cell("%sql\nSELECT i AS n FROM range(getvariable('rows')::BIGINT) t(i)"),
        cell("print('skipped')"),
    ]});
    std::fs::write(&nb, doc.to_string()).unwrap();
    let out_dir = dir.path().join("results");
    let run = ucnb(&[
        "run",
        nb.to_str().unwrap(),
        "--out-dir",
        out_dir.to_str().unwrap(),
        "--param",
        "rows=7",
    ]);
    assert!(run.status.success(), "{}", text(&run.stderr));
    assert!(text(&run.stderr).contains("ran 1 cells, skipped 1"));
    let check = ucnb(&[
        "sql",
        &format!(
            "SELECT count(*) AS n FROM '{}'",
            out_dir.join("cell-01.parquet").display()
        ),
    ]);
    assert!(
        text(&check.stdout).contains("| 7 |"),
        "{}",
        text(&check.stdout)
    );

    let missing = ucnb(&["run", "/nonexistent/x.ipynb"]);
    assert_eq!(missing.status.code(), Some(1));
}

/// Python cells in a job, with a real Python from `uv`. Skipped where `uv` is not installed; CI installs it.
#[test]
fn run_executes_python_cells_only_with_the_flag_and_the_config() {
    if Command::new("uv").arg("--version").output().is_err() {
        eprintln!("skipped: uv is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let nb = dir.path().join("nb.ipynb");
    let cell = |source: &str| serde_json::json!({"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null, "source": source});
    let doc = serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
        cell("%sql\nCREATE TABLE sales AS SELECT * FROM (VALUES ('north', 10), ('south', 7)) v(region, amount)"),
        cell("import ucnb\nt = ucnb.sql('SELECT * FROM sales ORDER BY region')\ntotal = sum(t.column('amount').to_pylist())\nprint('total', total)"),
        cell("t"),
    ]});
    std::fs::write(&nb, doc.to_string()).unwrap();
    let nb = nb.to_str().unwrap();
    let on = dir.path().join("on.toml");
    std::fs::write(&on, "[python]\nenabled = true\n").unwrap();
    let on = on.to_str().unwrap();

    // Without the flag Python is skipped; the flag without the config is refused.
    let skipped = ucnb(&["--write", "--config", on, "run", nb]);
    assert!(skipped.status.success(), "{}", text(&skipped.stderr));
    assert!(
        text(&skipped.stderr).contains("ran 1 cells, skipped 2"),
        "{}",
        text(&skipped.stderr)
    );
    let refused = ucnb(&["--write", "run", nb, "--python"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        text(&refused.stderr).contains("[python]"),
        "{}",
        text(&refused.stderr)
    );

    // A job stopped for time takes its Python with it, even one busy in a cell.
    // On Linux the cell is stuck in native code that never lets another Python thread
    // run, which only the system can end; elsewhere a plain loop, which Python's own
    // watcher ends.
    let busy_python = if cfg!(target_os = "linux") {
        "re.fullmatch(r'(a+)+', 'a' * 64 + '!')"
    } else {
        "while True:\n    time.sleep(0.1)"
    };
    let busy = dir.path().join("busy.ipynb");
    let mark = dir.path().join("pid");
    std::fs::write(&busy, serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
        // Stuck in native code that never lets another Python thread run: only the
        // system can end it (Linux), which is the case a watcher inside Python misses.
        cell(&format!("import os, re, time\nopen({:?}, 'w').write(str(os.getpid()))\n{busy_python}", mark.to_str().unwrap())),
    ]}).to_string()).unwrap();
    // Its output is not read: a Python that outlived the job would hold those pipes open
    // and hang this test where it should fail it.
    let stopped = Command::new(env!("CARGO_BIN_EXE_ucnb"))
        // Long enough for Python to start first, even on a slow Windows machine.
        .args(["--local", "--config", on, "--timeout", "20", "run"])
        .args([busy.to_str().unwrap(), "--python"])
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(stopped.code(), Some(124));
    let pid = std::fs::read_to_string(&mark).expect("the Python cell started");
    std::thread::sleep(std::time::Duration::from_secs(3));
    #[cfg(unix)]
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists() || !cfg!(target_os = "linux"),
        "Python {pid} outlived the job"
    );

    // With both, Python sees what the SQL cell made, through ucnb.sql().
    let ran = ucnb(&["--write", "--config", on, "run", nb, "--python"]);
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    let out = text(&ran.stdout);
    assert!(
        out.contains("total 17") && out.contains("| north  | 10     |") && out.contains("2 rows"),
        "{out}"
    );
    assert!(text(&ran.stderr).contains("ran 3 cells, skipped 0"));

    // A mixed notebook, both ways: SQL result into Python as _sqldf, a Python table back into SQL.
    let mixed = dir.path().join("mixed.ipynb");
    let doc = serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
        cell("%sql\nSELECT * FROM (VALUES ('north', 10), ('south', 7)) v(region, amount)"),
        cell("import pyarrow as pa, ucnb\nrows = _sqldf.to_pylist()\nucnb.table('doubled', pa.table({'region': [r['region'] for r in rows], 'amount': [r['amount'] * 2 for r in rows]}))"),
        cell("%sql\nSELECT region, amount FROM doubled ORDER BY amount DESC"),
    ]});
    std::fs::write(&mixed, doc.to_string()).unwrap();
    let both = ucnb(&["--config", on, "run", mixed.to_str().unwrap(), "--python"]);
    assert!(both.status.success(), "{}", text(&both.stderr));
    let out = text(&both.stdout);
    assert!(
        out.contains("| north  | 20     |") && out.contains("| south  | 14     |"),
        "{out}"
    );

    // The same with results going to files: _sqldf then comes from the SQL cell's file.
    let files = dir.path().join("files");
    let saved = ucnb(&[
        "--config",
        on,
        "run",
        mixed.to_str().unwrap(),
        "--python",
        "--out-dir",
        files.to_str().unwrap(),
    ]);
    assert!(saved.status.success(), "{}", text(&saved.stderr));
    let check = ucnb(&[
        "sql",
        &format!(
            "SELECT sum(amount) AS total FROM '{}'",
            files.join("cell-03.parquet").display()
        ),
    ]);
    assert!(
        text(&check.stdout).contains("34"),
        "{}",
        text(&check.stdout)
    );

    // A thread left in a long query does not keep the finished job alive.
    let left = dir.path().join("left.ipynb");
    let doc = serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [cell(
        "import threading, time, ucnb\nthreading.Thread(target=ucnb.sql, args=('SELECT count(*) FROM range(100000000000) t(i) WHERE i % 7 = 3',), daemon=True).start()\ntime.sleep(1)\nprint('done')"
    )]});
    std::fs::write(&left, doc.to_string()).unwrap();
    let began = std::time::Instant::now();
    let quick = ucnb(&["--config", on, "run", left.to_str().unwrap(), "--python"]);
    assert!(
        quick.status.success() && text(&quick.stdout).contains("done"),
        "{}",
        text(&quick.stderr)
    );
    assert!(
        began.elapsed() < std::time::Duration::from_secs(30),
        "the job waited for an abandoned query: {:?}",
        began.elapsed()
    );

    // A Python error fails the job with the cell's number.
    let bad = dir.path().join("bad.ipynb");
    let doc = serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [cell("1 / 0")]});
    std::fs::write(&bad, doc.to_string()).unwrap();
    let failed = ucnb(&["--config", on, "run", bad.to_str().unwrap(), "--python"]);
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        text(&failed.stderr).contains("cell 1 failed")
            && text(&failed.stderr).contains("ZeroDivisionError"),
        "{}",
        text(&failed.stderr)
    );
}

#[test]
fn a_job_says_how_it_ended_and_which_limit_it_hit() {
    let last_line = |out: &Output| -> serde_json::Value {
        let stderr = text(&out.stderr);
        serde_json::from_str(stderr.trim_end().lines().last().unwrap())
            .unwrap_or_else(|e| panic!("{e}: {stderr}"))
    };

    // Named with --job: one JSON line at the end of stderr.
    let ok = ucnb(&["--job", "daily", "sql", "SELECT 1"]);
    assert!(ok.status.success());
    let line = last_line(&ok);
    assert_eq!(
        (&line["ucnb_job"], &line["status"]),
        (&"daily".into(), &"ok".into())
    );
    assert!(line["seconds"].is_number() && line.get("message").is_none());
    // Not named: stderr stays as it was.
    assert!(!text(&ucnb(&["sql", "SELECT 1"]).stderr).contains("ucnb_job"));

    let failed = ucnb(&["--job", "daily", "sql", "SELECT nope"]);
    assert_eq!(failed.status.code(), Some(1));
    let line = last_line(&failed);
    assert_eq!(line["status"], "error");
    assert!(line["message"].as_str().unwrap().contains("nope"), "{line}");

    // Out of time: stopped by ucnb, with its own exit code.
    let started = std::time::Instant::now();
    let slow = ucnb(&[
        "--job",
        "slow",
        "--timeout",
        "1",
        "sql",
        "SELECT count(*) FROM range(100000000000) a, range(1000) b",
    ]);
    assert_eq!(slow.status.code(), Some(124), "{}", text(&slow.stderr));
    assert_eq!(last_line(&slow)["status"], "timeout");
    assert!(started.elapsed().as_secs() < 20);

    // Out of memory: DuckDB's own error under the limit, not a kill from outside.
    let big = ucnb(&[
        "--job",
        "big",
        "--memory-limit",
        "20MB",
        "sql",
        "SELECT list(i::VARCHAR || repeat('x', 200)) FROM range(2000000) t(i)",
    ]);
    assert_eq!(big.status.code(), Some(125), "{}", text(&big.stderr));
    assert_eq!(last_line(&big)["status"], "out_of_memory");
    // The same from a notebook cell, which adds its own words in front.
    let dir = tempfile::tempdir().unwrap();
    let nb = dir.path().join("big.ipynb");
    std::fs::write(
        &nb,
        serde_json::json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": [
        {"cell_type": "code", "metadata": {}, "outputs": [], "execution_count": null,
         "source": "%sql\nSELECT list(i::VARCHAR || repeat('x', 200)) FROM range(2000000) t(i)"}]})
        .to_string(),
    )
    .unwrap();
    let cell = ucnb(&[
        "--job",
        "big",
        "--memory-limit",
        "20MB",
        "run",
        nb.to_str().unwrap(),
    ]);
    assert_eq!(cell.status.code(), Some(125), "{}", text(&cell.stderr));
    let line = last_line(&cell);
    assert_eq!(line["status"], "out_of_memory");
    assert!(
        line["message"]
            .as_str()
            .unwrap()
            .starts_with("cell 1 failed"),
        "{line}"
    );
    // The words alone, in a file name say, are not a memory failure.
    let named = ucnb(&["--job", "x", "run", "Out of Memory Error.ipynb"]);
    assert_eq!(named.status.code(), Some(1), "{}", text(&named.stderr));
    assert_eq!(last_line(&named)["status"], "error");
    // The limit holds while ucnb is busy with something that never yields.
    let busy = ucnb(&[
        "--job",
        "busy",
        "--timeout",
        "1",
        "--param",
        "n=1",
        "sql",
        "SELECT count(*) FROM range(100000000000) a, range(1000) b; SELECT 1",
    ]);
    assert_eq!(busy.status.code(), Some(124), "{}", text(&busy.stderr));
    // Under a limit a query that fits still runs, spilling where it can.
    let fits = ucnb(&[
        "--memory-limit",
        "200MB",
        "sql",
        "SELECT count(*) FROM range(1000)",
    ]);
    assert!(fits.status.success(), "{}", text(&fits.stderr));
    let wrong = ucnb(&["--memory-limit", "lots", "sql", "SELECT 1"]);
    assert!(
        text(&wrong.stderr).contains("--memory-limit"),
        "{}",
        text(&wrong.stderr)
    );
}

#[test]
fn the_python_environment_can_be_built_ahead_of_time() {
    if Command::new("uv").arg("--version").output().is_err() {
        eprintln!("skipped: uv is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let pinned = dir.path().join("requirements.txt");
    std::fs::write(&pinned, "six==1.17.0\n").unwrap();
    let config = dir.path().join("c.toml");
    std::fs::write(
        &config,
        format!(
            "[python]\nenabled = true\nrequirements = {:?}\n",
            pinned.to_str().unwrap()
        ),
    )
    .unwrap();
    let env = dir.path().join("envs");
    let build = || {
        Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .args(["--config", config.to_str().unwrap(), "python-env"])
            .env("UCNB_PYTHON_ENV", &env)
            .output()
            .unwrap()
    };
    let built = build();
    assert!(built.status.success(), "{}", text(&built.stderr));
    // It prints the Python it made, under the folder it was told to use, with the
    // requirements file's package and pyarrow in it.
    let python = text(&built.stdout).trim().to_owned();
    assert!(python.starts_with(env.to_str().unwrap()), "{python}");
    let has = Command::new(&python)
        .args(["-c", "import six, pyarrow; print(six.__version__)"])
        .output()
        .unwrap();
    assert_eq!(text(&has.stdout).trim(), "1.17.0", "{}", text(&has.stderr));
    // Built once: the same request finds it; a changed file makes another.
    assert_eq!(text(&build().stdout).trim(), python);
    std::fs::write(&pinned, "six==1.16.0\n").unwrap();
    assert_ne!(text(&build().stdout).trim(), python);
    // A file that pulls in another is refused: a change there would go unseen.
    std::fs::write(&pinned, "-r more.txt\nsix\n").unwrap();
    let nested = build();
    assert!(!nested.status.success());
    assert!(
        text(&nested.stderr).contains("pulls in another file"),
        "{}",
        text(&nested.stderr)
    );
    // So is one that would be built from source, which wheels-only is there to prevent.
    std::fs::write(&pinned, "six\n-e /tmp/project\n").unwrap();
    assert!(text(&build().stderr).contains("editable install"));
}

#[test]
fn job_files_are_checked_before_anything_is_deployed() {
    let dir = tempfile::tempdir().unwrap();
    let put = |path: &str, text: &str| {
        let file = dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    put("notebooks/daily.ipynb", r#"{"nbformat": 4, "cells": []}"#);
    put(
        "jobs/trading/daily-stakes.yaml",
        "description: Stakes by sport for yesterday\nrun: notebooks/daily.ipynb\nout: /tmp/out\nschedule: \"15 6 * * *\"\ntimezone: Europe/London\nplatform: fargate\ntimeout: 3600\nmemory_mb: 8192\nimportance: critical\n",
    );
    let root = dir.path().to_str().unwrap();
    let good = ucnb(&["jobs", "check", "--root", root]);
    assert!(good.status.success(), "{}", text(&good.stderr));
    let out = text(&good.stdout);
    assert!(
        out.contains("trading/daily-stakes") && out.contains("critical"),
        "{out}"
    );
    assert!(text(&good.stderr).contains("1 job(s), no problems"));

    // One mistake in one file: said with the file's name, and the check fails.
    put(
        "jobs/risk/exposure.yaml",
        "sql: sql/exposure.sql\nschedule: \"0 * * * *\"\nplatform: lambda\ntimeout: 1200\nmemory_mb: 1024\nneeds: [trading/daily-stakes]\n",
    );
    let bad = ucnb(&["jobs", "check", "--root", root]);
    assert_eq!(bad.status.code(), Some(1));
    let said = text(&bad.stderr).replace('\\', "/");
    assert!(
        said.contains("jobs/risk/exposure.yaml: sql/exposure.sql does not exist"),
        "{said}"
    );
    assert!(
        said.contains("jobs/risk/exposure.yaml: timeout 1200 is more than Lambda allows"),
        "{said}"
    );
    assert!(said.contains("2 problem(s) in the job files"), "{said}");
    assert!(text(&bad.stdout).is_empty());
}
