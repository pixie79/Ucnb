//! Browser sign-in against a stand-in workspace. One test: the redirect
//! port is fixed.

use std::sync::{Arc, Mutex};

use axum::extract::Form;
use axum::http::{Request, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tower::ServiceExt;
use ucnb::config::Config;
use ucnb::server::{App, router};

async fn call(app: &Arc<App>, method: &str, path: &str, body: Value) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:8642")
        .header(header::AUTHORIZATION, "Bearer session")
        .header(header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let res = router(Arc::clone(app)).oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn browser_sign_in_exchanges_the_code_and_renews_the_token() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let forms = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
    let (seen, base) = (forms.clone(), host.clone());
    let mock = Router::new()
        .route(
            "/oidc/.well-known/oauth-authorization-server",
            get(move || async move {
                Json(json!({"authorization_endpoint": format!("{base}/oidc/v1/authorize"), "token_endpoint": format!("{base}/oidc/v1/token")}))
            }),
        )
        .route(
            "/oidc/v1/token",
            post(move |Form(f): Form<HashMap<String, String>>| async move {
                let n = {
                    let mut all = seen.lock().unwrap();
                    all.push(f);
                    all.len()
                };
                // Short-lived, so the next use has to renew it.
                Json(json!({"access_token": format!("access-{n}"), "refresh_token": format!("refresh-{n}"), "expires_in": 1}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let cfg = Config::parse(&format!(
        "[workspaces.prod]\nhost = '{host}'\ncatalogs = ['sales']\n"
    ))
    .unwrap();
    let app = App::new(cfg, "session".into(), 8642).unwrap();

    let started = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    let url = reqwest::Url::parse(started["url"].as_str().expect("an address to open")).unwrap();
    assert!(
        url.as_str()
            .starts_with(&format!("{host}/oidc/v1/authorize?"))
    );
    let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        (q["client_id"].as_str(), q["redirect_uri"].as_str()),
        ("databricks-cli", "http://localhost:8020")
    );
    assert_eq!(q["code_challenge_method"], "S256");

    // A second sign-in cannot start while one is waiting.
    let busy = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    assert!(
        busy["error"]
            .as_str()
            .unwrap()
            .contains("another sign-in is in progress"),
        "{busy}"
    );

    // Someone else's link (wrong state) is refused and reaches no token endpoint.
    let http = reqwest::Client::new();
    let forged = http
        .get("http://127.0.0.1:8020/?code=stolen&state=guess")
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 400);
    assert!(forms.lock().unwrap().is_empty());
    assert_eq!(app.workspaces["prod"].auth.kind(), None);

    // The real browser comes back with our state.
    let back = http
        .get("http://127.0.0.1:8020/")
        .query(&[("code", "the-code"), ("state", q["state"].as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(back.status(), 200);
    let page = back.text().await.unwrap();
    assert!(
        page.starts_with("Signed in.") && !page.contains("the-code"),
        "{page}"
    );

    let auth = &app.workspaces["prod"].auth;
    // The page is answered first; the code is exchanged straight after.
    for _ in 0..50 {
        if auth.kind().is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(auth.kind().as_deref(), Some("external-browser"));
    {
        let sent = forms.lock().unwrap();
        assert_eq!(sent[0]["grant_type"], "authorization_code");
        assert_eq!(sent[0]["code"], "the-code");
        assert_eq!(sent[0]["redirect_uri"], "http://localhost:8020");
        // PKCE: the verifier sent to the token endpoint matches the challenge the browser carried.
        assert_eq!(
            B64URL.encode(Sha256::digest(sent[0]["code_verifier"].as_bytes())),
            q["code_challenge"]
        );
    }

    // The token lasts a second; after that the SDK renews it with the refresh token.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let bearer = auth.bearer().await.unwrap();
    {
        let sent = forms.lock().unwrap();
        assert!(
            sent.iter()
                .any(|f| f["grant_type"] == "refresh_token" && f["refresh_token"] == "refresh-1"),
            "{sent:?}"
        );
        assert!(
            bearer.starts_with("access-") && bearer != "access-1",
            "{bearer}"
        );
    }

    // Status names the sign-in and never a token; the listener is gone.
    // "done" is reported once the catalogs have been tried as well (here that fails: no extension).
    let mut status = Value::Null;
    for _ in 0..300 {
        status = call(&app, "GET", "/api/status", Value::Null).await;
        if status["workspaces"][0]["sign_in"] != "pending" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(status["workspaces"][0]["auth_type"], "external-browser");
    assert_eq!(status["workspaces"][0]["sign_in"], "done");
    assert!(!status.to_string().contains("access-") && !status.to_string().contains("refresh-"));
    assert!(http.get("http://127.0.0.1:8020/").send().await.is_err());

    // Pasting a token afterwards replaces the browser sign-in.
    auth.login(Some("pasted".into())).await.unwrap();
    assert_eq!(auth.bearer().await.unwrap(), "pasted");
}

/// Behind a hub the browser is on another computer, so it comes back to the hub's
/// address and through it to the session, which knows its own sign-in by its `state`.
#[tokio::test]
async fn behind_a_hub_the_browser_comes_back_through_the_hub() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let forms = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
    let held = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = held.clone();
    let (seen, base) = (forms.clone(), host.clone());
    let mock = Router::new()
        .route(
            "/oidc/.well-known/oauth-authorization-server",
            get(move || async move {
                // Slow enough for a second sign-in to be asked for meanwhile.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                Json(json!({"authorization_endpoint": format!("{base}/oidc/v1/authorize"), "token_endpoint": format!("{base}/oidc/v1/token")}))
            }),
        )
        .route(
            "/oidc/v1/token",
            post(move |Form(f): Form<HashMap<String, String>>| async move {
                seen.lock().unwrap().push(f);
                // Held until the test has tried something else meanwhile.
                gate.acquire().await.unwrap().forget();
                Json(json!({"access_token": "access", "refresh_token": "refresh", "expires_in": 3600}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });

    let new_app = || {
        let cfg = Config::parse(&format!(
            "[workspaces.prod]\nhost = '{host}'\ncatalogs = ['sales']\noauth_client_id = 'ucnb-app'\n[workspaces.dev]\nhost = '{host}'\ncatalogs = ['dev']\noauth_client_id = 'ucnb-app'\n"
        ))
        .unwrap();
        App::new(cfg, "session".into(), 8642).unwrap()
    };
    // A session of a hub that has no address of its own cannot do a browser sign-in,
    // wherever it listens, and says so.
    let app = new_app();
    app.hub.set(None).unwrap();
    let refused = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    assert!(
        refused["error"].as_str().unwrap().contains("paste a token"),
        "{refused}"
    );

    let app = new_app();
    app.any_host
        .store(true, std::sync::atomic::Ordering::Relaxed);
    app.hub
        .set(Some("https://ucnb.example.com".into()))
        .unwrap();
    // Starting another workspace's sign-in ends the one that was waiting, and says so.
    call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "dev"}),
    )
    .await;
    let started = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    let url = reqwest::Url::parse(started["url"].as_str().expect("an address to open")).unwrap();
    let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        (q["client_id"].as_str(), q["redirect_uri"].as_str()),
        ("ucnb-app", "https://ucnb.example.com/api/auth/callback")
    );

    let sign_in = |status: &Value, name: &str| {
        let ws = status["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == name)
            .unwrap();
        (
            ws["sign_in"].as_str().unwrap().to_owned(),
            ws["auth_error"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let now = call(&app, "GET", "/api/status", Value::Null).await;
    assert_eq!(sign_in(&now, "prod").0, "pending");
    let (dev, why) = sign_in(&now, "dev");
    assert!(dev == "failed" && why.contains("another sign-in"), "{now}");

    let back = |query: String, token: &'static str| {
        let app = Arc::clone(&app);
        async move {
            let req = Request::builder()
                .uri(format!("/api/auth/callback?{query}"))
                .header(header::HOST, "10.0.0.7:8642")
                .header(header::AUTHORIZATION, token)
                .body(axum::body::Body::empty())
                .unwrap();
            let res = router(app).oneshot(req).await.unwrap();
            let status = res.status().as_u16();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    // Only the hub may call, and only with the state of the sign-in that was started.
    assert_eq!(
        back(format!("code=c&state={}", q["state"]), "Bearer wrong")
            .await
            .0,
        401
    );
    let (status, page) = back("code=stolen&state=guess".into(), "Bearer session").await;
    assert_eq!(status, 400);
    assert!(
        !page.contains("stolen") && forms.lock().unwrap().is_empty(),
        "{page}"
    );
    assert_eq!(app.workspaces["prod"].auth.kind(), None);

    // The guess did not end the real sign-in. While its code is being exchanged,
    // another sign-in cannot start and then be finished over by this one.
    let returning = tokio::spawn(back(
        format!("code=the-code&state={}", q["state"]),
        "Bearer session",
    ));
    for _ in 0..500 {
        if !forms.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !forms.lock().unwrap().is_empty(),
        "the code was never exchanged"
    );
    let early = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    assert!(
        early["error"]
            .as_str()
            .unwrap()
            .contains("just being finished"),
        "{early}"
    );
    held.add_permits(1);
    let (status, page) = returning.await.unwrap();
    assert_eq!(
        (status, page.as_str()),
        (200, "Signed in. You can close this tab.")
    );
    assert_eq!(
        app.workspaces["prod"].auth.kind().as_deref(),
        Some("external-browser")
    );
    {
        let sent = forms.lock().unwrap();
        assert_eq!(sent[0]["code"], "the-code");
        assert_eq!(
            sent[0]["redirect_uri"],
            "https://ucnb.example.com/api/auth/callback"
        );
    }
    // Used once: the same link again is nobody's sign-in.
    assert_eq!(
        back(
            format!("code=the-code&state={}", q["state"]),
            "Bearer session"
        )
        .await
        .0,
        400
    );

    // Refused on Databricks' page: it comes back with no code.
    let again = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    let url = reqwest::Url::parse(again["url"].as_str().unwrap()).unwrap();
    let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let (status, _) = back(
        format!("error=access_denied&state={}", q["state"]),
        "Bearer session",
    )
    .await;
    assert_eq!(status, 400);
    let now = call(&app, "GET", "/api/status", Value::Null).await;
    assert_eq!(sign_in(&now, "prod").0, "failed", "{now}");

    // A token pasted after a browser sign-in set out supersedes it: when the browser
    // comes back, its code is not even exchanged.
    let out = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    let url = reqwest::Url::parse(out["url"].as_str().unwrap()).unwrap();
    let q: HashMap<_, _> = url.query_pairs().into_owned().collect();
    call(
        &app,
        "POST",
        "/api/auth/connect",
        json!({"workspace": "dev", "token": "pasted"}),
    )
    .await;
    let exchanged = forms.lock().unwrap().len();
    let (status, _) = back(format!("code=late&state={}", q["state"]), "Bearer session").await;
    assert_eq!(status, 400);
    assert_eq!(forms.lock().unwrap().len(), exchanged);
    let now = call(&app, "GET", "/api/status", Value::Null).await;
    let (prod, why) = sign_in(&now, "prod");
    assert!(prod == "failed" && why.contains("in its place"), "{now}");

    // Two asked for almost at once: the earlier, still finding out where to sign in,
    // gives way to the later.
    let earlier = tokio::spawn({
        let app = Arc::clone(&app);
        async move {
            call(
                &app,
                "POST",
                "/api/auth/browser",
                json!({"workspace": "dev"}),
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let later = call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "prod"}),
    )
    .await;
    let earlier = earlier.await.unwrap();
    assert!(
        earlier["error"].as_str().unwrap().contains("in its place"),
        "{earlier}"
    );
    assert!(later["url"].is_string(), "{later}");

    // Started and never finished (the tab was closed): given up on by itself.
    app.sign_in_seconds
        .store(1, std::sync::atomic::Ordering::Relaxed);
    call(
        &app,
        "POST",
        "/api/auth/browser",
        json!({"workspace": "dev"}),
    )
    .await;
    let now = call(&app, "GET", "/api/status", Value::Null).await;
    assert_eq!(sign_in(&now, "dev").0, "pending");
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let now = call(&app, "GET", "/api/status", Value::Null).await;
    let (dev, why) = sign_in(&now, "dev");
    assert!(
        dev == "failed" && why.contains("not finished in time"),
        "{now}"
    );
}
