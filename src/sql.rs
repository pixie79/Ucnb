//! SQL text helpers: statement splitting, quoting, the drag-and-drop query
//! builder, and the Unity Catalog secret/attach statements.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Workspace;

pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// Local tables holding Genie answers. The fixed prefix stops a notebook
/// from elsewhere naming (and so replacing) one of the user's own tables.
pub fn is_genie_table(name: &str) -> bool {
    name.strip_prefix("genie_").is_some_and(|rest| {
        (1..=50).contains(&rest.len())
            && rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    })
}

pub fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Split a cell into statements on `;`, ignoring those inside strings,
/// quoted identifiers, comments and dollar-quoted bodies.
pub fn split_statements(sql: &str) -> Vec<String> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i, mut has_code) = (0, 0, false);
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                has_code = true;
                i += 1;
                while i < b.len() {
                    if b[i] == q {
                        if b.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'$' => {
                has_code = true;
                i = dollar_quote_end(sql, i).unwrap_or(i + 1);
            }
            b';' => {
                if has_code {
                    out.push(sql[start..i].trim().to_owned());
                }
                start = i + 1;
                i += 1;
                has_code = false;
            }
            c => {
                has_code |= !c.is_ascii_whitespace();
                i += 1;
            }
        }
    }
    if has_code {
        out.push(sql[start..].trim().to_owned());
    }
    out
}

/// If `$tag$` opens at `i` and is closed later, the index just past the close.
pub(crate) fn dollar_quote_end(sql: &str, i: usize) -> Option<usize> {
    let rest = &sql[i + 1..];
    let len = rest.find('$')?;
    let tag = &rest[..len];
    let named = tag
        .chars()
        .next()
        .is_none_or(|c| c.is_alphabetic() || c == '_')
        && tag.chars().all(|c| c.is_alphanumeric() || c == '_');
    if !named {
        return None;
    }
    let open = &sql[i..i + len + 2];
    let body = i + len + 2;
    sql[body..].find(open).map(|p| body + p + open.len())
}

// ---- Unity Catalog -------------------------------------------------------

/// Each workspace gets its own DuckDB secret, so accounts never mix.
fn secret_name(workspace: &str) -> String {
    format!("ucnb_{workspace}")
}

pub fn secret_sql(name: &str, ws: &Workspace, token: &str) -> String {
    let mut s = format!(
        "CREATE OR REPLACE TEMPORARY SECRET {} (TYPE unity_catalog, TOKEN {}, ENDPOINT {}",
        secret_name(name),
        quote_lit(token),
        quote_lit(&format!("{}/", ws.host)),
    );
    if let Some(r) = &ws.aws_region {
        s.push_str(&format!(", AWS_REGION {}", quote_lit(r)));
    }
    s.push_str(");");
    s
}

pub fn attach_sql(name: &str, ws: &Workspace, catalog: &str) -> String {
    format!(
        "ATTACH IF NOT EXISTS {} AS {} (TYPE unity_catalog, SECRET {});",
        quote_lit(catalog),
        quote_ident(&ws.alias(catalog)),
        secret_name(name)
    )
}

pub fn detach_sql(ws: &Workspace, catalog: &str) -> String {
    format!(
        "DETACH DATABASE IF EXISTS {};",
        quote_ident(&ws.alias(catalog))
    )
}

/// Remove a secret from any text that might be shown or logged.
pub fn scrub(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    text.replace(secret, "***")
        .replace(&secret.replace('\'', "''"), "***")
}

// ---- Drag-and-drop builder -----------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TableRef {
    pub catalog: String,
    pub schema: String,
    pub table: String,
}

impl TableRef {
    /// `catalog.schema.table` as typed on a command line. Each part may be in double
    /// quotes, which is how a name with a dot in it is given; a quote inside is doubled,
    /// as `sql()` writes it.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = Vec::new();
        let mut rest = text.trim();
        loop {
            let (part, after) = match rest.strip_prefix('"') {
                Some(quoted) => {
                    let mut part = String::new();
                    let mut chars = quoted.char_indices().peekable();
                    let end = loop {
                        match chars.next()? {
                            (_, '"') if chars.peek().is_some_and(|(_, c)| *c == '"') => {
                                chars.next();
                                part.push('"');
                            }
                            (at, '"') => break at,
                            (_, c) => part.push(c),
                        }
                    };
                    (part, &quoted[end + 1..])
                }
                None => {
                    let end = rest.find('.').unwrap_or(rest.len());
                    (rest[..end].to_owned(), &rest[end..])
                }
            };
            if part.is_empty() {
                return None;
            }
            parts.push(part);
            match after.strip_prefix('.') {
                Some(more) => rest = more,
                None if after.is_empty() => break,
                None => return None,
            }
        }
        let [catalog, schema, table] = <[String; 3]>::try_from(parts).ok()?;
        Some(Self {
            catalog,
            schema,
            table,
        })
    }

    pub fn sql(&self) -> String {
        format!(
            "{}.{}.{}",
            quote_ident(&self.catalog),
            quote_ident(&self.schema),
            quote_ident(&self.table)
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Agg {
    Count,
    CountDistinct,
    Sum,
    Avg,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Contains,
    IsNull,
    NotNull,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    pub agg: Agg,
    /// `None` only makes sense for `count` (count of rows).
    #[serde(default)]
    pub column: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub column: String,
    pub op: Op,
    #[serde(default)]
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BuildSpec {
    pub table: TableRef,
    #[serde(default)]
    pub dimensions: Vec<String>,
    #[serde(default)]
    pub measures: Vec<Measure>,
    #[serde(default)]
    pub filters: Vec<Filter>,
    #[serde(default)]
    pub limit: Option<u32>,
}

const DEFAULT_LIMIT: u32 = 1000;

fn literal(v: &Value) -> Result<String> {
    Ok(match v {
        Value::String(s) => quote_lit(s),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => bail!("filter values must be text, a number or true/false"),
    })
}

pub fn build_sql(spec: &BuildSpec) -> Result<String> {
    let mut select: Vec<String> = spec.dimensions.iter().map(|d| quote_ident(d)).collect();
    for m in &spec.measures {
        let (func, name) = match m.agg {
            Agg::Count => ("count", "count"),
            Agg::CountDistinct => ("count(DISTINCT ", "distinct"),
            Agg::Sum => ("sum", "sum"),
            Agg::Avg => ("avg", "avg"),
            Agg::Min => ("min", "min"),
            Agg::Max => ("max", "max"),
        };
        let expr = match (&m.column, m.agg) {
            (None, Agg::Count) => "count(*)".to_owned(),
            (None, _) => bail!("choose a column for {name}"),
            (Some(c), Agg::CountDistinct) => format!("{func}{})", quote_ident(c)),
            (Some(c), _) => format!("{func}({})", quote_ident(c)),
        };
        let alias = match &m.column {
            Some(c) => format!("{name}_{c}"),
            None => "row_count".to_owned(),
        };
        select.push(format!("{expr} AS {}", quote_ident(&alias)));
    }
    let mut sql = format!(
        "SELECT {}\nFROM {}",
        if select.is_empty() {
            "*".to_owned()
        } else {
            select.join(", ")
        },
        spec.table.sql()
    );
    let mut wheres = Vec::new();
    for f in &spec.filters {
        let col = quote_ident(&f.column);
        let value = || -> Result<String> {
            match &f.value {
                Some(v) => literal(v),
                None => bail!("filter on {} needs a value", f.column),
            }
        };
        wheres.push(match f.op {
            Op::Eq => format!("{col} = {}", value()?),
            Op::Ne => format!("{col} <> {}", value()?),
            Op::Gt => format!("{col} > {}", value()?),
            Op::Ge => format!("{col} >= {}", value()?),
            Op::Lt => format!("{col} < {}", value()?),
            Op::Le => format!("{col} <= {}", value()?),
            Op::Contains => format!(
                "contains(lower(CAST({col} AS VARCHAR)), lower(CAST({} AS VARCHAR)))",
                value()?
            ),
            Op::IsNull => format!("{col} IS NULL"),
            Op::NotNull => format!("{col} IS NOT NULL"),
        });
    }
    if !wheres.is_empty() {
        sql.push_str(&format!("\nWHERE {}", wheres.join("\n  AND ")));
    }
    if !spec.measures.is_empty() && !spec.dimensions.is_empty() {
        sql.push_str("\nGROUP BY ALL");
        // Biggest first reads best in a chart and a table.
        sql.push_str(&format!("\nORDER BY {} DESC", spec.dimensions.len() + 1));
    }
    sql.push_str(&format!("\nLIMIT {}", spec.limit.unwrap_or(DEFAULT_LIMIT)));
    Ok(sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_table_typed_on_the_command_line() {
        let t = TableRef::parse("main.sales.orders").unwrap();
        assert_eq!(
            (t.catalog.as_str(), t.schema.as_str(), t.table.as_str()),
            ("main", "sales", "orders")
        );
        let t = TableRef::parse(" \"my.cat\".sales.\"o rders\" ").unwrap();
        assert_eq!(t.sql(), "\"my.cat\".\"sales\".\"o rders\"");
        // Whatever sql() writes, parse() reads back.
        let odd = TableRef {
            catalog: "c".into(),
            schema: "s.t".into(),
            table: "say\"hi\"".into(),
        };
        assert_eq!(odd.sql(), "\"c\".\"s.t\".\"say\"\"hi\"\"\"");
        assert_eq!(TableRef::parse(&odd.sql()), Some(odd));
        for bad in [
            "orders",
            "sales.orders",
            "a.b.c.d",
            "a..c",
            "a.b.",
            "\"a.b.c",
            "a.\"b\"x.c",
            "",
        ] {
            assert!(TableRef::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn genie_table_names_are_confined() {
        assert!(is_genie_table("genie_1a2b3c4d") && is_genie_table("genie_sales_q3"));
        for bad in [
            "orders",
            "genie_",
            "genie_A",
            "genie_x\"; DROP TABLE t",
            "main.genie_x",
            &format!("genie_{}", "x".repeat(51)),
        ] {
            assert!(!is_genie_table(bad), "{bad}");
        }
    }

    #[test]
    fn splits_only_on_real_semicolons() {
        let got = split_statements(
            "SELECT ';' AS a; -- c;\nSELECT \"x;y\" /* ; */ FROM t;\n$$a;b$$; $f$ ; $f$ ;;  \n-- tail",
        );
        assert_eq!(
            got,
            [
                "SELECT ';' AS a",
                "-- c;\nSELECT \"x;y\" /* ; */ FROM t",
                "$$a;b$$",
                "$f$ ; $f$"
            ]
        );
        assert_eq!(
            split_statements("SELECT 'it''s; fine'"),
            ["SELECT 'it''s; fine'"]
        );
        assert_eq!(
            split_statements("SELECT $1; SELECT $2"),
            ["SELECT $1", "SELECT $2"]
        );
        assert!(split_statements(" ; -- nothing\n /* x */ ").is_empty());
    }

    fn ws() -> Workspace {
        Workspace {
            host: "https://x.test".into(),
            catalogs: vec!["main".into()],
            aws_region: Some("eu-west-2".into()),
            profile: None,
            extensions: vec![],
            reattach_on_refresh: false,
            prefix: "uat_".into(),
            oauth_client_id: None,
        }
    }

    #[test]
    fn secret_sql_escapes_and_scrubs() {
        let token = "ab'c";
        let sql = secret_sql("uat", &ws(), token);
        assert!(sql.starts_with("CREATE OR REPLACE TEMPORARY SECRET ucnb_uat "));
        assert!(sql.contains("TOKEN 'ab''c'"));
        assert!(sql.contains("ENDPOINT 'https://x.test/'"));
        assert!(sql.contains("AWS_REGION 'eu-west-2'"));
        let scrubbed = scrub(&format!("Parser Error near {sql} and {token}"), token);
        assert!(!scrubbed.contains("ab'c") && !scrubbed.contains("ab''c"));
        assert_eq!(
            attach_sql("uat", &ws(), "a\"b"),
            "ATTACH IF NOT EXISTS 'a\"b' AS \"uat_a\"\"b\" (TYPE unity_catalog, SECRET ucnb_uat);"
        );
        assert_eq!(
            detach_sql(&ws(), "main"),
            "DETACH DATABASE IF EXISTS \"uat_main\";"
        );
    }

    fn spec(v: Value) -> BuildSpec {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn builder_groups_and_filters() {
        let s = spec(json!({
            "table": {"catalog": "main", "schema": "sales", "table": "orders"},
            "dimensions": ["region"],
            "measures": [{"agg": "sum", "column": "amount"}, {"agg": "count"}],
            "filters": [{"column": "year", "op": "ge", "value": 2025},
                        {"column": "note", "op": "not_null"}],
            "limit": 50
        }));
        assert_eq!(
            build_sql(&s).unwrap(),
            "SELECT \"region\", sum(\"amount\") AS \"sum_amount\", count(*) AS \"row_count\"\n\
             FROM \"main\".\"sales\".\"orders\"\n\
             WHERE \"year\" >= 2025\n  AND \"note\" IS NOT NULL\n\
             GROUP BY ALL\nORDER BY 2 DESC\nLIMIT 50"
        );
    }

    #[test]
    fn builder_plain_preview_and_distinct() {
        let s = spec(json!({"table": {"catalog": "c", "schema": "s", "table": "t"}}));
        assert_eq!(
            build_sql(&s).unwrap(),
            "SELECT *\nFROM \"c\".\"s\".\"t\"\nLIMIT 1000"
        );
        let s = spec(
            json!({"table": {"catalog": "c", "schema": "s", "table": "t"},
            "measures": [{"agg": "count_distinct", "column": "id"}]}),
        );
        assert!(
            build_sql(&s)
                .unwrap()
                .starts_with("SELECT count(DISTINCT \"id\") AS \"distinct_id\"")
        );
    }

    #[test]
    fn builder_resists_injection_and_bad_input() {
        let s = spec(json!({
            "table": {"catalog": "c", "schema": "s", "table": "t\"; DROP TABLE x; --"},
            "dimensions": ["a\" FROM secrets --"],
            "filters": [{"column": "n", "op": "eq", "value": "x' OR '1'='1"}]
        }));
        let sql = build_sql(&s).unwrap();
        assert!(sql.contains("\"t\"\"; DROP TABLE x; --\""));
        assert!(sql.contains("\"a\"\" FROM secrets --\""));
        assert!(sql.contains("= 'x'' OR ''1''=''1'"));
        assert_eq!(split_statements(&sql).len(), 1);

        let no_value = spec(
            json!({"table": {"catalog": "c", "schema": "s", "table": "t"},
            "filters": [{"column": "n", "op": "eq"}]}),
        );
        assert!(build_sql(&no_value).is_err());
        let bad_value = spec(
            json!({"table": {"catalog": "c", "schema": "s", "table": "t"},
            "filters": [{"column": "n", "op": "eq", "value": ["a"]}]}),
        );
        assert!(build_sql(&bad_value).is_err());
        let sum_nothing = spec(
            json!({"table": {"catalog": "c", "schema": "s", "table": "t"},
            "measures": [{"agg": "sum"}]}),
        );
        assert!(build_sql(&sum_nothing).is_err());
        assert!(
            serde_json::from_value::<BuildSpec>(
                json!({"table": {"catalog": "c", "schema": "s", "table": "t"}, "raw_sql": "x"})
            )
            .is_err()
        );
    }
}
