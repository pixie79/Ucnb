//! Lineage: the tables this process's SQL read and wrote, for the run's record.
//!
//! Taken from the text of each statement as it is run, never from the data. Reads come
//! from DuckDB's own parse of the query; what a statement writes is the name after its
//! leading words (`INSERT INTO`, `CREATE TABLE`, ...). A name is kept as it was written.
//!
//! shortcut: files and table functions (`read_parquet(...)`, `COPY ... TO 'file'`) are
//! not tables and are not recorded, and a query inside a statement is only read when
//! DuckDB parses it from its first `SELECT`/`WITH` to the statement's end (so not one
//! followed by `ON CONFLICT` or `RETURNING`). Parse with a full SQL parser if the
//! dependency check ever needs those.
use std::collections::BTreeSet;
use std::sync::Mutex;

use duckdb::Connection;
use serde_json::Value;

static SEEN: Mutex<(BTreeSet<String>, BTreeSet<String>)> =
    Mutex::new((BTreeSet::new(), BTreeSet::new()));

/// Everything noted so far: what was read, what was written.
pub fn seen() -> (Vec<String>, Vec<String>) {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    (
        seen.0.iter().cloned().collect(),
        seen.1.iter().cloned().collect(),
    )
}

/// Note what `statement` reads and writes. Never an error: a statement this cannot
/// make sense of simply adds nothing.
pub fn note(conn: &Connection, statement: &str) {
    let (reads, writes) = tables(conn, statement);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.0.extend(reads);
    seen.1.extend(writes);
}

/// What one statement reads and writes.
pub fn tables(conn: &Connection, statement: &str) -> (Vec<String>, Vec<String>) {
    if let Some(reads) = query_tables(conn, statement) {
        return (reads, Vec::new());
    }
    let tokens = tokens(statement);
    let word = |i: usize| match tokens.get(i) {
        Some(Token::Word(w, _)) => w.to_uppercase(),
        _ => String::new(),
    };
    // Past the leading words to where the written table's name stands.
    let mut at = 1;
    let skip = |at: &mut usize, words: &[&str]| {
        while words.contains(&word(*at).as_str()) {
            *at += 1;
        }
    };
    let mut temporary = false;
    let written = match word(0).as_str() {
        "INSERT" => {
            skip(&mut at, &["OR", "REPLACE", "IGNORE", "INTO"]);
            true
        }
        "CREATE" => {
            skip(&mut at, &["OR", "REPLACE"]);
            temporary = ["TEMP", "TEMPORARY"].contains(&word(at).as_str());
            skip(&mut at, &["TEMP", "TEMPORARY"]);
            let table = ["TABLE", "VIEW"].contains(&word(at).as_str());
            skip(&mut at, &["TABLE", "VIEW", "IF", "NOT", "EXISTS"]);
            table
        }
        "DROP" | "ALTER" | "TRUNCATE" => {
            let table = word(0) == "TRUNCATE" || ["TABLE", "VIEW"].contains(&word(at).as_str());
            skip(&mut at, &["TABLE", "VIEW", "IF", "EXISTS"]);
            table
        }
        "UPDATE" => true,
        "DELETE" => {
            skip(&mut at, &["FROM"]);
            true
        }
        "MERGE" => {
            skip(&mut at, &["INTO"]);
            true
        }
        // `COPY t FROM 'file'` writes t; `COPY t TO` and `COPY (query) TO` read.
        "COPY" => true,
        _ => return Default::default(),
    };
    let (mut reads, mut writes) = (Vec::new(), Vec::new());
    let (target, mut next) = name(&tokens, at);
    if let Some(target) = target.filter(|_| written && !temporary) {
        match (word(0).as_str(), word(next).as_str()) {
            ("COPY", "TO") => reads.push(target),
            _ => writes.push(target),
        }
    }
    // The query the statement holds, if DuckDB can read one from here to the end.
    let mut found = false;
    while let Some(token) = tokens.get(next) {
        match token {
            Token::Word(w, start)
                if !found && ["SELECT", "WITH"].contains(&w.to_uppercase().as_str()) =>
            {
                let mut text = statement[*start..].trim_end();
                // `COPY (query) TO ...` and `CREATE TABLE t AS (query)`.
                if let Some(Token::Open(close)) = next.checked_sub(1).and_then(|i| tokens.get(i)) {
                    text = &statement[*start..*close];
                }
                if let Some(more) = query_tables(conn, text) {
                    reads.extend(more);
                    found = true;
                }
            }
            // `UPDATE t ... FROM s`, `DELETE FROM t USING s`, `MERGE INTO t USING s`.
            Token::Word(w, _)
                if !found && ["USING", "FROM"].contains(&w.to_uppercase().as_str()) =>
            {
                if let (Some(source), _) = name(&tokens, next + 1) {
                    reads.push(source);
                }
            }
            _ => {}
        }
        next += 1;
    }
    (reads, writes)
}

/// The tables a query names, by DuckDB's own parse. `None` if it is not one query.
fn query_tables(conn: &Connection, text: &str) -> Option<Vec<String>> {
    let parsed: String = conn
        .query_row("SELECT json_serialize_sql(?::VARCHAR)", [text], |r| {
            r.get(0)
        })
        .ok()?;
    let parsed: Value = serde_json::from_str(&parsed).ok()?;
    if parsed["error"] == Value::Bool(true) {
        return None;
    }
    fn walk(v: &Value, tables: &mut BTreeSet<String>, local: &mut BTreeSet<String>) {
        match v {
            Value::Object(map) => {
                // A WITH's names are the query's own, not tables.
                if let Some(Value::Array(ctes)) = map.get("cte_map").map(|m| &m["map"]) {
                    local.extend(
                        ctes.iter()
                            .filter_map(|c| c["key"].as_str())
                            .map(str::to_lowercase),
                    );
                }
                if map.get("type").and_then(Value::as_str) == Some("BASE_TABLE") {
                    let parts: Vec<&str> = ["catalog_name", "schema_name", "table_name"]
                        .iter()
                        .filter_map(|k| map.get(*k).and_then(Value::as_str))
                        .filter(|part| !part.is_empty())
                        .collect();
                    if !parts.is_empty() {
                        tables.insert(parts.join("."));
                    }
                }
                map.values().for_each(|v| walk(v, tables, local));
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, tables, local)),
            _ => {}
        }
    }
    let (mut tables, mut local) = Default::default();
    walk(&parsed, &mut tables, &mut local);
    Some(
        tables
            .into_iter()
            .filter(|t| !local.contains(&t.to_lowercase()))
            .collect(),
    )
}

enum Token<'a> {
    /// A bare word or a quoted identifier (without its quotes), and where it starts.
    Word(std::borrow::Cow<'a, str>, usize),
    /// `(`: where its `)` is.
    Open(usize),
    /// Any other character that is not space.
    Other(char),
}

/// The words and punctuation of a statement; strings and comments are left out.
fn tokens(sql: &str) -> Vec<Token<'_>> {
    let b = sql.as_bytes();
    let (mut out, mut open, mut i) = (Vec::new(), Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                let start = i + 1;
                let mut text = String::new();
                i += 1;
                while i < b.len() {
                    if b[i] == q {
                        if b.get(i + 1) != Some(&q) {
                            break;
                        }
                        i += 1;
                    }
                    // Whole characters: `i` only ever stops on ASCII bytes above.
                    let ch = sql[i..].chars().next().unwrap_or(' ');
                    text.push(ch);
                    i += ch.len_utf8();
                }
                i += 1;
                if q == b'"' {
                    out.push(Token::Word(text.into(), start - 1));
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..].find("*/").map_or(b.len(), |end| i + end + 4);
            }
            b'(' => {
                open.push(out.len());
                out.push(Token::Open(b.len()));
                i += 1;
            }
            b')' => {
                if let Some(Token::Open(close)) = open.pop().and_then(|n| out.get_mut(n)) {
                    *close = i;
                }
                out.push(Token::Other(')'));
                i += 1;
            }
            c if c.is_ascii_whitespace() => i += 1,
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80)
                {
                    i += 1;
                }
                out.push(Token::Word(sql[start..i].into(), start));
            }
            c => {
                out.push(Token::Other(c as char));
                i += 1;
            }
        }
    }
    out
}

/// The dotted name that starts at token `at`, and the token after it.
fn name(tokens: &[Token], mut at: usize) -> (Option<String>, usize) {
    let mut parts: Vec<&str> = Vec::new();
    while let Some(Token::Word(part, _)) = tokens.get(at) {
        parts.push(part);
        at += 1;
        match tokens.get(at) {
            Some(Token::Other('.')) => at += 1,
            _ => break,
        }
    }
    (Some(parts.join(".")).filter(|n| !n.is_empty()), at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(sql: &str) -> (Vec<String>, Vec<String>) {
        tables(&Connection::open_in_memory().unwrap(), sql)
    }
    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_query_reads_its_tables_and_not_its_own_names() {
        let (reads, writes) = of(
            "WITH recent AS (SELECT * FROM prod.bets.placed WHERE day > 1) \
             SELECT * FROM recent r JOIN prod.ref.sports s USING (sport) \
             WHERE r.id IN (SELECT id FROM local_ids) -- FROM nowhere",
        );
        assert_eq!(
            reads,
            names(&["local_ids", "prod.bets.placed", "prod.ref.sports"])
        );
        assert!(writes.is_empty());
        // Files and functions are not tables.
        assert_eq!(
            of("SELECT * FROM read_parquet('s3://b/x.parquet')").0,
            names(&[])
        );
    }

    #[test]
    fn a_statement_writes_the_table_it_names() {
        for (sql, reads, writes) in [
            (
                "INSERT INTO prod.agg.daily (day, stake) SELECT day, sum(stake) FROM prod.bets.placed GROUP BY 1",
                vec!["prod.bets.placed"],
                vec!["prod.agg.daily"],
            ),
            (
                "create or replace table \"my cat\".agg.\"daily.v2\" as with x as (select 1 from a.b.c) select * from x",
                vec!["a.b.c"],
                vec!["my cat.agg.daily.v2"],
            ),
            (
                "CREATE TABLE IF NOT EXISTS t AS (SELECT * FROM s1 UNION ALL SELECT * FROM s2)",
                vec!["s1", "s2"],
                vec!["t"],
            ),
            (
                "CREATE TEMP TABLE scratch AS SELECT * FROM a.b.c",
                vec!["a.b.c"],
                vec![],
            ),
            (
                "CREATE VIEW v AS SELECT 'FROM x' FROM y",
                vec!["y"],
                vec!["v"],
            ),
            (
                "UPDATE a.b.t SET x = s.x FROM a.b.s WHERE t.id = s.id",
                vec!["a.b.s"],
                vec!["a.b.t"],
            ),
            ("DELETE FROM a.b.t WHERE id = 1", vec![], vec!["a.b.t"]),
            (
                "MERGE INTO a.b.t USING a.b.s ON t.id = s.id WHEN MATCHED THEN DELETE",
                vec!["a.b.s"],
                vec!["a.b.t"],
            ),
            ("DROP TABLE IF EXISTS a.b.t", vec![], vec!["a.b.t"]),
            ("TRUNCATE a.b.t", vec![], vec!["a.b.t"]),
            ("ALTER TABLE a.b.t ADD COLUMN x INT", vec![], vec!["a.b.t"]),
            ("COPY a.b.t FROM 'in.csv'", vec![], vec!["a.b.t"]),
            ("COPY a.b.t TO 'out.csv'", vec!["a.b.t"], vec![]),
            (
                "COPY (SELECT * FROM a.b.t JOIN u USING (id)) TO 'out.parquet' (FORMAT PARQUET)",
                vec!["a.b.t", "u"],
                vec![],
            ),
            // Not tables at all.
            ("CREATE SCHEMA a.b", vec![], vec![]),
            ("SET memory_limit = '1GB'", vec![], vec![]),
            ("DROP SCHEMA a.b", vec![], vec![]),
            ("", vec![], vec![]),
        ] {
            assert_eq!(of(sql), (names(&reads), names(&writes)), "{sql}");
        }
    }
}
