//! Functions written in Rust, compiled into ucnb and callable from SQL.
//!
//! Use this for logic that is awkward in SQL or must match Rust code used
//! elsewhere. Anything that is a one-line expression belongs in a SQL
//! macro instead. These functions exist only in ucnb: SQL that calls them
//! will not run on Databricks.

use std::sync::Arc;

use anyhow::Result;
use duckdb::Connection;
use duckdb::arrow::array::{Array, AsArray, Float64Array, RecordBatch};
use duckdb::arrow::datatypes::DataType;
use duckdb::vscalar::arrow::{ArrowFunctionSignature, VArrowScalar};

/// Name and one-line help for every function, for the UI and the docs.
pub const FUNCTIONS: &[(&str, &str)] = &[(
    "odds_to_decimal",
    "odds_to_decimal(text): decimal odds from '5/2', '+150', '-200', 'evens' or '3.5'; NULL if it is not a price",
)];

/// Make every function in [`FUNCTIONS`] available on this database.
pub fn register(conn: &Connection) -> Result<()> {
    conn.register_scalar_function::<OddsToDecimal>("odds_to_decimal")?;
    Ok(())
}

/// Decimal odds from a price written as fractional (`5/2`), American
/// (`+150`, `-200`), `evens`, or already decimal (`3.5`). A number with no
/// sign is read as decimal. `None` for anything that is not a valid price.
pub fn odds_to_decimal(text: &str) -> Option<f64> {
    let s = text.trim();
    let decimal = if let Some((num, den)) = s.split_once('/') {
        let (num, den): (f64, f64) = (num.trim().parse().ok()?, den.trim().parse().ok()?);
        (num >= 0.0 && den > 0.0).then_some(num / den + 1.0)?
    } else if matches!(s.to_ascii_lowercase().as_str(), "evens" | "even" | "evs") {
        2.0
    } else if let Some(stake) = s.strip_prefix('-') {
        // American favourite: stake this much to win 100.
        let stake: f64 = stake.parse().ok()?;
        (stake >= 100.0).then_some(100.0 / stake + 1.0)?
    } else if let Some(win) = s.strip_prefix('+') {
        // American outsider: win this much for a stake of 100.
        let win: f64 = win.parse().ok()?;
        (win >= 100.0).then_some(win / 100.0 + 1.0)?
    } else {
        s.parse().ok()?
    };
    (decimal.is_finite() && decimal >= 1.0).then_some(decimal)
}

struct OddsToDecimal;

impl VArrowScalar for OddsToDecimal {
    type State = ();

    fn invoke(
        _: &(),
        input: RecordBatch,
    ) -> std::result::Result<Arc<dyn Array>, Box<dyn std::error::Error>> {
        let prices = input.column(0).as_string::<i32>();
        let out: Float64Array = prices.iter().map(|p| p.and_then(odds_to_decimal)).collect();
        Ok(Arc::new(out))
    }

    fn signatures() -> Vec<ArrowFunctionSignature> {
        vec![ArrowFunctionSignature::exact(
            vec![DataType::Utf8],
            DataType::Float64,
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_price_format_and_rejects_nonsense() {
        for (text, want) in [
            ("5/2", Some(3.5)),
            (" 1 / 4 ", Some(1.25)),
            ("0/1", Some(1.0)),
            ("+150", Some(2.5)),
            ("-200", Some(1.5)),
            ("+100", Some(2.0)),
            ("evens", Some(2.0)),
            ("EVS", Some(2.0)),
            ("3.5", Some(3.5)),
            ("150", Some(150.0)),
            ("0.5", None),
            ("5/0", None),
            ("-5/2", None),
            ("+50", None),
            ("-99", None),
            ("", None),
            ("abc", None),
            ("nan", None),
            ("inf", None),
            ("1/2/3", None),
        ] {
            assert_eq!(odds_to_decimal(text), want, "{text:?}");
        }
    }

    #[test]
    fn every_listed_function_is_registered() {
        let conn = Connection::open_in_memory().unwrap();
        register(&conn).unwrap();
        for (name, help) in FUNCTIONS {
            assert!(
                help.starts_with(name),
                "help for {name} should start with its name"
            );
            let found: i64 = conn
                .query_row(
                    "SELECT count(*) FROM duckdb_functions() WHERE function_name = ?",
                    [name],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(found > 0, "{name} is listed but not registered");
        }
    }
}
