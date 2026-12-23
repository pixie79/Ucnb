//! Job mode: run SQL or a notebook from the command line, with no server.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use arrow::util::pretty::pretty_format_batches;

use crate::engine::Engine;
use crate::ipynb::{self, Cell, Kind};
use crate::sql::{self, BuildSpec};

/// Run `text`. With `out`, the whole result goes to that file; otherwise a
/// table (capped at `max_rows`) is written to `w`.
pub fn run_sql(
    engine: &Engine,
    text: &str,
    read_only: bool,
    out: Option<&Path>,
    w: &mut impl Write,
) -> Result<()> {
    if let Some(path) = out {
        engine.export(text, read_only, path)?;
        return Ok(());
    }
    let result = engine.run(text, read_only, None)?;
    writeln!(w, "{}", pretty_format_batches(&result.batches)?)?;
    let cap = if result.truncated {
        " (more rows exist; use --out for all of them)"
    } else {
        ""
    };
    writeln!(w, "{} rows{cap}", result.num_rows())?;
    Ok(())
}

#[derive(Debug, PartialEq)]
pub struct Summary {
    pub ran: usize,
    /// Text cells, Python and other non-SQL cells, and Genie cells.
    pub skipped: usize,
}

/// The SQL a cell would run, and whether it must be read-only regardless.
fn cell_sql(cell: &Cell) -> Result<Option<(String, bool)>> {
    let mode = cell.ucnb["mode"].as_str().unwrap_or("sql");
    // A Genie cell's SQL is Databricks dialect and its cache dies with the UI.
    if cell.kind != Kind::Sql || mode == "genie" {
        return Ok(None);
    }
    let text = match (mode, cell.source.trim()) {
        ("build", "") => sql::build_sql(&serde_json::from_value::<BuildSpec>(
            cell.ucnb["build"].clone(),
        )?)?,
        (_, "") => return Ok(None),
        (_, source) => source.to_owned(),
    };
    Ok(Some((text, mode != "sql")))
}

/// Run a notebook's SQL cells in order, stopping at the first failure.
/// With `out_dir`, each cell's result is saved as `cell-NN.parquet`.
pub fn run_notebook(
    engine: &Engine,
    notebook: &Path,
    read_only: bool,
    out_dir: Option<&Path>,
    w: &mut impl Write,
) -> Result<Summary> {
    let bytes =
        std::fs::read(notebook).with_context(|| format!("cannot read {}", notebook.display()))?;
    let nb = ipynb::from_ipynb(serde_json::from_slice(&bytes).context("not a notebook file")?)?;
    if let Some(dir) = out_dir {
        std::fs::create_dir_all(dir)?;
    }
    let mut summary = Summary { ran: 0, skipped: 0 };
    for (i, cell) in nb.cells.iter().enumerate() {
        let n = i + 1;
        let mut step = || -> Result<bool> {
            let Some((text, locked)) = cell_sql(cell)? else {
                return Ok(false);
            };
            let out = out_dir.map(|d| d.join(format!("cell-{n:02}.parquet")));
            if out.is_none() {
                writeln!(w, "-- cell {n}")?;
            }
            run_sql(engine, &text, read_only || locked, out.as_deref(), w)?;
            Ok(true)
        };
        match step().map_err(|e| anyhow!("cell {n} failed: {e:#}"))? {
            true => summary.ran += 1,
            false => summary.skipped += 1,
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn notebook(dir: &Path, cells: serde_json::Value) -> std::path::PathBuf {
        let path = dir.join("nb.ipynb");
        let doc = json!({"nbformat": 4, "nbformat_minor": 5, "metadata": {}, "cells": cells});
        std::fs::write(&path, doc.to_string()).unwrap();
        path
    }

    fn code(source: &str, ucnb: serde_json::Value) -> serde_json::Value {
        json!({"cell_type": "code", "metadata": {"ucnb": ucnb}, "outputs": [], "execution_count": null, "source": source})
    }

    #[test]
    fn sql_prints_a_table_or_writes_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(2).unwrap();
        let mut out = Vec::new();
        run_sql(&e, "SELECT i AS n FROM range(5) t(i)", true, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("| n |") && text.contains("2 rows (more rows exist"),
            "{text}"
        );

        let file = dir.path().join("all.csv");
        let mut out = Vec::new();
        run_sql(
            &e,
            "SELECT i AS n FROM range(5) t(i)",
            true,
            Some(&file),
            &mut out,
        )
        .unwrap();
        assert!(out.is_empty());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "n\n0\n1\n2\n3\n4\n");
    }

    #[test]
    fn notebook_runs_in_order_and_skips_what_it_cannot_run() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(100).unwrap();
        e.set_var("min_amount", "6").unwrap();
        let nb = notebook(
            dir.path(),
            json!([
                {"cell_type": "markdown", "metadata": {}, "source": "# Daily"},
                code("%sql\nCREATE TABLE orders AS SELECT * FROM (VALUES ('north', 10), ('north', 5), ('south', 7)) v(region, amount)", json!({})),
                code("print('python')", json!({})),
                code("%sql\n", json!({"mode": "build", "build": {"table": {"catalog": "memory", "schema": "main", "table": "orders"},
                    "dimensions": ["region"], "measures": [{"agg": "sum", "column": "amount"}]}})),
                code("%sql\nSELECT count(*) AS big FROM orders WHERE amount >= getvariable('min_amount')::INT", json!({"mode": "sql"})),
                code("%sql\nSELECT 1", json!({"mode": "genie"})),
            ]),
        );
        let out_dir = dir.path().join("out");
        let mut out = Vec::new();
        let summary = run_notebook(&e, &nb, false, Some(&out_dir), &mut out).unwrap();
        assert_eq!(summary, Summary { ran: 3, skipped: 3 });
        let read = |f: &str| {
            let r = e
                .run(&format!("FROM '{}'", out_dir.join(f).display()), true, None)
                .unwrap();
            crate::engine::text_rows(&r.batches).unwrap()
        };
        assert!(
            !out_dir.join("cell-02.parquet").exists(),
            "a CREATE has nothing to save"
        );
        // (Parquet has no 128-bit integer, so DuckDB stores a sum of INTs as DOUBLE.)
        assert_eq!(
            read("cell-04.parquet")[0],
            [Some("north".to_owned()), Some("15.0".to_owned())]
        );
        assert_eq!(read("cell-05.parquet"), [[Some("2".to_owned())]]);

        // Without an output folder, results are printed under cell headings.
        let mut out = Vec::new();
        let nb2 = notebook(
            dir.path(),
            json!([code("%sql\nSELECT 42 AS answer", json!({}))]),
        );
        run_notebook(&e, &nb2, true, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("-- cell 1") && text.contains("42"), "{text}");
    }

    #[test]
    fn notebook_stops_at_the_first_failure_and_respects_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(100).unwrap();
        let nb = notebook(
            dir.path(),
            json!([
                code("%sql\nSELECT 1", json!({})),
                code("%sql\nSELEC broken", json!({})),
                code("%sql\nCREATE TABLE never(i INT)", json!({})),
            ]),
        );
        let err = run_notebook(&e, &nb, false, None, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("cell 2 failed:"), "{err}");
        assert!(
            e.tables("memory", "main").unwrap().is_empty(),
            "cell 3 must not run"
        );

        let writes = notebook(
            dir.path(),
            json!([code("%sql\nCREATE TABLE t(i INT)", json!({}))]),
        );
        let err = run_notebook(&e, &writes, true, None, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(err.contains("read-only"), "{err}");
        // A Build cell stays read-only even when the job allows writes.
        let sneaky = notebook(
            dir.path(),
            json!([code(
                "%sql\nCREATE TABLE t(i INT)",
                json!({"mode": "build"})
            )]),
        );
        assert!(run_notebook(&e, &sneaky, false, None, &mut Vec::new()).is_err());
    }
}
