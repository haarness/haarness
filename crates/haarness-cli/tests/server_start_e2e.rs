//! A workspace server that cannot start says why, and `serve` starts where
//! it can. The detached server's stderr goes nowhere, so its launcher
//! (`serve --daemon`, and the TUI's and Desktop's own launches) once
//! reported only "exited during startup (exit status: 1)".

use std::process::{Command, Stdio};

use uuid::Uuid;

#[test]
fn a_server_launched_on_a_port_in_use_says_the_port_is_in_use() {
    let root = std::env::temp_dir().join(format!("haarness-server-start-{}", Uuid::now_v7()));
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for directory in [&workspace, &data, &home] {
        std::fs::create_dir_all(directory).expect("create fixture directory");
    }
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy a port");
    let port = occupied.local_addr().expect("occupied port").port();
    let output = Command::new(env!("CARGO_BIN_EXE_haarness"))
        .arg("--workspace")
        .arg(&workspace)
        .arg("--data-dir")
        .arg(&data)
        .args(["serve", "--daemon", "--port", &port.to_string()])
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("HAARNESS_HOME", &home)
        .env("HAARNESS_TEST_PROVIDER", "1")
        .env_remove("HAARNESS_SERVER_TOKEN")
        .env_remove("HAARNESS_SERVER_PASSWORD")
        .stdin(Stdio::null())
        .output()
        .expect("launch haarness serve --daemon");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("exited during startup"), "{stderr}");
    assert!(
        stderr.contains(&format!("Port {port} on 127.0.0.1 is already in use")),
        "{stderr}"
    );
    // The server's own log says it too, at ERROR.
    let logs = std::fs::read_dir(data.join("data/logs"))
        .expect("logs folder")
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("haarness.log")
        })
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap_or_default())
        .collect::<String>();
    assert!(
        logs.lines().any(|line| line.contains(" ERROR ")
            && line.contains("command failed")
            && line.contains("already in use")),
        "{logs}"
    );
    drop(occupied);
    let _ = std::fs::remove_dir_all(root);
}

/// Runs its closure when dropped, a failed assertion included.
struct Cleanup<F: FnMut()>(F);
impl<F: FnMut()> Drop for Cleanup<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// The folder's runtime record, which names its server.
fn record_file(data: &std::path::Path) -> std::path::PathBuf {
    let workspaces = data.join("cache/workspaces");
    std::fs::read_dir(&workspaces)
        .expect("workspace cache")
        .flatten()
        .map(|entry| entry.path().join("runtime.json"))
        .find(|path| path.exists())
        .expect("the folder's runtime.json")
}

/// The folder's server, as its runtime record names it.
fn recorded_server(data: &std::path::Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(record_file(data)).expect("read runtime.json"))
        .expect("runtime JSON")
}

/// `haarness serve` in a folder whose server already runs (here the one a
/// `haarness run` started in the background, as the TUI and Desktop do) used
/// to stop with "is already running". It now listens beside that server and
/// serves the same chats through it, on a free port when 4096 is taken, and
/// stopping it leaves that server and its runtime record alone.
#[test]
fn a_second_serve_listens_beside_the_running_server() {
    let root = std::env::temp_dir().join(format!("haarness-serve-twice-{}", Uuid::now_v7()));
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for directory in [&workspace, &data, &home] {
        std::fs::create_dir_all(directory).expect("create fixture directory");
    }
    let haarness = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_haarness"));
        command
            .arg("--workspace")
            .arg(&workspace)
            .arg("--data-dir")
            .arg(&data)
            .current_dir(&workspace)
            .env("HOME", &home)
            .env("HAARNESS_HOME", &home)
            .env("HAARNESS_TEST_PROVIDER", "1")
            .env("RUST_LOG", "warn")
            .env_remove("HAARNESS_SERVER_TOKEN")
            .env_remove("HAARNESS_SERVER_PASSWORD")
            .stdin(Stdio::null());
        command
    };
    let stop = Cleanup(|| {
        let _ = haarness()
            .args(["serve", "--stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });

    let run = haarness()
        .args(["run", "--provider", "echo", "-m", "echo-1", "hello"])
        .output()
        .expect("launch haarness run");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let daemon = recorded_server(&data);
    let daemon_url = daemon["url"].as_str().expect("daemon url").to_owned();
    let daemon_token = daemon["token"].as_str().expect("daemon token").to_owned();

    // The default port is taken, by this test or by whatever already has it.
    let _default_port = std::net::TcpListener::bind("127.0.0.1:4096");
    let mut front = haarness()
        .arg("serve")
        .env("HAARNESS_SERVER_TOKEN", "front-token")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch the second haarness serve");
    let stdout = front.stdout.take().expect("serve stdout");
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = sender.send(line);
        }
    });
    let url = loop {
        let Ok(line) = lines.recv_timeout(std::time::Duration::from_secs(30)) else {
            let _ = front.kill();
            let output = front.wait_with_output().expect("serve output");
            panic!(
                "the second serve did not listen: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        if let Some(url) = line.strip_prefix("Haarness server listening on ") {
            break url.trim().to_owned();
        }
    };
    assert!(!url.ends_with(":4096"), "{url}");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let client = reqwest::Client::new();
        let get = |url: String, token: &str| client.get(url).bearer_auth(token).send();
        // The same server: its pid, its folder, its chats.
        let info: serde_json::Value = get(format!("{url}/v1/info"), "front-token")
            .await
            .expect("front info")
            .error_for_status()
            .expect("front admits its own token")
            .json()
            .await
            .expect("info JSON");
        assert_eq!(info["pid"], daemon["pid"]);
        let through_front: serde_json::Value = get(format!("{url}/v1/threads"), "front-token")
            .await
            .expect("threads through the front")
            .json()
            .await
            .expect("threads JSON");
        let direct: serde_json::Value = get(format!("{daemon_url}/v1/threads"), &daemon_token)
            .await
            .expect("threads from the server")
            .json()
            .await
            .expect("threads JSON");
        assert!(
            through_front
                .as_array()
                .is_some_and(|chats| !chats.is_empty()),
            "{through_front}"
        );
        assert_eq!(through_front, direct);
        // The front's credential is its own.
        let refused = get(format!("{url}/v1/info"), &daemon_token)
            .await
            .expect("front refusal");
        assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);
    });
    // Clients still find the server itself.
    assert_eq!(recorded_server(&data), daemon);

    // A port asked for by name must be free, server or not.
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").expect("occupy a port");
    let port = occupied.local_addr().expect("occupied port").port();
    let busy = haarness()
        .args(["serve", "--port", &port.to_string()])
        .output()
        .expect("serve on a busy port");
    let stderr = String::from_utf8_lossy(&busy.stderr);
    assert!(!busy.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("Port {port} on 127.0.0.1 is already in use")),
        "{stderr}"
    );
    drop(occupied);

    // --yolo cannot reach a server that is already running.
    let yolo = haarness()
        .args(["--yolo", "serve", "--port", "0"])
        .output()
        .expect("serve --yolo");
    let stderr = String::from_utf8_lossy(&yolo.stderr);
    assert!(!yolo.status.success(), "{stderr}");
    assert!(stderr.contains("--yolo cannot change"), "{stderr}");

    // Shutting the front down closes only the front.
    runtime.block_on(async {
        let accepted = reqwest::Client::new()
            .post(format!("{url}/v1/shutdown"))
            .bearer_auth("front-token")
            .send()
            .await
            .expect("front shutdown");
        assert_eq!(accepted.status(), reqwest::StatusCode::ACCEPTED);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = front.try_wait().expect("front status") {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the front did not stop"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let mut stderr = String::new();
    std::io::Read::read_to_string(&mut front.stderr.take().expect("serve stderr"), &mut stderr)
        .expect("read serve stderr");
    assert!(status.success(), "{stderr}");
    assert!(
        stderr.contains("port 4096 on 127.0.0.1 is in use, so this server took a free port"),
        "{stderr}"
    );
    assert!(stderr.contains("this address serves it too"), "{stderr}");
    runtime.block_on(async {
        let info = reqwest::Client::new()
            .get(format!("{daemon_url}/v1/info"))
            .bearer_auth(&daemon_token)
            .send()
            .await
            .expect("the server still answers");
        assert!(info.status().is_success());
    });
    assert_eq!(recorded_server(&data), daemon);
    drop(stop);
    let _ = std::fs::remove_dir_all(root);
}

/// A `sleep` this test started, ended with the test however that ends.
#[cfg(unix)]
struct Sleep(std::process::Child);

#[cfg(unix)]
impl Drop for Sleep {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A runtime record outlives a server that died (a crash, `kill -9`, a
/// restart), the system may give its pid to another program, and a server
/// that is starting holds the folder's lease before it records itself.
/// `serve --stop` signals only a process that is still the server its record
/// names, and stops a starting server once it listens. Here the folder's own
/// server holds the lease while its record names a `sleep` this test started,
/// at an address nothing answers, until the server's own record comes back
/// as a starting server's would.
#[cfg(unix)]
#[test]
fn serve_stop_signals_only_the_server_its_record_names() {
    let root = std::env::temp_dir().join(format!("haarness-serve-stop-pid-{}", Uuid::now_v7()));
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for directory in [&workspace, &data, &home] {
        std::fs::create_dir_all(directory).expect("create fixture directory");
    }
    let haarness = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_haarness"));
        command
            .arg("--workspace")
            .arg(&workspace)
            .arg("--data-dir")
            .arg(&data)
            .current_dir(&workspace)
            .env("HOME", &home)
            .env("HAARNESS_HOME", &home)
            .env("HAARNESS_TEST_PROVIDER", "1")
            .env("RUST_LOG", "warn")
            .env_remove("HAARNESS_SERVER_TOKEN")
            .env_remove("HAARNESS_SERVER_PASSWORD")
            .stdin(Stdio::null());
        command
    };
    let stop = Cleanup(|| {
        let _ = haarness()
            .args(["serve", "--stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
    // Dropped before `stop`: a failed assertion puts the running server's
    // own record back, so `serve --stop` still finds the server to stop.
    let running: std::cell::RefCell<Option<(std::path::PathBuf, Vec<u8>)>> =
        std::cell::RefCell::default();
    let _restore = Cleanup(|| {
        if let Some((file, record)) = running.borrow().as_ref() {
            let _ = std::fs::write(file, record);
        }
    });
    let start_server = || {
        let started = haarness()
            .args(["serve", "--daemon", "--port", "0"])
            .output()
            .expect("launch haarness serve --daemon");
        assert!(
            started.status.success(),
            "{}",
            String::from_utf8_lossy(&started.stderr)
        );
        let file = record_file(&data);
        let record = std::fs::read(&file).expect("read runtime.json");
        *running.borrow_mut() = Some((file.clone(), record.clone()));
        let server: serde_json::Value = serde_json::from_slice(&record).expect("runtime JSON");
        (file, server, record)
    };
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let unanswered = format!("http://{}", closed.local_addr().expect("free port"));
    drop(closed);
    // Swapped in whole, as a server records itself: a write in place shows
    // `serve --stop` an empty file for an instant.
    let replace = |file: &std::path::Path, record: &[u8]| {
        let fresh = file.with_extension("test");
        std::fs::write(&fresh, record).expect("write the record");
        std::fs::rename(&fresh, file).expect("replace runtime.json");
    };
    let rewrite = |file: &std::path::Path, record: &serde_json::Value| {
        replace(file, &serde_json::to_vec(record).expect("record JSON"));
    };

    let (mut file, mut server, mut record) = start_server();
    assert!(
        server["started"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "the record says when its server started: {server}"
    );
    // A pid goes to another program only once its server has ended, so that
    // program starts later; macOS says when a process started to the second.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let mut sleep = Sleep(
        Command::new("sleep")
            .arg("600")
            .spawn()
            .expect("start sleep"),
    );
    // As records are written now, with the start time, and as servers
    // before them wrote them.
    for older in [false, true] {
        if older {
            (file, server, record) = start_server();
        }
        let mut stale = server.clone();
        stale["pid"] = sleep.0.id().into();
        stale["url"] = unanswered.clone().into();
        if older {
            stale
                .as_object_mut()
                .expect("record object")
                .remove("started");
        }
        rewrite(&file, &stale);
        let stopping = haarness()
            .args(["serve", "--stop"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("haarness serve --stop");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        // The starting server records itself.
        replace(&file, &record);
        let output = stopping.wait_with_output().expect("serve --stop output");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "older: {older}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains(&format!("Stopped Haarness server {}.", server["pid"])),
            "{stdout}"
        );
        assert!(
            sleep.0.try_wait().expect("sleep status").is_none(),
            "serve --stop signalled a program that is not the server ({stale})"
        );
        assert!(!file.exists());
    }

    // A server that holds the lease, alive but not answering, is still ended.
    let (file, server, _) = start_server();
    let mut unanswering = server.clone();
    unanswering["url"] = unanswered.into();
    rewrite(&file, &unanswering);
    let output = haarness()
        .args(["serve", "--stop"])
        .output()
        .expect("haarness serve --stop");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&format!(
            "Stopped unresponsive Haarness server {}.",
            server["pid"]
        )),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(!file.exists());
    assert!(sleep.0.try_wait().expect("sleep status").is_none());
    drop(sleep);
    drop(stop);
    let _ = std::fs::remove_dir_all(root);
}

/// `serve` streams its log to stderr. A reader that stops reading (a paused
/// terminal, a stalled SSH session, a pipe nobody reads) once filled the
/// pipe, and then every request that logged waited inside that write: once
/// the runtime's threads were all waiting, the server answered nobody.
#[test]
fn a_serve_whose_stderr_nobody_reads_keeps_answering() {
    let root = std::env::temp_dir().join(format!("haarness-serve-stalled-{}", Uuid::now_v7()));
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for directory in [&workspace, &data, &home] {
        std::fs::create_dir_all(directory).expect("create fixture directory");
    }
    let mut server = Command::new(env!("CARGO_BIN_EXE_haarness"))
        .arg("--workspace")
        .arg(&workspace)
        .arg("--data-dir")
        .arg(&data)
        .args(["serve", "--port", "0"])
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("HAARNESS_HOME", &home)
        .env("HAARNESS_TEST_PROVIDER", "1")
        .env("HAARNESS_SERVER_TOKEN", "stalled-token")
        .env_remove("HAARNESS_SERVER_PASSWORD")
        // One line for every rejected request body.
        .env("HAARNESS_LOG", "warn,axum::rejection=trace")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // Held open and never read.
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch haarness serve");
    let stdout = server.stdout.take().expect("serve stdout");
    let stop = Cleanup(move || {
        let _ = server.kill();
        let _ = server.wait();
    });
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = sender.send(line);
        }
    });
    let url = loop {
        let line = lines
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("serve did not listen");
        if let Some(url) = line.strip_prefix("Haarness server listening on ") {
            break url.trim().to_owned();
        }
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .expect("client");
        // Several times what a pipe holds, from as many requests at once as
        // the server has threads, and more.
        for _ in 0..30 {
            let rejected = (0..50).map(|_| {
                client
                    .post(format!("{url}/v1/threads"))
                    .bearer_auth("stalled-token")
                    .header("content-type", "application/json")
                    .body("not json")
                    .send()
            });
            for answer in futures::future::join_all(rejected).await {
                let answer = answer.expect("a rejected request still got its answer");
                assert!(answer.status().is_client_error(), "{}", answer.status());
            }
        }
        let info = client
            .get(format!("{url}/v1/info"))
            .bearer_auth("stalled-token")
            .send()
            .await
            .expect("the server still answers");
        assert!(info.status().is_success(), "{}", info.status());
    });
    drop(stop);
    let _ = std::fs::remove_dir_all(root);
}

/// A server that `haarness run` starts from an agent's shell command leaves
/// out Haarness's own markers (`AGENT`, `HAARNESS`, that command's
/// `HAARNESS_SESSION_ID`, and `AI_AGENT=haarness`): it outlives the command
/// and serves a person's own `!` commands and terminals, which stay unmarked.
/// Its agent commands are marked again, and an outer agent's own `AI_AGENT`
/// is kept.
#[cfg(unix)]
#[test]
fn a_server_started_from_an_agent_s_command_leaves_haarness_s_markers_out() {
    for (ai_agent, outer) in [("haarness", false), ("outer-agent", true)] {
        let root = std::env::temp_dir().join(format!("haarness-serve-markers-{}", Uuid::now_v7()));
        let workspace = root.join("workspace");
        let data = root.join("data");
        let home = root.join("home");
        for directory in [&workspace, &data, &home] {
            std::fs::create_dir_all(directory).expect("create fixture directory");
        }
        let show = |name: &str| {
            format!(
                r#"printf '%s|%s|%s|%s' "${{AGENT-unset}}" "${{HAARNESS-unset}}" "${{AI_AGENT-unset}}" "${{HAARNESS_SESSION_ID-unset}}" > '{}'"#,
                workspace.join(name).display()
            )
        };
        let seen = |name: &str| {
            let path = workspace.join(name);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while !path.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{name} was not written"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::fs::read_to_string(path).expect("read what the command saw")
        };
        // As an agent's command that runs `haarness run` has it.
        let haarness = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_haarness"));
            command
                .arg("--workspace")
                .arg(&workspace)
                .arg("--data-dir")
                .arg(&data)
                .current_dir(&workspace)
                .env("HOME", &home)
                .env("HAARNESS_HOME", &home)
                .env("HAARNESS_TEST_PROVIDER", "1")
                .env("AGENT", "1")
                .env("HAARNESS", "1")
                .env("AI_AGENT", ai_agent)
                .env("HAARNESS_SESSION_ID", "another-chat")
                .env_remove("HAARNESS_SERVER_TOKEN")
                .env_remove("HAARNESS_SERVER_PASSWORD")
                .stdin(Stdio::null());
            command
        };
        let stop = Cleanup(|| {
            let _ = haarness()
                .args(["serve", "--stop"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
        let prompt = format!(
            "!tool bash {}",
            serde_json::json!({ "command": show("model.txt") })
        );
        let run = haarness()
            .args(["run", "--provider", "echo", "-m", "echo-1", &prompt])
            .output()
            .expect("launch haarness run");
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let daemon = recorded_server(&data);
        let url = daemon["url"].as_str().expect("daemon url").to_owned();
        let token = daemon["token"].as_str().expect("daemon token").to_owned();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let thread = runtime.block_on(async {
            let client = reqwest::Client::new();
            let threads: serde_json::Value = client
                .get(format!("{url}/v1/threads"))
                .bearer_auth(&token)
                .send()
                .await
                .expect("threads")
                .json()
                .await
                .expect("threads JSON");
            let thread = threads[0]["id"]
                .as_str()
                .expect("the run's chat")
                .to_owned();
            // The person's own `!` command and a terminal.
            let person = client
                .post(format!("{url}/v1/threads/{thread}/shell"))
                .bearer_auth(&token)
                .json(&serde_json::json!({ "command": show("person.txt") }))
                .send()
                .await
                .expect("person command");
            assert_eq!(person.status(), reqwest::StatusCode::ACCEPTED);
            let terminal = client
                .post(format!("{url}/v1/ptys"))
                .bearer_auth(&token)
                .json(&serde_json::json!({ "command": "sh", "args": ["-c", show("terminal.txt")] }))
                .send()
                .await
                .expect("terminal");
            assert!(terminal.status().is_success(), "{}", terminal.status());
            thread
        });
        let kept = if outer { ai_agent } else { "unset" };
        assert_eq!(seen("model.txt"), format!("1|1|{ai_agent}|{thread}"));
        assert_eq!(seen("person.txt"), format!("unset|unset|{kept}|unset"));
        assert_eq!(seen("terminal.txt"), format!("unset|unset|{kept}|unset"));
        let logs = std::fs::read_dir(data.join("data/logs"))
            .expect("logs folder")
            .flatten()
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap_or_default())
            .collect::<String>();
        let marked: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("agent shell environment set"))
            .collect();
        assert_eq!(marked.len(), 1, "{marked:?}");
        assert!(
            marked[0].ends_with(&format!(
                "thread_id={thread} outer_marker_kept={outer} stale_id_replaced=false"
            )),
            "{marked:?}"
        );
        drop(stop);
        let _ = std::fs::remove_dir_all(root);
    }
}

/// A `haarness serve` an agent's shell command runs in the foreground keeps
/// the environment it was started with, markers included, and a person's
/// later TUI, Desktop or `run` can use it. A person's own `!` command and a
/// terminal there still get none of Haarness's own markers, and its agent
/// commands count `AI_AGENT=haarness` as Haarness's own, not an outer agent's.
#[cfg(unix)]
#[test]
fn a_foreground_serve_from_an_agent_s_command_keeps_a_person_s_commands_unmarked() {
    let root = std::env::temp_dir().join(format!("haarness-serve-own-markers-{}", Uuid::now_v7()));
    let workspace = root.join("workspace");
    let data = root.join("data");
    let home = root.join("home");
    for directory in [&workspace, &data, &home] {
        std::fs::create_dir_all(directory).expect("create fixture directory");
    }
    let show = |name: &str| {
        format!(
            r#"printf '%s|%s|%s|%s' "${{AGENT-unset}}" "${{HAARNESS-unset}}" "${{AI_AGENT-unset}}" "${{HAARNESS_SESSION_ID-unset}}" > '{}'"#,
            workspace.join(name).display()
        )
    };
    let seen = |name: &str| {
        let path = workspace.join(name);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !path.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "{name} was not written"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::read_to_string(path).expect("read what the command saw")
    };
    let mut server = Command::new(env!("CARGO_BIN_EXE_haarness"))
        .arg("--workspace")
        .arg(&workspace)
        .arg("--data-dir")
        .arg(&data)
        .args(["serve", "--port", "0"])
        .current_dir(&workspace)
        .env("HOME", &home)
        .env("HAARNESS_HOME", &home)
        .env("HAARNESS_TEST_PROVIDER", "1")
        .env("HAARNESS_SERVER_TOKEN", "foreground-token")
        .env_remove("HAARNESS_SERVER_PASSWORD")
        .env("AGENT", "1")
        .env("HAARNESS", "1")
        .env("AI_AGENT", "haarness")
        .env("HAARNESS_SESSION_ID", "another-chat")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("launch haarness serve");
    let stdout = server.stdout.take().expect("serve stdout");
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead as _;
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = sender.send(line);
        }
    });
    let url = loop {
        let Ok(line) = lines.recv_timeout(std::time::Duration::from_secs(30)) else {
            let _ = server.kill();
            panic!("the foreground serve did not listen");
        };
        if let Some(url) = line.strip_prefix("Haarness server listening on ") {
            break url.trim().to_owned();
        }
    };
    let stop = Cleanup(|| {
        let _ = server.kill();
        let _ = server.wait();
    });
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let thread = runtime.block_on(async {
        let client = reqwest::Client::new();
        let post = |path: String, body: serde_json::Value| {
            client
                .post(format!("{url}/v1{path}"))
                .bearer_auth("foreground-token")
                .json(&body)
                .send()
        };
        let thread: serde_json::Value = post(
            "/threads".into(),
            serde_json::json!({ "provider": "echo", "model": "echo-1", "title": "Markers" }),
        )
        .await
        .expect("create a chat")
        .json()
        .await
        .expect("chat JSON");
        let thread = thread["id"].as_str().expect("chat id").to_owned();
        let prompt = format!(
            "!tool bash {}",
            serde_json::json!({ "command": show("model.txt") })
        );
        let turn = post(
            format!("/threads/{thread}/turns"),
            serde_json::json!({ "requestId": Uuid::now_v7().to_string(), "text": prompt }),
        )
        .await
        .expect("start a turn");
        assert!(turn.status().is_success(), "{}", turn.status());
        thread
    });
    assert_eq!(seen("model.txt"), format!("1|1|haarness|{thread}"));
    runtime.block_on(async {
        let client = reqwest::Client::new();
        // Once the model's turn is over, the person's own `!` command.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let person = client
                .post(format!("{url}/v1/threads/{thread}/shell"))
                .bearer_auth("foreground-token")
                .json(&serde_json::json!({ "command": show("person.txt") }))
                .send()
                .await
                .expect("person command");
            if person.status() == reqwest::StatusCode::ACCEPTED {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{}", person.status());
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let terminal = client
            .post(format!("{url}/v1/ptys"))
            .bearer_auth("foreground-token")
            .json(&serde_json::json!({ "command": "sh", "args": ["-c", show("terminal.txt")] }))
            .send()
            .await
            .expect("terminal");
        assert!(terminal.status().is_success(), "{}", terminal.status());
    });
    assert_eq!(seen("person.txt"), "unset|unset|unset|unset");
    assert_eq!(seen("terminal.txt"), "unset|unset|unset|unset");
    let logs = std::fs::read_dir(data.join("data/logs"))
        .expect("logs folder")
        .flatten()
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap_or_default())
        .collect::<String>();
    let marked: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("agent shell environment set"))
        .collect();
    assert_eq!(marked.len(), 1, "{marked:?}");
    assert!(
        marked[0].ends_with(&format!(
            "thread_id={thread} outer_marker_kept=false stale_id_replaced=true"
        )),
        "{marked:?}"
    );
    drop(stop);
    let _ = std::fs::remove_dir_all(root);
}
