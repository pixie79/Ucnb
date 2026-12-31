//! Lineage: the tables this process's SQL read and wrote, for the run's record.
//!
//! Taken from the text of each statement just before it runs, never from the data. A
//! name is kept as it was written. Every query in a statement (the statement itself,
//! a query it inserts from, each subquery) is read with DuckDB's own parser; what a
//! statement writes is the name after its leading words (`INSERT INTO`, `CREATE
//! TABLE`, ...), and the sources of an `UPDATE ... FROM`, `DELETE ... USING` or
//! `MERGE ... USING` are parsed as a query's FROM clause.
//!
//! shortcut: files and table functions (`read_parquet(...)`, `COPY ... TO 'file'`) are
//! not tables and are not recorded, and a query that does not start with `SELECT` or
//! `WITH` inside another statement (`CREATE TABLE t AS FROM s`) is not seen. Parse with
//! a full SQL parser if the dependency check ever needs those.
use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use duckdb::Connection;
use serde_json::Value;

/// Off until a run that will leave a record asks for it: nothing else reads this.
static ON: AtomicBool = AtomicBool::new(false);
static SEEN: Mutex<(BTreeSet<String>, BTreeSet<String>)> =
    Mutex::new((BTreeSet::new(), BTreeSet::new()));

/// From here on, note what this process's SQL reads and writes.
pub fn record() {
    ON.store(true, Ordering::Relaxed);
}

/// Everything noted so far: what was read, what was written.
pub fn seen() -> (Vec<String>, Vec<String>) {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    (
        seen.0.iter().cloned().collect(),
        seen.1.iter().cloned().collect(),
    )
}

/// Note what `statement`, about to run on `conn`, reads and writes. Never an error: a
/// statement this cannot make sense of simply adds nothing.
pub fn note(conn: &Connection, statement: &str) {
    if ON.load(Ordering::Relaxed) {
        let (reads, writes) = tables(conn, statement);
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.0.extend(reads);
        seen.1.extend(writes);
    }
}

/// Note what SQL that ran somewhere else read: Genie's, on Databricks. Read with a
/// DuckDB of its own, and never run.
pub fn note_elsewhere(sql: &str) {
    if ON.load(Ordering::Relaxed) {
        let reads = elsewhere(sql);
        SEEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .extend(reads);
    }
}

/// shortcut: Databricks SQL is read by DuckDB's parser with backticks turned into
/// double quotes; a query in syntax DuckDB does not share adds nothing. Use a
/// Databricks-dialect parser if Genie jobs need their lineage to be complete.
fn elsewhere(sql: &str) -> Vec<String> {
    Connection::open_in_memory()
        .map(|conn| tables(&conn, &sql.replace('`', "\"")).0)
        .unwrap_or_default()
}

/// A table's name in its parts, so that a dot inside quotes stays in its part.
type Name = Vec<String>;

/// What one statement names.
#[derive(Default)]
struct Found {
    reads: Vec<Name>,
    writes: Vec<Name>,
}

impl Found {
    /// As text, without the temporary tables on `conn`: those are the connection's
    /// own and never lineage. Asked of DuckDB before the statement runs, so a
    /// statement that makes a temporary table still reads a real one of that name.
    fn named(mut self, conn: &Connection) -> (Vec<String>, Vec<String>) {
        if self.reads.is_empty() && self.writes.is_empty() {
            return Default::default();
        }
        let temporary: BTreeSet<String> = conn
            .prepare(
                "SELECT lower(table_name) FROM duckdb_tables() WHERE temporary \
                 UNION ALL SELECT lower(view_name) FROM duckdb_views() WHERE temporary",
            )
            .and_then(|mut names| names.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default();
        // A temporary table hides any other of its name, so a bare name is it.
        let real = |name: &Name| {
            let lower: Vec<String> = name.iter().map(|part| part.to_lowercase()).collect();
            let (bare, before) = lower.split_last().expect("a name has a part");
            let unqualified = matches!(before.join(".").as_str(), "" | "temp" | "temp.main");
            // Nor is a Genie answer kept in local memory: its tables are noted from
            // Genie's own SQL (`note_elsewhere`).
            let genie = before.is_empty() && crate::sql::is_genie_table(bare);
            !(unqualified && temporary.contains(bare)) && !genie
        };
        let text = |names: &mut Vec<Name>| {
            names.retain(real);
            let mut text: Vec<String> = names.iter().map(|name| name.join(".")).collect();
            text.sort();
            text.dedup();
            text
        };
        (text(&mut self.reads), text(&mut self.writes))
    }
}

const VERBS: [&str; 9] = [
    "INSERT", "CREATE", "DROP", "ALTER", "TRUNCATE", "UPDATE", "DELETE", "MERGE", "COPY",
];

/// What a whole script would read and write, without running any of it: for checking
/// a job's file before the job is ever run. A table the script has already written by
/// the time it reads it is its own work and not among the reads; one it reads first,
/// or in the statement that writes it, is.
pub fn of_script(sql: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut reads, mut writes) = (BTreeSet::new(), BTreeSet::new());
    let Ok(conn) = Connection::open_in_memory() else {
        return (reads, writes);
    };
    // Tables the script has made outright so far, in lower case.
    let mut own = BTreeSet::new();
    for statement in crate::sql::split_statements(sql) {
        let mut made = Made::default();
        let (read, written) = read(&conn, &statement, &mut made);
        let read: Vec<String> = read
            .into_iter()
            .filter(|table| !own.contains(&table.to_lowercase()))
            .collect();
        reads.extend(read);
        writes.extend(written);
        // Nothing runs, so stand an empty one in its place: the statements after
        // this one then see the name as the temporary table it will be.
        own.extend(made.created.map(|name| name.to_lowercase()));
        if let Some(name) = made.temporary {
            let _ = conn.execute_batch(&format!(
                "CREATE OR REPLACE TEMP TABLE {} (i INT)",
                crate::sql::quote_ident(&name)
            ));
        }
        // A stand-in that the script drops or renames goes the same way, so a real
        // table of its name is seen again. Never by running the script's own
        // statement (a DROP can reach outside this database: a stored secret, say):
        // the name is read from it, and a statement of ours is run on the stand-in,
        // which is always a table whatever the script made.
        let tokens = tokens(&statement);
        let word = |i: usize| match tokens.get(i).map(|t| &t.kind) {
            Some(Kind::Word(w)) => w.to_uppercase(),
            _ => String::new(),
        };
        let mut at = 2;
        while ["IF", "EXISTS"].contains(&word(at).as_str()) {
            at += 1;
        }
        let (target, after) = name(&tokens, at);
        let stand_in = target
            .filter(|_| ["TABLE", "VIEW"].contains(&word(1).as_str()))
            .and_then(|n| {
                let before = n[..n.len() - 1].join(".").to_lowercase();
                matches!(before.as_str(), "" | "temp" | "temp.main")
                    .then(|| format!("temp.main.{}", crate::sql::quote_ident(&n[n.len() - 1])))
            });
        let ours = match (word(0).as_str(), stand_in, name(&tokens, after + 2).0) {
            ("DROP", Some(table), _) => format!("DROP TABLE IF EXISTS {table}"),
            ("ALTER", Some(table), Some(new))
                if word(after) == "RENAME" && word(after + 1) == "TO" && new.len() == 1 =>
            {
                format!(
                    "ALTER TABLE {table} RENAME TO {}",
                    crate::sql::quote_ident(&new[0])
                )
            }
            _ => continue,
        };
        let _ = conn.execute_batch(&ours);
    }
    (reads, writes)
}

/// What one statement, about to run on `conn`, reads and writes.
fn tables(conn: &Connection, statement: &str) -> (Vec<String>, Vec<String>) {
    read(conn, statement, &mut Made::default())
}

/// What a statement brings into being, for `of_script`.
#[derive(Default)]
struct Made {
    /// A temporary table or view, by its bare name.
    temporary: Option<String>,
    /// A table or view it creates or replaces outright: its contents are then
    /// this script's, whatever was there before.
    created: Option<String>,
}

/// As `tables`; `made` is set to the temporary table the statement makes, if it does.
fn read(conn: &Connection, statement: &str, made: &mut Made) -> (Vec<String>, Vec<String>) {
    let mut found = Found::default();
    if let Some(reads) = query_tables(conn, statement) {
        found.reads = reads;
        return found.named(conn);
    }
    let tokens = tokens(statement);
    // Only a bare word can be a keyword: "into" in quotes is a name.
    let word = |i: usize| match tokens.get(i).map(|t| &t.kind) {
        Some(Kind::Word(w)) => w.to_uppercase(),
        _ => String::new(),
    };
    let top = |i: usize| tokens.get(i).is_some_and(|t| t.depth == 0);
    let start = |i: usize| tokens.get(i).map_or(statement.len(), |t| t.at);

    // `WITH x AS (...) INSERT ...`: the verb comes after the WITH, whose names are
    // the statement's own and not tables.
    let mut local = BTreeSet::new();
    let mut verb = 0;
    if word(0) == "WITH" {
        let dml = ["INSERT", "UPDATE", "DELETE", "MERGE"];
        let Some(at) = (1..tokens.len()).find(|&i| top(i) && dml.contains(&word(i).as_str()))
        else {
            return Default::default();
        };
        for i in 1..at {
            let first = i == 1 || (i == 2 && word(1) == "RECURSIVE");
            let after_comma = matches!(tokens[i - 1].kind, Kind::Other(','));
            if top(i) && (first || after_comma) {
                match &tokens[i].kind {
                    Kind::Word(name) => local.insert(name.to_lowercase()),
                    Kind::Quoted(name) => local.insert(name.to_lowercase()),
                    _ => false,
                };
            }
        }
        verb = at;
    }
    if !VERBS.contains(&word(verb).as_str()) {
        return Default::default();
    }

    // Past the leading words to where the written table's name stands.
    let mut at = verb + 1;
    let skip = |at: &mut usize, words: &[&str]| {
        while words.contains(&word(*at).as_str()) {
            *at += 1;
        }
    };
    let mut temporary = false;
    let mut definite = false;
    let is_table = match word(verb).as_str() {
        "INSERT" => {
            skip(&mut at, &["OR", "REPLACE", "IGNORE", "INTO"]);
            true
        }
        "CREATE" => {
            skip(&mut at, &["OR", "REPLACE"]);
            temporary = ["TEMP", "TEMPORARY"].contains(&word(at).as_str());
            skip(&mut at, &["TEMP", "TEMPORARY"]);
            let table = ["TABLE", "VIEW"].contains(&word(at).as_str());
            skip(&mut at, &["TABLE", "VIEW"]);
            // IF NOT EXISTS may make nothing: the table is then whatever it was.
            definite = table && word(at) != "IF";
            skip(&mut at, &["IF", "NOT", "EXISTS"]);
            table
        }
        "DROP" | "ALTER" => {
            let table = ["TABLE", "VIEW"].contains(&word(at).as_str());
            skip(&mut at, &["TABLE", "VIEW", "IF", "EXISTS"]);
            table
        }
        "TRUNCATE" => {
            skip(&mut at, &["TABLE"]);
            true
        }
        "DELETE" => {
            skip(&mut at, &["FROM"]);
            true
        }
        "MERGE" => {
            skip(&mut at, &["INTO"]);
            true
        }
        // UPDATE t, and COPY t FROM 'file' (writes t) or COPY t TO (reads it).
        _ => true,
    };
    let (target, after) = name(&tokens, at);
    if let Some(target) = target.filter(|_| is_table) {
        let copied_out = word(verb) == "COPY"
            && (after..tokens.len())
                .find(|&i| top(i) && ["TO", "FROM"].contains(&word(i).as_str()))
                .is_some_and(|i| word(i) == "TO");
        match (temporary, copied_out) {
            // It does not exist yet, so nothing else would leave it out.
            (true, _) => made.temporary = target.last().cloned(),
            (false, false) if definite => {
                made.created = Some(target.join("."));
                found.writes.push(target)
            }
            (_, true) => found.reads.push(target),
            _ => found.writes.push(target),
        }
    }

    // Every query the statement holds: from a SELECT or WITH to the end of the
    // brackets it stands in. One inside a query already read is part of that query.
    let mut covered = 0;
    let has_sources = ["UPDATE", "DELETE", "MERGE"].contains(&word(verb).as_str());
    for (i, token) in tokens.iter().enumerate() {
        if token.at < covered {
            continue;
        }
        if ["SELECT", "WITH"].contains(&word(i).as_str()) {
            // At the top, a query may be followed by more of the statement.
            let tail = (i + 1..tokens.len()).find(|&j| {
                top(j) && (word(j) == "RETURNING" || (word(j) == "ON" && word(j + 1) == "CONFLICT"))
            });
            let ends = [
                Some(token.end),
                tail.filter(|_| token.depth == 0).map(start),
            ];
            for end in ends.into_iter().flatten() {
                if let Some(reads) = query_tables(conn, &statement[token.at..end]) {
                    found.reads.extend(reads);
                    covered = end;
                    break;
                }
            }
        } else if has_sources
            && i >= after
            && top(i)
            && ["FROM", "USING"].contains(&word(i).as_str())
        {
            // `... FROM s JOIN u ON ... WHERE`: read as a query's FROM clause, which
            // ends where the statement's next clause begins. For MERGE that is its
            // ON, and a join has ONs of its own, so try the furthest first.
            let stop = (i + 1..tokens.len())
                .find(|&j| {
                    top(j) && ["WHERE", "WHEN", "RETURNING", "SET"].contains(&word(j).as_str())
                })
                .unwrap_or(tokens.len());
            let mut ends = vec![start(stop)];
            ends.extend(
                (i + 1..stop)
                    .rev()
                    .filter(|&j| top(j) && word(j) == "ON")
                    .map(start),
            );
            for end in ends {
                let sources = format!("SELECT * FROM {}", &statement[start(i + 1)..end]);
                if let Some(reads) = query_tables(conn, &sources) {
                    found.reads.extend(reads);
                    covered = end;
                    break;
                }
            }
        }
    }
    found
        .reads
        .retain(|name| !(name.len() == 1 && local.contains(&name[0].to_lowercase())));
    found.named(conn)
}

/// The tables a query names, by DuckDB's own parse. `None` if it is not one query.
fn query_tables(conn: &Connection, text: &str) -> Option<Vec<Name>> {
    let parsed: String = conn
        .query_row("SELECT json_serialize_sql(?::VARCHAR)", [text], |r| {
            r.get(0)
        })
        .ok()?;
    let parsed: Value = serde_json::from_str(&parsed).ok()?;
    if parsed["error"] == Value::Bool(true) {
        return None;
    }
    // `local`: the WITH names in force here, innermost last. A name belongs to the
    // query that declares it and to nothing outside.
    fn walk(v: &Value, tables: &mut BTreeSet<Name>, local: &mut Vec<String>) {
        match v {
            Value::Object(map) => {
                let before = local.len();
                if let Some(Value::Array(ctes)) = map.get("cte_map").map(|m| &m["map"]) {
                    local.extend(
                        ctes.iter()
                            .filter_map(|c| c["key"].as_str())
                            .map(str::to_lowercase),
                    );
                }
                if map.get("type").and_then(Value::as_str) == Some("BASE_TABLE") {
                    let parts: Name = ["catalog_name", "schema_name", "table_name"]
                        .iter()
                        .filter_map(|k| map.get(*k).and_then(Value::as_str))
                        .filter(|part| !part.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let own = parts.len() == 1 && local.contains(&parts[0].to_lowercase());
                    if !parts.is_empty() && !own {
                        tables.insert(parts);
                    }
                }
                map.values().for_each(|v| walk(v, tables, local));
                local.truncate(before);
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, tables, local)),
            _ => {}
        }
    }
    let mut tables = BTreeSet::new();
    walk(&parsed, &mut tables, &mut Vec::new());
    Some(tables.into_iter().collect())
}

struct Token<'a> {
    /// Where it starts.
    at: usize,
    /// How many brackets it stands in, and where the innermost of them closes (the
    /// statement's end for none).
    depth: usize,
    end: usize,
    kind: Kind<'a>,
}

enum Kind<'a> {
    /// A bare word: a keyword or a name.
    Word(&'a str),
    /// A quoted identifier, without its quotes: only ever a name.
    Quoted(String),
    Open,
    Close,
    /// Any other character that is not space.
    Other(char),
}

/// The words and punctuation of a statement; strings and comments are left out.
fn tokens(sql: &str) -> Vec<Token<'_>> {
    let b = sql.as_bytes();
    let (mut out, mut open, mut i): (Vec<Token>, Vec<usize>, usize) = (Vec::new(), Vec::new(), 0);
    fn push<'a>(out: &mut Vec<Token<'a>>, open: &[usize], end: usize, at: usize, kind: Kind<'a>) {
        out.push(Token {
            at,
            depth: open.len(),
            end,
            kind,
        });
    }
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                let at = i;
                let mut text = String::new();
                i += 1;
                while i < b.len() {
                    if b[i] == q {
                        if b.get(i + 1) != Some(&q) {
                            break;
                        }
                        i += 1;
                    }
                    // Whole characters: the checks above only ever match ASCII bytes.
                    let ch = sql[i..].chars().next().unwrap_or(' ');
                    text.push(ch);
                    i += ch.len_utf8();
                }
                i += 1;
                if q == b'"' {
                    push(&mut out, &open, b.len(), at, Kind::Quoted(text));
                }
            }
            b'$' => i = crate::sql::dollar_quote_end(sql, i).unwrap_or(i + 1),
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..].find("*/").map_or(b.len(), |end| i + end + 4);
            }
            b'(' => {
                push(&mut out, &open, b.len(), i, Kind::Open);
                open.push(out.len());
                i += 1;
            }
            b')' => {
                // Everything since the bracket opened ends here.
                if let Some(from) = open.pop() {
                    let depth = open.len() + 1;
                    for token in &mut out[from..] {
                        if token.depth == depth {
                            token.end = i;
                        }
                    }
                }
                push(&mut out, &open, b.len(), i, Kind::Close);
                i += 1;
            }
            c if c.is_ascii_whitespace() => i += 1,
            c if c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80 => {
                let at = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80)
                {
                    i += 1;
                }
                push(&mut out, &open, b.len(), at, Kind::Word(&sql[at..i]));
            }
            c => {
                push(&mut out, &open, b.len(), i, Kind::Other(c as char));
                i += 1;
            }
        }
    }
    out
}

/// The dotted name that starts at token `at`, and the token after it.
fn name(tokens: &[Token], mut at: usize) -> (Option<Name>, usize) {
    let mut parts = Name::new();
    loop {
        match tokens.get(at).map(|t| &t.kind) {
            Some(Kind::Word(part)) => parts.push(part.to_string()),
            Some(Kind::Quoted(part)) => parts.push(part.clone()),
            _ => break,
        }
        at += 1;
        match tokens.get(at).map(|t| &t.kind) {
            Some(Kind::Other('.')) => at += 1,
            _ => break,
        }
    }
    (Some(parts).filter(|n| !n.is_empty()), at)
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
        // A WITH name is the query's own only where it is declared.
        assert_eq!(
            of("SELECT * FROM t WHERE EXISTS (WITH t AS (SELECT 1) SELECT * FROM t)").0,
            names(&["t"])
        );
        // Files and functions are not tables.
        assert_eq!(
            of("SELECT * FROM read_parquet('s3://b/x.parquet')").0,
            names(&[])
        );
    }

    #[test]
    fn genie_reads_what_its_own_sql_names_not_the_local_copy() {
        assert_eq!(
            elsewhere(
                "SELECT `s`.sport, sum(b.stake) FROM `prod`.`bets`.`placed` b JOIN prod.ref.sports AS `s` USING (sport) GROUP BY ALL"
            ),
            names(&["prod.bets.placed", "prod.ref.sports"])
        );
        assert_eq!(elsewhere("SHOW TBLPROPERTIES x"), names(&[]));
        assert_eq!(
            of("SELECT * FROM genie_answer JOIN t USING (i)").0,
            names(&["t"])
        );
    }

    #[test]
    fn a_script_is_read_without_being_run() {
        let (reads, writes) = of_script(
            "CREATE TEMP TABLE scratch AS SELECT * FROM prod.bets.placed; \
             INSERT INTO scratch SELECT * FROM prod.bets.late; \
             CREATE OR REPLACE TABLE prod.agg.daily AS SELECT * FROM scratch JOIN prod.ref.sports USING (sport);",
        );
        assert_eq!(
            reads.into_iter().collect::<Vec<_>>(),
            names(&["prod.bets.late", "prod.bets.placed", "prod.ref.sports"])
        );
        assert_eq!(
            writes.into_iter().collect::<Vec<_>>(),
            names(&["prod.agg.daily"])
        );

        // Read before it is written, and in the statement that writes it: someone
        // else's table. Read after: the script's own.
        let reads = |sql| of_script(sql).0.into_iter().collect::<Vec<_>>();
        assert_eq!(
            reads("SELECT * FROM prod.t; INSERT INTO prod.t VALUES (1)"),
            names(&["prod.t"])
        );
        assert_eq!(
            reads("INSERT INTO prod.t SELECT * FROM PROD.T"),
            names(&["PROD.T"])
        );
        assert_eq!(
            reads("CREATE TABLE prod.t AS SELECT 1; SELECT * FROM Prod.T"),
            names(&[])
        );
        // Only a table the script makes outright is its own: one it may merely add
        // to, or may find already there, still holds someone else's rows.
        assert_eq!(
            reads("CREATE TABLE IF NOT EXISTS prod.t AS SELECT 1; SELECT * FROM prod.t"),
            names(&["prod.t"])
        );
        assert_eq!(
            reads("INSERT INTO prod.t VALUES (1); SELECT * FROM prod.t"),
            names(&["prod.t"])
        );
        // A temporary table that is dropped or renamed no longer hides a real one.
        assert_eq!(
            reads("CREATE TEMP TABLE t (i INT); SELECT * FROM t; DROP TABLE t; SELECT * FROM t"),
            names(&["t"])
        );
        assert_eq!(
            reads(
                "CREATE TEMP TABLE t (i INT); ALTER TABLE t RENAME TO u; SELECT * FROM t JOIN u USING (i)"
            ),
            names(&["t"])
        );
        assert_eq!(
            reads(
                "CREATE TEMP VIEW \"T x\" AS SELECT 1; DROP VIEW IF EXISTS temp.\"t X\"; SELECT * FROM \"t x\""
            ),
            names(&["t x"])
        );
        // Still hidden after a drop of something else, which is never run.
        assert_eq!(
            reads(
                "CREATE TEMP TABLE t (i INT); DROP TABLE prod.t; DROP PERSISTENT SECRET t; SELECT * FROM t"
            ),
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
            // A quoted name is never a keyword, and a string is never SQL.
            ("INSERT INTO \"into\" VALUES (1)", vec![], vec!["into"]),
            (
                "INSERT INTO t VALUES ($$FROM phantom$$), ($x$ SELECT * FROM y $x$)",
                vec![],
                vec!["t"],
            ),
            // A WITH in front of the statement: its names are not tables.
            (
                "WITH x AS (SELECT * FROM source), \"y\" AS (SELECT * FROM x) INSERT INTO target SELECT * FROM y",
                vec!["source"],
                vec!["target"],
            ),
            // Every query and every source, not only the first.
            (
                "UPDATE target SET x = (SELECT max(x) FROM a), y = (SELECT max(y) FROM b) WHERE id IN (SELECT id FROM c)",
                vec!["a", "b", "c"],
                vec!["target"],
            ),
            (
                "UPDATE target SET x = s.x FROM s JOIN u ON s.id = u.id, read_parquet('in.parquet') p WHERE target.id = s.id",
                vec!["s", "u"],
                vec!["target"],
            ),
            (
                "MERGE INTO a.b.t USING s JOIN u ON s.id = u.id ON t.id = s.id WHEN MATCHED THEN UPDATE SET x = 1",
                vec!["s", "u"],
                vec!["a.b.t"],
            ),
            (
                "MERGE INTO t USING (SELECT * FROM q) AS s ON t.id = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id)",
                vec!["q"],
                vec!["t"],
            ),
            (
                "DELETE FROM t USING a, b WHERE t.id = a.id",
                vec!["a", "b"],
                vec!["t"],
            ),
            // A query followed by more of the statement.
            (
                "INSERT INTO t SELECT * FROM s ON CONFLICT DO NOTHING",
                vec!["s"],
                vec!["t"],
            ),
            (
                "INSERT INTO t SELECT * FROM s RETURNING id",
                vec!["s"],
                vec!["t"],
            ),
            ("COPY t (a, b) FROM 'in.csv'", vec![], vec!["t"]),
            // Not tables at all.
            ("CREATE SCHEMA a.b", vec![], vec![]),
            ("SET memory_limit = '1GB'", vec![], vec![]),
            ("DROP SCHEMA a.b", vec![], vec![]),
            ("", vec![], vec![]),
        ] {
            assert_eq!(of(sql), (names(&reads), names(&writes)), "{sql}");
        }
    }

    #[test]
    fn a_temporary_table_is_never_lineage_on_its_own_connection() {
        let conn = Connection::open_in_memory().unwrap();
        // The statement that makes one still reads a real table of its name.
        let make = "CREATE TEMP TABLE \"Scratch.v1\" AS SELECT * FROM \"scratch.v1\" JOIN prod.source USING (i)";
        assert_eq!(
            tables(&conn, make),
            (names(&["prod.source", "scratch.v1"]), names(&[]))
        );
        conn.execute_batch("CREATE TEMP TABLE \"Scratch.v1\" AS SELECT 1 AS i; CREATE TEMP VIEW peek AS SELECT 2 AS i")
            .unwrap();
        for (sql, reads, writes) in [
            // The name is one part with a dot in it: not `scratch`.`v1`, and not `v1`.
            (
                "INSERT INTO \"scratch.v1\" SELECT * FROM prod.more JOIN v1 USING (i) JOIN scratch.v1 USING (i)",
                vec!["prod.more", "scratch.v1", "v1"],
                vec![],
            ),
            (
                "CREATE TABLE prod.out AS SELECT * FROM temp.\"scratch.v1\" JOIN peek USING (i) JOIN other USING (i)",
                vec!["other"],
                vec!["prod.out"],
            ),
            ("DROP TABLE temp.main.\"scratch.v1\"", vec![], vec![]),
        ] {
            assert_eq!(tables(&conn, sql), (names(&reads), names(&writes)), "{sql}");
        }
        // Another connection has no such table: there the name is a real one.
        let other = Connection::open_in_memory().unwrap();
        assert_eq!(
            tables(&other, "SELECT * FROM \"scratch.v1\"").0,
            names(&["scratch.v1"])
        );
    }
}
