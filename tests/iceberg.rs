//! An Iceberg REST catalog source through the real binary and the embedded extensions.
//! Needs a catalog, a store and the embedded `iceberg` extension, so it runs only where
//! `UCNB_TEST_ICEBERG` is set (the `iceberg` job in CI).

use std::process::{Command, Output};

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn an_iceberg_rest_catalog_is_read_only_until_switched_on() {
    let Ok(catalog) = std::env::var("UCNB_TEST_ICEBERG") else {
        eprintln!("skipped: UCNB_TEST_ICEBERG is not set");
        return;
    };
    let store = std::env::var("UCNB_TEST_ICEBERG_STORE").unwrap();
    let keys = std::env::var("UCNB_TEST_ICEBERG_KEYS").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("ucnb.toml");
    std::fs::write(
        &config,
        format!(
            "[sources.store]\nkind = 's3'\nscope = 's3://warehouse/'\nendpoint = '{store}'\nregion = 'us-east-1'\nsecret = 'env:STORE_KEYS'\n\
             [sources.ice]\nkind = 'iceberg'\nscope = '{catalog}'\nwarehouse = 'demo'\nsecret = 'env:ICE_TOKEN'\n"
        ),
    )
    .unwrap();
    let ucnb = |args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("--local")
            .args(["--config", config.to_str().unwrap()])
            .env("STORE_KEYS", &keys)
            .env("ICE_TOKEN", "catalog-token-789")
            // Offline: the extensions must come from the binary, not a download.
            .env("XDG_CACHE_HOME", dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let ok = |out: Output, what: &str| {
        assert!(
            out.status.success(),
            "{what}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    };

    // Read-only by default: nothing can be made.
    let refused = ucnb(&["sql", "CREATE SCHEMA ice.sales"]);
    assert!(!refused.status.success(), "{}", text(&refused.stdout));

    // With --write the catalog takes a schema, a table and rows.
    ok(
        ucnb(&["--write", "sql", "CREATE SCHEMA ice.sales"]),
        "create schema",
    );
    ok(
        ucnb(&[
            "--write",
            "sql",
            "CREATE TABLE ice.sales.orders (id INTEGER, sport VARCHAR, stake DECIMAL(12,2)); \
             INSERT INTO ice.sales.orders VALUES (1, 'football', 10.50), (2, 'tennis', 7.25), (3, 'football', 5.00)",
        ]),
        "create and fill the table",
    );

    // Read back as catalog.schema.table, without write mode.
    let read = ok(
        ucnb(&[
            "sql",
            "SELECT sport, sum(stake) AS total, count(*) AS n FROM ice.sales.orders GROUP BY sport ORDER BY sport",
        ]),
        "read",
    );
    assert!(
        read.contains("football") && read.contains("15.50") && read.contains("7.25"),
        "{read}"
    );

    // Without --write a row cannot be added, and none was.
    let insert = ucnb(&["sql", "INSERT INTO ice.sales.orders VALUES (9, 'x', 1)"]);
    assert!(!insert.status.success(), "{}", text(&insert.stdout));
    let count = ok(
        ucnb(&["sql", "SELECT count(*) AS n FROM ice.sales.orders"]),
        "count",
    );
    assert!(count.contains("| 3 "), "{count}");

    // The token is in no text DuckDB will show.
    let shown = ok(
        ucnb(&[
            "sql",
            "SELECT path FROM duckdb_databases() WHERE database_name = 'ice' UNION ALL SELECT secret_string FROM duckdb_secrets()",
        ]),
        "what DuckDB shows",
    );
    assert!(!shown.contains("catalog-token-789"), "{shown}");
}
