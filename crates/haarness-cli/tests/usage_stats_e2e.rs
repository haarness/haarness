//! Usage statistics end to end: real history from `haarness run`, the report
//! the server's management API previews (as the TUI and Desktop show it), and
//! the report a mock Haarness Cloud receives.
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::Command, time::timeout};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Cloud {
    reports: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    /// Takes a while to answer a report sent with an account.
    slow_signed_in: Arc<AtomicBool>,
    answered: Arc<AtomicUsize>,
}

async fn ingest(
    State(cloud): State<Cloud>,
    headers: HeaderMap,
    Json(report): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let days = report["days"].as_array().map_or(0, Vec::len);
    let signed_in = headers.contains_key("authorization");
    cloud
        .reports
        .lock()
        .expect("reports lock")
        .push((headers, report));
    if signed_in && cloud.slow_signed_in.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(2500)).await;
    }
    cloud.answered.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::ACCEPTED,
        Json(json!({"accepted": true, "days": days, "linked": false})),
    )
}

/// A Haarness Cloud that may predate failure kinds, and a provider that
/// refuses every key, on one address.
#[derive(Clone, Default)]
struct OlderCloud {
    reports: Arc<Mutex<Vec<Value>>>,
    /// Refuses `failures` as an unknown field, as a Cloud older than them does.
    older: Arc<AtomicBool>,
    refused: Arc<AtomicUsize>,
}

async fn ingest_maybe_older(
    State(cloud): State<OlderCloud>,
    Json(report): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let carries_failures = report["days"]
        .as_array()
        .is_some_and(|days| days.iter().any(|day| day.get("failures").is_some()));
    if cloud.older.load(Ordering::SeqCst) && carries_failures {
        cloud.refused.fetch_add(1, Ordering::SeqCst);
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "code": "invalid_request",
                "message": "Failed to deserialize the JSON body into the target type: days[0]: unknown field `failures`, expected one of `day`, `chats`, `turns` at line 1 column 400",
            })),
        );
    }
    let days = report["days"].as_array().map_or(0, Vec::len);
    cloud.reports.lock().expect("reports lock").push(report);
    (
        StatusCode::ACCEPTED,
        Json(json!({"accepted": true, "days": days, "linked": false})),
    )
}

async fn refuse_the_key() -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error": {
            "message": "Incorrect API key provided: sk-SENTINEL-KEY",
            "type": "invalid_request_error",
            "code": "invalid_api_key",
        }})),
    )
}

async fn models() -> Json<Value> {
    Json(json!({"object": "list", "data": [{"id": "acme-1", "object": "model"}]}))
}

struct TestDirectory(PathBuf);

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn haarness(directory: &Path, workspace: &Path, cloud: SocketAddr) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_haarness"));
    command
        .arg("--workspace")
        .arg(workspace)
        .arg("--data-dir")
        .arg(directory.join("data"))
        .current_dir(workspace)
        .env_clear()
        .envs(windows_env())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", directory.join("home"))
        .env("XDG_CONFIG_HOME", directory.join("xdg-config"))
        .env("XDG_DATA_HOME", directory.join("xdg-data"))
        .env("XDG_CACHE_HOME", directory.join("xdg-cache"))
        .env("HAARNESS_HOME", directory.join("haarness-home"))
        .env("HAARNESS_TEST_PROVIDER", "1")
        .env("HAARNESS_CLOUD_API_URL", format!("http://{cloud}"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Stops the project's server when the test ends, also when an assertion
/// fails first, so no server outlives a failed run.
struct ServerStop(Command);

impl ServerStop {
    fn new(directory: &Path, workspace: &Path, cloud: SocketAddr) -> Self {
        let mut command = haarness(directory, workspace, cloud);
        command.args(["serve", "--stop"]);
        Self(command)
    }
}

impl Drop for ServerStop {
    fn drop(&mut self) {
        let _ = self.0.as_std_mut().output();
    }
}

async fn output(mut command: Command) -> (bool, String) {
    let output = timeout(Duration::from_secs(60), command.output())
        .await
        .expect("haarness finished within a minute")
        .expect("run haarness");
    (
        output.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn usage_statistics_are_sent_from_real_history_and_never_when_off() {
    let cloud = Cloud::default();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloud");
    let address = listener.local_addr().expect("mock cloud address");
    let router = Router::new()
        .route("/api/v1/telemetry/usage", post(ingest))
        .with_state(cloud.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let directory =
        TestDirectory(std::env::temp_dir().join(format!("haarness-usage-e2e-{}", Uuid::now_v7())));
    let workspace = directory.0.join("SENTINEL_PROJECT");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let _stop = ServerStop::new(&directory.0, &workspace, address);
    std::fs::write(workspace.join("README.md"), "# readme\n").expect("write readme");
    let prompt = r#"!multi [{"name":"read","arguments":{"path":"README.md"}},{"name":"read","arguments":{"path":"SENTINEL_MISSING.txt"}}]"#;
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args([
            "--yolo",
            "run",
            "--provider",
            "echo",
            "--model",
            "echo-1",
            prompt,
        ]);
        command
    })
    .await;
    assert!(ok, "run failed: {text}");

    // The TUI and Desktop read status and the preview from the running server.
    let runtime: Value = serde_json::from_slice(
        &std::fs::read(
            walk(&directory.0.join("data/cache"))
                .into_iter()
                .find(|path| path.ends_with("runtime.json"))
                .expect("the run left its server's discovery file"),
        )
        .expect("read runtime.json"),
    )
    .expect("parse runtime.json");
    let view: Value = reqwest::Client::new()
        .post(format!(
            "{}/v1/manage/usage-statistics",
            runtime["url"].as_str().unwrap()
        ))
        .bearer_auth(runtime["token"].as_str().unwrap())
        .json(&json!({"action": "preview"}))
        .send()
        .await
        .expect("ask for the preview")
        .json()
        .await
        .expect("view");
    assert_eq!(view["data"]["setting"]["enabled"], true, "{view}");
    assert_eq!(view["data"]["report"]["days"][0]["turns"], 1, "{view}");
    assert!(
        cloud.reports.lock().unwrap().is_empty(),
        "a preview sends nothing"
    );

    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["telemetry", "send"]);
        command
    })
    .await;
    assert!(ok && text.contains("Sent 1 day"), "{text}");
    let (headers, report) = cloud.reports.lock().unwrap()[0].clone();
    assert!(headers.get("authorization").is_none(), "not signed in");
    assert_eq!(report["schemaVersion"], 1);
    assert!(Uuid::parse_str(report["installId"].as_str().unwrap()).is_ok());
    let day = &report["days"][0];
    assert_eq!(day["turns"], 1);
    assert!(day["inputTokens"].as_u64().unwrap() > 0);
    assert_eq!(day["toolCalls"], 2);
    assert_eq!(day["toolErrors"], 1);
    // The echo test provider is not one Haarness ships: no names leave.
    assert_eq!(day["models"][0]["provider"], "custom");
    assert_eq!(day["models"][0]["model"], "custom");
    assert_eq!(day["tools"][0]["name"], "read");
    // The read that missed says so in Haarness's words, without the name.
    let errors = day["toolErrorMessages"]
        .as_array()
        .expect("tool errors in words");
    assert_eq!(errors.len(), 1, "{day}");
    assert_eq!(errors[0]["tool"], "read");
    assert_eq!(errors[0]["errors"], 1);
    assert!(errors[0]["message"].as_str().is_some_and(|m| !m.is_empty()));
    let sent = report.to_string();
    for private in [
        "SENTINEL_PROJECT",
        "SENTINEL_MISSING",
        "README",
        "!multi",
        "echo-1",
    ] {
        assert!(!sent.contains(private), "{private} was sent: {sent}");
    }

    // `preview` shows the same report.
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["telemetry", "preview"]);
        command
    })
    .await;
    let preview: Value = serde_json::from_str(&text).expect("preview is JSON");
    assert!(ok);
    assert_eq!(preview["installId"], report["installId"]);
    assert_eq!(preview["days"], report["days"]);

    // Off: by environment, and by the setting.
    for (variable, value) in [("HAARNESS_TELEMETRY", "0"), ("DO_NOT_TRACK", "1")] {
        let (_, text) = output({
            let mut command = haarness(&directory.0, &workspace, address);
            command.env(variable, value).args(["telemetry", "send"]);
            command
        })
        .await;
        assert!(text.contains("off; nothing was sent"), "{variable}: {text}");
    }
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["telemetry", "off"]);
        command
    })
    .await;
    assert!(ok && text.contains("Usage statistics are off."), "{text}");
    let (_, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["telemetry", "send"]);
        command
    })
    .await;
    assert!(text.contains("off; nothing was sent"), "{text}");
    assert_eq!(
        cloud.reports.lock().unwrap().len(),
        1,
        "only the one report"
    );

    server.abort();
}

/// A failed turn is sent with its kind, version and scrubbed words, never a
/// name the person chose or a key; a Cloud older than failure details gets
/// the rest of the report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_turn_is_sent_with_its_scrubbed_words_and_an_older_cloud_gets_the_rest() {
    let cloud = OlderCloud::default();
    cloud.older.store(true, Ordering::SeqCst);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloud");
    let address = listener.local_addr().expect("mock cloud address");
    let router = Router::new()
        .route("/api/v1/telemetry/usage", post(ingest_maybe_older))
        .route("/v1/chat/completions", post(refuse_the_key))
        .route("/v1/models", get(models))
        .with_state(cloud.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let directory = TestDirectory(
        std::env::temp_dir().join(format!("haarness-usage-failures-{}", Uuid::now_v7())),
    );
    let workspace = directory.0.join("SENTINEL_PROJECT");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let _stop = ServerStop::new(&directory.0, &workspace, address);
    let haarness = || {
        let mut command = haarness(&directory.0, &workspace, address);
        command
            .env("OPENAI_COMPATIBLE_BASE_URL", format!("http://{address}/v1"))
            .env("OPENAI_COMPATIBLE_MODEL", "acme-1")
            .env("OPENAI_COMPATIBLE_API_KEY", "sk-SENTINEL-KEY");
        command
    };
    let (ok, text) = output({
        let mut command = haarness();
        command.args([
            "--yolo",
            "run",
            "--provider",
            "openai-compatible",
            "--model",
            "acme-1",
            "SENTINEL PROMPT",
        ]);
        command
    })
    .await;
    assert!(!ok && text.contains("rejected the API key"), "{text}");

    let send = || async {
        let (ok, text) = output({
            let mut command = haarness();
            command.args(["telemetry", "send"]);
            command
        })
        .await;
        assert!(ok && text.contains("Sent 1 day"), "{text}");
    };
    send().await;
    assert_eq!(
        cloud.refused.load(Ordering::SeqCst),
        1,
        "refused once for the field"
    );
    let older = cloud.reports.lock().unwrap()[0].clone();
    assert_eq!(older["days"][0]["failedTurns"], 1, "{older}");
    assert!(older["days"][0].get("failures").is_none(), "{older}");

    cloud.older.store(false, Ordering::SeqCst);
    send().await;
    let report = cloud.reports.lock().unwrap()[1].clone();
    let failures = report["days"][0]["failures"]
        .as_array()
        .expect("failures sent");
    assert_eq!(failures.len(), 1, "{report}");
    let failure = &failures[0];
    assert_eq!(
        (
            &failure["kind"],
            &failure["provider"],
            &failure["model"],
            &failure["version"]
        ),
        (
            &json!("auth"),
            &json!("custom"),
            &json!("custom"),
            &json!(env!("CARGO_PKG_VERSION"))
        ),
        "{report}"
    );
    let message = failure["message"].as_str().expect("words sent");
    assert!(message.contains("rejected the API key"), "{message}");
    assert!(failure["turnId"].as_str().is_some_and(|id| id.len() == 36));
    assert!(failure["at"].as_str().is_some_and(|at| at.ends_with('Z')));
    assert_eq!(
        report["days"][0]["versions"],
        json!([{"version": env!("CARGO_PKG_VERSION"), "turns": 1, "completedTurns": 0,
                "failedTurns": 1, "interruptedTurns": 0}]),
        "{report}"
    );
    let body = report.to_string();
    for private in [
        "SENTINEL",
        "sk-",
        "openai-compatible",
        "OpenAI-compatible",
        "acme-1",
    ] {
        assert!(!body.contains(private), "{private} was sent: {body}");
    }

    server.abort();
}

/// Signing in to Haarness Cloud links this install to the account at once:
/// `haarness login` (the terminal's sign-in, and Desktop's) sends the report
/// with the account's token instead of leaving the install anonymous until the
/// next scheduled report, hours later. The sign-in says it is complete without
/// waiting for that report, and signing in again, perhaps as someone else,
/// links the install again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signing_in_links_this_install_to_the_account_at_once() {
    let cloud = Cloud::default();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock cloud");
    let address = listener.local_addr().expect("mock cloud address");
    let router = Router::new()
        .route("/api/v1/telemetry/usage", post(ingest))
        .route(
            "/oauth/device_authorization",
            post(|| async {
                Json(json!({"device_code": "dc-1", "user_code": "ABCD-EFGH",
                    "verification_uri_complete": "http://127.0.0.1/device?code=ABCD-EFGH",
                    "expires_in": 60, "interval": 1}))
            }),
        )
        .route(
            "/oauth/token",
            post(|| async {
                Json(json!({"access_token": "access-e2e", "refresh_token": "refresh", "expires_in": 600}))
            }),
        )
        .route(
            "/api/v1/me",
            get(|| async {
                Json(json!({"user": {"email": "e2e@example.test"}, "accounts": [],
                    "defaultAccountId": "a"}))
            }),
        )
        .with_state(cloud.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let directory =
        TestDirectory(std::env::temp_dir().join(format!("haarness-usage-link-{}", Uuid::now_v7())));
    let workspace = directory.0.join("project");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let _stop = ServerStop::new(&directory.0, &workspace, address);
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["run", "--provider", "echo", "--model", "echo-1", "hello"]);
        command
    })
    .await;
    assert!(ok, "run failed: {text}");
    // Used before signing in: the report goes out without an account.
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["telemetry", "send"]);
        command
    })
    .await;
    assert!(ok && text.contains("Sent 1 day"), "{text}");
    assert!(
        cloud.reports.lock().unwrap()[0]
            .0
            .get("authorization")
            .is_none()
    );

    cloud.slow_signed_in.store(true, Ordering::SeqCst);
    let mut login = haarness(&directory.0, &workspace, address);
    login.args(["login", "--json", "--no-browser", "--device"]);
    let mut login = login.spawn().expect("start haarness login");
    let mut lines =
        tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(login.stdout.take().unwrap()));
    loop {
        let line = timeout(Duration::from_secs(60), lines.next_line())
            .await
            .expect("login answered within a minute")
            .expect("read login output")
            .expect("login said it is complete");
        if line.contains(r#""type":"complete""#) {
            break;
        }
    }
    assert_eq!(
        cloud.answered.load(Ordering::SeqCst),
        1,
        "complete before Cloud answered the report"
    );
    let exit = timeout(Duration::from_secs(60), login.wait())
        .await
        .expect("login exited within a minute")
        .expect("login exit");
    assert!(exit.success());
    cloud.slow_signed_in.store(false, Ordering::SeqCst);
    let reports = cloud.reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 2, "signing in sent the report again");
    let (headers, report) = &reports[1];
    assert_eq!(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
        Some("Bearer access-e2e"),
        "with the account"
    );
    assert_eq!(
        report["installId"], reports[0].1["installId"],
        "the same install"
    );

    // Linked: the next scheduled check waits the usual six hours.
    // `--data-dir` is the root: its own data folder is `data` inside it.
    let status: Value = serde_json::from_str(
        &std::fs::read_to_string(directory.0.join("data/data/telemetry/state.json"))
            .expect("state"),
    )
    .expect("state is JSON");
    let sent_as = status["sentAs"].as_str().unwrap_or_default().to_owned();
    assert_eq!(sent_as.len(), 16, "{status}");

    // Signed in again (as someone else, perhaps): linked again at once.
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.args(["login", "--json", "--no-browser", "--device"]);
        command
    })
    .await;
    assert!(ok && text.contains(r#""type":"complete""#), "{text}");
    assert_eq!(
        cloud.reports.lock().unwrap().len(),
        3,
        "signing in again sent the report again"
    );
    let status: Value = serde_json::from_str(
        &std::fs::read_to_string(directory.0.join("data/data/telemetry/state.json"))
            .expect("state"),
    )
    .expect("state is JSON");
    assert_ne!(
        status["sentAs"].as_str(),
        Some(sent_as.as_str()),
        "{status}"
    );

    // Off means off, signing in or not.
    let (ok, text) = output({
        let mut command = haarness(&directory.0, &workspace, address);
        command.env("HAARNESS_TELEMETRY", "0").args([
            "login",
            "--json",
            "--no-browser",
            "--device",
        ]);
        command
    })
    .await;
    assert!(ok, "{text}");
    assert_eq!(cloud.reports.lock().unwrap().len(), 3);

    server.abort();
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// What a cleared environment keeps for Windows, whose programs must know
/// where Windows is: without `SystemRoot` not even a socket opens. Nothing
/// elsewhere.
fn windows_env() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["SystemRoot", "SystemDrive", "windir"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
}
