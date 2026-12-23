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
