//! Jupyter `.ipynb` (nbformat 4) in and out.
//!
//! SQL cells are stored as code cells starting with `%sql`, which is how
//! Databricks runs SQL in an `.ipynb`. Anything this app does not
//! understand (other cells, metadata, outputs) is carried through untouched.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::sql::BuildSpec;

const MAGIC: &str = "%sql";
const PY_MAGIC: &str = "%python";
const MAX_PROMPT: usize = 4000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Sql,
    Markdown,
    /// Python: runnable when Python cells are switched on.
    Python,
    /// Scala, R, shell, raw... shown read-only and preserved.
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cell {
    pub kind: Kind,
    pub source: String,
    /// This app's own cell settings; see [`Meta`].
    #[serde(default)]
    pub ucnb: Value,
    /// The cell as it was read, for lossless write-back.
    #[serde(default)]
    pub raw: Value,
    /// The cell's last result, when the notebook keeps results; see [`sanitize_output`].
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub output: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notebook {
    pub cells: Vec<Cell>,
    /// The notebook as it was read, minus its cells.
    #[serde(default)]
    pub raw: Value,
    /// Write each cell's `output` into the file. Off by default: results are data.
    #[serde(default)]
    pub keep_outputs: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Sql,
    Build,
    Ask,
    Genie,
}

/// What a Genie cell remembers about its last answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenieMeta {
    space: String,
    question: String,
    /// Local table holding the cached answer.
    table: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    conversation_id: Option<String>,
    /// With `conversation_id`, identifies the SQL to run again on refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attachment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetched_at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mark {
    Bar,
    Line,
    Area,
    Point,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChartAgg {
    None,
    Sum,
    Mean,
    Min,
    Max,
    Count,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chart {
    mark: Mark,
    x: String,
    y: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agg: Option<ChartAgg>,
}

/// Cell settings are untrusted when they come from a file, so each field
/// is parsed into a closed type and anything that does not fit is dropped.
pub fn sanitize_meta(v: &Value) -> Value {
    let mut out = Map::new();
    if let Ok(m) = Mode::deserialize(&v["mode"]) {
        out.insert("mode".into(), json!(m));
    }
    if let Some(p) = v["prompt"].as_str() {
        out.insert(
            "prompt".into(),
            json!(p.chars().take(MAX_PROMPT).collect::<String>()),
        );
    }
    if let Ok(b) = BuildSpec::deserialize(&v["build"]) {
        out.insert("build".into(), json!(b));
    }
    if let Ok(tables) = Vec::<crate::sql::TableRef>::deserialize(&v["tables"]) {
        out.insert("tables".into(), json!(tables));
    }
    if let Ok(g) = GenieMeta::deserialize(&v["genie"])
        && crate::sql::is_genie_table(&g.table)
        && [&g.space, &g.question]
            .into_iter()
            .chain(&g.conversation_id)
            .chain(&g.note)
            .chain(&g.fetched_at)
            .all(|s| s.len() <= MAX_PROMPT)
        // These three go into a URL path when the answer is refreshed.
        && [&g.conversation_id, &g.message_id, &g.attachment_id]
            .into_iter()
            .flatten()
            .all(|i| crate::dbx::id(&json!(i), "id").is_ok())
    {
        out.insert("genie".into(), json!(g));
    }
    if let Ok(c) = Chart::deserialize(&v["chart"]) {
        out.insert("chart".into(), json!(c));
    }
    Value::Object(out)
}

/// Where a kept result lives in a cell's outputs. Other tools show the plain text beside it.
const RESULT_MIME: &str = "application/vnd.ucnb.result+json";
const MAX_OUT_ROWS: usize = 200;
const MAX_OUT_COLS: usize = 200;
const MAX_OUT_VALUE: usize = 2000;
const MAX_OUT_TEXT: usize = 20_000;

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// A kept result is untrusted when it comes from a file, and large when it comes from the
/// browser: only plain values in a closed shape survive, up to fixed limits. `Null` if
/// nothing does.
pub fn sanitize_output(v: &Value) -> Value {
    let mut out = Map::new();
    let columns: Option<Vec<Value>> = v["columns"].as_array().and_then(|cols| {
        cols.iter()
            .map(|c| {
                let (name, ty, kind) = (
                    c["name"].as_str()?,
                    c["type"].as_str()?,
                    c["kind"].as_str()?,
                );
                ["number", "string", "temporal", "boolean"]
                    .contains(&kind)
                    .then(|| json!({"name": cut(name, 200), "type": cut(ty, 100), "kind": kind}))
            })
            .collect()
    });
    if let Some(columns) = columns.filter(|c| !c.is_empty() && c.len() <= MAX_OUT_COLS) {
        let all = v["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
        let rows: Vec<Value> = all
            .iter()
            .filter_map(Value::as_array)
            .filter(|r| r.len() == columns.len())
            .take(MAX_OUT_ROWS)
            .map(|r| {
                r.iter()
                    .map(|cell| match cell {
                        Value::Null | Value::Bool(_) | Value::Number(_) => cell.clone(),
                        Value::String(s) => json!(cut(s, MAX_OUT_VALUE)),
                        other => json!(cut(&other.to_string(), MAX_OUT_VALUE)),
                    })
                    .collect()
            })
            .collect();
        // How many rows the result had, so a reader knows what the file left out.
        let total = v["total"].as_u64().unwrap_or(0).max(all.len() as u64);
        out.insert("total".into(), json!(total));
        out.insert(
            "truncated".into(),
            json!(v["truncated"].as_bool().unwrap_or(false)),
        );
        out.insert("columns".into(), json!(columns));
        out.insert("rows".into(), json!(rows));
    }
    if let Some(text) = v["text"].as_str().filter(|t| !t.is_empty()) {
        out.insert("text".into(), json!(cut(text, MAX_OUT_TEXT)));
    }
    if out.is_empty() {
        Value::Null
    } else {
        Value::Object(out)
    }
}

/// A kept result as tab-separated text, for tools that do not know ucnb's own form.
fn plain(output: &Value) -> String {
    let mut text = output["text"].as_str().unwrap_or_default().to_owned();
    let line = |cells: Vec<String>| cells.join("\t") + "\n";
    if let Some(columns) = output["columns"].as_array() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text += &line(
            columns
                .iter()
                .map(|c| c["name"].as_str().unwrap_or_default().to_owned())
                .collect(),
        );
        for row in output["rows"].as_array().into_iter().flatten() {
            text += &line(
                row.as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect(),
            );
        }
    }
    text
}

fn kept_output(raw: &Value) -> Value {
    raw["outputs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| sanitize_output(&o["data"][RESULT_MIME]))
        .find(|o| !o.is_null())
        .unwrap_or(Value::Null)
}

fn source_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

fn source_lines(s: &str) -> Value {
    json!(s.split_inclusive('\n').collect::<Vec<_>>())
}

/// Whether a bare code cell in this notebook is Python. Databricks records
/// the notebook's default language; Jupyter the kernel's.
fn is_python_notebook(doc: &Value) -> bool {
    let language = doc["metadata"]["application/vnd.databricks.v1+notebook"]["language"]
        .as_str()
        .or_else(|| doc["metadata"]["language_info"]["name"].as_str())
        .or_else(|| doc["metadata"]["kernelspec"]["language"].as_str());
    language.is_none_or(|l| l.eq_ignore_ascii_case("python"))
}

/// The body of a cell that starts with `magic` (`%sql`, `%python`), or
/// `None` if it does not.
fn strip_magic<'a>(src: &'a str, magic: &str) -> Option<&'a str> {
    let rest = src.trim_start().strip_prefix(magic)?;
    match rest.chars().next() {
        None => Some(""),
        Some(c) if c.is_whitespace() => Some(
            rest.trim_start_matches([' ', '\t'])
                .trim_start_matches(['\r', '\n']),
        ),
        Some(_) => None,
    }
}

pub fn from_ipynb(mut doc: Value) -> Result<Notebook> {
    if doc["nbformat"].as_u64() != Some(4) {
        bail!("only nbformat 4 notebooks are supported");
    }
    let Some(Value::Array(cells)) = doc.as_object_mut().and_then(|d| d.remove("cells")) else {
        bail!("notebook has no cells array");
    };
    let python_notebook = is_python_notebook(&doc);
    let cells: Vec<Cell> = cells
        .into_iter()
        .map(|raw| {
            let src = source_text(&raw["source"]);
            let (kind, source) = match raw["cell_type"].as_str() {
                Some("markdown") => (Kind::Markdown, src),
                Some("code") => match (strip_magic(&src, MAGIC), strip_magic(&src, PY_MAGIC)) {
                    (Some(sql), _) => (Kind::Sql, sql.to_owned()),
                    (_, Some(py)) => (Kind::Python, py.to_owned()),
                    // No magic: the notebook's own language. Another magic (%scala, %sh) is not ours.
                    _ if python_notebook && !src.trim_start().starts_with('%') => {
                        (Kind::Python, src)
                    }
                    _ => (Kind::Other, src),
                },
                _ => (Kind::Other, src),
            };
            Cell {
                kind,
                source,
                ucnb: sanitize_meta(&raw["metadata"]["ucnb"]),
                output: kept_output(&raw),
                raw,
            }
        })
        .collect();
    Ok(Notebook {
        // A notebook that came with results goes on keeping them.
        keep_outputs: cells.iter().any(|c| !c.output.is_null()),
        cells,
        raw: doc,
    })
}

pub fn to_ipynb(nb: &Notebook) -> Value {
    let mut doc = match &nb.raw {
        Value::Object(_) => nb.raw.clone(),
        _ => json!({
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": {
                "kernelspec": {"display_name": "Python 3", "language": "python", "name": "python3"},
                "language_info": {"name": "python"}
            }
        }),
    };
    let python_notebook = is_python_notebook(&doc);
    doc["cells"] = nb
        .cells
        .iter()
        .map(|c| cell_json(c, python_notebook, nb.keep_outputs))
        .collect();
    doc
}

fn cell_json(c: &Cell, python_notebook: bool, keep_outputs: bool) -> Value {
    if c.kind == Kind::Other && c.raw.is_object() {
        return c.raw.clone();
    }
    let code = c.kind != Kind::Markdown;
    let text = match c.kind {
        Kind::Sql => format!("{MAGIC}\n{}", c.source),
        // The magic is what makes a cell Python in a SQL or Scala notebook, so
        // a new cell there gets one and an existing cell keeps its own.
        Kind::Python
            if !python_notebook
                || strip_magic(&source_text(&c.raw["source"]), PY_MAGIC).is_some() =>
        {
            format!("{PY_MAGIC}\n{}", c.source)
        }
        _ => c.source.clone(),
    };
    let mut cell = if c.raw.is_object() {
        c.raw.clone()
    } else {
        json!({})
    };
    let changed = source_text(&cell["source"]) != text;
    cell["cell_type"] = json!(if code { "code" } else { "markdown" });
    cell["source"] = source_lines(&text);
    if !cell["metadata"].is_object() {
        cell["metadata"] = json!({});
    }
    let meta = sanitize_meta(&c.ucnb);
    if meta.as_object().is_some_and(|m| !m.is_empty()) {
        cell["metadata"]["ucnb"] = meta;
    } else if let Some(m) = cell["metadata"].as_object_mut() {
        m.remove("ucnb");
    }
    if code {
        let output = sanitize_output(&c.output);
        if keep_outputs && !output.is_null() {
            cell["outputs"] = json!([{
                "output_type": "execute_result", "execution_count": null, "metadata": {},
                "data": {"text/plain": plain(&output), RESULT_MIME: output}
            }]);
            cell["execution_count"] = Value::Null;
        } else if changed || !cell["outputs"].is_array() {
            // Old results would be wrong for edited SQL; unchanged cells keep theirs.
            cell["outputs"] = json!([]);
            cell["execution_count"] = Value::Null;
        } else if let Some(outputs) = cell["outputs"].as_array_mut() {
            // Keeping was switched off, or this result is stale: ours go, others stay.
            outputs.retain(|o| o["data"][RESULT_MIME].is_null());
        }
    } else if let Some(m) = cell.as_object_mut() {
        m.remove("outputs");
        m.remove("execution_count");
    }
    cell
}

/// A notebook file name inside the notebook directory: no path parts.
pub fn safe_name(name: &str) -> Result<&str> {
    let ok = name.ends_with(".ipynb")
        && name.len() > ".ipynb".len()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..");
    if !ok {
        bail!("notebook names must be plain file names ending in .ipynb");
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "nbformat": 4, "nbformat_minor": 0,
            "metadata": {"application/vnd.databricks.v1+notebook": {"notebookName": "n", "language": "python"}, "custom": [1, 2]},
            "cells": [
                {"cell_type": "markdown", "metadata": {"x": 1}, "source": ["# Title\n", "text"]},
                {"cell_type": "code", "execution_count": 3, "metadata": {"keep": true, "ucnb": {"mode": "sql", "chart": {"mark": "bar", "x": "a", "y": "b"}}},
                 "outputs": [{"output_type": "stream", "text": ["old"]}], "source": "%sql\nSELECT 1"},
                {"cell_type": "code", "execution_count": 4, "metadata": {"db": {"z": 9}},
                 "outputs": [{"output_type": "stream", "text": ["hi"]}], "source": ["print('hi')\n"]},
                {"cell_type": "raw", "metadata": {}, "source": "raw text"}
            ]
        })
    }

    /// `sample()` as it is written back: sources in the list-of-lines form.
    fn sample_normalised() -> Value {
        let mut expected = sample();
        expected["cells"][1]["source"] = json!(["%sql\n", "SELECT 1"]);
        expected
    }

    #[test]
    fn python_cells_follow_the_notebook_language_and_keep_their_magic() {
        let code = |src: &str| json!({"cell_type": "code", "metadata": {}, "source": src, "outputs": [], "execution_count": null});
        let nb = |language: &str| {
            json!({"nbformat": 4, "nbformat_minor": 5,
                "metadata": {"application/vnd.databricks.v1+notebook": {"language": language}},
                "cells": [code("x = 1"), code("%python\ny = 2"), code("%scala\nval z = 3"), code("%sql\nSELECT 1")]})
        };
        let kinds = |language: &str| {
            from_ipynb(nb(language))
                .unwrap()
                .cells
                .iter()
                .map(|c| c.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds("python"),
            [Kind::Python, Kind::Python, Kind::Other, Kind::Sql]
        );
        // In a SQL or Scala notebook a bare cell is not Python; a %python cell still is.
        assert_eq!(
            kinds("sql"),
            [Kind::Other, Kind::Python, Kind::Other, Kind::Sql]
        );
        assert_eq!(
            kinds("scala"),
            [Kind::Other, Kind::Python, Kind::Other, Kind::Sql]
        );

        let mut parsed = from_ipynb(nb("sql")).unwrap();
        assert_eq!(parsed.cells[1].source, "y = 2");
        parsed.cells[1].source = "y = 3".into();
        let out = to_ipynb(&parsed);
        assert_eq!(source_text(&out["cells"][1]["source"]), "%python\ny = 3");
        assert_eq!(source_text(&out["cells"][0]["source"]), "x = 1");

        // A Python cell added here, in a SQL notebook, is saved with the magic and is Python again when reopened.
        let added = Cell {
            kind: Kind::Python,
            source: "z = 1".into(),
            ucnb: json!({}),
            raw: Value::Null,
            output: Value::Null,
        };
        parsed.cells.push(added);
        let saved = to_ipynb(&parsed);
        assert_eq!(source_text(&saved["cells"][4]["source"]), "%python\nz = 1");
        assert_eq!(from_ipynb(saved).unwrap().cells[4].kind, Kind::Python);
    }

    #[test]
    fn unchanged_notebook_round_trips_exactly() {
        let nb = from_ipynb(sample()).unwrap();
        let kinds: Vec<_> = nb.cells.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [Kind::Markdown, Kind::Sql, Kind::Python, Kind::Other]
        );
        assert_eq!(nb.cells[1].source, "SELECT 1");
        // Through the browser and back: the DTO must survive JSON too.
        let nb: Notebook = serde_json::from_value(serde_json::to_value(&nb).unwrap()).unwrap();
        let mut expected = sample();
        // Sources are normalised to the list-of-lines form.
        expected["cells"][1]["source"] = json!(["%sql\n", "SELECT 1"]);
        assert_eq!(to_ipynb(&nb), expected);
    }

    #[test]
    fn edited_sql_drops_stale_outputs_but_keeps_other_metadata() {
        let mut nb = from_ipynb(sample()).unwrap();
        nb.cells[1].source = "SELECT 2".into();
        let out = to_ipynb(&nb);
        assert_eq!(out["cells"][1]["outputs"], json!([]));
        assert_eq!(out["cells"][1]["execution_count"], Value::Null);
        assert_eq!(out["cells"][1]["metadata"]["keep"], json!(true));
        assert_eq!(out["cells"][2], sample()["cells"][2]);
        assert_eq!(out["metadata"], sample()["metadata"]);
    }

    #[test]
    fn new_notebook_is_valid_nbformat() {
        let nb = Notebook {
            cells: vec![Cell {
                kind: Kind::Sql,
                source: "SELECT 1\n".into(),
                ucnb: json!({"mode": "ask", "prompt": "p"}),
                raw: Value::Null,
                output: Value::Null,
            }],
            raw: Value::Null,
            keep_outputs: false,
        };
        let out = to_ipynb(&nb);
        assert_eq!(out["nbformat"], 4);
        assert_eq!(out["cells"][0]["source"], json!(["%sql\n", "SELECT 1\n"]));
        assert_eq!(out["cells"][0]["metadata"]["ucnb"]["mode"], "ask");
        assert_eq!(from_ipynb(out).unwrap().cells[0].source, "SELECT 1\n");
    }

    #[test]
    fn results_are_kept_only_when_asked_and_only_in_a_safe_shape() {
        let result = json!({
            "columns": [{"name": "sport", "type": "Utf8", "kind": "string"}, {"name": "n", "type": "Int64", "kind": "number"}],
            "rows": [["football", 2], ["<b>x</b>", null], ["short"], [{"a": 1}, true]],
            "truncated": true, "text": "printed", "html": "<script>"
        });
        let mut nb = from_ipynb(sample()).unwrap();
        assert!(!nb.keep_outputs && nb.cells[1].output.is_null());
        nb.cells[1].output = result.clone();

        // Off: the result stays out of the file, and outputs from other tools are untouched.
        assert_eq!(to_ipynb(&nb)["cells"][1], sample_normalised()["cells"][1]);

        nb.keep_outputs = true;
        let saved = to_ipynb(&nb);
        let output = &saved["cells"][1]["outputs"][0];
        assert_eq!(output["output_type"], "execute_result");
        assert_eq!(
            output["data"]["text/plain"],
            "printed\nsport\tn\nfootball\t2\n<b>x</b>\tnull\n{\"a\":1}\ttrue\n"
        );
        // The short row and the unknown key are gone; the nested value is text.
        let kept = &output["data"][RESULT_MIME];
        assert_eq!(
            kept["rows"],
            json!([["football", 2], ["<b>x</b>", null], ["{\"a\":1}", true]])
        );
        assert_eq!(kept["total"], 4);
        assert!(kept.get("html").is_none());

        // Reopened, the result is back and the notebook goes on keeping results.
        let mut again = from_ipynb(saved.clone()).unwrap();
        assert!(again.keep_outputs);
        assert_eq!(again.cells[1].output, *kept);
        // Switched off, or with the SQL edited and not run again, it leaves the file.
        again.keep_outputs = false;
        assert_eq!(to_ipynb(&again)["cells"][1]["outputs"], json!([]));

        // A file cannot smuggle in a column kind, or more rows than the limit.
        assert!(
            sanitize_output(
                &json!({"columns": [{"name": "a", "type": "t", "kind": "html"}], "rows": []})
            )
            .is_null()
        );
        let many: Vec<_> = (0..500).map(|i| json!([i])).collect();
        let big = sanitize_output(
            &json!({"columns": [{"name": "a", "type": "t", "kind": "number"}], "rows": many}),
        );
        assert_eq!(big["rows"].as_array().unwrap().len(), MAX_OUT_ROWS);
        assert_eq!(big["total"], 500);
    }

    #[test]
    fn magic_detection() {
        assert_eq!(strip_magic("%sql\nSELECT 1", MAGIC), Some("SELECT 1"));
        assert_eq!(strip_magic("%sql SELECT 1", MAGIC), Some("SELECT 1"));
        assert_eq!(strip_magic("%sql", MAGIC), Some(""));
        assert_eq!(strip_magic("%sqlfoo", MAGIC), None);
        assert_eq!(strip_magic("%python\nx", MAGIC), None);
    }

    #[test]
    fn hostile_metadata_is_dropped() {
        let m = sanitize_meta(&json!({
            "mode": "<script>",
            "prompt": "x".repeat(10_000),
            "chart": {"mark": "bar", "x": "a", "y": "b", "$schema": "evil", "data": {"url": "http://x"}},
            "build": {"table": {"catalog": "c", "schema": "s", "table": "t"}, "raw_sql": "DROP"},
            "html": "<img onerror=alert(1)>"
        }));
        assert_eq!(m, json!({"prompt": "x".repeat(4000)}));
        let ok = sanitize_meta(
            &json!({"mode": "build", "chart": {"mark": "line", "x": "a", "y": "b", "agg": "sum"},
            "build": {"table": {"catalog": "c", "schema": "s", "table": "t"}}}),
        );
        assert_eq!(ok["chart"]["agg"], "sum");
        assert_eq!(ok["build"]["table"]["table"], "t");
        let genie = |table: &str| {
            sanitize_meta(
                &json!({"mode": "genie", "genie": {"space": "sales", "question": "q", "table": table, "fetched_at": "2026-12-23T09:00:00Z"}}),
            )
        };
        assert_eq!(genie("genie_ab12")["genie"]["table"], "genie_ab12");
        assert_eq!(genie("genie_ab12")["mode"], "genie");
        // A notebook cannot point a Genie cell at one of the user's own tables.
        assert!(genie("orders").get("genie").is_none());
        let ids = |attachment: &str| {
            sanitize_meta(
                &json!({"genie": {"space": "s", "question": "q", "table": "genie_a",
                "conversation_id": "c-1", "message_id": "m_1", "attachment_id": attachment}}),
            )
        };
        assert_eq!(ids("01ef-ab")["genie"]["attachment_id"], "01ef-ab");
        assert!(
            ids("../../secrets").get("genie").is_none(),
            "ids end up in a URL path"
        );
    }

    #[test]
    fn rejects_non_v4_and_bad_names() {
        assert!(from_ipynb(json!({"nbformat": 3, "worksheets": []})).is_err());
        assert!(from_ipynb(json!({"nbformat": 4})).is_err());
        assert!(safe_name("a b.ipynb").is_ok());
        for bad in [
            "../x.ipynb",
            "a/b.ipynb",
            "a\\b.ipynb",
            ".ipynb",
            ".hidden.ipynb",
            "x.txt",
            "a..ipynb",
        ] {
            assert!(safe_name(bad).is_err(), "{bad}");
        }
    }
}
