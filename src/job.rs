//! Job mode: run SQL or a notebook from the command line, with no server.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use arrow::util::pretty::pretty_format_batches;

use crate::engine::Engine;
use crate::ipynb::{self, Cell, Kind};
use crate::python::Reply;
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
    /// Text cells, Genie cells, other languages, and Python unless it was asked for.
    pub skipped: usize,
}

/// Runs one Python cell's source, given the last SQL cell's text (for
/// `_sqldf`); present only when the job was started with `--python`.
pub type Python<'a> = &'a mut dyn FnMut(&str, Option<&str>) -> Result<Reply>;

/// Show what a Python cell produced; its failure is the cell's failure.
/// A table result is printed, or saved as `cell-NN.arrow` with `out_dir`.
fn finish_python(reply: Reply, n: usize, out_dir: Option<&Path>, w: &mut impl Write) -> Result<()> {
    writeln!(w, "-- cell {n}")?;
    write!(w, "{}", reply.stdout)?;
    if let Some(error) = reply.error {
        return Err(anyhow!("{error}"));
    }
    if let Some(text) = reply.text {
        writeln!(w, "{text}")?;
    }
    let Some(arrow) = reply.arrow else {
        return Ok(());
    };
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(arrow)?;
    match out_dir {
        // A file that is quietly short would make every later sum wrong.
        Some(_) if reply.truncated => Err(anyhow!(
            "the table has more rows than max_rows, so it was not saved; write it to a file in Python, or raise max_rows in the config"
        )),
        Some(dir) => Ok(std::fs::write(
            dir.join(format!("cell-{n:02}.arrow")),
            bytes,
        )?),
        None => {
            let batches = arrow::ipc::reader::StreamReader::try_new(bytes.as_slice(), None)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            writeln!(w, "{}", pretty_format_batches(&batches)?)?;
            let cap = if reply.truncated {
                " (more rows exist)"
            } else {
                ""
            };
            writeln!(
                w,
                "{} rows{cap}",
                batches.iter().map(|b| b.num_rows()).sum::<usize>()
            )?;
            Ok(())
        }
    }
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

/// Run a notebook's SQL cells (and, with `python`, its Python cells) in
/// order, stopping at the first failure. With `out_dir`, each SQL cell's
/// result is saved as `cell-NN.parquet`.
pub fn run_notebook(
    engine: &Engine,
    notebook: &Path,
    read_only: bool,
    out_dir: Option<&Path>,
    mut python: Option<Python>,
    w: &mut impl Write,
) -> Result<Summary> {
    let bytes =
        std::fs::read(notebook).with_context(|| format!("cannot read {}", notebook.display()))?;
    let nb = ipynb::from_ipynb(serde_json::from_slice(&bytes).context("not a notebook file")?)?;
    if let Some(dir) = out_dir {
        std::fs::create_dir_all(dir)?;
    }
    let mut summary = Summary { ran: 0, skipped: 0 };
    let mut last_sql: Option<String> = None;
    for (i, cell) in nb.cells.iter().enumerate() {
        let n = i + 1;
        let mut step = || -> Result<bool> {
            if let (Kind::Python, Some(run)) = (&cell.kind, python.as_mut()) {
                if cell.source.trim().is_empty() {
                    return Ok(false);
                }
                finish_python(run(&cell.source, last_sql.as_deref())?, n, out_dir, w)?;
                return Ok(true);
            }
            let Some((text, locked)) = cell_sql(cell)? else {
                return Ok(false);
            };
            let out = out_dir.map(|d| d.join(format!("cell-{n:02}.parquet")));
            if out.is_none() {
                writeln!(w, "-- cell {n}")?;
            }
            run_sql(engine, &text, read_only || locked, out.as_deref(), w)?;
            last_sql = Some(text);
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
        let summary = run_notebook(&e, &nb, false, Some(&out_dir), None, &mut out).unwrap();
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
        run_notebook(&e, &nb2, true, None, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("-- cell 1") && text.contains("42"), "{text}");
    }

    #[test]
    fn python_cells_run_only_when_asked_and_their_failure_stops_the_job() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(100).unwrap();
        // A SQL notebook, so Python cells carry the magic.
        let nb = dir.path().join("nb.ipynb");
        let doc = json!({"nbformat": 4, "nbformat_minor": 5,
            "metadata": {"application/vnd.databricks.v1+notebook": {"language": "sql"}},
            "cells": [code("%sql\nSELECT 1 AS one", json!({})), code("%python\nmake_table()", json!({})), code("%python\nboom()", json!({})), code("%sql\nSELECT 2", json!({}))]});
        std::fs::write(&nb, doc.to_string()).unwrap();

        // Not asked for: skipped, as before.
        let s = run_notebook(&e, &nb, true, None, None, &mut Vec::new()).unwrap();
        assert_eq!(s, Summary { ran: 2, skipped: 2 });

        let table = e
            .run("SELECT 7 AS n", true, None)
            .unwrap()
            .to_ipc()
            .unwrap();
        let table = base64::engine::general_purpose::STANDARD.encode(table);
        let mut seen = Vec::new();
        let mut fake = |source: &str, last_sql: Option<&str>| {
            seen.push(format!("{source} after {}", last_sql.unwrap_or("-")));
            let failed = source.contains("boom");
            Ok(Reply {
                stdout: "printed\n".into(),
                error: failed.then(|| "NameError: boom".into()),
                text: None,
                arrow: (!failed).then(|| table.clone()),
                truncated: false,
            })
        };
        let mut out = Vec::new();
        let err = run_notebook(&e, &nb, true, None, Some(&mut fake), &mut out)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "cell 3 failed: NameError: boom");
        assert_eq!(
            seen,
            [
                "make_table() after SELECT 1 AS one",
                "boom() after SELECT 1 AS one"
            ],
            "the magic is not sent, and cell 4 never ran"
        );
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("-- cell 2\nprinted\n")
                && text.contains("| 7 |")
                && text.contains("1 rows"),
            "{text}"
        );

        // With an output folder the table is saved as Arrow, and never a cut-off one.
        let out_dir = dir.path().join("out");
        let mut ok = |_: &str, _: Option<&str>| {
            Ok(Reply {
                stdout: String::new(),
                error: None,
                text: None,
                arrow: Some(table.clone()),
                truncated: false,
            })
        };
        let one = notebook(dir.path(), json!([code("t", json!({}))]));
        run_notebook(
            &e,
            &one,
            true,
            Some(&out_dir),
            Some(&mut ok),
            &mut Vec::new(),
        )
        .unwrap();
        assert!(out_dir.join("cell-01.arrow").metadata().unwrap().len() > 0);
        let mut cut = |_: &str, _: Option<&str>| {
            Ok(Reply {
                stdout: String::new(),
                error: None,
                text: None,
                arrow: Some(table.clone()),
                truncated: true,
            })
        };
        let err = run_notebook(
            &e,
            &one,
            true,
            Some(&out_dir),
            Some(&mut cut),
            &mut Vec::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not saved"), "{err}");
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
        let err = run_notebook(&e, &nb, false, None, None, &mut Vec::new())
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
        let err = run_notebook(&e, &writes, true, None, None, &mut Vec::new())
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
        assert!(run_notebook(&e, &sneaky, false, None, None, &mut Vec::new()).is_err());
    }
}
