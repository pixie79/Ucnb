//! A Delta Sharing share through a stand-in sharing server: listing in pages, table queries,
//! partition values, tables left out, and the views DuckDB then reads.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::Router;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use serde_json::json;
use ucnb::config::Config;
use ucnb::engine::Engine;
use ucnb::server::App;

const TOKEN: &str = "share-token-123";

fn allowed(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .is_some_and(|v| v == format!("Bearer {TOKEN}").as_str())
}

#[tokio::test]
async fn a_share_is_read_as_views_and_kept_out_of_reach_of_writes() {
    let dir = tempfile::tempdir().unwrap();
    // Two files of one partitioned table; the partition column is not in the files.
    let maker = Engine::open(100).unwrap();
    // A folder named like a partition, with a value the server does not give: DuckDB must
    // take the server's.
    std::fs::create_dir(dir.path().join("shop=99")).unwrap();
    let file = |n: u8| dir.path().join(format!("shop=99/part{n}.parquet"));
    for (n, rows) in [(7u8, "(1, 10.50), (2, 5.00)"), (8u8, "(3, 7.25)")] {
        maker
            .run(
                &format!(
                    "COPY (SELECT * FROM (VALUES {rows}) t(id, stake)) TO '{}' (FORMAT PARQUET)",
                    file(n).display()
                ),
                false,
                None,
            )
            .unwrap();
    }
    let reply = |shop: u8| {
        json!({"file": {"url": file(shop).to_str().unwrap(), "id": shop.to_string(),
                        "partitionValues": {"shop": shop.to_string()}, "size": 1}})
        .to_string()
    };
    let orders = format!(
        "{}\n{}\n{}\n{}\n",
        json!({"protocol": {"minReaderVersion": 1}}),
        json!({"metaData": {"id": "t", "format": {"provider": "parquet"}, "partitionColumns": ["shop"],
               "schemaString": json!({"type": "struct", "fields": [
                   {"name": "id", "type": "integer"}, {"name": "stake", "type": "decimal(12,2)"},
                   {"name": "shop", "type": "integer"},
                   // Added to the table since these files were written.
                   {"name": "note", "type": "string"}]}).to_string()}}),
        reply(7),
        reply(8),
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let pages = Arc::clone(&asked);
    let withdrawn = Arc::new(AtomicBool::new(false));
    let gone = Arc::clone(&withdrawn);
    let routes = Router::new()
        .route(
            "/shares/my_share/all-tables",
            get(move |headers: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>| {
                let (pages, gone) = (Arc::clone(&pages), Arc::clone(&gone));
                async move {
                    if !allowed(&headers) {
                        // A server that repeats what it was sent, token and all.
                        let sent = headers[header::AUTHORIZATION].to_str().unwrap();
                        return (StatusCode::UNAUTHORIZED, format!("who is {sent}?"));
                    }
                    if gone.load(Ordering::Relaxed) {
                        return (StatusCode::OK, json!({"items": []}).to_string());
                    }
                    pages.fetch_add(1, Ordering::Relaxed);
                    // Two pages: the client must follow the token.
                    let body = match q.get("pageToken").map(String::as_str) {
                        None => json!({"items": [{"name": "orders", "schema": "sales", "share": "my_share"}],
                                       "nextPageToken": "more"}),
                        Some("more") => json!({"items": [{"name": "fancy", "schema": "sales", "share": "my_share"}]}),
                        Some(other) => panic!("unexpected page {other}"),
                    };
                    (StatusCode::OK, body.to_string())
                }
            }),
        )
        .route(
            "/shares/my_share/schemas/sales/tables/orders/query",
            post(move |headers: HeaderMap| {
                let orders = orders.clone();
                async move {
                    assert!(allowed(&headers));
                    assert_eq!(headers["delta-sharing-capabilities"], "responseformat=parquet");
                    orders
                }
            }),
        )
        .route(
            "/shares/my_share/schemas/sales/tables/fancy/query",
            // A table the server will not serve this way: left out, not a failure.
            post(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    json!({"errorCode": "UNSUPPORTED_OPERATION", "message": "not this table"}).to_string(),
                )
            }),
        )
        .route(
            "/shares/loop/all-tables",
            // A server that never finishes its list.
            get(|| async {
                json!({"items": [{"name": "t", "schema": "s", "share": "loop"}], "nextPageToken": "again"})
                    .to_string()
            }),
        )
        .route(
            "/shares/echo/all-tables",
            // A reply that is not a list, and carries the token it was sent.
            get(|headers: HeaderMap| async move {
                json!({"items": headers[header::AUTHORIZATION].to_str().unwrap()}).to_string()
            }),
        )
        .route(
            "/shares/loop/schemas/s/tables/t/query",
            post(|| async { String::new() }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!(
        "http://127.0.0.1:{}/",
        listener.local_addr().unwrap().port()
    );
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

    // SAFETY: set before anything else in this test process reads the environment.
    unsafe {
        std::env::set_var("UCNB_SHARE_TOKEN", TOKEN);
        std::env::set_var("UCNB_WRONG_TOKEN", "not-the-token-456");
    }
    let shared = |share: &str, secret: &str| {
        Config::parse(&format!(
            "[sources.partner]\nkind = 'delta_sharing'\nscope = '{server}'\nshare = '{share}'\nsecret = 'env:{secret}'\n"
        ))
        .unwrap()
    };
    let config = |secret: &str| shared("my_share", secret);
    let app = App::new(config("UCNB_SHARE_TOKEN"), "session".into(), 0).unwrap();
    app.connect_source("partner").await.unwrap();
    assert_eq!(
        asked.load(Ordering::Relaxed),
        2,
        "both pages of the table list"
    );

    let out = dir.path().join("out.csv");
    let engine = Arc::clone(&app.engine);
    let target = out.clone();
    tokio::task::spawn_blocking(move || {
        // A read-only request reads the share, with the partition column typed.
        assert!(
            engine
                .export(
                    "SELECT shop, count(*) AS n, sum(stake) AS total, typeof(shop) AS kind, count(note) AS notes, typeof(any_value(note)) AS note_kind FROM partner.sales.orders GROUP BY ALL ORDER BY shop",
                    true,
                    &target,
                )
                .unwrap()
        );
        // The table this client cannot read is simply not there.
        assert!(engine.run("SELECT * FROM partner.sales.fancy", true, None).is_err());
        // And nothing is written through a share.
        assert!(
            engine
                .run("INSERT INTO partner.sales.orders VALUES (9, 1, 7)", false, None)
                .is_err()
        );
    })
    .await
    .unwrap();
    let csv = std::fs::read_to_string(&out).unwrap();
    // The server's partition values, not the folder's 99; the new column is there, and NULL.
    assert!(
        csv.contains("7,2,15.50,INTEGER,0,VARCHAR") && csv.contains("8,1,7.25,INTEGER,0,VARCHAR"),
        "{csv}"
    );

    // Connecting again (the hourly refresh) replaces the views in place.
    app.connect_source("partner").await.unwrap();

    // A wrong token fails without the token in the message, though the server repeated it.
    let wrong = App::new(config("UCNB_WRONG_TOKEN"), "session".into(), 0).unwrap();
    let err = format!("{:#}", wrong.connect_source("partner").await.unwrap_err());
    assert!(
        err.contains("401") && err.contains("who is") && !err.contains("not-the-token-456"),
        "{err}"
    );

    // A list that repeats itself is an error, not an endless wait.
    let looping = App::new(shared("loop", "UCNB_SHARE_TOKEN"), "session".into(), 0).unwrap();
    let err = format!("{:#}", looping.connect_source("partner").await.unwrap_err());
    assert!(err.contains("repeats itself"), "{err}");

    // A reply that cannot be read does not put the token in the error either.
    let echo = App::new(shared("echo", "UCNB_SHARE_TOKEN"), "session".into(), 0).unwrap();
    let err = format!("{:#}", echo.connect_source("partner").await.unwrap_err());
    assert!(
        err.contains("list of tables") && !err.contains(TOKEN),
        "{err}"
    );

    // When the provider stops sharing a table, the next refresh takes its view away.
    withdrawn.store(true, Ordering::Relaxed);
    app.connect_source("partner").await.unwrap();
    let engine = Arc::clone(&app.engine);
    tokio::task::spawn_blocking(move || {
        assert!(
            engine
                .run("SELECT * FROM partner.sales.orders", true, None)
                .is_err()
        );
    })
    .await
    .unwrap();
}
