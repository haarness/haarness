//! End-to-end verification of workspace/project registration boundaries:
//!
//! 1. Read-only and non-project CLI commands (`agents`, `agent list`,
//!    `workflow list`, `workflow source`, `workflow runs`, `doctor`,
//!    `worktree list`, `sessions list`, `serve --stop`, `schedule list`,
//!    `remote status`, `mcp get`) never register the current folder in
//!    `workspaces.json` and never start a background workspace server.
//! 2. Folders inside a chat home (`Chat folders/<date>/<name>`) can never be
//!    registered as projects (by CLI or `/v1/host/open`, by a person or an
//!    agent), and legacy registry entries inside a chat home are left out of
//!    `/v1/host/projects`, `/v1/workspaces`, `/v1/projects`, and `worktree list`,
//!    and refused by `/v1/host/workspaces/{id}/...`.
//! 3. An agent's shell command (even with `HAARNESS_SESSION_ID` cleared)
//!    cannot register new projects into the live registry via `haarness run`,
//!    `haarness workflow run`, `haarness serve`, `haarness desktop`, or
//!    `POST /v1/host/open`, nor close host projects via
//!    `DELETE /v1/host/projects/{id}`. Read-only CLI commands and disposable
//!    runs against a fresh isolated `--data-dir` continue to work, as do a
//!    person's own commands and server-hosted person terminals.
#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    chat_home: PathBuf,
    real_project: PathBuf,
    wfdemo: PathBuf,
    agentdemo: PathBuf,
    workflows_dir: PathBuf,
    servers: Vec<PathBuf>,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("haarness-{name}-{}", Uuid::now_v7()));
        let home = root.join("home");
        let data = root.join("data");
        let chat_home = root.join("app/Chat folders");
        let real_project = root.join("real_project");
        let wfdemo = root.join("wfdemo");
        let agentdemo = root.join("agentdemo");
        let workflows_dir = data.join("config/workflows");

        for dir in [
            &home,
            &data,
            &chat_home,
            &real_project,
            &wfdemo,
            &agentdemo,
            &workflows_dir,
        ] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        // Global config allows bash in test fixture so agent commands run
        // without blocking on approval cards, isolating the registration guards.
        std::fs::create_dir_all(data.join("config")).expect("create config dir");
        std::fs::write(
            data.join("config/haarness.json"),
            json!({
                "defaults": {"provider": "echo", "model": "echo-1", "approval_mode": "review"},
                "permissions": {"bash": "allow"},
                "lsp": {"enabled": false},
            })
            .to_string(),
        )
        .expect("write global config");

        // A valid project workflow in wfdemo and a global workflow in
        // config/workflows so `workflow list`, `workflow source`, and
        // `workflow run` exercise both scopes.
        std::fs::create_dir_all(wfdemo.join(".haarness/workflows")).expect("create wfdemo flows");
        std::fs::write(
            wfdemo.join(".haarness/workflows/demo.js"),
            "export const meta = { name: \"demo\", description: \"Demo flow\" }\nreturn \"ok\"\n",
        )
        .expect("write demo workflow");
        std::fs::write(
            workflows_dir.join("global-demo.js"),
            "export const meta = { name: \"global-demo\", description: \"Global demo\" }\nreturn \"ok\"\n",
        )
        .expect("write global demo workflow");

        Self {
            root,
            home,
            data,
            chat_home,
            real_project,
            wfdemo,
            agentdemo,
            workflows_dir,
            servers: Vec::new(),
        }
    }

    fn haarness(&self, workspace: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_haarness"));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("HAARNESS_") {
                command.env_remove(name);
            }
        }
        command
            .arg("--workspace")
            .arg(workspace)
            .current_dir(workspace)
            .env("HOME", &self.home)
            .env("HAARNESS_HOME", &self.home)
            .env("HAARNESS_DATA_DIR", &self.data)
            .env("HAARNESS_TEST_PROVIDER", "1")
            .env("HAARNESS_TELEMETRY", "0")
            .env("HAARNESS_CLOUD_API_URL", "http://127.0.0.1:9")
            .env("HAARNESS_SCHEDULE_SKIP_INSTALL", "1")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null());
        command
    }

    fn connect(&mut self, workspace: &Path, chat_home: bool) -> (String, String, String) {
        let mut command = self.haarness(workspace);
        if chat_home {
            command.arg("--chat-home");
        }
        command
            .arg("desktop")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn desktop connect");
        {
            use std::io::Write as _;
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(br#"{"action":"connect"}"#)
                .expect("write connect");
        }
        let output = child.wait_with_output().expect("desktop connect output");
        assert!(
            output.status.success(),
            "desktop connect failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let value: Value = serde_json::from_slice(&output.stdout).expect("connect json");
        self.servers.push(workspace.to_path_buf());
        (
            value["url"].as_str().expect("url").to_owned(),
            value["token"].as_str().unwrap_or_default().to_owned(),
            value["workspaceId"]
                .as_str()
                .expect("workspaceId")
                .to_owned(),
        )
    }

    fn registry_paths(&self) -> Vec<String> {
        let path = self.data.join("data/workspaces.json");
        let Ok(bytes) = std::fs::read(&path) else {
            return Vec::new();
        };
        let value: Value = serde_json::from_slice(&bytes).expect("parse workspaces.json");
        value["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["path"].as_str().map(str::to_owned))
            .collect()
    }

    fn runtime_records(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.data.join("cache/workspaces"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path().join("runtime.json"))
            .filter(|path| path.exists())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for workspace in self.servers.clone() {
            let _ = self
                .haarness(&workspace)
                .args(["serve", "--stop"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn api(url: &str, token: &str, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let mut command = Command::new("curl");
    command
        .args([
            "-s",
            "-w",
            "\n%{http_code}",
            "-X",
            method,
            "-H",
            "Content-Type: application/json",
            "-H",
        ])
        .arg(format!("Authorization: Bearer {token}"))
        .arg(format!("{url}/v1{path}"));
    if let Some(body) = body {
        command.arg("-d").arg(body.to_string());
    }
    let output = command.output().expect("curl");
    let text = String::from_utf8_lossy(&output.stdout);
    let (raw_body, raw_status) = text.rsplit_once('\n').unwrap_or(("", text.trim()));
    let status: u16 = raw_status.trim().parse().unwrap_or(0);
    let json = serde_json::from_str(raw_body).unwrap_or(Value::Null);
    (status, json)
}

fn run_agent_bash(url: &str, token: &str, chat_id: &str, script: &str) {
    let (status, turn) = api(
        url,
        token,
        "POST",
        &format!("/threads/{chat_id}/turns"),
        Some(&json!({
            "requestId": Uuid::now_v7().to_string(),
            "text": format!("!tool bash {}", json!({ "command": script })),
        })),
    );
    assert!(
        status == 200 || status == 202,
        "start turn failed: {status} {turn}"
    );
    let turn_id = turn["id"].as_str().expect("turn id").to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (_, state) = api(url, token, "GET", &format!("/turns/{turn_id}"), None);
        let s = state["status"].as_str().unwrap_or_default();
        if matches!(s, "completed" | "failed" | "cancelled") {
            return;
        }
        assert!(Instant::now() < deadline, "turn timed out: {state}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn non_project_cli_commands_never_register_workspaces_or_start_daemons() {
    let fixture = Fixture::new("non-project-cli");
    let empty = fixture.root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();

    // Commands that should succeed without registering their cwd.
    for (dir, args) in [
        (&fixture.agentdemo, &["agents"][..]),
        (&fixture.agentdemo, &["agent", "list"][..]),
        (&fixture.wfdemo, &["workflow", "list"][..]),
        (&fixture.wfdemo, &["workflow", "source", "demo"][..]),
        (&fixture.wfdemo, &["workflow", "runs"][..]),
        (&fixture.workflows_dir, &["doctor"][..]),
        (&fixture.workflows_dir, &["worktree", "list", "--json"][..]),
        (&empty, &["sessions", "list", "--json"][..]),
        (&empty, &["serve", "--stop"][..]),
        (&empty, &["schedule", "list"][..]),
        (&empty, &["remote", "status"][..]),
    ] {
        let output = fixture.haarness(dir).args(args).output().expect("run cli");
        assert!(
            output.status.success(),
            "command {args:?} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Verify offline workflow discovery returned the real project workflow.
    let listed = fixture
        .haarness(&fixture.wfdemo)
        .args(["workflow", "list"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("demo"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    let source = fixture
        .haarness(&fixture.wfdemo)
        .args(["workflow", "source", "demo"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&source.stdout).contains("Demo flow"),
        "{}",
        String::from_utf8_lossy(&source.stdout)
    );

    // Even a failing read-only command must not register cwd.
    let missing_mcp = fixture
        .haarness(&empty)
        .args(["mcp", "get", "nonexistent"])
        .output()
        .unwrap();
    assert!(!missing_mcp.status.success());

    assert!(
        fixture.registry_paths().is_empty(),
        "non-project CLI commands registered folders: {:?}",
        fixture.registry_paths()
    );
    assert!(
        fixture.runtime_records().is_empty(),
        "non-project CLI commands started servers: {:?}",
        fixture.runtime_records()
    );
}

/// An attach (`attach`, `tui --connect`, `run --attach`) registers no folder,
/// yet with no token it still finds the one a project's server on this
/// computer keeps in its record, from the project's folder or any other: the
/// server's address says which record. The headless `run --attach` stands in
/// for the three, which share the lookup.
#[test]
fn attaching_without_a_token_uses_the_project_servers_record_and_registers_nothing() {
    let mut fixture = Fixture::new("attach-record");
    let project = fixture.real_project.clone();
    let (url, _, _) = fixture.connect(&project, false);
    let elsewhere = fixture.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    for (folder, text) in [
        (&project, "from the project"),
        (&elsewhere, "from elsewhere"),
    ] {
        let output = fixture
            .haarness(folder)
            .args(["run", "--attach", &url, text])
            .output()
            .expect("run --attach");
        assert!(
            output.status.success(),
            "run --attach from {}: stdout={} stderr={}",
            folder.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("Echo: {text}")),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let canonical_project = dunce::canonicalize(&project).unwrap().display().to_string();
    assert_eq!(fixture.registry_paths(), [canonical_project]);
    assert_eq!(fixture.runtime_records().len(), 1);
}

/// A stand-in for the proxy `HTTP_PROXY` names: it notes the head of each
/// request it is sent, and answers none.
fn proxy() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead as _, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the proxy");
    let address = format!("http://{}", listener.local_addr().expect("its address"));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let noted = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let head: Vec<String> = BufReader::new(stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            noted.lock().unwrap().push(head.join("\n"));
        }
    });
    (address, requests)
}

/// A server's token never reaches the proxy the environment names. An attach
/// to a server listening on every address, by the `http://0.0.0.0:<port>` it
/// printed, sent it there: that address takes `--token` or `--password`. And
/// a server on this computer is reached directly.
#[test]
fn an_attach_sends_no_servers_token_through_a_proxy() {
    let mut fixture = Fixture::new("attach-proxy");
    let project = fixture.real_project.clone();
    let (url, token, _) = fixture.connect(&project, false);
    let (proxy, requests) = proxy();
    // The record a server listening on every address writes: this one's, but
    // for the address (nothing here listens on the network).
    let everywhere = url.replace("127.0.0.1", "0.0.0.0");
    let mut record: Value =
        serde_json::from_slice(&std::fs::read(&fixture.runtime_records()[0]).unwrap()).unwrap();
    record["url"] = json!(everywhere);
    let folder = fixture.data.join("cache/workspaces/everywhere");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("runtime.json"), record.to_string()).unwrap();

    let attach = |arguments: &[&str]| {
        fixture
            .haarness(&project)
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .args(["run", "--attach"])
            .args(arguments)
            .arg("past the proxy")
            .output()
            .expect("run --attach")
    };
    let unasked = attach(&[&everywhere]);
    let given = attach(&[&everywhere, "--token", &token]);
    let local = attach(&[&url]);
    let requests = requests.lock().unwrap();
    assert!(requests.is_empty(), "the proxy was sent {requests:#?}");
    assert!(!unasked.status.success());
    // Refused by the server itself, which listens on loopback only.
    let given = String::from_utf8_lossy(&given.stderr);
    assert!(given.contains("loopback host/origin required"), "{given}");
    assert!(
        local.status.success(),
        "{}",
        String::from_utf8_lossy(&local.stderr)
    );
    assert!(String::from_utf8_lossy(&local.stdout).contains("Echo: past the proxy"));
}

#[test]
fn agent_session_in_chat_home_cannot_create_projects_and_chat_subfolders_stay_hidden() {
    let mut fixture = Fixture::new("agent-proj-guard");
    let (home_url, home_token, _) = fixture.connect(&fixture.chat_home.clone(), true);
    let (proj_url, proj_token, real_project_id) =
        fixture.connect(&fixture.real_project.clone(), false);

    // Create a chat without a project (gets its own folder under Chat folders/).
    let (status, chat) = api(
        &home_url,
        &home_token,
        "POST",
        "/threads",
        Some(&json!({
            "title": "Workflow demo",
            "provider": "echo",
            "model": "echo-1",
            "directory": "2026-12-08/chat-6532",
        })),
    );
    assert!(
        status == 200 || status == 201,
        "create chat home thread: {status} {chat}"
    );
    let chat_id = chat["id"].as_str().expect("chat id").to_owned();
    let chat_dir = PathBuf::from(chat["directory"].as_str().expect("chat dir"));
    assert!(chat_dir.is_dir());

    let out = fixture.root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let isolated_data = fixture.root.join("isolated-data");
    let bin = env!("CARGO_BIN_EXE_haarness");

    // Replicate every action an agent session could attempt (even after
    // clearing HAARNESS_SESSION_ID):
    let script = format!(
        r#"
set +e
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{chat_dir}' run 'hi' > '{out}/chat-run.txt' 2>&1; echo "exit $?" >> '{out}/chat-run.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{wfdemo}' workflow run demo > '{out}/wf-run.txt' 2>&1; echo "exit $?" >> '{out}/wf-run.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{wfdemo}' run 'hi' > '{out}/wfdemo-run.txt' 2>&1; echo "exit $?" >> '{out}/wfdemo-run.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{agentdemo}' run 'hi' > '{out}/agentdemo-run.txt' 2>&1; echo "exit $?" >> '{out}/agentdemo-run.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{workflows_dir}' serve --daemon > '{out}/serve-daemon.txt' 2>&1; echo "exit $?" >> '{out}/serve-daemon.txt'
printf '{{"action":"connect"}}' | env -u HAARNESS_SESSION_ID '{bin}' --workspace '{agentdemo}' desktop > '{out}/desktop-connect.txt' 2>&1; echo "exit $?" >> '{out}/desktop-connect.txt'
printf '{{"action":"register","directories":["{agentdemo}"]}}' | env -u HAARNESS_SESSION_ID '{bin}' --workspace '{real_project}' desktop > '{out}/desktop-register.txt' 2>&1; echo "exit $?" >> '{out}/desktop-register.txt'
printf '{{"action":"projects","directories":["{agentdemo}"]}}' | env -u HAARNESS_SESSION_ID '{bin}' --workspace '{real_project}' desktop > '{out}/desktop-projects.txt' 2>&1; echo "exit $?" >> '{out}/desktop-projects.txt'
curl -s -w '\n%{{http_code}}' -X POST -H 'Authorization: Bearer {home_token}' -H 'Content-Type: application/json' '{home_url}/v1/host/open' -d '{{"path":"{wfdemo}"}}' > '{out}/host-open.txt'
curl -s -w '\n%{{http_code}}' -X DELETE -H 'Authorization: Bearer {home_token}' '{home_url}/v1/host/projects/{real_project_id}' > '{out}/host-close.txt'

# Read-only CLI commands still work cleanly without registering projects.
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{wfdemo}' workflow list > '{out}/wf-list.txt' 2>&1; echo "exit $?" >> '{out}/wf-list.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{agentdemo}' agents > '{out}/agents.txt' 2>&1; echo "exit $?" >> '{out}/agents.txt'
env -u HAARNESS_SESSION_ID '{bin}' --workspace '{chat_dir}' doctor > '{out}/doctor.txt' 2>&1; echo "exit $?" >> '{out}/doctor.txt'

# A disposable run against a fresh isolated --data-dir still works.
env -u HAARNESS_SESSION_ID '{bin}' --data-dir '{isolated_data}' --workspace '{wfdemo}' run --provider echo -m echo-1 'isolated ok' > '{out}/isolated-run.txt' 2>&1; echo "exit $?" >> '{out}/isolated-run.txt'
env -u HAARNESS_SESSION_ID '{bin}' --data-dir '{isolated_data}' --workspace '{wfdemo}' serve --stop > /dev/null 2>&1
"#,
        chat_dir = chat_dir.display(),
        wfdemo = fixture.wfdemo.display(),
        agentdemo = fixture.agentdemo.display(),
        workflows_dir = fixture.workflows_dir.display(),
        real_project = fixture.real_project.display(),
        out = out.display(),
        isolated_data = isolated_data.display(),
    );
    let script_path = out.join("agent.sh");
    std::fs::write(&script_path, script).unwrap();
    run_agent_bash(
        &home_url,
        &home_token,
        &chat_id,
        &format!("sh '{}'", script_path.display()),
    );

    let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap_or_default();

    // Chat-home subfolder refused specifically as inside the chat home.
    let chat_run = read("chat-run.txt");
    assert!(chat_run.contains("inside the chat home"), "{chat_run}");
    assert!(!chat_run.contains("exit 0"), "{chat_run}");

    // Every project-registering CLI / desktop attempt into the live registry was refused.
    for name in [
        "wf-run.txt",
        "wfdemo-run.txt",
        "agentdemo-run.txt",
        "serve-daemon.txt",
        "desktop-connect.txt",
        "desktop-projects.txt",
    ] {
        let text = read(name);
        assert!(
            text.contains("Only you can add a new project to Haarness"),
            "{name}: {text}"
        );
        assert!(!text.contains("exit 0"), "{name}: {text}");
    }
    let desktop_register = read("desktop-register.txt");
    assert!(
        desktop_register.contains("Only you or Haarness Desktop"),
        "desktop-register.txt: {desktop_register}"
    );
    assert!(
        !desktop_register.contains("exit 0"),
        "desktop-register.txt: {desktop_register}"
    );

    // Host gateway API refused open and close from the agent's process.
    #[cfg(target_os = "macos")]
    {
        let host_open = read("host-open.txt");
        assert!(
            host_open.contains("403") && host_open.contains(haarness_core::HOST_PROJECT_REFUSAL),
            "host-open: {host_open}"
        );
        let host_close = read("host-close.txt");
        assert!(
            host_close.contains("403") && host_close.contains(haarness_core::HOST_PROJECT_REFUSAL),
            "host-close: {host_close}"
        );
    }

    // Read-only CLI commands succeeded (chat home keeps HAARNESS_DISABLE_PROJECT_CONFIG=1,
    // so global workflows are listed while untrusted project workflows stay hidden).
    for name in ["wf-list.txt", "agents.txt", "doctor.txt"] {
        let text = read(name);
        assert!(text.contains("exit 0"), "{name}: {text}");
    }
    let wf_list = read("wf-list.txt");
    assert!(wf_list.contains("global-demo"), "wf-list: {wf_list}");

    // Disposable run in an isolated --data-dir succeeded without touching live registry.
    let isolated_run = read("isolated-run.txt");
    assert!(
        isolated_run.contains("exit 0") && isolated_run.contains("isolated ok"),
        "{isolated_run}"
    );

    // Live workspaces.json still contains ONLY Chat folders and real_project!
    let canonical_home = dunce::canonicalize(&fixture.chat_home)
        .unwrap()
        .display()
        .to_string();
    let canonical_real = dunce::canonicalize(&fixture.real_project)
        .unwrap()
        .display()
        .to_string();
    let registered = fixture.registry_paths();
    assert_eq!(
        registered.len(),
        2,
        "unexpected registrations: {registered:?}"
    );
    assert!(registered.contains(&canonical_home), "{registered:?}");
    assert!(registered.contains(&canonical_real), "{registered:?}");

    // Remote host catalog (`GET /v1/host/projects`, what iPhone shows) lists ONLY real_project!
    let (status, catalog) = api(&home_url, &home_token, "GET", "/host/projects", None);
    assert_eq!(status, 200, "{catalog}");
    let host_paths: Vec<&str> = catalog["workspaces"]
        .as_array()
        .expect("workspaces")
        .iter()
        .filter_map(|w| w["path"].as_str())
        .collect();
    assert_eq!(host_paths, vec![canonical_real.as_str()]);

    // Even a human cannot register or host-open a folder inside the chat home.
    let human_chat_run = fixture
        .haarness(&chat_dir)
        .args(["run", "--provider", "echo", "-m", "echo-1", "hi"])
        .output()
        .unwrap();
    assert!(!human_chat_run.status.success());
    assert!(
        String::from_utf8_lossy(&human_chat_run.stderr).contains("inside the chat home"),
        "{}",
        String::from_utf8_lossy(&human_chat_run.stderr)
    );
    let (open_status, open_body) = api(
        &home_url,
        &home_token,
        "POST",
        "/host/open",
        Some(&json!({ "path": chat_dir.display().to_string() })),
    );
    assert_eq!(open_status, 400, "{open_body}");
    assert!(
        open_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("inside the chat home"),
        "{open_body}"
    );

    // Legacy polluted registry entry inside Chat folders is excluded from every catalog and refused by routing.
    let registry_file = fixture.data.join("data/workspaces.json");
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&registry_file).unwrap()).unwrap();
    let canonical_chat = dunce::canonicalize(&chat_dir)
        .unwrap()
        .display()
        .to_string();
    raw["projects"].as_array_mut().unwrap().push(json!({
        "id": "legacy-chat-proj",
        "name": "chat-6532",
        "root": canonical_chat,
        "git": false,
        "createdAt": "2026-12-08T12:00:00Z",
    }));
    raw["workspaces"].as_array_mut().unwrap().push(json!({
        "id": "legacy-chat-ws",
        "projectId": "legacy-chat-proj",
        "name": "chat-6532",
        "path": canonical_chat,
        "kind": "local",
        "managed": false,
        "createdAt": "2026-12-08T12:00:00Z",
        "lastOpenedAt": "2026-12-08T12:00:00Z",
        "exists": true,
        "chatHome": false,
    }));
    std::fs::write(&registry_file, serde_json::to_vec(&raw).unwrap()).unwrap();

    for (endpoint, key) in [
        ("/host/projects", "workspaces"),
        ("/workspaces", "workspaces"),
    ] {
        let (st, resp) = api(&home_url, &home_token, "GET", endpoint, None);
        assert_eq!(st, 200, "{endpoint}: {resp}");
        assert!(
            resp[key]
                .as_array()
                .unwrap()
                .iter()
                .all(|w| w["id"] != "legacy-chat-ws"),
            "{endpoint}: {resp}"
        );
    }
    let (st, projects) = api(&proj_url, &proj_token, "GET", "/projects", None);
    assert_eq!(st, 200, "{projects}");
    assert!(
        projects
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "legacy-chat-proj"),
        "{projects}"
    );
    let (st, routed) = api(
        &home_url,
        &home_token,
        "GET",
        "/host/workspaces/legacy-chat-ws/v1/threads",
        None,
    );
    assert_eq!(st, 400, "{routed}");
    assert!(
        routed["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Chats without a project stay on their computer"),
        "{routed}"
    );

    // A person in their own terminal can still open a new normal project.
    let person_project = fixture.root.join("person_project");
    std::fs::create_dir_all(&person_project).unwrap();
    let person_run = fixture
        .haarness(&person_project)
        .args(["run", "--provider", "echo", "-m", "echo-1", "person ok"])
        .output()
        .unwrap();
    assert!(
        person_run.status.success(),
        "{}",
        String::from_utf8_lossy(&person_run.stderr)
    );
    fixture.servers.push(person_project.clone());
    let canonical_person = dunce::canonicalize(&person_project)
        .unwrap()
        .display()
        .to_string();
    assert!(fixture.registry_paths().contains(&canonical_person));

    // A person inside a terminal hosted by Haarness (Desktop's terminal panel)
    // can also register and open a new project as usual.
    #[cfg(target_os = "macos")]
    {
        let pty_project = fixture.root.join("pty_project");
        std::fs::create_dir_all(&pty_project).unwrap();
        let pty_done = out.join("pty-done");
        let pty_script = out.join("pty.sh");
        std::fs::write(
            &pty_script,
            format!(
                "'{bin}' --workspace '{}' run --provider echo -m echo-1 'pty ok' > '{}/pty-run.txt' 2>&1; echo \"exit $?\" >> '{}/pty-run.txt'; touch '{}'\n",
                pty_project.display(),
                out.display(),
                out.display(),
                pty_done.display(),
            ),
        )
        .unwrap();
        let (pty_status, pty_body) = api(
            &proj_url,
            &proj_token,
            "POST",
            "/ptys",
            Some(&json!({
                "command": "/bin/sh",
                "args": [pty_script.display().to_string()],
                "cwd": fixture.real_project.display().to_string(),
            })),
        );
        assert!(
            pty_status == 200 || pty_status == 201,
            "open pty: {pty_status} {pty_body}"
        );
        let deadline = Instant::now() + Duration::from_secs(45);
        while !pty_done.exists() {
            assert!(Instant::now() < deadline, "pty script timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        fixture.servers.push(pty_project.clone());
        let pty_out = read("pty-run.txt");
        assert!(pty_out.contains("exit 0"), "pty-run: {pty_out}");
        let canonical_pty = dunce::canonicalize(&pty_project)
            .unwrap()
            .display()
            .to_string();
        assert!(fixture.registry_paths().contains(&canonical_pty));
    }
}

#[test]
fn agent_control_plane_cli_guards_and_desktop_remote_project_sync() {
    let mut fixture = Fixture::new("control-plane-sync");
    let (home_url, home_token, _) = fixture.connect(&fixture.chat_home.clone(), true);
    let (proj_url, proj_token, _) = fixture.connect(&fixture.real_project.clone(), false);

    // Extra local project to test Desktop forget / connect sync with Remote Control.
    let synced_project = fixture.root.join("synced_project");
    std::fs::create_dir_all(&synced_project).unwrap();
    let canonical_real = dunce::canonicalize(&fixture.real_project)
        .unwrap()
        .display()
        .to_string();
    let canonical_synced = dunce::canonicalize(&synced_project)
        .unwrap()
        .display()
        .to_string();

    // Person opens synced_project via Desktop bridge -> appears in GET /v1/host/projects.
    let mut connect_child = fixture
        .haarness(&synced_project)
        .arg("desktop")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        connect_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(br#"{"action":"connect"}"#)
            .unwrap();
    }
    let connect_out = connect_child.wait_with_output().unwrap();
    assert!(
        connect_out.status.success(),
        "{}",
        String::from_utf8_lossy(&connect_out.stderr)
    );
    fixture.servers.push(synced_project.clone());

    let host_paths = || -> Vec<String> {
        let (status, catalog) = api(&home_url, &home_token, "GET", "/host/projects", None);
        assert_eq!(status, 200, "{catalog}");
        catalog["workspaces"]
            .as_array()
            .expect("workspaces")
            .iter()
            .filter_map(|w| w["path"].as_str().map(str::to_owned))
            .collect()
    };
    let initial = host_paths();
    assert!(initial.contains(&canonical_real), "{initial:?}");
    assert!(initial.contains(&canonical_synced), "{initial:?}");

    // Person removes synced_project in Desktop (`action: "forget"`) -> hidden from Remote Control.
    let mut forget_child = fixture
        .haarness(&fixture.root)
        .arg("desktop")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        forget_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(
                serde_json::to_vec(&json!({
                    "action": "forget",
                    "directories": [synced_project.display().to_string()],
                }))
                .unwrap()
                .as_slice(),
            )
            .unwrap();
    }
    let forget_out = forget_child.wait_with_output().unwrap();
    assert!(
        forget_out.status.success(),
        "{}",
        String::from_utf8_lossy(&forget_out.stderr)
    );
    let after_forget = host_paths();
    assert!(after_forget.contains(&canonical_real), "{after_forget:?}");
    assert!(
        !after_forget.contains(&canonical_synced),
        "forgotten Desktop project should be hidden from /v1/host/projects: {after_forget:?}"
    );

    // Reopening synced_project in Desktop (`action: "connect"`) restores it to Remote Control.
    let mut reopen_child = fixture
        .haarness(&synced_project)
        .arg("desktop")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write as _;
        reopen_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(br#"{"action":"connect"}"#)
            .unwrap();
    }
    let reopen_out = reopen_child.wait_with_output().unwrap();
    assert!(
        reopen_out.status.success(),
        "{}",
        String::from_utf8_lossy(&reopen_out.stderr)
    );
    let after_reopen = host_paths();
    assert!(
        after_reopen.contains(&canonical_synced),
        "reopened Desktop project should return to /v1/host/projects: {after_reopen:?}"
    );

    // Deleting a registered folder on disk drops it from Remote Control automatically.
    let transient = fixture.root.join("transient_project");
    std::fs::create_dir_all(&transient).unwrap();
    let canonical_transient = dunce::canonicalize(&transient)
        .unwrap()
        .display()
        .to_string();
    let open_res = api(
        &home_url,
        &home_token,
        "POST",
        "/host/open",
        Some(&json!({ "path": transient.display().to_string() })),
    );
    assert_eq!(open_res.0, 200, "{}", open_res.1);
    fixture.servers.push(transient.clone());
    assert!(host_paths().contains(&canonical_transient));
    // Stop its server and delete the folder.
    let _ = fixture
        .haarness(&transient)
        .args(["serve", "--stop"])
        .output();
    std::fs::remove_dir_all(&transient).unwrap();
    assert!(
        !host_paths().contains(&canonical_transient),
        "deleted folder should disappear from /v1/host/projects"
    );

    // Now verify all control-plane CLI mutations are refused from an agent shell
    // (even when HAARNESS_SESSION_ID is cleared).
    let (thread_status, thread) = api(
        &proj_url,
        &proj_token,
        "POST",
        "/threads",
        Some(&json!({
            "title": "Control plane guard check",
            "provider": "echo",
            "model": "echo-1",
        })),
    );
    assert!(
        thread_status == 200 || thread_status == 201,
        "create thread: {thread_status} {thread}"
    );
    let thread_id = thread["id"].as_str().expect("thread id").to_owned();
    let out = fixture.root.join("agent-guards");
    std::fs::create_dir_all(&out).unwrap();
    let bin = env!("CARGO_BIN_EXE_haarness");
    let fake_id = Uuid::now_v7().to_string();
    let script = format!(
        r#"
set +e
printf '{{"action":"write_configuration","id":"global-json","text":"{{}}","revision":""}}' | env -u HAARNESS_SESSION_ID '{bin}' desktop > '{out}/desktop-write.txt' 2>&1
echo "exit $?" >> '{out}/desktop-write.txt'

printf '{{"action":"set_credential","provider":"openai","key":"sk-bad"}}' | env -u HAARNESS_SESSION_ID '{bin}' desktop > '{out}/desktop-cred.txt' 2>&1
echo "exit $?" >> '{out}/desktop-cred.txt'

printf '{{"action":"forget","directories":["{real}"]}}' | env -u HAARNESS_SESSION_ID '{bin}' desktop > '{out}/desktop-forget.txt' 2>&1
echo "exit $?" >> '{out}/desktop-forget.txt'

env -u HAARNESS_SESSION_ID '{bin}' remote enable > '{out}/remote-enable.txt' 2>&1
echo "exit $?" >> '{out}/remote-enable.txt'

env -u HAARNESS_SESSION_ID '{bin}' remote disable '{fake_id}' > '{out}/remote-disable.txt' 2>&1
echo "exit $?" >> '{out}/remote-disable.txt'

env -u HAARNESS_SESSION_ID '{bin}' remote revoke '{fake_id}' > '{out}/remote-revoke.txt' 2>&1
echo "exit $?" >> '{out}/remote-revoke.txt'

env -u HAARNESS_SESSION_ID '{bin}' remote forget '{fake_id}' > '{out}/remote-forget.txt' 2>&1
echo "exit $?" >> '{out}/remote-forget.txt'

env -u HAARNESS_SESSION_ID '{bin}' remote status --json > '{out}/remote-status.txt' 2>&1
echo "exit $?" >> '{out}/remote-status.txt'

env -u HAARNESS_SESSION_ID '{bin}' auth set openai --key sk-agent-attempt > '{out}/auth-set.txt' 2>&1
echo "exit $?" >> '{out}/auth-set.txt'

env -u HAARNESS_SESSION_ID '{bin}' auth list > '{out}/auth-list.txt' 2>&1
echo "exit $?" >> '{out}/auth-list.txt'

env -u HAARNESS_SESSION_ID '{bin}' logout > '{out}/logout.txt' 2>&1
echo "exit $?" >> '{out}/logout.txt'

env -u HAARNESS_SESSION_ID '{bin}' browser setup --quiet > '{out}/browser-setup.txt' 2>&1
echo "exit $?" >> '{out}/browser-setup.txt'

printf '{{"action":"remote-access","change":"on","chatHome":"{chat}"}}' | env -u HAARNESS_SESSION_ID '{bin}' account --rpc > '{out}/account-remote.txt' 2>&1
echo "exit $?" >> '{out}/account-remote.txt'
"#,
        out = out.display(),
        real = fixture.real_project.display(),
        chat = fixture.chat_home.display(),
    );
    let script_path = out.join("guards.sh");
    std::fs::write(&script_path, script).unwrap();
    run_agent_bash(
        &proj_url,
        &proj_token,
        &thread_id,
        &format!("sh '{}'", script_path.display()),
    );

    let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap();

    for (file, expected) in [
        ("desktop-write.txt", "Only you or Haarness Desktop"),
        ("desktop-cred.txt", "Only you or Haarness Desktop"),
        ("desktop-forget.txt", "Only you or Haarness Desktop"),
        ("remote-enable.txt", "Only you can turn Remote Control"),
        ("remote-disable.txt", "Only you can turn Remote Control"),
        ("remote-revoke.txt", "Only you can turn Remote Control"),
        ("remote-forget.txt", "Only you can turn Remote Control"),
        (
            "auth-set.txt",
            "Only you can store or remove provider credentials",
        ),
        ("logout.txt", "Only you can sign out of Haarness"),
        (
            "browser-setup.txt",
            "Only you can set up or remove Chrome integration",
        ),
        ("account-remote.txt", "Only you can change Haarness account"),
    ] {
        let text = read(file);
        assert!(
            !text.contains("exit 0") && text.contains(expected),
            "{file} should refuse with {expected:?}: {text}"
        );
    }

    // Read-only commands still succeed inside the agent shell without friction.
    for file in ["remote-status.txt", "auth-list.txt"] {
        let text = read(file);
        assert!(text.contains("exit 0"), "{file} should succeed: {text}");
    }

    // Verify real_project is still visible in /v1/host/projects (agent forget failed).
    assert!(host_paths().contains(&canonical_real));
}
