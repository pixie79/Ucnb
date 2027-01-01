//! `ucnb hub`: a ucnb for each person, behind one address.
use std::time::Duration;

use reqwest::StatusCode;

struct Hub {
    child: std::process::Child,
    base: String,
    http: reqwest::Client,
}

impl Hub {
    /// One call as `user` ("" for nobody); the status and the body's text.
    async fn call(
        &self,
        user: &str,
        sql: Option<&str>,
        extra: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let mut req = match sql {
            Some(sql) => self
                .http
                .post(format!("{}/api/query", self.base))
                .header("content-type", "application/json")
                .body(serde_json::json!({"sql": sql}).to_string()),
            None => self.http.get(format!("{}/hub/status", self.base)),
        };
        if !user.is_empty() {
            req = req.header("x-user", user);
        }
        for (name, value) in extra {
            req = req.header(*name, *value);
        }
        let res = req.send().await.unwrap();
        (res.status(), res.text().await.unwrap())
    }

    /// Wait until the hub reports this many sessions and spares.
    async fn settles(&self, sessions: u64, spares: u64) {
        let want = serde_json::json!({"sessions": sessions, "spares": spares});
        let mut last = String::new();
        for _ in 0..300 {
            if let Ok(res) = self
                .http
                .get(format!("{}/hub/status", self.base))
                .header("x-user", "watch")
                .send()
                .await
            {
                last = res.text().await.unwrap();
                if serde_json::from_str::<serde_json::Value>(&last)
                    .ok()
                    .as_ref()
                    == Some(&want)
                {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("wanted {want}, last saw {last}");
    }
}

/// The environment of every session started with this config file.
#[cfg(target_os = "linux")]
fn sessions(config: &std::path::Path) -> Vec<String> {
    let wanted = config.to_string_lossy().into_owned();
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let read = |file: &str| {
                String::from_utf8_lossy(&std::fs::read(entry.path().join(file)).unwrap_or_default())
                    .into_owned()
            };
            let cmd = read("cmdline");
            (cmd.contains(&wanted) && cmd.contains("--port")).then(|| read("environ"))
        })
        .collect()
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_person_gets_a_ucnb_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[server]\nread_only = false\n[hub]\nlisten = \"127.0.0.1:{port}\"\nuser_header = \"X-User\"\nidle_seconds = 3\nspare = 1\nmax_sessions = 2\n"),
    )
    .unwrap();
    let hub = Hub {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&config)
            // A sign-in of the hub's own must not reach a session.
            .env("DATABRICKS_TOKEN", "the-hubs-own")
            .spawn()
            .unwrap(),
        base: format!("http://127.0.0.1:{port}"),
        http: reqwest::Client::new(),
    };
    // A spare is started before anyone arrives.
    hub.settles(0, 1).await;

    // Nobody: the proxy in front did not name anyone.
    assert_eq!(
        hub.call("", Some("SELECT 1"), &[]).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Alice takes the spare, and another is started behind her.
    let (status, body) = hub
        .call(
            "alice",
            Some("CREATE TABLE t AS SELECT 7 AS n; SELECT n FROM t"),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The sessions were started without the hub's own Databricks sign-in.
    #[cfg(target_os = "linux")]
    {
        let found = sessions(&config);
        assert!(!found.is_empty());
        for env in found {
            assert!(
                env.contains("UCNB_SESSION_TOKEN=") && !env.contains("DATABRICKS_TOKEN"),
                "{env}"
            );
        }
    }
    hub.settles(1, 1).await;

    // Bob's is another engine: Alice's table is not in it.
    let (status, body) = hub.call("bob", Some("SELECT * FROM t"), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        hub.call("alice", Some("SELECT * FROM t"), &[]).await.0,
        StatusCode::OK
    );
    // Two is the limit here; the spare is not kept beyond it.
    hub.settles(2, 0).await;
    let (status, body) = hub.call("carol", Some("SELECT 1"), &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("every session is in use"), "{body}");

    // Another site cannot act as Alice through her browser.
    let own = format!("http://127.0.0.1:{port}");
    for (extra, want) in [
        (("origin", "https://evil.test"), StatusCode::FORBIDDEN),
        (("sec-fetch-site", "cross-site"), StatusCode::FORBIDDEN),
        (("origin", own.as_str()), StatusCode::OK),
        (("sec-fetch-site", "same-origin"), StatusCode::OK),
        // Whatever the browser sends as a token, the hub's is used.
        (("authorization", "Bearer null"), StatusCode::OK),
    ] {
        assert_eq!(
            hub.call("alice", Some("SELECT 1"), &[extra]).await.0,
            want,
            "{extra:?}"
        );
    }
    // Coming back from Databricks' sign-in page is let through to the session (which
    // has no sign-in waiting here), though it is another site that sent the browser.
    let from_elsewhere = |path: &'static str| {
        let req = hub
            .http
            .get(format!("{own}{path}"))
            .header("x-user", "alice")
            .header("sec-fetch-site", "cross-site");
        async move { req.send().await.unwrap().status() }
    };
    assert_eq!(
        from_elsewhere("/api/auth/callback?code=c&state=s").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(from_elsewhere("/api/status").await, StatusCode::FORBIDDEN);
    // Python's own entrance is not reachable from outside, and the notebook page is.
    let res = hub
        .http
        .post(format!("{own}/py/sql"))
        .header("x-user", "alice")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let page = hub
        .http
        .get(&own)
        .header("x-user", "alice")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(page.text().await.unwrap().contains("<title>"));

    // Left alone, the sessions are stopped, and a spare is kept again.
    hub.settles(0, 1).await;
    let (status, body) = hub.call("alice", Some("SELECT * FROM t"), &[]).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a new session has no table: {body}"
    );

    // Killed outright, with no chance to tidy up, its sessions still end (Linux).
    #[cfg(target_os = "linux")]
    {
        let other = dir.path().join("other.toml");
        std::fs::write(
            &other,
            "[hub]\nlisten = \"127.0.0.1:0\"\nuser_header = \"x-user\"\nspare = 1\n",
        )
        .unwrap();
        let mut second = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&other)
            .spawn()
            .unwrap();
        let count = |want: usize| {
            for _ in 0..300 {
                if sessions(&other).len() == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            sessions(&other).len()
        };
        assert_eq!(count(1), 1, "the spare");
        second.kill().unwrap();
        second.wait().unwrap();
        assert_eq!(count(0), 0);
    }

    // Told to stop, the hub takes its sessions and their folders with it.
    #[cfg(unix)]
    {
        let mut hub = hub;
        let pid = hub.child.id();
        let folders = || {
            let mine = format!("ucnb-hub-{pid}-");
            std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(&mine)
                })
                .count()
        };
        assert!(folders() >= 1);
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        assert!(hub.child.wait().unwrap().success());
        assert_eq!(folders(), 0);
    }
}

#[test]
fn a_hub_refuses_to_start_without_knowing_who_is_who() {
    let dir = tempfile::tempdir().unwrap();
    let run = |config: &str| {
        let path = dir.path().join("config.toml");
        std::fs::write(&path, config).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&path)
            .output()
            .unwrap();
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    assert!(run("[hub]\nlisten = \"127.0.0.1:0\"").contains("user_header"));
    // One shared Databricks sign-in would give everyone the same access.
    let shared = "[hub]\nuser_header = \"x-user\"\n[workspaces.main]\nhost = \"https://x.cloud.databricks.com\"\ncatalogs = [\"a\"]\nprofile = \"DEFAULT\"";
    assert!(run(shared).contains("remove profile"));
    // Sign-in codes come back to public_url: plain http only on this computer itself.
    for bad in [
        "http://ucnb.example.com",
        "http://localhost.example.com",
        "http://127.0.0.1@evil.example",
        "ucnb.example.com",
    ] {
        let said = run(&format!(
            "[hub]\nuser_header = \"x-user\"\npublic_url = \"{bad}\""
        ));
        assert!(said.contains("must be an https address"), "{bad}: {said}");
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("hub")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs --config"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_start_is_shown_as_starting() {
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.path().join("config.toml");
    // No patience at all, so every start is "slow".
    std::fs::write(
        &config,
        format!(
            "[hub]\nlisten = \"127.0.0.1:{port}\"\nuser_header = \"x-user\"\nwait_seconds = 0\n"
        ),
    )
    .unwrap();
    let hub = Hub {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&config)
            .spawn()
            .unwrap(),
        base: format!("http://127.0.0.1:{port}"),
        http: reqwest::Client::new(),
    };
    hub.settles(0, 0).await;
    let page = hub
        .http
        .get(&hub.base)
        .header("x-user", "alice")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(page.text().await.unwrap().contains("http-equiv=refresh"));
    // A call from the page is told to come back, and soon the session is there.
    let mut told = false;
    for _ in 0..300 {
        let (status, body) = hub.call("alice", Some("SELECT 1"), &[]).await;
        if status == StatusCode::OK {
            break;
        }
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        told |= body.contains("your session is starting");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(told);
    assert_eq!(
        hub.call("alice", Some("SELECT 1"), &[]).await.0,
        StatusCode::OK
    );
    hub.settles(1, 0).await;
}

/// Sessions as ECS tasks, against a stand-in for the ECS API whose "tasks" are real
/// ucnb processes, each on a loopback address of its own (which only Linux gives freely).
#[cfg(target_os = "linux")]
mod ecs {
    use super::*;
    use axum::http::HeaderMap;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    struct Task {
        ip: String,
        child: std::process::Child,
        overrides: Value,
        tags: Vec<Value>,
        stopped: bool,
    }

    impl Drop for Task {
        fn drop(&mut self) {
            let _ = self.child.kill();
        }
    }

    #[derive(Default)]
    struct Cloud {
        tasks: Vec<Task>,
        session_config: std::path::PathBuf,
    }

    impl Cloud {
        fn running(&self) -> usize {
            self.tasks.iter().filter(|t| !t.stopped).count()
        }
        fn of(&self, user: &str) -> Vec<usize> {
            (0..self.tasks.len())
                .filter(|i| {
                    !self.tasks[*i].stopped
                        && self.tasks[*i]
                            .tags
                            .contains(&json!({"key": "ucnb-user", "value": user}))
                })
                .collect()
        }
        fn stop(&mut self, n: usize) {
            let _ = self.tasks[n].child.kill();
            let _ = self.tasks[n].child.wait();
            self.tasks[n].stopped = true;
        }
    }

    async fn api(
        axum::extract::State(cloud): axum::extract::State<Arc<Mutex<Cloud>>>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> Result<axum::Json<Value>, StatusCode> {
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(text("content-type"), "application/x-amz-json-1.1");
        let body: Value = serde_json::from_slice(&body).unwrap();
        if !text("authorization").contains("/eu-west-1/ecs/aws4_request") {
            return Err(StatusCode::FORBIDDEN);
        }
        let number = |arn: &Value| {
            arn.as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        let mut cloud = cloud.lock().unwrap();
        assert_eq!(body.get("cluster").unwrap_or(&json!("jobs")), "jobs");
        Ok(axum::Json(
            match text("x-amz-target").rsplit('.').next().unwrap() {
                "RunTask" => {
                    assert_eq!(
                        (&body["startedBy"], &body["launchType"]),
                        (&json!("ucnb-hub"), &json!("FARGATE"))
                    );
                    let over = &body["overrides"]["containerOverrides"][0];
                    assert_eq!(over["name"], "ucnb");
                    let env = |name: &str| {
                        over["environment"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|e| e["name"] == name)
                            .unwrap()["value"]
                            .as_str()
                            .unwrap()
                            .to_owned()
                    };
                    assert_eq!(env("UCNB_LISTEN"), "0.0.0.0");
                    let ip = format!("127.0.0.{}", cloud.tasks.len() + 2);
                    let child = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
                        .arg("--config")
                        .arg(&cloud.session_config)
                        .args(
                            over["command"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|a| a.as_str().unwrap()),
                        )
                        .env("UCNB_SESSION_TOKEN", env("UCNB_SESSION_TOKEN"))
                        .env("UCNB_LISTEN", &ip)
                        .spawn()
                        .unwrap();
                    cloud.tasks.push(Task {
                        ip,
                        child,
                        overrides: body["overrides"].clone(),
                        tags: body["tags"].as_array().unwrap().clone(),
                        stopped: false,
                    });
                    json!({"tasks": [{"taskArn": format!("arn:aws:ecs:eu-west-1:1:task/jobs/{}", cloud.tasks.len() - 1)}], "failures": []})
                }
                "DescribeTasks" => {
                    assert_eq!(body["include"], json!(["TAGS"]));
                    let tasks: Vec<Value> = body["tasks"].as_array().unwrap().iter().map(|arn| {
                    let t = &cloud.tasks[number(arn)];
                    json!({"taskArn": arn, "lastStatus": if t.stopped { "STOPPED" } else { "RUNNING" }, "stoppedReason": "stopped",
                        "attachments": [{"type": "ElasticNetworkInterface", "details": [{"name": "subnetId", "value": "s"}, {"name": "privateIPv4Address", "value": t.ip}]}],
                        "overrides": t.overrides, "tags": t.tags})
                }).collect();
                    json!({"tasks": tasks, "failures": []})
                }
                "ListTasks" => {
                    // As ECS has it: startedBy is the only filter it takes with it.
                    assert_eq!(body["startedBy"], "ucnb-hub");
                    let filters = [
                        "desiredStatus",
                        "family",
                        "launchType",
                        "serviceName",
                        "containerInstance",
                    ];
                    assert!(filters.iter().all(|f| body.get(f).is_none()), "{body}");
                    let arns: Vec<String> = (0..cloud.tasks.len())
                        .filter(|i| !cloud.tasks[*i].stopped)
                        .map(|i| format!("arn:aws:ecs:eu-west-1:1:task/jobs/{i}"))
                        .collect();
                    json!({"taskArns": arns})
                }
                "TagResource" => {
                    let n = number(&body["resourceArn"]);
                    cloud.tasks[n]
                        .tags
                        .extend(body["tags"].as_array().unwrap().clone());
                    json!({})
                }
                "StopTask" => {
                    cloud.stop(number(&body["task"]));
                    json!({})
                }
                other => panic!("unexpected call {other}"),
            },
        ))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn each_person_gets_a_task_and_a_new_hub_finds_them_again() {
        let dir = tempfile::tempdir().unwrap();
        let session_config = dir.path().join("session.toml");
        std::fs::write(&session_config, "[server]\nread_only = false\n").unwrap();
        let cloud = Arc::new(Mutex::new(Cloud {
            tasks: Vec::new(),
            session_config,
        }));
        let app = axum::Router::new()
            .route("/", axum::routing::post(api))
            .with_state(cloud.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ecs_port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let free = || {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let (port, session_port) = (free(), free());
        let config = dir.path().join("hub.toml");
        std::fs::write(
            &config,
            format!("[hub]\nlisten = \"127.0.0.1:{port}\"\nuser_header = \"x-user\"\nidle_seconds = 6\nspare = 1\nmax_sessions = 3\n\
                [hub.ecs]\nregion = \"eu-west-1\"\ncluster = \"jobs\"\ntask_definition = \"ucnb-session\"\ncontainer = \"ucnb\"\nsubnets = [\"s\"]\nport = {session_port}\nendpoint = \"http://127.0.0.1:{ecs_port}/\"\n"),
        )
        .unwrap();
        let start = || Hub {
            child: std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
                .arg("hub")
                .arg("--config")
                .arg(&config)
                .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
                .env(
                    "AWS_SECRET_ACCESS_KEY",
                    "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                )
                .env_remove("AWS_SESSION_TOKEN")
                .env_remove("AWS_PROFILE")
                .env("AWS_EC2_METADATA_DISABLED", "true")
                .spawn()
                .unwrap(),
            base: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::new(),
        };
        let hub = start();
        hub.settles(0, 1).await;
        assert!(
            cloud.lock().unwrap().tasks[0].tags.is_empty(),
            "a spare is nobody's yet"
        );

        // Alice takes the spare, which is then labelled hers; Bob gets the next.
        let (status, body) = hub
            .call("alice", Some("CREATE TABLE t AS SELECT 7 AS n"), &[])
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(cloud.lock().unwrap().of("alice"), [0]);
        assert_eq!(
            hub.call("bob", Some("SELECT * FROM t"), &[]).await.0,
            StatusCode::BAD_REQUEST
        );
        hub.settles(2, 1).await;
        // A name that cannot label a task is refused before anything is started.
        let (status, body) = hub.call("a;b", Some("SELECT 1"), &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("cannot be used"), "{body}");

        // The hub is killed. Its tasks run on, and the next hub finds each person's again.
        drop(hub);
        assert_eq!(cloud.lock().unwrap().running(), 3);
        let hub = start();
        hub.settles(2, 1).await;
        assert_eq!(
            hub.call("alice", Some("SELECT * FROM t"), &[]).await.0,
            StatusCode::OK
        );
        assert_eq!(
            cloud.lock().unwrap().tasks.len(),
            3,
            "nothing new was started"
        );

        // Bob's task dies on its own. The hub learns of it and he gets another.
        let bobs = cloud.lock().unwrap().of("bob")[0];
        cloud.lock().unwrap().stop(bobs);
        let mut status = StatusCode::BAD_GATEWAY;
        for _ in 0..100 {
            status = hub.call("bob", Some("SELECT 1"), &[]).await.0;
            if status == StatusCode::OK {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(status, StatusCode::OK);
        let now = cloud.lock().unwrap().of("bob");
        assert!(now.len() == 1 && now[0] != bobs, "{now:?}");

        // Left alone, both are stopped in ECS, and one spare is kept.
        hub.settles(0, 1).await;
        // The hub forgets a session first and asks ECS to stop it straight after.
        for _ in 0..50 {
            if cloud.lock().unwrap().running() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let cloud = cloud.lock().unwrap();
        assert_eq!(cloud.running(), 1);
        assert!(cloud.of("alice").is_empty() && cloud.of("bob").is_empty());
    }
}

/// Behind an AWS load balancer, a person is whoever its signed token names, and
/// nothing else is believed.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_balancers_token_is_checked() {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use base64::Engine as _;
    use serde_json::json;

    let rng = aws_lc_rs::rand::SystemRandom::new();
    let pair = || {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).unwrap()
    };
    let (real, other) = (pair(), pair());
    // The load balancer's key, as it publishes it.
    let mut der = hex("3059301306072a8648ce3d020106082a8648ce3d030107034200");
    der.extend(real.public_key().as_ref());
    let pem = format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    );
    let keys = axum::Router::new().route(
        "/{id}",
        axum::routing::get(
            move |axum::extract::Path(id): axum::extract::Path<String>| {
                let pem = pem.clone();
                async move {
                    if id == "key-1" {
                        Ok(pem)
                    } else {
                        Err(StatusCode::NOT_FOUND)
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let keys_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, keys).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[hub]\nlisten = \"127.0.0.1:{port}\"\n[hub.alb]\narn = \"arn:lb/ours\"\nregion = \"eu-west-1\"\nkeys_url = \"http://127.0.0.1:{keys_port}\"\n"),
    )
    .unwrap();
    let hub = Hub {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&config)
            .spawn()
            .unwrap(),
        base: format!("http://127.0.0.1:{port}"),
        http: reqwest::Client::new(),
    };
    // Padded, as a load balancer writes them.
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE.encode(bytes);
    let token = |key: &EcdsaKeyPair, header: serde_json::Value, claims: serde_json::Value| {
        let signed = format!(
            "{}.{}",
            b64(header.to_string().as_bytes()),
            b64(claims.to_string().as_bytes())
        );
        format!(
            "{signed}.{}",
            b64(key.sign(&rng, signed.as_bytes()).unwrap().as_ref())
        )
    };
    let later = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 120;
    let header = json!({"alg": "ES256", "kid": "key-1", "signer": "arn:lb/ours", "typ": "JWT"});
    let alice = json!({"email": "alice@example.com", "sub": "1", "exp": later});
    let ask = |header_name: &'static str, value: String| {
        let req = hub
            .http
            .post(format!("{}/api/query", hub.base))
            .header("content-type", "application/json")
            .header(header_name, value)
            .body(json!({"sql": "SELECT 1"}).to_string());
        async move { req.send().await.unwrap().status() }
    };
    for _ in 0..100 {
        if hub
            .http
            .get(format!("{}/hub/status", hub.base))
            .send()
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let good = token(&real, header.clone(), alice.clone());
    assert_eq!(ask("x-amzn-oidc-data", good.clone()).await, StatusCode::OK);
    // As a load balancer sends it: the expiry in the signed header, none in the claims.
    let mut dated = header.clone();
    dated["exp"] = json!(later);
    let as_sent = token(
        &real,
        dated,
        json!({"email": "alice@example.com", "sub": "1"}),
    );
    assert_eq!(ask("x-amzn-oidc-data", as_sent).await, StatusCode::OK);
    // The expiry written as text, as AWS's own example has it.
    let mut texted = header.clone();
    texted["exp"] = json!(later.to_string());
    let as_text = token(&real, texted, json!({"email": "alice@example.com"}));
    assert_eq!(ask("x-amzn-oidc-data", as_text).await, StatusCode::OK);

    // The same token with another name put in it.
    let parts: Vec<&str> = good.split('.').collect();
    let forged = format!(
        "{}.{}.{}",
        parts[0],
        b64(json!({"email": "mallory@example.com", "exp": later})
            .to_string()
            .as_bytes()),
        parts[2]
    );
    let with = |change: (&str, serde_json::Value)| {
        let mut header = header.clone();
        header[change.0] = change.1;
        header
    };
    for (what, bad) in [
        ("another name, old signature", forged),
        (
            "signed by someone else",
            token(&other, header.clone(), alice.clone()),
        ),
        (
            "another load balancer",
            token(
                &real,
                with(("signer", json!("arn:lb/theirs"))),
                alice.clone(),
            ),
        ),
        (
            "a key that is not there",
            token(&real, with(("kid", json!("key-2"))), alice.clone()),
        ),
        (
            "not signed",
            token(&real, with(("alg", json!("none"))), alice.clone()),
        ),
        (
            "expired",
            token(
                &real,
                header.clone(),
                json!({"email": "alice@example.com", "exp": later - 600}),
            ),
        ),
        (
            "expired by its header",
            token(&real, with(("exp", json!(later - 600))), alice.clone()),
        ),
        (
            "an expiry that is not one, beside a good one",
            token(&real, with(("exp", json!("soon"))), alice.clone()),
        ),
        (
            "no expiry",
            token(&real, header.clone(), json!({"email": "alice@example.com"})),
        ),
        (
            "no email",
            token(&real, header.clone(), json!({"sub": "1", "exp": later})),
        ),
        ("not a token", "alice@example.com".to_owned()),
    ] {
        assert_eq!(
            ask("x-amzn-oidc-data", bad).await,
            StatusCode::UNAUTHORIZED,
            "{what}"
        );
    }
    // A plain header naming someone is not believed here.
    assert_eq!(
        ask("x-user", "alice@example.com".into()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ask("x-forwarded-email", "alice@example.com".into()).await,
        StatusCode::UNAUTHORIZED
    );
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// With a bucket for notebooks, the hub keeps each person's in a folder of their own
/// and answers the page's notebook calls itself: no session is needed for them, and a
/// notebook outlives the session it was written in.
#[tokio::test(flavor = "multi_thread")]
async fn notebooks_are_kept_in_a_bucket_by_the_hub() {
    use axum::extract::{Path, Query, State};
    use axum::http::HeaderMap;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    type Bucket = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;
    fn signed(headers: &HeaderMap) -> Result<(), StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        // S3 wants the body's checksum as a header, and signed.
        match auth.contains("/eu-west-1/s3/aws4_request")
            && auth.contains("x-amz-content-sha256")
            && headers.contains_key("x-amz-content-sha256")
        {
            true => Ok(()),
            false => Err(StatusCode::FORBIDDEN),
        }
    }
    async fn list(
        State(bucket): State<Bucket>,
        headers: HeaderMap,
        Query(q): Query<BTreeMap<String, String>>,
    ) -> Result<String, StatusCode> {
        signed(&headers)?;
        assert_eq!(q["list-type"], "2");
        // One to a page, so that the next page is asked for.
        let keys: Vec<String> = bucket
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(&q["prefix"]))
            .cloned()
            .collect();
        let from: usize = q
            .get("continuation-token")
            .map_or(0, |t| t.parse().unwrap());
        let mut xml = String::from("<ListBucketResult>");
        if let Some(key) = keys.get(from) {
            xml += &format!("<Contents><Key>{key}</Key><Size>1</Size></Contents>");
        }
        if from + 1 < keys.len() {
            xml += &format!(
                "<IsTruncated>true</IsTruncated><NextContinuationToken>{}</NextContinuationToken>",
                from + 1
            );
        }
        Ok(xml + "</ListBucketResult>")
    }
    async fn get(
        State(bucket): State<Bucket>,
        headers: HeaderMap,
        Path(key): Path<String>,
    ) -> Result<Vec<u8>, (StatusCode, &'static str)> {
        signed(&headers).map_err(|s| (s, ""))?;
        bucket.lock().unwrap().get(&key).cloned().ok_or((
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchKey</Code></Error>",
        ))
    }
    async fn put(
        State(bucket): State<Bucket>,
        headers: HeaderMap,
        Path(key): Path<String>,
        body: axum::body::Bytes,
    ) -> Result<(), StatusCode> {
        signed(&headers)?;
        bucket.lock().unwrap().insert(key, body.to_vec());
        Ok(())
    }
    let bucket: Bucket = Default::default();
    let s3 = axum::Router::new()
        .route("/team-notebooks", axum::routing::get(list))
        .route("/team-notebooks/", axum::routing::get(list))
        .route("/team-notebooks/{*key}", axum::routing::get(get).put(put))
        .with_state(bucket.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, s3).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[hub]\nlisten = \"127.0.0.1:{port}\"\nuser_header = \"x-user\"\n[hub.notebooks]\nbucket = \"team-notebooks\"\nregion = \"eu-west-1\"\nprefix = \"nb\"\nendpoint = \"http://127.0.0.1:{s3_port}\"\n"),
    )
    .unwrap();
    let hub = Hub {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
            .arg("hub")
            .arg("--config")
            .arg(&config)
            .env("AWS_ACCESS_KEY_ID", "AKIDEXAMPLE")
            .env(
                "AWS_SECRET_ACCESS_KEY",
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            )
            .env_remove("AWS_SESSION_TOKEN")
            .env_remove("AWS_PROFILE")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .spawn()
            .unwrap(),
        base: format!("http://127.0.0.1:{port}"),
        http: reqwest::Client::new(),
    };
    hub.settles(0, 0).await;
    let call = |method: reqwest::Method,
                user: &'static str,
                path: &'static str,
                body: Option<serde_json::Value>| {
        let mut req = hub
            .http
            .request(method, format!("{}{path}", hub.base))
            .header("x-user", user);
        if let Some(body) = body {
            req = req
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        async move {
            let res = req.send().await.unwrap();
            let status = res.status();
            (
                status,
                res.json::<serde_json::Value>().await.unwrap_or_default(),
            )
        }
    };
    use reqwest::Method as M;
    let cells = |sql: &str| serde_json::json!({"cells": [{"kind": "sql", "source": sql}]});

    assert_eq!(
        call(M::GET, "alice@example.com", "/api/notebooks", None)
            .await
            .1,
        serde_json::json!([])
    );
    for (name, sql) in [
        ("/api/notebooks/Sales%20report.ipynb", "SELECT 1"),
        ("/api/notebooks/b.ipynb", "SELECT 2"),
    ] {
        let (status, said) = call(M::PUT, "alice@example.com", name, Some(cells(sql))).await;
        assert_eq!(status, StatusCode::OK, "{said}");
    }
    // In her folder, as a notebook file, under names every store writes the same way.
    {
        let bucket = bucket.lock().unwrap();
        assert_eq!(
            bucket.keys().collect::<Vec<_>>(),
            [
                "nb/alice_40example.com/Sales_20report.ipynb",
                "nb/alice_40example.com/b.ipynb"
            ]
        );
        let file: serde_json::Value =
            serde_json::from_slice(&bucket["nb/alice_40example.com/b.ipynb"]).unwrap();
        assert_eq!(file["nbformat"], 4);
    }
    assert_eq!(
        call(M::GET, "alice@example.com", "/api/notebooks", None)
            .await
            .1,
        serde_json::json!(["Sales report.ipynb", "b.ipynb"])
    );
    let (status, back) = call(
        M::GET,
        "alice@example.com",
        "/api/notebooks/Sales%20report.ipynb",
        None,
    )
    .await;
    assert_eq!(
        (status, back["cells"][0]["source"].as_str()),
        (StatusCode::OK, Some("SELECT 1"))
    );

    // Bob has none of them, by any name.
    assert_eq!(
        call(M::GET, "bob@example.com", "/api/notebooks", None)
            .await
            .1,
        serde_json::json!([])
    );
    for path in [
        "/api/notebooks/b.ipynb",
        "/api/notebooks/..%2Falice_40example.com%2Fb.ipynb",
    ] {
        let (status, said) = call(M::GET, "bob@example.com", path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{said}");
    }
    // And someone whose name looks like a path gets a folder of their own, not hers.
    assert_eq!(
        call(M::GET, "alice@example.com/../x", "/api/notebooks", None)
            .await
            .1,
        serde_json::json!([])
    );

    // None of it started a session.
    hub.settles(0, 0).await;
}
