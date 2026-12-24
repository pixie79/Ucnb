//! Secret stores for external sources, against stand-in AWS Secrets
//! Manager and Databricks endpoints. One test, because it sets process
//! environment variables for the AWS SDK.

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Request, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use tower::ServiceExt;
use ucnb::config::Config;
use ucnb::server::{App, router};
use ucnb::sources::{SecretRef, fetch};

async fn serve(routes: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    host
}

#[tokio::test]
async fn secrets_come_from_env_aws_and_databricks() {
    let seen = Arc::new(Mutex::new(Vec::new()));

    // AWS Secrets Manager speaks JSON-RPC over POST / with a target header.
    let aws_seen = seen.clone();
    let aws = serve(Router::new().route(
        "/",
        post(move |h: HeaderMap, body: String| async move {
            // (AWS sends `application/x-amz-json-1.1`, so parse the body by hand.)
            let b: Value = serde_json::from_str(&body).unwrap();
            let signed = h.get(header::AUTHORIZATION).is_some_and(|a| a.to_str().unwrap().starts_with("AWS4-HMAC-SHA256 Credential=AKIDTEST/"));
            aws_seen.lock().unwrap().push(format!("aws {} signed={signed}", h["x-amz-target"].to_str().unwrap()));
            let aws_json = [(header::CONTENT_TYPE, "application/x-amz-json-1.1")];
            match b["SecretId"].as_str() {
                Some("ref/prices-reader") => (
                    axum::http::StatusCode::OK,
                    aws_json,
                    json!({"Name": "ref/prices-reader", "ARN": "arn:aws:secretsmanager:eu-west-2:1:secret:x", "VersionId": "v1",
                        "SecretString": "{\"access_key_id\": \"AKIDREF\", \"secret_access_key\": \"refsecret\"}"}).to_string(),
                ),
                _ => (
                    axum::http::StatusCode::BAD_REQUEST,
                    aws_json,
                    json!({"__type": "ResourceNotFoundException", "message": "Secrets Manager can't find the specified secret."}).to_string(),
                ),
            }
        }),
    ))
    .await;
    // SAFETY: this is the only test in this binary, so nothing else reads the environment concurrently.
    unsafe {
        std::env::set_var("AWS_ENDPOINT_URL", &aws);
        std::env::set_var("AWS_ACCESS_KEY_ID", "AKIDTEST");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "test");
        std::env::set_var("AWS_REGION", "eu-west-2");
        std::env::set_var("AWS_EC2_METADATA_DISABLED", "true");
        std::env::set_var("UCNB_TEST_TOKEN", "from-the-environment");
    }

    let dbx_seen = seen.clone();
    let lake_seen = seen.clone();
    let lakebase = post(move |h: HeaderMap, Json(b): Json<Value>| async move {
        let endpoint = b["endpoint"].as_str().unwrap_or("").to_owned();
        lake_seen.lock().unwrap().push(format!(
            "lakebase {endpoint} [{}]",
            h[header::AUTHORIZATION].to_str().unwrap()
        ));
        let ok = axum::http::StatusCode::OK;
        match endpoint.as_str() {
            "projects/p/branches/b/endpoints/e" => (
                ok,
                Json(json!({"token": "db-token", "expire_time": "2026-12-24T09:00:00Z"})),
            ),
            "projects/p/branches/b/endpoints/empty" => (ok, Json(json!({}))),
            _ => (
                axum::http::StatusCode::NOT_FOUND,
                Json(json!({"error_code": "NOT_FOUND", "message": "endpoint does not exist"})),
            ),
        }
    });
    let dbx = serve(
        Router::new()
            .route("/api/2.0/postgres/credentials", lakebase)
            .route(
                "/api/2.0/secrets/get",
                get(
                    move |q: axum::extract::Query<Value>, h: HeaderMap| async move {
                        dbx_seen.lock().unwrap().push(format!(
                            "databricks {}/{} [{}]",
                            q["scope"].as_str().unwrap(),
                            q["key"].as_str().unwrap(),
                            h[header::AUTHORIZATION].to_str().unwrap()
                        ));
                        Json(json!({"key": q["key"], "value": B64.encode("partner-token")}))
                    },
                ),
            ),
    )
    .await;

    let app = App::new(
        Config::parse(&format!(
            "[workspaces.prod]\nhost = '{dbx}'\ncatalogs = ['sales']\n\
             [sources.ref]\nkind = 's3'\nscope = 's3://ref-bucket/prices/'\nsecret = 'aws-sm:ref/prices-reader'\n\
             [sources.api]\nkind = 'http'\nscope = 'https://api.partner.test/'\nsecret = 'databricks:prod/etl/partner-token'"
        ))
        .unwrap(),
        "session".into(),
        8642,
    )
    .unwrap();
    app.workspaces["prod"]
        .auth
        .login(Some("dbx-token".into()))
        .await
        .unwrap();
    let api = |w: &str| app.workspace(Some(w))?.1.auth.api();

    assert_eq!(
        fetch(&SecretRef::parse("env:UCNB_TEST_TOKEN").unwrap(), api)
            .await
            .unwrap(),
        "from-the-environment"
    );
    assert!(
        fetch(&SecretRef::parse("env:UCNB_NOT_SET").unwrap(), api)
            .await
            .is_err()
    );

    let keys = fetch(&SecretRef::parse("aws-sm:ref/prices-reader").unwrap(), api)
        .await
        .unwrap();
    assert!(keys.contains("AKIDREF"));
    assert_eq!(
        fetch(
            &SecretRef::parse("aws-sm:ref/prices-reader#secret_access_key").unwrap(),
            api
        )
        .await
        .unwrap(),
        "refsecret"
    );
    let missing = fetch(&SecretRef::parse("aws-sm:nope").unwrap(), api)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        missing.contains("AWS Secrets Manager") && missing.contains("can't find"),
        "{missing}"
    );

    assert_eq!(
        fetch(
            &SecretRef::parse("databricks:prod/etl/partner-token").unwrap(),
            api
        )
        .await
        .unwrap(),
        "partner-token"
    );
    assert!(
        fetch(&SecretRef::parse("databricks:uat/etl/x").unwrap(), api)
            .await
            .is_err(),
        "unknown workspace"
    );

    // A Lakebase password is asked of the workspace, with the user's sign-in, for one endpoint.
    let lake = |endpoint: &str| {
        SecretRef::parse(&format!(
            "lakebase:prod/projects/p/branches/b/endpoints/{endpoint}"
        ))
        .unwrap()
    };
    assert_eq!(fetch(&lake("e"), api).await.unwrap(), "db-token");
    let none = fetch(&lake("empty"), api).await.unwrap_err().to_string();
    assert!(none.contains("no database credential"), "{none}");
    let missing = format!("{:#}", fetch(&lake("gone"), api).await.unwrap_err());
    assert!(missing.contains("does not exist"), "{missing}");
    assert!(
        fetch(&SecretRef::parse("lakebase:uat/projects/p").unwrap(), api)
            .await
            .is_err(),
        "unknown workspace"
    );

    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.contains(&"aws secretsmanager.GetSecretValue signed=true".to_owned()),
        "{seen:?}"
    );
    assert!(
        seen.contains(&"databricks etl/partner-token [Bearer dbx-token]".to_owned()),
        "{seen:?}"
    );
    assert!(
        seen.contains(&"lakebase projects/p/branches/b/endpoints/e [Bearer dbx-token]".to_owned()),
        "{seen:?}"
    );

    // Status says what each source is and whether it is ready, and nothing
    // about the credential or where it is kept.
    let req = Request::builder()
        .uri("/api/status")
        .header(header::HOST, "127.0.0.1:8642")
        .header(header::AUTHORIZATION, "Bearer session")
        .body(axum::body::Body::empty())
        .unwrap();
    let res = router(Arc::clone(&app)).oneshot(req).await.unwrap();
    let text = String::from_utf8(
        axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let status: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        status["sources"][1],
        json!({"name": "ref", "kind": "s3", "database": false, "scope": "s3://ref-bucket/prices/", "ready": false, "error": null})
    );
    assert!(
        !text.contains("aws-sm")
            && !text.contains("partner-token")
            && !text.contains("prices-reader"),
        "{text}"
    );
    assert_eq!(status["functions"][0][0], "odds_to_decimal");
}
