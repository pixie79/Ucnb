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
    let source = format!(
        "[sources.orders_db]\nkind = 'postgres'\nscope = '{scope}'\nusername = '{user}'\nsecret = 'env:ORDERS_PW'\n"
    );
    std::fs::write(&config, &source).unwrap();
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

    // Read-only by default: the write is refused and nothing changes.
    let insert = "INSERT INTO orders_db.public.orders VALUES (9, 'x', 1)";
    let refused = ucnb(&password, &["sql", insert]);
    assert!(
        !refused.status.success(),
        "a write went through without --write: {}",
        text(&refused.stdout)
    );
    let count = |want: &str| {
        let out = ucnb(
            &password,
            &["sql", "SELECT count(*) AS n FROM orders_db.public.orders"],
        );
        assert!(text(&out.stdout).contains(want), "{}", text(&out.stdout));
    };
    count("| 3 ");

    // With --write the same source is writable; put the table back afterwards.
    let wrote = ucnb(&password, &["--write", "sql", insert]);
    assert!(wrote.status.success(), "{}", text(&wrote.stderr));
    count("| 4 ");
    let undo = ucnb(
        &password,
        &[
            "--write",
            "sql",
            "DELETE FROM orders_db.public.orders WHERE id = 9",
        ],
    );
    assert!(undo.status.success(), "{}", text(&undo.stderr));

    // Without --write there is no other road either: an attach of one's own with the stored
    // secret, the pass-through functions, or those functions reached through a built-up string.
    for sneaky in [
        "ATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "/* note */ ATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "ATTACH '' AS w (TYPE postgres); DELETE FROM w.public.orders",
        "-- note\nATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "SELECT * FROM postgres_query('orders_db', 'DELETE FROM orders RETURNING id')",
        "CALL postgres_execute('orders_db', 'DELETE FROM orders')",
        "SELECT * FROM query('SELECT * FROM postgres_' || 'query(''orders_db'', ''DELETE FROM orders RETURNING id'')')",
    ] {
        let out = ucnb(&password, &["sql", sneaky]);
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

    // Without --write the switch is per source, as in the notebook: read_only = false alone
    // leaves a database read-only; the source's own write = true opens it.
    let open = "[server]\nread_only = false\n";
    std::fs::write(&config, format!("{open}{source}")).unwrap();
    let refused = ucnb(&password, &["sql", insert]);
    assert!(
        !refused.status.success(),
        "written without write = true: {}",
        text(&refused.stdout)
    );
    // Nor does write mode let SQL go round a source that is not switched on.
    for sneaky in [
        "ATTACH '' AS w (TYPE postgres, SECRET src_orders_db); DELETE FROM w.public.orders",
        "ATTACH '' AS w (TYPE postgres); DELETE FROM w.public.orders",
        // An address spelled so the guard cannot read it finds no stored credential to use.
        "ATTACH E'\\x70ostgres:dbname=orders host=localhost' AS w; DELETE FROM w.public.orders",
        "CALL postgres_execute('orders_db', 'DELETE FROM orders')",
        "CREATE MACRO gone() AS TABLE SELECT * FROM postgres_query('orders_db', 'DELETE FROM orders RETURNING id'); SELECT * FROM gone()",
    ] {
        let out = ucnb(&password, &["sql", sneaky]);
        assert!(!out.status.success(), "{sneaky}: {}", text(&out.stdout));
    }
    count("| 3 ");
    std::fs::write(&config, format!("{open}{source}write = true\n")).unwrap();
    let wrote = ucnb(&password, &["sql", insert]);
    assert!(wrote.status.success(), "{}", text(&wrote.stderr));
    let undo = ucnb(
        &password,
        &["sql", "DELETE FROM orders_db.public.orders WHERE id = 9"],
    );
    assert!(undo.status.success(), "{}", text(&undo.stderr));
}
