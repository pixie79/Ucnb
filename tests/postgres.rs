//! A PostgreSQL source through the real binary and the embedded extension.
//! Needs a server and an embedded `postgres_scanner`, so it runs only where
//! `UCNB_TEST_POSTGRES` is set (the `postgres` job in CI).

use std::process::{Command, Output};

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_postgres_database_is_read_as_a_catalog_and_cannot_be_written() {
    let Ok(scope) = std::env::var("UCNB_TEST_POSTGRES") else {
        eprintln!("skipped: UCNB_TEST_POSTGRES is not set");
        return;
    };
    let user = std::env::var("UCNB_TEST_POSTGRES_USER").unwrap();
    let password = std::env::var("UCNB_TEST_POSTGRES_PASSWORD").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("ucnb.toml");
    std::fs::write(
        &config,
        format!("[sources.orders_db]\nkind = 'postgres'\nscope = '{scope}'\nusername = '{user}'\nsecret = 'env:ORDERS_PW'\n"),
    )
    .unwrap();
    let ucnb = |password: &str, args: &[&str]| -> Output {
        Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("--local")
            .args(["--config", config.to_str().unwrap()])
            .env("ORDERS_PW", password)
            // Offline: the extension must come from the binary, not a download.
            .env("XDG_CACHE_HOME", dir.path())
            .args(args)
            .output()
            .unwrap()
    };

    // Read as catalog.schema.table, joined and aggregated like any other table.
    let read = ucnb(
        &password,
        &[
            "sql",
            "SELECT sport, sum(stake) AS total, count(*) AS n FROM orders_db.public.orders GROUP BY sport ORDER BY sport",
        ],
    );
    assert!(read.status.success(), "{}", text(&read.stderr));
    let out = text(&read.stdout);
    assert!(
        out.contains("football") && out.contains("15.50") && out.contains("7.25"),
        "{out}"
    );

    // Never written to, even with --write: the attach is read-only.
    let write = ucnb(
        &password,
        &[
            "--write",
            "sql",
            "INSERT INTO orders_db.public.orders VALUES (9, 'x', 1)",
        ],
    );
    assert!(
        !write.status.success(),
        "a write went through: {}",
        text(&write.stdout)
    );
    let still = ucnb(
        &password,
        &["sql", "SELECT count(*) AS n FROM orders_db.public.orders"],
    );
    assert!(
        text(&still.stdout).contains("| 3 "),
        "{}",
        text(&still.stdout)
    );

    // Nor by any other road, with --write on: an attach of one's own with the stored secret,
    // the pass-through functions, or those functions reached through a built-up string, which
    // gets past ucnb's text check and is stopped by PostgreSQL itself.
    for sneaky in [
        "ATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "/* note */ ATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "ATTACH '' AS w (TYPE postgres); DELETE FROM w.public.orders",
        "-- note\nATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "SELECT * FROM postgres_query('orders_db', 'DELETE FROM orders RETURNING id')",
        "CALL postgres_execute('orders_db', 'DELETE FROM orders')",
        "SELECT * FROM query('SELECT * FROM postgres_' || 'query(''orders_db'', ''DELETE FROM orders RETURNING id'')')",
    ] {
        let out = ucnb(&password, &["--write", "sql", sneaky]);
        assert!(!out.status.success(), "{sneaky}: {}", text(&out.stdout));
    }
    let still = ucnb(
        &password,
        &["sql", "SELECT count(*) AS n FROM orders_db.public.orders"],
    );
    assert!(
        text(&still.stdout).contains("| 3 "),
        "rows were deleted: {}",
        text(&still.stdout)
    );

    // The password is in no text DuckDB will show, and not in an error about it.
    let shown = ucnb(
        &password,
        &[
            "sql",
            "SELECT path FROM duckdb_databases() WHERE database_name = 'orders_db' UNION ALL SELECT secret_string FROM duckdb_secrets()",
        ],
    );
    assert!(shown.status.success(), "{}", text(&shown.stderr));
    assert!(
        !text(&shown.stdout).contains(&password),
        "{}",
        text(&shown.stdout)
    );
    let wrong = ucnb("wrong-password-123", &["sql", "SELECT 1"]);
    assert!(
        !wrong.status.success(),
        "a job must not run with a source that is not ready"
    );
    let err = text(&wrong.stderr);
    assert!(
        err.contains("orders_db") && !err.contains("wrong-password-123"),
        "{err}"
    );
}
