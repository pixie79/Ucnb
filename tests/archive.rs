//! Archive downloads against servers that misbehave.

use axum::Router;
use axum::http::{StatusCode, header};
use axum::routing::get;
use ucnb::archive::Ranged;

async fn open(routes: Router, path: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://127.0.0.1:{}{path}",
        listener.local_addr().unwrap().port()
    );
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let url = reqwest::Url::parse(&url).unwrap();
    match tokio::task::spawn_blocking(move || Ranged::open(url, None))
        .await
        .unwrap()
    {
        Ok(_) => "opened".to_owned(),
        Err(e) => format!("{e:#}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_cannot_send_more_than_was_asked_for() {
    // Asked for one byte, answers 206 with eight megabytes.
    let flood = Router::new().route(
        "/a.zip",
        get(|| async {
            (
                StatusCode::PARTIAL_CONTENT,
                [(header::CONTENT_RANGE, "bytes 0-0/8388608")],
                vec![0u8; 8 << 20],
            )
        }),
    );
    assert!(
        open(flood, "/a.zip")
            .await
            .contains("more than was asked for")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_are_not_followed() {
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = hits.clone();
    let routes = Router::new()
        .route(
            "/a.zip",
            get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/elsewhere.zip")]) }),
        )
        .route(
            "/elsewhere.zip",
            get(move || async move {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                "x"
            }),
        );
    assert!(open(routes, "/a.zip").await.contains("redirects elsewhere"));
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0);
}
