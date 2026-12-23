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

#[tokio::test(flavor = "multi_thread")]
async fn a_short_or_misplaced_range_is_an_error_not_a_crash() {
    use std::io::{Read, Seek, SeekFrom};
    // The size probe is honest; every later range comes back as one byte from the wrong place.
    let routes = Router::new().route(
        "/a.zip",
        get(|h: axum::http::HeaderMap| async move {
            let honest = h[header::RANGE] == "bytes=0-0";
            let range = if honest {
                "bytes 0-0/100000"
            } else {
                "bytes 5-5/100000"
            };
            (
                StatusCode::PARTIAL_CONTENT,
                [(header::CONTENT_RANGE, range)],
                vec![0u8; 1],
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = reqwest::Url::parse(&format!(
        "http://127.0.0.1:{}/a.zip",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let read = tokio::task::spawn_blocking(move || {
        let mut input = Ranged::open(url, None).unwrap();
        input.seek(SeekFrom::End(-1)).unwrap();
        input.read(&mut [0u8; 1]).map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    assert!(read.unwrap_err().contains("different range"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_whole_file_is_not_accepted_for_a_range_in_the_middle() {
    use std::io::{Read, Seek, SeekFrom};
    // Honest about the size, then ignores `Range` and sends the file from the start.
    let routes = Router::new().route(
        "/a.zip",
        get(|h: axum::http::HeaderMap| async move {
            match h[header::RANGE] == "bytes=0-0" {
                true => (
                    StatusCode::PARTIAL_CONTENT,
                    [(header::CONTENT_RANGE, "bytes 0-0/400000")],
                    vec![7u8; 1],
                ),
                false => (
                    StatusCode::OK,
                    [(header::CONTENT_RANGE, "")],
                    vec![7u8; 1000],
                ),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = reqwest::Url::parse(&format!(
        "http://127.0.0.1:{}/a.zip",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let read = tokio::task::spawn_blocking(move || {
        let mut input = Ranged::open(url, None).unwrap();
        input.seek(SeekFrom::Start(100_000)).unwrap();
        input.read(&mut [0u8; 1]).map_err(|e| e.to_string())
    })
    .await
    .unwrap();
    assert!(read.unwrap_err().contains("partial downloads"));
}
