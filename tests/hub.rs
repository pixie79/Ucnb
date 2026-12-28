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
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .arg("hub")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs --config"));
}
