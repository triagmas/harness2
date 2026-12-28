//! WEBUI-D2: the full offline scenario, from the real binary down to the event journal.
//!
//! One disposable root, one deterministic local OpenAI-compatible stub, one `harness serve`
//! process. Nothing here calls a cloud endpoint or needs a key: the stub is loopback, the key is
//! a marker that the test then proves never leaked into JSON, SSE or the run directory.
//!
//! The scenario is the one the WebUI uses: health → start one request → live SSE → reconnect →
//! repeat POST → denied tool call → cancellation. Every check reads the real API, not a fixture.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const API_KEY_MARKER: &str = "offline-test-key-must-not-leak";

struct ScratchDir {
    path: PathBuf,
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A directory this test process created and therefore owns. `create_dir` is atomic: an existing
/// path is never removed, and a parallel test with the same label gets a fresh suffix instead of
/// sharing (or deleting) another test's root.
fn scratch(name: &str) -> ScratchDir {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let attempt = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "harness-serve-{name}-{}-{attempt}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return ScratchDir { path },
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("create scratch root {}: {err}", path.display()),
        }
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create target directory");
    for entry in std::fs::read_dir(from).expect("read fixture tree") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

struct Stack {
    root: PathBuf,
    /// The owner home the server reads. It is outside the project tree on purpose: an owner store
    /// inside the executor's tree is refused, so the test must model the real layout.
    owner_home: PathBuf,
    base_url: String,
    stub_url: String,
    log: PathBuf,
    /// Exact model requests the stub received, one JSON line each.
    trace: PathBuf,
    /// The global limit the server was started with, preserved across a restart.
    max_runs: Option<usize>,
    _dir: ScratchDir,
    stub: Child,
    server: Child,
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = self.stub.kill();
        let _ = self.stub.wait();
        let _ = std::fs::remove_file(&self.trace);
        let _ = std::fs::remove_dir_all(&self.owner_home);
    }
}

/// `runs/` holds run directories and the reserved `sessions/` store; only the former are turns.
fn run_dirs(stack: &Stack) -> usize {
    std::fs::read_dir(stack.root.join("runs"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter(|entry| entry.file_name() != "sessions")
                .count()
        })
        .unwrap_or(0)
}

fn first_line(child: &mut Child) -> String {
    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read startup line");
    line.trim().to_string()
}

fn serve_command(
    root: &Path,
    stub_url: &str,
    log: &Path,
    permission_timeout: Option<u64>,
) -> Command {
    serve_command_with_limit(root, stub_url, log, permission_timeout, None)
}

fn serve_command_with_limit(
    root: &Path,
    stub_url: &str,
    log: &Path,
    permission_timeout: Option<u64>,
    max_runs: Option<usize>,
) -> Command {
    // The owner home must be outside the project tree: a store inside the executor's tree is
    // refused by design, so the test models the real `~/.harness` layout next to the root.
    let owner_home = std::env::temp_dir().join(format!(
        "{}-owner-home",
        root.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "harness".to_string())
    ));
    private_owner_home(&owner_home);
    serve_command_at(
        root,
        &owner_home,
        stub_url,
        log,
        permission_timeout,
        max_runs,
    )
}

/// The fixture must be `0700` itself: a plain `create_dir_all` under `umask 0022` leaves `0755`
/// and the owner store rightly refuses it.
fn private_owner_home(path: &Path) {
    std::fs::create_dir_all(path).expect("owner home");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .expect("owner home mode");
    }
}

fn serve_command_at(
    root: &Path,
    owner_home: &Path,
    stub_url: &str,
    log: &Path,
    permission_timeout: Option<u64>,
    max_runs: Option<usize>,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command
        .arg("serve")
        .arg("--root")
        .arg(root)
        .arg("--port")
        .arg("0")
        .arg("--max-steps")
        .arg("4");
    if let Some(seconds) = permission_timeout {
        command.arg("--permission-timeout").arg(seconds.to_string());
    }
    if let Some(max_runs) = max_runs {
        command.arg("--max-runs").arg(max_runs.to_string());
    }
    command
        .env("HARNESS_BASE_URL", stub_url)
        .env("HARNESS_API_KEY", API_KEY_MARKER)
        .env("HARNESS_MODEL", "offline-stub")
        .env("HARNESS_HTTP_TIMEOUT", "20")
        .env_remove("HARNESS_LIVE_PILOT_ALLOW")
        .env_remove("HARNESS_MAX_MODEL_REQUESTS")
        .env_remove("HARNESS_MODEL_LOG")
        .env("HARNESS_OWNER_HOME", owner_home)
        .stdout(Stdio::piped());
    // Keep stderr off the test harness's own stream so a leak assertion can read it back.
    if let Ok(file) = std::fs::File::create(log) {
        command.stderr(Stdio::from(file));
    }
    command
}

fn read_serve_url(server: &mut Child) -> String {
    let line = first_line(server);
    line.strip_prefix("harness serve: ")
        .and_then(|rest| rest.split_whitespace().next())
        .expect("serve prints its URL")
        .to_string()
}

impl Stack {
    fn start(name: &str, deny_bash: bool) -> Stack {
        let permissions = deny_bash
            .then_some("deny:\n  - \"bash:*\"\nallow:\n  - \"read:*\"\n  - \"recall:*\"\n");
        Stack::start_with(name, permissions, None)
    }

    /// A stack where the shipped rules allow reads but not the `[ask]` command: exactly the shape
    /// an interactive approval is for. The short default timeout keeps timeout tests quick; a
    /// test that resolves explicitly can pass a longer one.
    fn start_asking(name: &str, permission_timeout: u64) -> Stack {
        Stack::start_with(
            name,
            Some("deny:\n  - \"bash:echo denied*\"\nallow:\n  - \"read:*\"\n  - \"recall:*\"\n"),
            Some(permission_timeout),
        )
    }

    /// D4 needs a disposable project where a tracked edit and a `task` call are ordinary
    /// allowed work. The bash denial stays, so a nested subagent can be refused a tool.
    fn start_d4(name: &str) -> Stack {
        Stack::start_with(
            name,
            Some(
                "deny:\n  - \"bash:echo denied*\"\nallow:\n  - \"read:*\"\n  - \"recall:*\"\n  - \"task:*\"\n  - \"write:*\"\n  - \"edit:*\"\n  - \"bash:*\"\n",
            ),
            None,
        )
    }

    fn start_with(name: &str, permissions: Option<&str>, permission_timeout: Option<u64>) -> Stack {
        Stack::start_full(name, permissions, permission_timeout, None)
    }

    /// A stack with a deliberately small global run limit, for the reservation rollback test.
    fn start_limited(name: &str, max_runs: usize) -> Stack {
        Stack::start_full(name, None, None, Some(max_runs))
    }

    fn start_full(
        name: &str,
        permissions: Option<&str>,
        permission_timeout: Option<u64>,
        max_runs: Option<usize>,
    ) -> Stack {
        let dir = scratch(name);
        let root = dir.path.clone();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        copy_tree(&repo.join(".harness"), &root.join(".harness"));
        std::fs::copy(repo.join("AGENTS.md"), root.join("AGENTS.md")).expect("copy AGENTS.md");
        if let Some(permissions) = permissions {
            std::fs::write(root.join(".harness/permissions.yaml"), permissions)
                .expect("write permissions");
        }

        // Outside the project root: the trace is test plumbing, not an unattributed file change.
        let trace = std::env::temp_dir().join(format!(
            "harness-stub-trace-{}.jsonl",
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".to_string())
        ));
        let mut stub = Command::new(env!("CARGO_BIN_EXE_harness-stub"))
            .args(["--port", "0", "--trace"])
            .arg(&trace)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stub");
        let stub_line = first_line(&mut stub);
        let base_url = stub_line
            .strip_prefix("stub: ")
            .expect("stub prints its URL")
            .to_string();

        let log = root.join(".serve-test.stderr.log");
        // The owner home is outside the project tree: an owner store inside the executor's tree is
        // refused, so the test models the real `~/.harness` layout.
        let owner_home = std::env::temp_dir().join(format!(
            "{}-owner-home",
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "harness".to_string())
        ));
        let _ = std::fs::remove_dir_all(&owner_home);
        private_owner_home(&owner_home);
        let mut server = serve_command_at(
            &root,
            &owner_home,
            &base_url,
            &log,
            permission_timeout,
            max_runs,
        )
        .spawn()
        .expect("spawn serve");
        let server_url = read_serve_url(&mut server);
        Stack {
            root,
            owner_home,
            base_url: server_url,
            stub_url: base_url,
            log,
            trace,
            max_runs,
            _dir: dir,
            stub,
            server,
        }
    }

    /// Replace the server process while keeping the project and the stub. This is what a human
    /// does after stopping `harness serve`: the on-disk journal, statuses and idempotency entries
    /// are the only state that survives, and orphan recovery runs on the new process.
    fn restart_server(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let mut server = serve_command_at(
            &self.root,
            &self.owner_home,
            &self.stub_url,
            &self.log,
            None,
            self.max_runs,
        )
        .spawn()
        .expect("restart serve");
        self.base_url = read_serve_url(&mut server);
        self.server = server;
    }

    fn get(&self, path: &str) -> (u16, String) {
        request("GET", &format!("{}{}", self.base_url, path), &[], None)
    }

    fn post(&self, path: &str, key: Option<&str>, body: &str) -> (u16, String) {
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("Origin", self.base_url.as_str()),
            ("X-Harness-CSRF", "1"),
        ];
        if let Some(key) = key {
            headers.push(("Idempotency-Key", key));
        }
        request(
            "POST",
            &format!("{}{}", self.base_url, path),
            &headers,
            Some(body),
        )
    }

    fn start_run(&self, message: &str, key: &str) -> String {
        let (status, body) = self.post(
            "/api/v1/runs",
            Some(key),
            &serde_json::json!({"message": message}).to_string(),
        );
        assert_eq!(status, 202, "run start: {body}");
        let value: Value = serde_json::from_str(&body).expect("JSON run start");
        value["run_id"].as_str().expect("run_id").to_string()
    }

    fn create_session(&self) -> String {
        let (status, body) = self.post("/api/v1/sessions", None, "{}");
        assert_eq!(status, 201, "session create: {body}");
        let value: Value = serde_json::from_str(&body).expect("JSON session");
        value["session_id"]
            .as_str()
            .expect("session_id")
            .to_string()
    }

    /// Start a turn in a dialogue and return the run id it produced.
    fn start_turn(&self, message: &str, key: &str, session_id: &str) -> String {
        let (status, body) = self.post(
            "/api/v1/runs",
            Some(key),
            &serde_json::json!({"message": message, "session_id": session_id}).to_string(),
        );
        assert_eq!(status, 202, "turn start: {body}");
        let value: Value = serde_json::from_str(&body).expect("JSON turn");
        assert_eq!(value["session_id"], session_id, "{value}");
        value["run_id"].as_str().expect("run_id").to_string()
    }

    fn session(&self, session_id: &str) -> Value {
        let (status, body) = self.get(&format!("/api/v1/sessions/{session_id}"));
        assert_eq!(status, 200, "session detail: {body}");
        serde_json::from_str(&body).expect("JSON session detail")
    }

    fn sessions(&self) -> Vec<Value> {
        let (status, body) = self.get("/api/v1/sessions");
        assert_eq!(status, 200, "session list: {body}");
        let value: Value = serde_json::from_str(&body).expect("JSON sessions");
        value["sessions"].as_array().cloned().unwrap_or_default()
    }

    /// Every model request the stub actually received, oldest first.
    fn traced_requests(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(&self.trace).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect()
    }

    fn trace_after(&self, from: usize) -> Vec<Value> {
        self.traced_requests().into_iter().skip(from).collect()
    }

    fn detail(&self, run_id: &str) -> Value {
        let (status, body) = self.get(&format!("/api/v1/runs/{run_id}"));
        assert_eq!(status, 200, "run detail: {body}");
        serde_json::from_str(&body).expect("JSON run detail")
    }

    fn wait_status(&self, run_id: &str, expected: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let detail = self.detail(run_id);
            if detail["status"] == expected {
                return detail;
            }
            if Instant::now() > deadline {
                panic!("run {run_id} stayed {}: {detail}", detail["status"]);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn resolve(&self, run_id: &str, request_id: &str, decision: &str) -> (u16, String) {
        self.post(
            &format!("/api/v1/runs/{run_id}/permissions/{request_id}/resolve"),
            None,
            &serde_json::json!({"decision": decision}).to_string(),
        )
    }

    fn wait_permission(&self, run_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let detail = self.detail(run_id);
            if let Some(event) = events_of(&detail)
                .into_iter()
                .find(|event| event["type"] == "permission.requested")
            {
                return event["payload"].clone();
            }
            if detail["status"] != "running" && detail["status"] != "queued" {
                panic!("run {run_id} ended before asking: {detail}");
            }
            if Instant::now() > deadline {
                panic!("run {run_id} never asked for permission: {detail}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn proof(&self) -> Option<String> {
        std::fs::read_to_string(self.root.join("permission-proof.txt")).ok()
    }

    fn sse(&self, run_id: &str, last_event_id: Option<u64>, terminal: &str) -> Vec<Value> {
        let url = format!("{}/api/v1/runs/{run_id}/events", self.base_url);
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .new_agent();
        let mut request = agent.get(&url);
        if let Some(id) = last_event_id {
            request = request.header("Last-Event-ID", id.to_string());
        }
        let response = request.call().expect("SSE connection");
        assert_eq!(response.status().as_u16(), 200, "SSE status");
        let reader = BufReader::new(response.into_body().into_reader());
        let mut events = Vec::new();
        let mut frame = String::new();
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if let Some(name) = line.strip_prefix("event:") {
                frame = name.trim().to_string();
                continue;
            }
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let Ok(mut event) = serde_json::from_str::<Value>(payload.trim()) else {
                continue;
            };
            // `stream.error` is a named frame without a `type`: mirror what EventSource hands a
            // browser listener so a test can assert on the same signal the UI receives.
            if event.get("type").is_none() && frame == "stream.error" {
                event["type"] = Value::String("stream.error".to_string());
            }
            let kind = event["type"].as_str().unwrap_or_default().to_string();
            events.push(event);
            if kind == terminal {
                break;
            }
        }
        events
    }
}

fn request(method: &str, url: &str, headers: &[(&str, &str)], body: Option<&str>) -> (u16, String) {
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .new_agent();
    let response = match body {
        Some(body) => {
            let mut request = agent.post(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.send(body)
        }
        None => {
            assert_eq!(method, "GET", "a body-less request must be GET");
            let mut request = agent.get(url);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.call()
        }
    }
    .unwrap_or_else(|err| panic!("HTTP {method} {url}: {err}"));
    let status = response.status().as_u16();
    let mut response = response;
    let text = response
        .body_mut()
        .read_to_string()
        .unwrap_or_else(|err| panic!("HTTP {method} {url}: response body: {err}"));
    (status, text)
}

fn assert_monotonic(events: &[Value]) {
    let mut previous = 0u64;
    for event in events {
        let seq = event["seq"].as_u64().expect("seq");
        assert!(
            seq > previous,
            "SSE sequence went backwards: {seq} after {previous}"
        );
        previous = seq;
        assert_eq!(
            event["id"].as_u64(),
            Some(seq),
            "id and seq must agree for resume"
        );
    }
}

/// The answer must not overtake the request body; see `docs/webui-d2/api-contract.md`. #67.
#[test]
fn a_response_waits_for_the_request_body() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn read_response(stream: &mut TcpStream) -> (u16, String) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut byte).expect("read response head");
            assert_eq!(read, 1, "connection closed before the response head");
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let length = head
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length: ")
                    .and_then(|value| value.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).expect("read response body");
        let status = head
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse().ok())
            .expect("status line");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    let stack = Stack::start("late-body", false);
    let addr = stack.base_url.trim_start_matches("http://").to_string();
    let cases = [
        ("/api/v1/runs/nope/cancel", true, 404u16),
        ("/api/v1/runs", false, 403),
        ("/api/v1/nope", true, 404),
        ("/api/v1/sessions", true, 201),
    ];
    for (path, csrf, expected) in cases {
        let mut stream = TcpStream::connect(&addr).expect("connect");
        let csrf = if csrf { "X-Harness-CSRF: 1\r\n" } else { "" };
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{csrf}Content-Length: 2\r\n\r\n"
        );
        stream
            .write_all(head.as_bytes())
            .expect("write request head");
        // The answer must not overtake the body, even though this endpoint ignores it.
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("read timeout");
        let mut probe = [0u8; 1];
        match stream.read(&mut probe) {
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Ok(0) => panic!("{path}: the connection closed before the request body arrived"),
            Ok(_) => panic!("{path}: the answer overtook the request body"),
            Err(err) => panic!("{path}: waiting for the request body: {err}"),
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("read timeout");
        stream.write_all(b"{}").expect("write request body");
        let (status, body) = read_response(&mut stream);
        assert_eq!(status, expected, "{path}: {body}");
    }
}

#[test]
fn health_reports_the_real_project_and_hides_the_key() {
    let stack = Stack::start("health", false);
    let (status, body) = stack.get("/api/v1/health");
    assert_eq!(status, 200, "{body}");
    let health: Value = serde_json::from_str(&body).expect("health JSON");
    assert_eq!(health["api_version"], "1");
    assert_eq!(health["provider"]["configured"], true);
    assert_eq!(health["model"], "offline-stub");
    assert!(!body.contains(API_KEY_MARKER));
    assert!(!body.contains(&stack.base_url));
    assert!(!stack.root.as_os_str().is_empty());

    let (status, body) = stack.get("/api/v1/runs");
    assert_eq!(status, 200);
    let list: Value = serde_json::from_str(&body).expect("list JSON");
    assert_eq!(list["runs"].as_array().map(Vec::len), Some(0));

    let (status, _) = stack.get("/api/v1/does-not-exist");
    assert_eq!(status, 404, "unknown API route stays JSON 404");
}

#[test]
fn a_mode_switch_without_an_owner_hash_fails_closed() {
    let stack = Stack::start("mode-closed", false);
    let (status, body) = stack.get("/api/v1/improvement/mode");
    assert_eq!(status, 200, "{body}");
    let mode: Value = serde_json::from_str(&body).expect("mode JSON");
    assert_eq!(mode["mode"], "MANUAL");
    assert_eq!(mode["state"], "unavailable");
    assert_eq!(mode["configured"], false);
    assert_eq!(mode["reason"], "OWNER_AUTH_NOT_CONFIGURED");

    // A password in the body is a password, not authority: with no owner hash in the owner home
    // there is nothing to verify it against, so the call refuses and the status stays Manual.
    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &serde_json::json!({"mode": "full-auto", "password": "fake-owner-password"}).to_string(),
    );
    assert_eq!(status, 428, "{body}");
    assert!(body.contains("OWNER_AUTH_NOT_CONFIGURED"), "{body}");

    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &serde_json::json!({"mode": "full-auto", "password": ""}).to_string(),
    );
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("owner_required"), "{body}");

    // Returning to Manual is never gated. With no owner hash there is nothing to stop, so the call
    // reports the current status and writes no owner state.
    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &serde_json::json!({"mode": "manual", "password": ""}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        !stack.owner_home.join("owner-policy.json").exists(),
        "no policy is written without an owner hash"
    );

    let (_, body) = stack.get("/api/v1/improvement/mode");
    let mode: Value = serde_json::from_str(&body).expect("mode JSON");
    assert_eq!(mode["mode"], "MANUAL");
}

/// Provisioning the owner hash is the one prerequisite for the switch; afterwards the WebUI route
/// enters Full Auto and a wrong password does not.
#[test]
fn a_password_switch_enters_full_auto_inside_the_process() {
    let stack = Stack::start("mode-owner", false);
    let password = "e2e-owner-password (test only)";
    harness2::owner::init_at(&stack.owner_home, &stack.root, password, false).expect("owner init");

    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &json!({"mode": "full-auto", "password": "wrong"}).to_string(),
    );
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("OWNER_AUTH_FAILED"), "{body}");

    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &json!({"mode": "full-auto", "password": password}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).expect("mode JSON");
    assert_eq!(answer["status"]["mode"], "FULL_AUTO");
    assert_eq!(answer["status"]["state"], "active");
    assert_eq!(answer["status"]["configured"], true);
    // The browser gets a CSRF value, never the session or the password.
    assert!(
        answer["csrf"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(!body.contains(password), "{body}");

    let (_, body) = stack.get("/api/v1/improvement/mode");
    let mode: Value = serde_json::from_str(&body).expect("mode JSON");
    assert_eq!(mode["mode"], "FULL_AUTO");

    // Manual is always reachable and needs no credential.
    let (status, body) = stack.post(
        "/api/v1/improvement/mode",
        None,
        &json!({"mode": "manual", "password": ""}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let (_, body) = stack.get("/api/v1/improvement/mode");
    let mode: Value = serde_json::from_str(&body).expect("mode JSON");
    assert_eq!(mode["mode"], "MANUAL");
}

#[test]
fn mutation_guards_reject_cross_origin_and_missing_csrf() {
    let stack = Stack::start("guard", false);
    let body = serde_json::json!({"message": "прочитай AGENTS.md"}).to_string();

    let (status, _) = request(
        "POST",
        &format!("{}/api/v1/runs", stack.base_url),
        &[
            ("Content-Type", "application/json"),
            ("Idempotency-Key", "guard-key-0001"),
        ],
        Some(&body),
    );
    assert_eq!(
        status, 403,
        "a form-shaped POST without the custom header is refused"
    );

    let (status, _) = request(
        "POST",
        &format!("{}/api/v1/runs", stack.base_url),
        &[
            ("Content-Type", "application/json"),
            ("Idempotency-Key", "guard-key-0002"),
            ("X-Harness-CSRF", "1"),
            ("Origin", "http://evil.example"),
        ],
        Some(&body),
    );
    assert_eq!(status, 403, "a foreign Origin is refused");

    let (status, _) = request(
        "POST",
        &format!("{}/api/v1/runs", stack.base_url),
        &[
            ("Content-Type", "application/json"),
            ("Idempotency-Key", "guard-key-0003"),
            ("X-Harness-CSRF", "1"),
            ("Origin", &stack.base_url),
            ("Host", "evil.example"),
        ],
        Some(&body),
    );
    assert_eq!(status, 403, "a non-loopback Host is refused");

    assert_eq!(run_dirs(&stack), 0, "no refused request may create a run");
}

#[test]
fn run_streams_real_steps_reconnects_and_is_idempotent() {
    let mut stack = Stack::start("run", false);
    let run_id = stack.start_run("Прочитай AGENTS.md и скажи, что изменил", "run-key-0001");

    // Live stream from the beginning: the terminal event arrives over the same connection.
    let live = stack.sse(&run_id, None, "run.completed");
    assert_monotonic(&live);
    let kinds: Vec<&str> = live
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert_eq!(kinds.first(), Some(&"run.started"));
    assert!(kinds.contains(&"tool.completed"));
    assert_eq!(kinds.last(), Some(&"run.completed"));

    // The terminal frame is only sent after `status.json` was committed: a client that closes
    // the stream here and re-reads the detail must never see the old `running`.
    let immediately = stack.detail(&run_id);
    assert_eq!(immediately["status"], "completed");
    assert_eq!(
        immediately["final_text"],
        live.last().expect("terminal")["payload"]["final_text"]
    );

    let tool = live
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("a real tool step");
    assert_eq!(tool["payload"]["tool"], "read");
    assert_eq!(tool["payload"]["verdict"], "allow");
    assert_eq!(tool["payload"]["ran"], true);
    assert!(
        tool["payload"]["output"]
            .as_str()
            .unwrap_or_default()
            .contains("harness"),
        "the read tool returned real file content"
    );

    let detail = stack.wait_status(&run_id, "completed");
    assert_eq!(detail["status"], "completed");
    assert_eq!(detail["message"], "Прочитай AGENTS.md и скажи, что изменил");
    assert_eq!(detail["title"], "Прочитай AGENTS.md и скажи, что изменил");
    assert_eq!(detail["source"], "api");
    assert_eq!(
        detail["event_count"].as_u64(),
        Some(live.len() as u64),
        "detail counts the same journal the stream replayed"
    );
    assert!(detail["step_count"].as_u64().unwrap_or_default() >= 1);
    assert!(!detail.to_string().contains(API_KEY_MARKER));

    // Reconnect after the first two events: only the remainder is replayed.
    let after = live[1]["seq"].as_u64().expect("seq");
    let rest = stack.sse(&run_id, Some(after), "run.completed");
    assert_monotonic(&rest);
    assert_eq!(
        rest.first().and_then(|event| event["seq"].as_u64()),
        Some(after + 1)
    );

    // The same Idempotency-Key does not start a second run, before or after a restart of the
    // client. `created: false` is the contract; the disk has one directory, one journal.
    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("run-key-0001"),
        &serde_json::json!({"message": "Прочитай AGENTS.md и скажи, что изменил"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let repeated: Value = serde_json::from_str(&body).expect("repeat JSON");
    assert_eq!(repeated["run_id"], run_id.as_str());
    assert_eq!(repeated["created"], false);
    assert_eq!(repeated["status"], "completed");

    // A restart rebuilds the index from disk; a repeat still reports the real statuses, not a
    // synthesized `running`.
    stack.restart_server();
    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("run-key-0001"),
        &serde_json::json!({"message": "Прочитай AGENTS.md и скажи, что изменил"}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let repeated_after_restart: Value = serde_json::from_str(&body).expect("restart JSON");
    assert_eq!(repeated_after_restart["run_id"], run_id.as_str());
    assert_eq!(repeated_after_restart["created"], false);
    assert_eq!(repeated_after_restart["status"], "completed");
    // `runs/` also holds the single-writer lock file; only directories are runs.
    let runs = run_dirs(&stack);
    assert_eq!(runs, 1);
    let events =
        std::fs::read_to_string(stack.root.join("runs").join(&run_id).join("events.jsonl"))
            .expect("journal");
    assert_eq!(events.matches("\"run.started\"").count(), 1);

    // Secrets never reach the journal or the request record.
    for file in ["events.jsonl", "request.json", "status.json"] {
        let text = std::fs::read_to_string(stack.root.join("runs").join(&run_id).join(file))
            .unwrap_or_default();
        assert!(!text.contains(API_KEY_MARKER), "{file} leaked the API key");
    }
}

#[test]
fn a_denied_tool_is_recorded_and_never_runs() {
    let stack = Stack::start("deny", true);
    let run_id = stack.start_run("[denied] запусти команду", "deny-key-0001");
    let events = stack.sse(&run_id, None, "run.completed");
    let tool = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("the refused call is still a recorded step");
    assert_eq!(tool["payload"]["tool"], "bash");
    assert_eq!(tool["payload"]["verdict"], "deny");
    assert_eq!(tool["payload"]["ran"], false);
    assert_eq!(
        tool["payload"]["output"].as_str().unwrap_or_default(),
        "",
        "a denied call has no output because it never executed"
    );
    let detail = stack.wait_status(&run_id, "completed");
    assert!(
        !detail.to_string().contains("denied\n"),
        "stub output must not appear"
    );
    assert!(!detail.to_string().contains(API_KEY_MARKER));
}

#[test]
fn cancellation_is_a_real_terminal_state_and_survives_reload() {
    let stack = Stack::start("cancel", false);
    let run_id = stack.start_run("[slow] посчитай что-нибудь", "cancel-key-0001");
    // The stub pauses after its first streamed piece; give the run a moment to enter the model
    // call, then cancel it between pieces.
    std::thread::sleep(Duration::from_millis(400));
    let (status, body) = stack.post(&format!("/api/v1/runs/{run_id}/cancel"), None, "{}");
    assert_eq!(status, 202, "{body}");
    let detail = stack.wait_status(&run_id, "cancelled");
    assert_eq!(detail["status"], "cancelled");
    let events = stack.sse(&run_id, None, "run.cancelled");
    assert_monotonic(&events);
    assert_eq!(
        events.last().and_then(|event| event["type"].as_str()),
        Some("run.cancelled")
    );
    assert_eq!(stack.detail(&run_id)["status"], "cancelled");
    let (status, _) = stack.post(&format!("/api/v1/runs/{run_id}/cancel"), None, "{}");
    assert_eq!(
        status, 409,
        "cancelling a finished run is a conflict, not a second cancel"
    );
}

#[test]
fn bad_run_ids_cannot_escape_the_runs_directory() {
    let stack = Stack::start("ids", false);
    for id in ["..", "..%2F..%2Fetc", ".hidden", "a/b"] {
        let (status, body) = stack.get(&format!("/api/v1/runs/{id}"));
        assert!(
            status == 404 || status == 400,
            "id {id:?} answered {status}: {body}"
        );
        assert!(!body.contains("root:"));
    }
}

#[test]
fn the_stub_is_loopback_only_by_construction() {
    let stack = Stack::start("loopback", false);
    assert!(stack.base_url.starts_with("http://127.0.0.1:"));
}

#[test]
fn a_failed_run_is_terminal_and_a_later_run_recovers() {
    let stack = Stack::start("recovery", false);
    let failed = stack.start_run("[fail] сломай провайдера", "fail-once");
    let detail = stack.wait_status(&failed, "failed");
    assert!(
        detail["error"].as_str().unwrap_or_default().contains("400"),
        "the provider failure is recorded: {detail}"
    );
    let events = stack.sse(&failed, None, "run.failed");
    assert_eq!(events.last().expect("terminal event")["type"], "run.failed");
    let immediately = stack.detail(&failed);
    assert_eq!(immediately["status"], "failed");
    assert_eq!(
        immediately["error"],
        events.last().expect("terminal")["payload"]["error"]
    );

    // A terminal failure must not poison the process: the next request is a fresh run.
    let recovered = stack.start_run("Прочитай AGENTS.md после ошибки", "recover-0001");
    let detail = stack.wait_status(&recovered, "completed");
    assert_eq!(detail["status"], "completed");
    assert_eq!(detail["hit_cap"], false);
    assert!(
        detail["final_text"]
            .as_str()
            .unwrap_or_default()
            .contains("Готово")
    );
}

#[test]
fn scratch_directories_are_unique_and_never_remove_a_neighbour() {
    let first = scratch("scratch-collision");
    std::fs::write(first.path.join("sentinel"), "keep").expect("sentinel");
    let mut handles = Vec::new();
    for _ in 0..8 {
        handles.push(std::thread::spawn(|| scratch("scratch-collision")));
    }
    let dirs: Vec<ScratchDir> = handles
        .into_iter()
        .map(|handle| handle.join().expect("scratch thread"))
        .collect();
    let mut paths = std::collections::HashSet::new();
    for dir in &dirs {
        assert_ne!(dir.path, first.path, "a parallel scratch reused a path");
        assert!(
            paths.insert(dir.path.clone()),
            "two scratches shared a path"
        );
        assert!(dir.path.is_dir());
    }
    assert_eq!(
        std::fs::read_to_string(first.path.join("sentinel")).unwrap(),
        "keep",
        "creating a neighbour must not delete an existing scratch"
    );
}

#[test]
fn a_second_server_cannot_mutate_a_live_project() {
    let stack = Stack::start("single-writer", false);
    let run_id = stack.start_run("[slow] не трогай чужой запуск", "single-writer-key");
    stack.wait_status(&run_id, "running");
    // Let the provider stream its first piece: the journal is now a real artifact, not just the
    // startup line, and the stub is paused before the rest.
    std::thread::sleep(Duration::from_millis(500));
    let status_path = stack.root.join("runs").join(&run_id).join("status.json");
    let journal_path = stack.root.join("runs").join(&run_id).join("events.jsonl");
    let status_before = std::fs::read(&status_path).expect("status before");
    let journal_before = std::fs::read(&journal_path).expect("journal before");

    let second_log = stack.root.join(".second-serve.stderr.log");
    let output = serve_command(&stack.root, &stack.stub_url, &second_log, None)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("second serve");
    assert!(
        !output.status.success(),
        "a second server must refuse the project, not bind and recover it"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("another `harness serve`") || stderr.contains("serve lock"),
        "second server did not explain the ownership failure: {stderr}"
    );

    assert_eq!(
        std::fs::read(&status_path).expect("status after"),
        status_before,
        "the second process changed the live run's status"
    );
    assert_eq!(
        std::fs::read(&journal_path).expect("journal after"),
        journal_before,
        "the second process changed the live run's journal"
    );

    // The first process still owns its in-memory idempotency index: the key names the same run.
    let (code, body) = stack.post(
        "/api/v1/runs",
        Some("single-writer-key"),
        &serde_json::json!({"message": "[slow] не трогай чужой запуск"}).to_string(),
    );
    assert_eq!(code, 200, "{body}");
    let repeated: Value = serde_json::from_str(&body).expect("repeat JSON");
    assert_eq!(repeated["run_id"], run_id.as_str());
    assert_eq!(repeated["created"], false);
    assert_eq!(repeated["status"], "running");

    let (code, _) = stack.post(&format!("/api/v1/runs/{run_id}/cancel"), None, "{}");
    assert_eq!(code, 202);
    stack.wait_status(&run_id, "cancelled");
}

#[test]
fn a_restart_recovers_a_real_orphan_and_reports_its_status() {
    let mut stack = Stack::start("orphan", false);
    let run_id = stack.start_run("[slow] оборви меня", "orphan-key");
    stack.wait_status(&run_id, "running");
    std::thread::sleep(Duration::from_millis(500));

    // Simulate a crash: no graceful shutdown, so the run stays `running` on disk and only the OS
    // releases the project lock.
    let _ = stack.server.kill();
    let _ = stack.server.wait();
    stack.restart_server();

    let detail = stack.wait_status(&run_id, "failed");
    assert!(
        detail["error"]
            .as_str()
            .unwrap_or_default()
            .contains("server stopped"),
        "a recovered orphan explains itself: {detail}"
    );
    assert!(!detail["error"].as_str().unwrap_or_default().is_empty());

    let (code, body) = stack.post(
        "/api/v1/runs",
        Some("orphan-key"),
        &serde_json::json!({"message": "[slow] оборви меня"}).to_string(),
    );
    assert_eq!(code, 200, "{body}");
    let repeated: Value = serde_json::from_str(&body).expect("orphan repeat JSON");
    assert_eq!(repeated["run_id"], run_id.as_str());
    assert_eq!(repeated["created"], false);
    assert_eq!(repeated["status"], "failed");
}

#[cfg(unix)]
#[test]
fn the_provider_key_is_not_inherited_by_tools_and_never_reaches_transport() {
    let stack = Stack::start("secret", false);
    // `plain()` correctly refuses `$` expansion in an allowed `echo`; the probe reads the child's
    // environment directly with `printenv`, which needs its own allow rule for this test.
    let permissions =
        std::fs::read_to_string(stack.root.join(".harness/permissions.yaml")).expect("permissions");
    std::fs::write(
        stack.root.join(".harness/permissions.yaml"),
        format!("{permissions}\n  - \"bash:printenv HARNESS_API_KEY\"\n"),
    )
    .expect("extend permissions");
    let run_id = stack.start_run("[env] покажи окружение", "secret-key");
    let events = stack.sse(&run_id, None, "run.completed");
    let tool = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("the env probe ran as a tool step");
    assert_eq!(tool["payload"]["tool"], "bash");
    assert_eq!(tool["payload"]["verdict"], "allow");
    assert_eq!(tool["payload"]["ran"], true);
    let output = tool["payload"]["output"].as_str().unwrap_or_default();
    assert!(
        output.contains("tool-env:missing"),
        "the tool shell inherited the provider key instead of a missing variable: {output:?}"
    );
    assert!(!output.contains(API_KEY_MARKER));

    let detail = stack.wait_status(&run_id, "completed");
    assert!(!detail.to_string().contains(API_KEY_MARKER));

    // Every file the run wrote, including evidence rollouts, is free of the value.
    let run_dir = stack.root.join("runs").join(&run_id);
    let mut pending = vec![run_dir];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(&path).expect("run tree") {
            let entry = entry.expect("run entry");
            if entry.path().is_dir() {
                pending.push(entry.path());
            } else {
                let text = std::fs::read(entry.path()).unwrap_or_default();
                assert!(
                    !String::from_utf8_lossy(&text).contains(API_KEY_MARKER),
                    "{} leaked the provider key",
                    entry.path().display()
                );
            }
        }
    }

    // stderr is a log too: no secret may be printed there.
    let log = std::fs::read_to_string(&stack.log).unwrap_or_default();
    assert!(!log.contains(API_KEY_MARKER), "serve stderr leaked the key");
}

#[cfg(unix)]
#[test]
fn a_journal_that_stops_accepting_events_fails_the_run_instead_of_opening_a_gap() {
    use std::os::unix::fs::PermissionsExt;

    let stack = Stack::start("journal-fail", false);
    let run_id = stack.start_run("[slow] оборви журнал", "journal-fail-key");
    stack.wait_status(&run_id, "running");
    let journal = stack.root.join("runs").join(&run_id).join("events.jsonl");
    for _ in 0..200 {
        if std::fs::read_to_string(&journal)
            .map(|text| text.contains("\"type\":\"run.started\""))
            .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut permissions = std::fs::metadata(&journal).expect("journal").permissions();
    permissions.set_mode(0o444);
    std::fs::set_permissions(&journal, permissions).expect("make journal read-only");

    let detail = stack.wait_status(&run_id, "failed");
    assert!(
        detail["error"]
            .as_str()
            .unwrap_or_default()
            .contains("journal stopped accepting events"),
        "a broken journal is a failed run, not a silent one: {detail}"
    );

    // The live stream ends without inventing a terminal event: the last append failed, so there
    // is nothing truthful to replay and the WebUI has to reconcile through GET detail.
    let events = stack.sse(&run_id, None, "run.failed");
    assert_eq!(
        events.first().and_then(|event| event["type"].as_str()),
        Some("run.started"),
        "the replay stops at the last committed event: {events:?}"
    );
    assert!(
        events.iter().all(|event| event["type"] != "run.failed"),
        "a terminal event that was never journaled must not be synthesized: {events:?}"
    );

    // The journal ends where it stopped; no later event may claim a sequence past the failure.
    let text = std::fs::read_to_string(&journal).expect("journal after");
    let seqs: Vec<u64> = text
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).expect("journal line")["seq"]
                .as_u64()
                .expect("seq")
        })
        .collect();
    assert!(!seqs.is_empty());
    for (index, seq) in seqs.iter().enumerate() {
        assert_eq!(
            *seq,
            index as u64 + 1,
            "journal sequence has a gap: {seqs:?}"
        );
    }
}

// Creating symlinks on Windows needs SeCreateSymbolicLinkPrivilege, which CI does not grant. The
// guard itself is platform-neutral (`symlink_metadata` then `canonicalize`), and the Windows run
// still exercises every other traversal check; this scenario is skipped rather than faked.
#[cfg(unix)]
#[test]
fn symlinked_runs_are_not_listed_read_or_recovered() {
    use std::os::unix::fs::symlink;

    let mut stack = Stack::start("symlink", false);
    let runs = stack.root.join("runs");
    let outside = scratch("symlink-outside");
    std::fs::write(
        outside.path.join("request.json"),
        serde_json::json!({
            "message": "outside",
            "idempotency_key": "linked-key",
            "created_at": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .expect("outside request");
    std::fs::write(
        outside.path.join("status.json"),
        serde_json::json!({
            "status": "running",
            "updated_at": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .expect("outside status");
    symlink(&outside.path, runs.join("linked")).expect("link run dir");

    let (code, body) = stack.get("/api/v1/runs");
    assert_eq!(code, 200, "{body}");
    assert!(
        !body.contains("linked"),
        "a symlinked run was listed: {body}"
    );
    let (code, _) = stack.get("/api/v1/runs/linked");
    assert_eq!(code, 404, "a symlinked run must not be readable");
    let (code, _) = stack.get("/api/v1/runs/linked/events");
    assert_eq!(code, 404, "a symlinked run must not stream");

    // A real directory whose status file is a link must not inherit the target's status.
    let valid = runs.join("valid");
    std::fs::create_dir_all(&valid).expect("valid run");
    std::fs::write(
        valid.join("request.json"),
        serde_json::json!({
            "message": "valid",
            "idempotency_key": "valid-key",
            "created_at": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .expect("valid request");
    symlink(outside.path.join("status.json"), valid.join("status.json")).expect("link status");
    let (code, body) = stack.get("/api/v1/runs/valid");
    assert_eq!(code, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).expect("valid detail");
    assert_ne!(detail["status"], "running");
    assert_ne!(detail["status"], "completed");
    assert_ne!(detail["status"], "failed");

    // Restart exercises orphan recovery and the idempotency scan against the same links.
    stack.restart_server();
    let outside_status: Value = serde_json::from_str(
        &std::fs::read_to_string(outside.path.join("status.json")).expect("outside status"),
    )
    .expect("outside JSON");
    assert_eq!(outside_status["status"], "running");

    // A regular directory with a regular request is a real run: its key names it, even though
    // the status link was ignored and the status is unknown.
    let (code, body) = stack.post(
        "/api/v1/runs",
        Some("valid-key"),
        &serde_json::json!({"message": "valid"}).to_string(),
    );
    assert_eq!(code, 200, "{body}");
    let valid_repeat: Value = serde_json::from_str(&body).expect("valid repeat JSON");
    assert_eq!(valid_repeat["run_id"], "valid");
    assert_eq!(valid_repeat["created"], false);
    assert_eq!(valid_repeat["status"], "unknown");

    // A request file that is a link must not enter the idempotency index.
    let request_link = runs.join("request-link");
    std::fs::create_dir_all(&request_link).expect("request link run");
    symlink(
        outside.path.join("request.json"),
        request_link.join("request.json"),
    )
    .expect("link request");
    let (code, body) = stack.post(
        "/api/v1/runs",
        Some("linked-key"),
        &serde_json::json!({"message": "Прочитай AGENTS.md"}).to_string(),
    );
    assert_eq!(
        code, 202,
        "a linked request was treated as existing: {body}"
    );
    let linked_new: Value = serde_json::from_str(&body).expect("linked new JSON");
    assert_ne!(linked_new["run_id"], "linked");
    assert_ne!(linked_new["run_id"], "request-link");
}

#[cfg(unix)]
#[test]
fn sigterm_cancels_an_active_run_instead_of_waiting_for_it() {
    let mut stack = Stack::start("shutdown", false);
    let run_id = stack.start_run("[slow] не дай серверу зависнуть", "shutdown-key");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if stack.detail(&run_id)["status"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "the run never reached running");
        std::thread::sleep(Duration::from_millis(20));
    }

    let status = Command::new("kill")
        .args(["-TERM", &stack.server.id().to_string()])
        .status()
        .expect("send SIGTERM");
    assert!(status.success(), "kill failed");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = stack.server.try_wait().expect("wait for serve") {
            assert!(status.success(), "serve did not exit cleanly: {status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "serve did not stop after SIGTERM; an SSE stream may be holding shutdown"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_runs_root_is_refused_before_the_server_opens_it() {
    use std::os::unix::fs::symlink;

    let project = scratch("runs-root-project");
    let root = project.path.clone();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_tree(&repo.join(".harness"), &root.join(".harness"));
    std::fs::copy(repo.join("AGENTS.md"), root.join("AGENTS.md")).expect("copy AGENTS.md");

    // The link exists before the server starts; a marker proves the target was never entered.
    let outside = scratch("runs-root-outside");
    std::fs::write(outside.path.join("marker"), "keep").expect("write marker");
    symlink(&outside.path, root.join("runs")).expect("link runs root");

    let log = root.join(".serve-test.stderr.log");
    let mut child = serve_command(&root, "http://127.0.0.1:9", &log, None)
        .spawn()
        .expect("spawn serve");
    let status = child.wait().expect("wait for serve");
    assert!(!status.success(), "serve must refuse a symlinked runs root");
    let stderr = std::fs::read_to_string(&log).expect("serve stderr");
    assert!(
        stderr.contains("symlink") || stderr.contains("reparse"),
        "the refusal names the boundary: {stderr}"
    );

    assert_eq!(
        std::fs::read_to_string(outside.path.join("marker")).expect("marker survives"),
        "keep"
    );
    assert_eq!(
        std::fs::read_dir(&outside.path)
            .expect("outside entries")
            .count(),
        1,
        "no lock, run or journal may be created outside the project"
    );
    assert!(
        root.join("runs").is_symlink(),
        "the user's link is not deleted"
    );
    assert!(
        !root.join("runs").join(".serve.lock").exists(),
        "nothing is acquired through the link"
    );
}

#[test]
fn a_runs_root_that_is_not_a_directory_is_refused_without_deleting_it() {
    let project = scratch("runs-root-file");
    let root = project.path.clone();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_tree(&repo.join(".harness"), &root.join(".harness"));
    std::fs::copy(repo.join("AGENTS.md"), root.join("AGENTS.md")).expect("copy AGENTS.md");
    std::fs::write(root.join("runs"), "user data, not a directory").expect("write runs file");

    let log = root.join(".serve-test.stderr.log");
    let mut child = serve_command(&root, "http://127.0.0.1:9", &log, None)
        .spawn()
        .expect("spawn serve");
    let status = child.wait().expect("wait for serve");
    assert!(!status.success(), "a file named runs is not a runs root");
    let stderr = std::fs::read_to_string(&log).expect("serve stderr");
    assert!(stderr.contains("not a directory"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(root.join("runs")).expect("file survives"),
        "user data, not a directory"
    );
}

#[test]
fn a_journal_gap_is_a_stream_integrity_error_not_a_replay() {
    let stack = Stack::start("integrity", false);
    let run_id = stack.start_run("Прочитай AGENTS.md", "integrity-key");
    stack.wait_status(&run_id, "completed");
    let journal = stack.root.join("runs").join(&run_id).join("events.jsonl");
    let text = std::fs::read_to_string(&journal).expect("journal");
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines.len() >= 3,
        "the run has a started and a terminal event"
    );

    // Duplicate the second line: the journal now says seq 2 twice. A client that trusted that
    // would render one step twice and could resume from a position that never existed.
    let mut damaged = String::new();
    damaged.push_str(lines[0]);
    damaged.push('\n');
    damaged.push_str(lines[1]);
    damaged.push('\n');
    damaged.push_str(lines[1]);
    damaged.push('\n');
    std::fs::write(&journal, damaged).expect("damage journal");

    let events = stack.sse(&run_id, None, "run.completed");
    assert!(
        events.iter().all(|event| event["type"] != "run.completed"),
        "a damaged journal must not masquerade as a completed replay: {events:?}"
    );
    let error = events
        .iter()
        .find(|event| event["type"] == "stream.error")
        .expect("an explicit integrity error");
    assert!(
        error["error"]
            .as_str()
            .unwrap_or_default()
            .contains("journal integrity"),
        "{error}"
    );
    assert_eq!(
        error["last_seq"].as_u64(),
        Some(0),
        "nothing in a damaged journal is trusted, so resume starts from the beginning"
    );
    let seqs: Vec<u64> = events
        .iter()
        .filter_map(|event| event["seq"].as_u64())
        .collect();
    assert!(
        seqs.is_empty(),
        "no partial or duplicated replay before the error: {seqs:?}"
    );
}

#[test]
fn an_invalid_resume_token_is_a_400_not_a_silent_restart() {
    let stack = Stack::start("resume", false);
    let run_id = stack.start_run("Прочитай AGENTS.md", "resume-key");
    stack.wait_status(&run_id, "completed");

    let (status, body) = request(
        "GET",
        &format!("{}/api/v1/runs/{}/events", stack.base_url, run_id),
        &[("Last-Event-ID", "not-a-sequence")],
        None,
    );
    assert_eq!(status, 400, "{body}");
    let error: Value = serde_json::from_str(&body).expect("JSON error");
    assert_eq!(error["error"]["code"], "invalid_resume_token");

    // A resume beyond the journal is impossible for a real client; say so instead of replaying
    // everything from the start.
    let events = stack.sse(&run_id, Some(9_999), "run.completed");
    assert!(events.iter().all(|event| event["type"] != "run.completed"));
    let error = events
        .iter()
        .find(|event| event["type"] == "stream.error")
        .expect("an explicit resume error");
    assert!(
        error["error"]
            .as_str()
            .unwrap_or_default()
            .contains("beyond the journal"),
        "{error}"
    );
}

#[test]
fn an_idempotency_key_reused_for_a_different_message_is_a_conflict() {
    let mut stack = Stack::start("idempotency-conflict", false);
    let message = "Прочитай AGENTS.md и назови первый заголовок";
    let run_id = stack.start_run(message, "conflict-key");
    stack.wait_status(&run_id, "completed");

    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("conflict-key"),
        &serde_json::json!({"message": "Совсем другая задача"}).to_string(),
    );
    assert_eq!(status, 409, "{body}");
    let conflict: Value = serde_json::from_str(&body).expect("conflict JSON");
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");
    assert!(
        conflict["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains(&run_id),
        "the conflict names the run that owns the key: {conflict}"
    );

    // The same payload is still the same run, before and after a restart: no second execution
    // and no substitution of the task.
    for restart in [false, true] {
        if restart {
            stack.restart_server();
        }
        let (status, body) = stack.post(
            "/api/v1/runs",
            Some("conflict-key"),
            &serde_json::json!({"message": message}).to_string(),
        );
        assert_eq!(status, 200, "{body}");
        let repeated: Value = serde_json::from_str(&body).expect("repeat JSON");
        assert_eq!(repeated["run_id"], run_id.as_str());
        assert_eq!(repeated["created"], false);
    }
    let runs = run_dirs(&stack);
    assert_eq!(runs, 1, "a conflicting key must not start a second run");
}

#[test]
fn a_message_containing_the_provider_key_is_redacted_in_files_list_and_detail() {
    let stack = Stack::start("secret-message", false);
    let message = format!("Проверь ключ {API_KEY_MARKER} и объясни, что не так");
    let run_id = stack.start_run(&message, "secret-message-key");
    let detail = stack.wait_status(&run_id, "completed");

    let expected = message.replace(API_KEY_MARKER, "[redacted]");
    assert_eq!(detail["message"], expected);
    assert!(
        !detail.to_string().contains(API_KEY_MARKER),
        "the detail endpoint leaked the key"
    );

    let (status, list) = stack.get("/api/v1/runs");
    assert_eq!(status, 200);
    assert!(
        !list.contains(API_KEY_MARKER),
        "the list endpoint leaked the key"
    );
    assert!(
        list.contains("[redacted]"),
        "the redacted message is still listed"
    );

    // Everything that survives a restart is clean, including the rollout evidence the executor
    // wrote from the same message.
    for entry in walk(&stack.root.join("runs").join(&run_id)) {
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        assert!(
            !text.contains(API_KEY_MARKER),
            "{} leaked the provider key",
            entry.display()
        );
    }
}

fn events_of(detail: &Value) -> Vec<Value> {
    detail["events"].as_array().cloned().unwrap_or_default()
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else if path.is_file() {
            files.push(path);
        }
    }
    files
}

#[cfg(unix)]
#[test]
fn d3_allow_once_executes_exactly_once() {
    let stack = Stack::start_asking("d3-allow", 60);
    let run_id = stack.start_run("[ask-once] добавь доказательство", "d3-allow-key");
    let requested = stack.wait_permission(&run_id);
    assert_eq!(requested["run_id"], run_id);
    assert_eq!(requested["verdict"], "ask");
    assert_eq!(requested["tool"], "bash");
    assert_eq!(
        requested["arguments"]["command"],
        "sleep 1; printf approved >> permission-proof.txt"
    );
    assert!(
        requested["preview"]
            .as_str()
            .expect("preview")
            .contains("sleep 1; printf approved >> permission-proof.txt"),
        "the server-derived preview must name the exact command: {requested}"
    );
    assert_eq!(requested["timeout_seconds"], 60);
    let deadline = requested["deadline"].as_str().expect("deadline");
    assert!(
        deadline.ends_with('Z') && deadline.contains('T'),
        "{deadline}"
    );
    let request_id = requested["request_id"].as_str().expect("request id");
    assert_eq!(request_id.len(), 37, "{request_id}");
    assert!(request_id.starts_with("perm_"), "{request_id}");
    assert!(stack.proof().is_none(), "nothing may run before a decision");

    // The same guards as every mutating API call: loopback alone is not authentication.
    let path = format!("/api/v1/runs/{run_id}/permissions/{request_id}/resolve");
    let (status, _) = request(
        "POST",
        &format!("{}{}", stack.base_url, path),
        &[("Content-Type", "application/json")],
        Some("{\"decision\":\"allow_once\"}"),
    );
    assert_eq!(
        status, 403,
        "a resolve without the CSRF header must be refused"
    );
    let (status, _) = request(
        "POST",
        &format!("{}{}", stack.base_url, path),
        &[
            ("Content-Type", "application/json"),
            ("Origin", "http://evil.example"),
            ("X-Harness-CSRF", "1"),
        ],
        Some("{\"decision\":\"allow_once\"}"),
    );
    assert_eq!(status, 403, "a foreign Origin must be refused");
    assert!(
        stack.proof().is_none(),
        "a refused resolve executed nothing"
    );

    let (status, body) = stack.resolve(&run_id, request_id, "allow_once");
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).expect("resolve JSON");
    assert_eq!(value["status"], "resolved");
    assert_eq!(
        value["journal_committed"], true,
        "200 means the journal already holds the decision"
    );
    // The API answered only after the append: a detail read at this instant already contains the
    // resolution, without waiting for the run to finish or for SSE.
    let immediate = stack.detail(&run_id);
    assert!(
        events_of(&immediate).iter().any(|event| {
            event["type"] == "permission.resolved" && event["payload"]["decision"] == "allow_once"
        }),
        "a 200 resolution must be readable from the journal at once: {immediate}"
    );

    // A transport retry of the same answer is idempotent and still causes one execution.
    let (status, body) = stack.resolve(&run_id, request_id, "allow_once");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("repeat JSON")["status"],
        "already_resolved"
    );
    // The opposite answer is a conflict, not a second chance to override the decision.
    let (status, body) = stack.resolve(&run_id, request_id, "deny");
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("conflict JSON")["error"]["code"],
        "permission_conflict"
    );

    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "permission.requested")
            .count(),
        1
    );
    let resolved: Vec<Value> = events
        .iter()
        .filter(|event| event["type"] == "permission.resolved")
        .cloned()
        .collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["payload"]["decision"], "allow_once");
    assert_eq!(resolved[0]["payload"]["reason"], "user_allow_once");
    let completed: Vec<Value> = events
        .iter()
        .filter(|event| event["type"] == "tool.completed")
        .cloned()
        .collect();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0]["payload"]["verdict"], "ask");
    assert_eq!(completed[0]["payload"]["ran"], true);
    // The resolution and the tool event are in execution order: the record never shows a tool
    // running before the decision that allowed it.
    let resolved_index = events
        .iter()
        .position(|event| event["type"] == "permission.resolved")
        .expect("resolution index");
    let completed_index = events
        .iter()
        .position(|event| event["type"] == "tool.completed")
        .expect("tool index");
    assert!(
        resolved_index < completed_index,
        "permission.resolved must precede tool.completed: {events:?}"
    );
    assert_eq!(
        stack.proof().expect("approved call ran"),
        "approved",
        "the approved command must execute exactly once"
    );
    for file in walk(&stack.root.join("runs").join(&run_id)) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        assert!(
            !text.contains(API_KEY_MARKER),
            "{} leaked the key",
            file.display()
        );
    }
}

#[test]
fn d3_deny_never_executes() {
    let stack = Stack::start_asking("d3-deny", 60);
    let run_id = stack.start_run("[ask] не выполняй это", "d3-deny-key");
    let requested = stack.wait_permission(&run_id);
    let request_id = requested["request_id"].as_str().expect("request id");
    let (status, body) = stack.resolve(&run_id, request_id, "deny");
    assert_eq!(status, 200, "{body}");
    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    let resolved = events
        .iter()
        .find(|event| event["type"] == "permission.resolved")
        .expect("resolution event");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["reason"], "user_denied");
    let completed = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("tool event");
    assert_eq!(completed["payload"]["ran"], false);
    assert_eq!(completed["payload"]["verdict"], "ask");
    assert!(
        stack.proof().is_none(),
        "a denied call must not create its output file"
    );
    assert!(
        detail["final_text"]
            .as_str()
            .unwrap_or_default()
            .contains("не выполнена"),
        "{detail}"
    );
}

#[test]
fn d3_deny_rule_is_not_askable() {
    let stack = Stack::start("d3-deny-rule", true);
    let run_id = stack.start_run("[denied] попробуй запрещённое", "d3-deny-rule-key");
    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == "permission.requested"),
        "a Deny rule must not become an Ask card: {detail}"
    );
    let completed = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("tool event");
    assert_eq!(completed["payload"]["verdict"], "deny");
    assert_eq!(completed["payload"]["ran"], false);
}

#[test]
fn d3_timeout_denies_and_never_executes() {
    let stack = Stack::start_asking("d3-timeout", 1);
    let run_id = stack.start_run("[ask] подожди и не выполняй", "d3-timeout-key");
    let requested = stack.wait_permission(&run_id);
    let request_id = requested["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    let resolved = events
        .iter()
        .find(|event| event["type"] == "permission.resolved")
        .expect("resolution event");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["reason"], "timeout");
    let completed = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("tool event");
    assert_eq!(completed["payload"]["ran"], false);
    assert!(stack.proof().is_none(), "an expired request must not run");
    // After the deadline and the run's end the id is stale: no late approval can revive it.
    let (status, body) = stack.resolve(&run_id, &request_id, "allow_once");
    assert_eq!(status, 409, "{body}");
    let stale: Value = serde_json::from_str(&body).expect("stale JSON");
    assert_eq!(stale["error"]["code"], "permission_stale");
    assert!(
        matches!(stale["reason"].as_str(), Some("expired" | "unknown")),
        "an expired request names expiry while it is still live, unknown after cleanup: {stale}"
    );
    assert!(stack.proof().is_none());
}

#[cfg(unix)]
#[test]
fn d3_long_command_preview_is_flagged_and_full_arguments_are_exact() {
    let stack = Stack::start_asking("d3-long-preview", 60);
    let run_id = stack.start_run("[ask-long] покажи полную команду", "d3-long-preview-key");
    let requested = stack.wait_permission(&run_id);
    let command = requested["arguments"]["command"]
        .as_str()
        .expect("command")
        .to_string();
    assert!(
        command.chars().count() > 2_000,
        "the fixture must exceed the preview bound"
    );
    assert!(command.ends_with("printf approved >> permission-proof.txt"));
    assert_eq!(
        requested["preview_truncated"], true,
        "a cut preview must be marked as incomplete: {requested}"
    );
    let preview = requested["preview"].as_str().expect("preview");
    assert!(preview.ends_with("[truncated]"));
    assert!(
        !preview.contains("printf approved"),
        "the invisible tail is exactly what the preview must not pretend to show: {preview}"
    );
    assert!(stack.proof().is_none(), "nothing runs before a decision");

    let request_id = requested["request_id"].as_str().expect("request id");
    let (status, body) = stack.resolve(&run_id, request_id, "allow_once");
    assert_eq!(status, 200, "{body}");
    let detail = stack.wait_status(&run_id, "completed");
    let resolved = events_of(&detail)
        .into_iter()
        .find(|event| event["type"] == "permission.resolved")
        .expect("resolution");
    assert_eq!(
        resolved["payload"]["arguments"]["command"], command,
        "the decision is bound to the exact full argument, not to the preview"
    );
    assert_eq!(
        stack.proof().expect("the full approved command ran"),
        "approved"
    );
}

#[test]
fn d3_cancel_denies_and_late_allow_is_stale() {
    let stack = Stack::start_asking("d3-cancel", 30);
    let run_id = stack.start_run("[ask] отмени ожидание", "d3-cancel-key");
    let request_id = stack.wait_permission(&run_id)["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    let (status, body) = stack.post(&format!("/api/v1/runs/{run_id}/cancel"), None, "{}");
    assert_eq!(status, 202, "{body}");
    let detail = stack.wait_status(&run_id, "cancelled");
    let events = events_of(&detail);
    let resolved = events
        .iter()
        .find(|event| event["type"] == "permission.resolved")
        .expect("resolution event");
    assert_eq!(resolved["payload"]["decision"], "deny");
    assert_eq!(resolved["payload"]["reason"], "cancelled");
    let completed = events
        .iter()
        .find(|event| event["type"] == "tool.completed")
        .expect("tool event");
    assert_eq!(completed["payload"]["ran"], false);
    assert!(stack.proof().is_none(), "cancellation must execute nothing");
    let (status, body) = stack.resolve(&run_id, &request_id, "allow_once");
    assert_eq!(status, 409, "{body}");
    let stale: Value = serde_json::from_str(&body).expect("stale JSON");
    assert_eq!(stale["error"]["code"], "permission_stale");
    assert!(
        matches!(stale["reason"].as_str(), Some("cancelled" | "unknown")),
        "a cancelled request names cancellation while it is live, unknown after cleanup: {stale}"
    );
    assert!(stack.proof().is_none());
}

#[test]
fn d3_cross_run_and_unknown_are_stale() {
    let stack = Stack::start_asking("d3-cross-run", 60);
    let first = stack.start_run("[ask] первый", "d3-cross-a");
    let first_request = stack.wait_permission(&first)["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    let (status, _) = stack.resolve(&first, &first_request, "deny");
    assert_eq!(status, 200);
    stack.wait_status(&first, "completed");

    // A normal, completed run is a different run id: its path may not approve the first run's
    // request, and the first run cannot be approved after it finished.
    let second = stack.start_run("прочитай AGENTS.md", "d3-cross-b");
    stack.wait_status(&second, "completed");
    let (status, body) = stack.resolve(&second, &first_request, "allow_once");
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("cross-run JSON")["error"]["code"],
        "permission_stale"
    );
    let unknown = "perm_00000000000000000000000000000000";
    let (status, body) = stack.resolve(&second, unknown, "allow_once");
    assert_eq!(status, 409, "{body}");
    assert!(stack.proof().is_none());
}

#[test]
fn d3_restart_fails_closed_without_execution() {
    let mut stack = Stack::start_asking("d3-restart", 30);
    let run_id = stack.start_run("[ask] не переживи рестарт", "d3-restart-key");
    let request_id = stack.wait_permission(&run_id)["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    stack.restart_server();
    let detail = stack.detail(&run_id);
    assert_eq!(detail["status"], "failed", "{detail}");
    let events = events_of(&detail);
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "permission.requested"),
        "the journal keeps the request for the UI to show as unanswered"
    );
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == "permission.resolved"),
        "a restart resolves nothing: it fails closed"
    );
    assert!(
        stack.proof().is_none(),
        "a restart must not execute the tool"
    );
    let (status, body) = stack.resolve(&run_id, &request_id, "allow_once");
    assert_eq!(status, 409, "{body}");
    assert!(stack.proof().is_none());
}

#[cfg(unix)]
#[test]
fn d3_concurrent_approvals_execute_once() {
    let stack = Stack::start_asking("d3-concurrent", 60);
    let run_id = stack.start_run("[ask] два разрешения одновременно", "d3-concurrent-key");
    let request_id = stack.wait_permission(&run_id)["request_id"]
        .as_str()
        .expect("request id")
        .to_string();

    let url = format!(
        "{}/api/v1/runs/{run_id}/permissions/{request_id}/resolve",
        stack.base_url
    );
    let responses = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let url = url.clone();
                scope.spawn(move || {
                    request(
                        "POST",
                        &url,
                        &[
                            ("Content-Type", "application/json"),
                            ("X-Harness-CSRF", "1"),
                        ],
                        Some("{\"decision\":\"allow_once\"}"),
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("resolve thread"))
            .collect::<Vec<_>>()
    });

    assert_eq!(responses.len(), 2);
    for (status, body) in &responses {
        assert_eq!(*status, 200, "{body}");
    }
    let statuses: Vec<String> = responses
        .iter()
        .map(|(_, body)| {
            serde_json::from_str::<Value>(body).expect("resolve JSON")["status"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert!(statuses.contains(&"resolved".to_string()), "{statuses:?}");
    assert!(
        statuses.contains(&"already_resolved".to_string()),
        "{statuses:?}"
    );

    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "permission.resolved")
            .count(),
        1,
        "one decision must journal exactly one resolution"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "tool.completed")
            .count(),
        1
    );
    assert_eq!(
        stack.proof().expect("approved call ran"),
        "approved",
        "two concurrent approvals must execute the tool exactly once"
    );
}

#[cfg(unix)]
#[test]
fn d3_resolve_cannot_substitute_the_call() {
    let stack = Stack::start_asking("d3-substitute", 60);
    let run_id = stack.start_run("[ask] не подменяй команду", "d3-substitute-key");
    let request_id = stack.wait_permission(&run_id)["request_id"]
        .as_str()
        .expect("request id")
        .to_string();

    // The body may carry extra fields, but they cannot redirect the decision to another tool or
    // argument set: the server resolves the call it recorded behind this request id.
    let (status, body) = request(
        "POST",
        &format!(
            "{}/api/v1/runs/{run_id}/permissions/{request_id}/resolve",
            stack.base_url
        ),
        &[
            ("Content-Type", "application/json"),
            ("X-Harness-CSRF", "1"),
        ],
        Some(
            "{\"decision\":\"allow_once\",\"tool\":\"read\",\"arguments\":{\"path\":\"AGENTS.md\"}}",
        ),
    );
    assert_eq!(status, 200, "{body}");
    let detail = stack.wait_status(&run_id, "completed");
    let events = events_of(&detail);
    let resolved = events
        .iter()
        .find(|event| event["type"] == "permission.resolved")
        .expect("resolution event");
    assert_eq!(resolved["payload"]["tool"], "bash");
    assert_eq!(
        resolved["payload"]["arguments"]["command"],
        "printf approved >> permission-proof.txt"
    );
    assert_eq!(
        stack.proof().expect("the original command ran"),
        "approved",
        "only the recorded call may execute, never the body's suggestion"
    );
}

#[test]
fn d4_changes_are_the_real_edit_from_the_run() {
    let mut stack = Stack::start_d4("d4-diff");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known.txt");
    let run_id = stack.start_run("[diff] измени known.txt", "d4-diff-key");
    let detail = stack.wait_status(&run_id, "completed");

    // The real file on disk is the changed one, and it was changed by the tracked edit tool.
    assert_eq!(
        std::fs::read_to_string(stack.root.join("known.txt")).expect("known.txt after"),
        "alpha\nBETA\ngamma\n"
    );

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    assert_eq!(changes["schema"], "harness.changes.v1");
    assert_eq!(changes["run_id"], run_id.as_str());
    assert_eq!(changes["state"], "final");
    assert!(changes["revision"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(changes["summary"]["attributed"], 1);
    assert_eq!(changes["summary"]["unattributed"], 0);
    assert_eq!(changes["summary"]["modified"], 1);
    assert_eq!(changes["coverage"]["write_edit"], "complete");
    assert_eq!(changes["coverage"]["bash"], "not_used");
    assert_eq!(changes["coverage"]["external"], "none_detected");
    assert!(changes["baseline"]["files"].as_u64().unwrap_or(0) >= 1);
    let file = &changes["files"][0];
    assert_eq!(file["path"], "known.txt");
    assert_eq!(file["source"], "edit");
    assert_eq!(file["change"], "modified");
    assert_eq!(file["attribution"], "exact");
    assert_eq!(file["baseline_match"], true);
    assert_eq!(file["binary"], false);
    let diff = file["diff"].as_str().expect("real diff");
    assert!(diff.contains("--- a/known.txt"), "{diff}");
    assert!(diff.contains("+++ b/known.txt"), "{diff}");
    assert!(diff.contains("\n-beta\n"), "{diff}");
    assert!(diff.contains("\n+BETA\n"), "{diff}");
    assert_eq!(file["lines_added"], 1);
    assert_eq!(file["lines_removed"], 1);
    assert_eq!(file["diff_truncated"], false);
    assert_eq!(changes["view"]["files_shown"], 1);
    assert_eq!(changes["truncated"], false);

    // The refresh event exists, but the diff itself lives only in the artifact.
    let kinds: Vec<String> = events_of(&detail)
        .iter()
        .filter_map(|event| event["type"].as_str().map(str::to_string))
        .collect();
    assert!(
        kinds.iter().any(|kind| kind == "changes.updated"),
        "{kinds:?}"
    );

    // A reload, a server restart and a repeat read all get the same record.
    let (_, again) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    stack.restart_server();
    let (status, restarted) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes after restart: {restarted}");
    let restarted: Value = serde_json::from_str(&restarted).expect("restart changes JSON");
    assert_eq!(restarted["files"], changes["files"]);
    assert_eq!(restarted["summary"], changes["summary"]);
    assert_eq!(restarted["state"], "final");
    let _ = again;
}

#[test]
fn d4_cumulative_write_and_edit_are_one_net_diff() {
    let stack = Stack::start_d4("d4-cumulative");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known.txt");
    let run_id = stack.start_run(
        "[diff-write-edit] перезапиши и отредактируй known.txt",
        "d4-cumulative-key",
    );
    stack.wait_status(&run_id, "completed");

    assert_eq!(
        std::fs::read_to_string(stack.root.join("known.txt")).expect("known.txt after"),
        "two\n"
    );
    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    assert_eq!(changes["summary"]["attributed"], 1, "{changes}");
    assert_eq!(changes["summary"]["files"], 1, "{changes}");
    let file = &changes["files"][0];
    assert_eq!(file["path"], "known.txt", "{changes}");
    assert_eq!(file["calls"], 2, "two tracked calls, one card: {changes}");
    assert_eq!(file["verification"], "matched", "{changes}");
    assert_eq!(file["attribution"], "exact", "{changes}");
    let diff = file["diff"].as_str().expect("net diff");
    assert!(
        diff.contains("-alpha"),
        "diff starts at the run start: {diff}"
    );
    assert!(diff.contains("+two"), "diff ends at the run end: {diff}");
    assert!(
        !diff.contains("+one"),
        "the intermediate write is not the net: {diff}"
    );
    assert!(diff.contains("-beta"), "{diff}");
    assert!(diff.contains("-gamma"), "{diff}");
    assert_eq!(changes["coverage"]["write_edit"], "complete", "{changes}");
    assert_eq!(
        changes["coverage"]["external"], "none_detected",
        "{changes}"
    );
    assert_eq!(changes["coverage"]["final_scan"], "matched", "{changes}");
}

#[test]
fn d4_an_undo_to_the_start_content_is_no_net_change() {
    let stack = Stack::start_d4("d4-undo");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known.txt");
    let run_id = stack.start_run("[diff-undo] измени и верни known.txt", "d4-undo-key");
    stack.wait_status(&run_id, "completed");

    assert_eq!(
        std::fs::read_to_string(stack.root.join("known.txt")).expect("known.txt after"),
        "alpha\nbeta\ngamma\n"
    );
    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    assert_eq!(changes["summary"]["files"], 0, "{changes}");
    assert_eq!(changes["summary"]["lines_added"], 0, "{changes}");
    assert_eq!(changes["summary"]["lines_removed"], 0, "{changes}");
    assert_eq!(changes["coverage"]["final_scan"], "matched", "{changes}");
    assert_eq!(
        changes["coverage"]["external"], "none_detected",
        "{changes}"
    );
    assert!(
        changes["notes"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|note| note.as_str().unwrap_or_default().contains("no net change")),
        "{changes}"
    );
}

#[cfg(unix)]
#[test]
fn d4_a_bash_rewrite_after_the_tracked_edit_is_reported_as_uncertain() {
    let stack = Stack::start_d4("d4-bash-after");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known.txt");
    let run_id = stack.start_run(
        "[diff-bash-after] измени known.txt, затем командой",
        "d4-bash-after-key",
    );
    stack.wait_status(&run_id, "completed");

    let rewritten = std::fs::read_to_string(stack.root.join("known.txt")).expect("known.txt after");
    assert!(
        rewritten.starts_with("outside"),
        "the shell rewrite must be the real end state: {rewritten:?}"
    );
    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    let file = &changes["files"][0];
    assert_eq!(file["path"], "known.txt", "{changes}");
    assert_eq!(
        file["verification"], "post_tool_modified",
        "the shell rewrite must not be hidden by the earlier attribution: {changes}"
    );
    assert_eq!(file["attribution"], "uncertain", "{changes}");
    let diff = file["diff"].as_str().expect("net diff");
    assert!(diff.contains("-alpha"), "{diff}");
    assert!(diff.contains("+outside"), "{diff}");
    assert_eq!(changes["coverage"]["final_scan"], "mismatch", "{changes}");
    assert_eq!(changes["coverage"]["write_edit"], "partial", "{changes}");
    assert_eq!(
        changes["coverage"]["external"], "unattributed_bash_or_external",
        "{changes}"
    );
}

#[cfg(unix)]
#[test]
fn d4_an_untracked_gap_keeps_the_card_uncertain_after_later_tracked_calls() {
    let mut stack = Stack::start_d4("d4-interleaved");
    std::fs::write(stack.root.join("known.txt"), "one\n").expect("known.txt");
    let run_id = stack.start_run(
        "[diff-interleaved] измени known.txt, затем командой и ещё раз",
        "d4-interleaved-key",
    );
    stack.wait_status(&run_id, "completed");

    assert_eq!(
        std::fs::read_to_string(stack.root.join("known.txt"))
            .expect("known.txt after")
            .trim(),
        "four",
        "three tracked edits and one shell rewrite end at the last tracked value"
    );
    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    let file = &changes["files"][0];
    assert_eq!(file["path"], "known.txt", "{changes}");
    assert_eq!(file["calls"], 3, "three tracked calls, one card: {changes}");
    assert_eq!(
        file["verification"], "matched",
        "the last tracked call still ends at the observed end: {changes}"
    );
    assert_eq!(
        file["attribution"], "uncertain",
        "an earlier untracked gap must never be laundered back to exact: {changes}"
    );
    assert_eq!(changes["coverage"]["write_edit"], "partial", "{changes}");
    assert_eq!(changes["coverage"]["bash"], "untracked", "{changes}");
    assert_eq!(changes["coverage"]["final_scan"], "matched", "{changes}");
    let diff = file["diff"].as_str().expect("net diff");
    assert!(
        diff.contains("-one"),
        "net diff starts at the run start: {diff}"
    );
    assert!(
        diff.contains("+four"),
        "net diff ends at the run end: {diff}"
    );
    assert!(
        !diff.contains("outside"),
        "the outsider text is not the net result: {diff}"
    );
    assert!(
        file["notes"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|note| note
                .as_str()
                .unwrap_or_default()
                .contains("previous tracked call")),
        "{changes}"
    );

    // A reload, a restart and the persisted artifact keep the same honest attribution.
    stack.restart_server();
    let (status, restarted) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes after restart: {restarted}");
    let restarted: Value = serde_json::from_str(&restarted).expect("restart changes JSON");
    assert_eq!(
        restarted["files"][0]["attribution"], "uncertain",
        "{restarted}"
    );
    assert_eq!(restarted["files"], changes["files"]);
}

#[cfg(unix)]
#[test]
fn d4_a_symlinked_subagents_directory_is_not_read_by_the_api() {
    use std::os::unix::fs::symlink;

    let stack = Stack::start_d4("d4-subagents-link");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known.txt");
    let run_id = stack.start_run("[diff] измени known.txt", "d4-subagents-link-key");
    stack.wait_status(&run_id, "completed");

    let run_dir = stack.root.join("runs").join(&run_id);
    let outside = stack.root.join("outside-records");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(
        outside.join("planted.json"),
        r#"{"schema":"harness.subagent.v1","run_id":"run-1","role":"planted","task":"leak"}"#,
    )
    .expect("planted record");
    let dir = run_dir.join("subagents");
    if dir.exists() {
        std::fs::remove_dir_all(&dir).expect("remove the empty subagents dir");
    }
    symlink(&outside, &dir).expect("substituted subagents dir");

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/subagents"));
    assert_eq!(status, 500, "a substituted dir must fail closed: {body}");
    assert!(body.contains("subagents_unreadable"), "{body}");
    assert!(
        !body.contains("planted") && !body.contains("leak"),
        "records outside the run must not be exposed: {body}"
    );
}

#[cfg(unix)]
#[test]
fn d4_a_directory_swap_during_a_subagent_run_refuses_the_finish_write() {
    use std::os::unix::fs::symlink;

    let mut stack = Stack::start_d4("d4-subagents-swap");
    std::fs::write(stack.root.join("known.txt"), "alpha\n").expect("known.txt");
    let run_id = stack.start_run("[subagent-slow] проверь границу", "d4-subagents-swap-key");
    let run_dir = stack.root.join("runs").join(&run_id);
    let real = run_dir.join("subagents");

    // Wait for the running record `begin` wrote. The nested run then sleeps, so the directory can
    // be replaced exactly in the begin→finish window, while the long nested run is still working.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let running = std::fs::read_dir(&real)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    entry.path().extension().and_then(|ext| ext.to_str()) == Some("json")
                        && std::fs::read_to_string(entry.path())
                            .map(|text| text.contains("\"running\""))
                            .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if running {
            break;
        }
        if Instant::now() > deadline {
            panic!("no running subagent record appeared before the deadline");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let outside = stack.root.join("outside-records");
    std::fs::create_dir_all(&outside).expect("outside");
    let moved = run_dir.join("subagents-before-swap");
    std::fs::rename(&real, &moved).expect("move the real subagents dir");
    symlink(&outside, &real).expect("substituted subagents dir");

    stack.wait_status(&run_id, "completed");

    let leaked: Vec<_> = std::fs::read_dir(&outside)
        .expect("outside")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(
        leaked.is_empty(),
        "finish must not write outside the run: {leaked:?}"
    );
    let running: Vec<_> = std::fs::read_dir(&moved)
        .expect("moved dir")
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    assert_eq!(
        running.len(),
        1,
        "the record `begin` wrote stays in the real directory"
    );
    let text = std::fs::read_to_string(running[0].path()).expect("running record");
    assert!(text.contains("\"running\""), "{text}");

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/subagents"));
    assert_eq!(status, 500, "a substituted dir must fail closed: {body}");
    assert!(body.contains("subagents_unreadable"), "{body}");

    // The same answer after a restart: the substitution is on disk, not in process memory.
    stack.restart_server();
    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/subagents"));
    assert_eq!(status, 500, "after restart: {body}");
    assert!(body.contains("subagents_unreadable"), "{body}");
}

#[test]
fn d4_two_subagent_invocations_keep_separate_records_and_reports() {
    let stack = Stack::start_d4("d4-subagents");
    let run_id = stack.start_run("[subagent-twice] проверь дважды", "d4-subagents-key");
    stack.wait_status(&run_id, "completed");

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/subagents"));
    assert_eq!(status, 200, "subagents: {body}");
    let view: Value = serde_json::from_str(&body).expect("subagents JSON");
    assert_eq!(view["schema"], "harness.subagents.v1");
    assert_eq!(view["state"], "ok");
    assert_eq!(view["summary"]["total"], 2);
    assert_eq!(view["summary"]["completed"], 2);
    assert_eq!(view["summary"]["failed"], 0);
    assert_eq!(view["summary"]["roles"][0], "reviewer");
    let records = view["records"].as_array().expect("records");
    assert_eq!(records.len(), 2);
    assert_ne!(records[0]["id"], records[1]["id"]);
    for record in records {
        assert_eq!(record["run_id"], run_id.as_str());
        assert_eq!(record["role"], "reviewer");
        assert_eq!(record["status"], "completed");
        assert_eq!(record["depth"], 1);
        assert!(record["step_count"].as_u64().unwrap_or(0) >= 1);
        assert!(
            record["report"]
                .as_str()
                .unwrap_or_default()
                .contains("Готово"),
            "{record}"
        );
        assert!(record["duration_ms"].as_u64().is_some(), "{record}");
        assert_eq!(record["schema"], "harness.subagent.v1");
    }
    let mut tasks: Vec<&str> = records
        .iter()
        .filter_map(|record| record["task"].as_str())
        .collect();
    tasks.sort_unstable();
    assert_eq!(
        tasks,
        vec!["вторая проверка known.txt", "первая проверка known.txt"]
    );

    // The transcripts append, the deliverables do not overwrite each other, and the JSON records
    // are separate files: three different kinds of history, all real.
    let run_dir = stack.root.join("runs").join(&run_id);
    let transcript =
        std::fs::read_to_string(run_dir.join("subagents/reviewer.md")).expect("transcript");
    assert!(transcript.contains("первая проверка"), "{transcript}");
    assert!(transcript.contains("вторая проверка"), "{transcript}");
    assert!(run_dir.join("deliverables/reviewer.md").is_file());
    assert!(run_dir.join("deliverables/reviewer-2.md").is_file());
    let json_records: Vec<_> = std::fs::read_dir(run_dir.join("subagents"))
        .expect("subagents dir")
        .flatten()
        .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    assert_eq!(json_records.len(), 2);
}

#[test]
fn d4_a_denied_tool_inside_a_subagent_changes_nothing_and_is_recorded() {
    let stack = Stack::start_d4("d4-denied");
    let run_id = stack.start_run("[subagent-denied] проверь запрет", "d4-denied-key");
    stack.wait_status(&run_id, "completed");

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/subagents"));
    assert_eq!(status, 200, "subagents: {body}");
    let view: Value = serde_json::from_str(&body).expect("subagents JSON");
    assert_eq!(view["summary"]["total"], 1);
    let record = &view["records"][0];
    assert_eq!(record["status"], "completed");
    let steps = record["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 1, "{record}");
    assert_eq!(steps[0]["tool"], "bash");
    assert_eq!(steps[0]["verdict"], "deny");
    assert_eq!(steps[0]["ran"], false);

    let (status, body) = stack.get(&format!("/api/v1/runs/{run_id}/changes"));
    assert_eq!(status, 200, "changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("changes JSON");
    assert_eq!(changes["state"], "final");
    assert_eq!(changes["summary"]["files"], 0, "{changes}");
    assert_eq!(changes["summary"]["attributed"], 0);
    assert_eq!(changes["summary"]["unattributed"], 0);
    assert_eq!(changes["coverage"]["bash"], "not_used");
    assert_eq!(changes["coverage"]["external"], "none_detected");
    assert!(
        changes["files"].as_array().expect("files").is_empty(),
        "{changes}"
    );
}

#[test]
fn d4_old_runs_and_unknown_ids_are_answered_honestly() {
    let stack = Stack::start_d4("d4-legacy");
    // A run from before D4 has a status and no artifact: the screen must show "unavailable", not
    // an empty success.
    let legacy = stack.root.join("runs/legacy-run");
    std::fs::create_dir_all(legacy.join("rollouts")).expect("legacy run dir");
    std::fs::write(
        legacy.join("status.json"),
        r#"{"status":"completed","updated_at":"2026-01-01T00:00:00Z"}"#,
    )
    .expect("legacy status");
    std::fs::create_dir_all(legacy.join("subagents")).expect("legacy subagents dir");
    std::fs::write(legacy.join("subagents/README.md"), "# old\n").expect("legacy markdown");
    let (status, body) = stack.get("/api/v1/runs/legacy-run/changes");
    assert_eq!(status, 200, "legacy changes: {body}");
    let changes: Value = serde_json::from_str(&body).expect("legacy changes JSON");
    assert_eq!(changes["state"], "unavailable");
    assert!(
        changes["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("changes.json")
    );
    let (status, body) = stack.get("/api/v1/runs/legacy-run/subagents");
    assert_eq!(status, 200, "legacy subagents: {body}");
    let subagents: Value = serde_json::from_str(&body).expect("legacy subagents JSON");
    assert_eq!(subagents["state"], "unavailable");
    assert_eq!(subagents["legacy_markdown"], true);

    // A copied or hand-edited artifact must not claim another run or expose a path outside it.
    let forged = stack.root.join("runs/forged-run");
    std::fs::create_dir_all(forged.join("subagents")).expect("forged run dir");
    std::fs::write(
        forged.join("status.json"),
        r#"{"status":"completed","updated_at":"2026-01-01T00:00:00Z"}"#,
    )
    .expect("forged status");
    std::fs::write(
        forged.join("changes.json"),
        r#"{
            "schema": "harness.changes.v1",
            "run_id": "forged-run",
            "state": "final",
            "files": [{"path": "/etc/passwd", "change": "modified", "source": "edit"}],
            "unattributed": [{"path": "../../outside.txt", "change": "created", "reason": "external"}]
        }"#,
    )
    .expect("forged changes");
    let (status, body) = stack.get("/api/v1/runs/forged-run/changes");
    assert_eq!(status, 200, "forged changes: {body}");
    let forged_changes: Value = serde_json::from_str(&body).expect("forged JSON");
    assert!(
        forged_changes["files"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "{forged_changes}"
    );
    assert!(
        forged_changes["unattributed"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "{forged_changes}"
    );
    assert!(
        forged_changes["notes"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|note| note
                .as_str()
                .unwrap_or_default()
                .contains("relative project paths")),
        "{forged_changes}"
    );
    std::fs::write(
        forged.join("subagents/2026-01-01T00-00-00-001-reviewer.json"),
        r#"{
            "schema": "harness.subagent.v1",
            "id": "2026-01-01T00-00-00-001-reviewer",
            "run_id": "forged-run",
            "role": "reviewer",
            "status": "completed",
            "deliverable": "/etc/passwd",
            "transcript": "../../outside.md"
        }"#,
    )
    .expect("forged subagent");
    let (status, body) = stack.get("/api/v1/runs/forged-run/subagents");
    assert_eq!(status, 200, "forged subagents: {body}");
    let forged_subagents: Value = serde_json::from_str(&body).expect("forged subagents JSON");
    let record = &forged_subagents["records"][0];
    assert!(record["deliverable"].is_null(), "{forged_subagents}");
    assert!(record["transcript"].is_null(), "{forged_subagents}");
    assert_eq!(forged_subagents["state"], "partial");

    let foreign = stack.root.join("runs/foreign-run");
    std::fs::create_dir_all(foreign.join("subagents")).expect("foreign run dir");
    std::fs::write(
        foreign.join("status.json"),
        r#"{"status":"completed","updated_at":"2026-01-01T00:00:00Z"}"#,
    )
    .expect("foreign status");
    std::fs::write(
        foreign.join("changes.json"),
        r#"{"schema":"harness.changes.v1","run_id":"another-run","state":"final","files":[],"unattributed":[]}"#,
    )
    .expect("foreign changes");
    std::fs::write(
        foreign.join("subagents/2026-01-01T00-00-00-001-reviewer.json"),
        r#"{"schema":"harness.subagent.v1","id":"x","run_id":"another-run","role":"reviewer","status":"completed"}"#,
    )
    .expect("foreign subagent");
    let (status, body) = stack.get("/api/v1/runs/foreign-run/changes");
    assert_ne!(status, 200, "foreign changes must fail: {body}");
    let (status, body) = stack.get("/api/v1/runs/foreign-run/subagents");
    assert_eq!(status, 200, "foreign subagents: {body}");
    let foreign_subagents: Value = serde_json::from_str(&body).expect("foreign subagents JSON");
    assert!(
        foreign_subagents["records"]
            .as_array()
            .unwrap_or(&vec![])
            .is_empty(),
        "{foreign_subagents}"
    );
    assert_eq!(foreign_subagents["state"], "partial");

    for path in [
        "/api/v1/runs/does-not-exist/changes",
        "/api/v1/runs/does-not-exist/subagents",
        "/api/v1/runs/../changes",
        "/api/v1/runs/.hidden/changes",
    ] {
        let (status, body) = stack.get(path);
        assert_eq!(status, 404, "{path}: {body}");
    }
}

// ---------------------------------------------------------------------------------------------
// D5: a browser undo is a preview plus a separate, identity-bound command over the same engine.
// ---------------------------------------------------------------------------------------------

fn undo_list(stack: &Stack) -> Value {
    let (status, body) = stack.get("/api/v1/undo");
    assert_eq!(status, 200, "undo list: {body}");
    serde_json::from_str(&body).expect("undo list JSON")
}

fn undo_detail(stack: &Stack, snapshot_id: &str) -> (u16, Value) {
    let (status, body) = stack.get(&format!("/api/v1/undo/{snapshot_id}"));
    let value = serde_json::from_str(&body).unwrap_or(Value::Null);
    (status, value)
}

fn undo_body(detail: &Value) -> String {
    serde_json::json!({
        "confirm": true,
        "expected_snapshot_id": detail["snapshot"]["snapshot_id"],
        "expected_storage_id": detail["snapshot"]["storage_id"],
        "expected_index_revision": detail["index_revision"],
        "expected_preview_token": detail["preview"]["preview_token"],
        "expected_run_id": detail["snapshot"]["run_id"],
    })
    .to_string()
}

fn restore(stack: &Stack, snapshot_id: &str, body: &str) -> (u16, Value) {
    let (status, text) = stack.post(&format!("/api/v1/undo/{snapshot_id}/restore"), None, body);
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn read_root(stack: &Stack, path: &str) -> String {
    std::fs::read_to_string(stack.root.join(path)).unwrap_or_default()
}

fn newest_for_run(stack: &Stack, run_id: &str) -> Value {
    let list = undo_list(stack);
    list["snapshots"]
        .as_array()
        .and_then(|snapshots| {
            snapshots
                .iter()
                .find(|snapshot| snapshot["run_id"] == run_id)
                .cloned()
        })
        .unwrap_or_else(|| panic!("no snapshot linked to {run_id}: {list}"))
}

/// `start_run` answers as soon as the run id exists; the snapshot beside it is written a moment
/// later by the turn thread. Poll the same API the browser reads instead of guessing a sleep.
fn wait_for_run_snapshot(stack: &Stack, run_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let list = undo_list(stack);
        if let Some(snapshot) = list["snapshots"].as_array().and_then(|snapshots| {
            snapshots
                .iter()
                .find(|snapshot| snapshot["run_id"] == run_id)
                .cloned()
        }) {
            return snapshot;
        }
        if Instant::now() > deadline {
            panic!("no snapshot linked to {run_id}: {list}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn d5_list_preview_restore_and_reload_keep_the_same_facts() {
    let stack = Stack::start_d4("d5-restore");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-restore-1");
    stack.wait_status(&run, "completed");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nBETA\ngamma\n");

    let list = undo_list(&stack);
    assert_eq!(list["schema"], "harness.undo.v1");
    let revision = list["index_revision"]
        .as_str()
        .expect("index revision")
        .to_string();
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();
    assert_eq!(snapshot["valid"], true, "{snapshot}");
    assert_eq!(snapshot["mechanism"], "copies", "{snapshot}");

    let (status, detail) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], true, "{detail}");
    assert_eq!(detail["index_revision"], revision, "{detail}");
    assert_eq!(detail["snapshot"]["run_id"], run, "{detail}");
    assert_eq!(detail["preview"]["restored"], 1, "{detail}");
    assert_eq!(detail["preview"]["removed"], 0, "{detail}");
    assert_eq!(detail["discards"]["count"], 1, "{detail}");
    assert_eq!(
        detail["discards"]["snapshots"][0]["snapshot_id"], snapshot_id,
        "{detail}"
    );
    let files = detail["preview"]["files"].as_array().expect("files");
    assert_eq!(files.len(), 1, "{detail}");
    assert_eq!(files[0]["path"], "known.txt");
    assert_eq!(files[0]["action"], "restore");

    let (status, restored) = restore(&stack, &snapshot_id, &undo_body(&detail));
    assert_eq!(status, 200, "{restored}");
    assert_eq!(restored["status"], "restored", "{restored}");
    assert_eq!(restored["snapshot_id"], snapshot_id, "{restored}");
    assert_eq!(restored["restored"], 1, "{restored}");
    assert_eq!(restored["removed"], 0, "{restored}");
    let after = undo_list(&stack);
    assert_eq!(
        restored["index_revision"], after["index_revision"],
        "the response names the list the client reads next: {restored} {after}"
    );
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");

    // The record is on disk beside the run, and the list no longer offers the point.
    let record = read_root(&stack, &format!("runs/{run}/undo.json"));
    let record: Value = serde_json::from_str(&record).expect("undo record JSON");
    assert_eq!(record["snapshot_id"], snapshot_id, "{record}");
    assert_eq!(record["restored"], 1, "{record}");
    assert_eq!(record["index_updated"], true, "{record}");
    let (status, body) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 404, "{body}");

    let (status, body) = stack.get(&format!("/api/v1/runs/{run}/undo"));
    assert_eq!(status, 200, "{body}");
    let run_undo: Value = serde_json::from_str(&body).expect("run undo JSON");
    assert_eq!(run_undo["state"], "already_undone", "{run_undo}");
    assert_eq!(
        run_undo["snapshot"]["snapshot_id"], snapshot_id,
        "{run_undo}"
    );

    // A reload reads the same files: an undo does not live in the browser's memory.
    let mut stack = stack;
    stack.restart_server();
    let list = undo_list(&stack);
    assert!(
        list["snapshots"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .all(|snapshot| snapshot["snapshot_id"] != snapshot_id),
        "a restored point must not come back after reload: {list}"
    );
    let (status, body) = stack.get(&format!("/api/v1/runs/{run}/undo"));
    assert_eq!(status, 200, "{body}");
    let run_undo: Value = serde_json::from_str(&body).expect("run undo JSON after reload");
    assert_eq!(run_undo["state"], "already_undone", "{run_undo}");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");
}

#[test]
fn d5_webui_undo_does_not_write_the_trusted_tree() {
    let stack = Stack::start_d4("d5-trusted");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-trusted-1");
    stack.wait_status(&run, "completed");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nBETA\ngamma\n");

    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();
    let original = read_root(&stack, ".harness/systemprompt.md");
    let local = format!("{original}\n# локальная правка после прогона\n");
    std::fs::write(stack.root.join(".harness/systemprompt.md"), &local).expect("trusted edit");

    let (status, detail) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], true, "{detail}");
    let files = detail["preview"]["files"].as_array().expect("files");
    assert!(
        files
            .iter()
            .any(|file| file["path"] == ".harness/systemprompt.md"),
        "the preview names the trusted path it would roll back: {detail}"
    );

    let (status, body) = restore(&stack, &snapshot_id, &undo_body(&detail));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "owner_required", "{body}");
    assert_eq!(
        read_root(&stack, ".harness/systemprompt.md"),
        local,
        "the browser must not write the trusted tree"
    );
    assert_eq!(
        read_root(&stack, "known.txt"),
        "alpha\nBETA\ngamma\n",
        "the refused restore changed nothing"
    );
}

#[test]
fn d5_restore_refuses_an_active_run_and_a_stale_list() {
    let stack = Stack::start_d4("d5-busy");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[slow] подожди немного", "d5-busy-1");
    let snapshot = wait_for_run_snapshot(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"].as_str().expect("snapshot id");

    let (status, detail) = undo_detail(&stack, snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], false, "{detail}");
    assert_eq!(detail["blocked_reason"], "run_active", "{detail}");

    // The same CSRF/Origin guard covers this mutation as every other POST.
    let (status, body) = request(
        "POST",
        &format!("{}/api/v1/undo/{snapshot_id}/restore", stack.base_url),
        &[("Content-Type", "application/json")],
        Some(&undo_body(&detail)),
    );
    assert_eq!(
        status, 403,
        "a restore without the CSRF header is refused: {body}"
    );

    let revision = detail["index_revision"]
        .as_str()
        .expect("revision")
        .to_string();
    let (status, body) = restore(&stack, snapshot_id, &undo_body(&detail));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "run_active", "{body}");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");
    assert!(
        !read_root(&stack, &format!("runs/{run}/snapshot.json")).is_empty(),
        "the run keeps its snapshot record"
    );
    stack.wait_status(&run, "completed");

    // A new turn adds a snapshot: a command previewed against the old list must not guess.
    let second = stack.start_run("просто ответь", "d5-busy-2");
    stack.wait_status(&second, "completed");
    let mut stale = detail.clone();
    stale["index_revision"] = Value::String(revision.clone());
    let (status, body) = restore(&stack, snapshot_id, &undo_body(&stale));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "index_changed", "{body}");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");

    // A snapshot that left the list is a 404, not a positional attempt at a neighbour.
    let (status, body) = restore(&stack, "2000-01-01T00:00:00.000000000", &undo_body(&detail));
    assert_eq!(status, 404, "{body}");
    let (status, body) = stack.get("/api/v1/undo/../runs");
    assert_eq!(status, 404, "path traversal is not a snapshot: {body}");
}

#[test]
fn d5_a_tampered_snapshot_fails_closed_before_any_write() {
    let stack = Stack::start_d4("d5-tampered");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-tampered-1");
    stack.wait_status(&run, "completed");
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();

    let (_, detail) = undo_detail(&stack, &snapshot_id);
    let body = undo_body(&detail);
    // Remove one file from the stored copy: the manifest and the tree no longer agree.
    std::fs::remove_file(
        stack
            .root
            .join(".harness/undo")
            .join(&snapshot_id)
            .join("known.txt"),
    )
    .expect("tamper snapshot");

    let (status, detail) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], false, "{detail}");
    assert_eq!(detail["snapshot"]["valid"], false, "{detail}");
    assert!(
        detail["snapshot"]["invalid_reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "a refused snapshot says why: {detail}"
    );
    let (status, body) = restore(&stack, &snapshot_id, &body);
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "undo_failed", "{body}");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nBETA\ngamma\n");
    assert!(
        stack.root.join(format!("runs/{run}/events.jsonl")).exists(),
        "evidence survives a refused restore"
    );
}

#[test]
fn d5_restore_refuses_working_tree_changes_after_the_preview() {
    let stack = Stack::start_d4("d5-stale-preview");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-stale-preview-1");
    stack.wait_status(&run, "completed");
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();

    let (status, detail) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{detail}");
    let token = detail["preview"]["preview_token"]
        .as_str()
        .expect("preview token")
        .to_string();
    assert_eq!(token.len(), 64, "the token is one SHA-256 digest: {detail}");
    let original = read_root(&stack, "known.txt");
    assert_eq!(original, "alpha\nBETA\ngamma\n");

    // (a) A file created after the preview would be removed by the old confirmation.
    let late = stack.root.join("late-after-preview.txt");
    std::fs::write(&late, "must survive\n").expect("late file");
    let (status, changed) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{changed}");
    assert_ne!(
        changed["preview"]["preview_token"], detail["preview"]["preview_token"],
        "the same snapshot now composes a different working tree: {changed}"
    );
    assert!(
        changed["preview"]["files"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|file| file["path"] == "late-after-preview.txt" && file["action"] == "remove"),
        "the new file is part of the changed composition: {changed}"
    );
    let (status, body) = restore(&stack, &snapshot_id, &undo_body(&detail));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "preview_stale", "{body}");
    assert_eq!(
        std::fs::read_to_string(&late).expect("late file survives"),
        "must survive\n"
    );
    assert_eq!(read_root(&stack, "known.txt"), original);
    assert!(
        !stack.root.join(format!("runs/{run}/undo.json")).exists(),
        "a stale restore writes no success record"
    );
    assert!(
        undo_list(&stack)["snapshots"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|item| item["snapshot_id"] == snapshot_id),
        "a stale restore keeps the snapshot"
    );

    // (b) New bytes at an already affected path must not be overwritten by the old confirmation.
    std::fs::remove_file(&late).expect("remove late file");
    let (status, fresh) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{fresh}");
    assert_eq!(
        fresh["preview"]["preview_token"], detail["preview"]["preview_token"],
        "removing the new file returns the composition to the original state: {fresh}"
    );
    std::fs::write(stack.root.join("known.txt"), "alpha\nLATE CONTENT\n").expect("change known");
    let (status, body) = restore(&stack, &snapshot_id, &undo_body(&fresh));
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "preview_stale", "{body}");
    assert_eq!(
        read_root(&stack, "known.txt"),
        "alpha\nLATE CONTENT\n",
        "the new bytes survive"
    );
    assert!(
        !stack.root.join(format!("runs/{run}/undo.json")).exists(),
        "the second stale restore also writes no success record"
    );
}

#[test]
fn d5_preview_token_covers_files_beyond_the_shown_limit() {
    let stack = Stack::start_d4("d5-token-limit");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-token-limit-1");
    stack.wait_status(&run, "completed");
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();

    // More affected paths than the response shows: the token must still cover the hidden ones.
    let bulk = stack.root.join("bulk");
    std::fs::create_dir_all(&bulk).expect("bulk dir");
    for index in 0..501 {
        std::fs::write(
            bulk.join(format!("bulk-{index:03}.txt")),
            format!("file {index}\n"),
        )
        .expect("bulk file");
    }
    let (status, detail) = undo_detail(&stack, &snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["preview"]["files_shown"], 500, "{detail}");
    assert_eq!(detail["preview"]["truncated"], true, "{detail}");
    let shown: Vec<String> = detail["preview"]["files"]
        .as_array()
        .expect("shown files")
        .iter()
        .filter_map(|file| file["path"].as_str().map(str::to_string))
        .collect();
    let hidden = (0..501)
        .map(|index| format!("bulk/bulk-{index:03}.txt"))
        .find(|path| !shown.contains(path))
        .expect("at least one affected path is beyond the shown limit");
    assert!(
        detail["preview"]["files"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .all(|file| file["path"] != hidden.as_str()),
        "the chosen path must be hidden: {detail}"
    );

    std::fs::write(stack.root.join(&hidden), "changed hidden file\n").expect("change hidden");
    let (status, body) = restore(&stack, &snapshot_id, &undo_body(&detail));
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["error"]["code"], "preview_stale",
        "a hidden affected path is part of the token: {body}"
    );
    assert_eq!(
        read_root(&stack, &hidden),
        "changed hidden file\n",
        "the hidden file survives"
    );
    assert!(
        !stack.root.join(format!("runs/{run}/undo.json")).exists(),
        "no success record for a stale hidden path"
    );
}

#[cfg(unix)]
#[test]
fn d5_restore_refuses_a_symlinked_target_before_writing_outside_the_project() {
    use std::os::unix::fs::symlink;

    let stack = Stack::start_d4("d5-symlink-target");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let outside = stack.root.with_file_name(format!(
        "{}-outside",
        stack.root.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(outside.join("secret.txt"), "outside\n").expect("outside file");

    let run = stack.start_run("[diff] поправь known.txt", "d5-symlink-target-1");
    stack.wait_status(&run, "completed");
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"].as_str().expect("snapshot id");
    let (status, detail) = undo_detail(&stack, snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], true, "{detail}");

    // The snapshot has a regular known.txt; the turn leaves a link in its place that points out.
    std::fs::remove_file(stack.root.join("known.txt")).expect("remove known");
    symlink(outside.join("secret.txt"), stack.root.join("known.txt")).expect("target symlink");
    let (status, body) = restore(&stack, snapshot_id, &undo_body(&detail));
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        body["error"]["code"], "preview_stale",
        "a target replaced by a link is a stale preview, not a write attempt: {body}"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "outside\n",
        "the restore must not write through the target link"
    );
    assert!(
        std::fs::symlink_metadata(stack.root.join("known.txt"))
            .expect("known link")
            .file_type()
            .is_symlink(),
        "the refused restore leaves the link in place"
    );
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn d5_two_commands_restore_once_and_the_second_changes_nothing() {
    let stack = Stack::start_d4("d5-double");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let run = stack.start_run("[diff] поправь known.txt", "d5-double-1");
    stack.wait_status(&run, "completed");
    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"]
        .as_str()
        .expect("snapshot id")
        .to_string();
    let (_, detail) = undo_detail(&stack, &snapshot_id);
    let body = undo_body(&detail);
    let url = format!("{}/api/v1/undo/{snapshot_id}/restore", stack.base_url);
    let origin = stack.base_url.clone();

    let first = {
        let url = url.clone();
        let body = body.clone();
        let origin = origin.clone();
        std::thread::spawn(move || {
            let headers = [
                ("Content-Type", "application/json"),
                ("Origin", origin.as_str()),
                ("X-Harness-CSRF", "1"),
            ];
            request("POST", &url, &headers, Some(&body)).0
        })
    };
    let second = {
        let url = url.clone();
        let body = body.clone();
        let origin = origin.clone();
        std::thread::spawn(move || {
            let headers = [
                ("Content-Type", "application/json"),
                ("Origin", origin.as_str()),
                ("X-Harness-CSRF", "1"),
            ];
            request("POST", &url, &headers, Some(&body)).0
        })
    };
    let a = first.join().expect("first request");
    let b = second.join().expect("second request");
    let mut statuses = [a, b];
    statuses.sort_unstable();
    assert_eq!(statuses[0], 200, "one command must win: {statuses:?}");
    assert!(
        matches!(statuses[1], 404 | 409),
        "the other must be refused, not repeat the write: {statuses:?}"
    );
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");
    assert!(
        stack.root.join(format!("runs/{run}/undo.json")).exists(),
        "exactly one success record"
    );
}

#[cfg(unix)]
#[test]
fn d5_restore_never_writes_or_deletes_through_a_symlink() {
    use std::os::unix::fs::symlink;

    let stack = Stack::start_d4("d5-symlink");
    std::fs::write(stack.root.join("known.txt"), "alpha\nbeta\ngamma\n").expect("known");
    let outside = stack.root.with_file_name(format!(
        "{}-outside",
        stack.root.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(outside.join("secret.txt"), "outside\n").expect("outside file");
    symlink(&outside, stack.root.join("escape")).expect("pre-existing symlink");

    let run = stack.start_run("[diff] поправь known.txt", "d5-symlink-1");
    stack.wait_status(&run, "completed");
    // A link the turn created is not in the snapshot either; a restore must leave both alone.
    symlink(&outside, stack.root.join("turn-escape")).expect("turn symlink");

    let snapshot = newest_for_run(&stack, &run);
    let snapshot_id = snapshot["snapshot_id"].as_str().expect("snapshot id");
    let (status, detail) = undo_detail(&stack, snapshot_id);
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["can_restore"], true, "{detail}");
    assert!(
        detail["preview"]["skipped_links"].as_u64().unwrap_or(0) >= 2,
        "links are reported, not silently dropped: {detail}"
    );
    let (status, body) = restore(&stack, snapshot_id, &undo_body(&detail));
    assert_eq!(status, 200, "{body}");
    assert_eq!(read_root(&stack, "known.txt"), "alpha\nbeta\ngamma\n");
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).expect("outside untouched"),
        "outside\n"
    );
    assert!(stack.root.join("escape").is_symlink());
    assert!(stack.root.join("turn-escape").is_symlink());
    let _ = std::fs::remove_dir_all(&outside);
}

// ---------------------------------------------------------------------------
// WEBUI-D6: a dialogue is the talk, and the next turn gets the previous one.
// ---------------------------------------------------------------------------

fn body_text(detail: &Value) -> String {
    detail["final_text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn traced_contents(request: &Value) -> String {
    request["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message["content"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[test]
fn d6_second_turn_gets_the_first_history_and_survives_a_restart() {
    let mut stack = Stack::start("d6-multi", false);
    let session_id = stack.create_session();
    assert_eq!(stack.session(&session_id)["turn_count"], 0);

    let first = stack.start_turn("[remember] alpha-42", "d6-multi-1", &session_id);
    let first_detail = stack.wait_status(&first, "completed");
    assert!(
        body_text(&first_detail).contains("Запомнил: alpha-42"),
        "{first_detail}"
    );
    let detail = stack.session(&session_id);
    assert_eq!(detail["turn_count"], 1, "{detail}");

    let mark = stack.traced_requests().len();
    let second = stack.start_turn("[recall] alpha-42", "d6-multi-2", &session_id);
    let second_detail = stack.wait_status(&second, "completed");
    assert_eq!(
        body_text(&second_detail),
        "Помню: alpha-42",
        "the second answer must be produced from the first turn: {second_detail}"
    );
    let requests = stack.trace_after(mark);
    assert_eq!(
        requests.len(),
        1,
        "one model request per turn: {requests:?}"
    );
    let sent = traced_contents(&requests[0]);
    assert!(
        sent.contains("[remember] alpha-42"),
        "first request in history: {sent}"
    );
    assert!(
        sent.contains("Запомнил: alpha-42"),
        "first answer in history: {sent}"
    );
    assert!(
        sent.contains("[recall] alpha-42"),
        "the new request: {sent}"
    );

    stack.restart_server();
    let restored = stack.session(&session_id);
    assert_eq!(restored["turn_count"], 2, "{restored}");
    assert_eq!(restored["turns"].as_array().unwrap().len(), 2, "{restored}");
    let third = stack.start_turn("[recall] alpha-42", "d6-multi-3", &session_id);
    let third_detail = stack.wait_status(&third, "completed");
    assert_eq!(
        body_text(&third_detail),
        "Помню: alpha-42",
        "a restart must not drop the history: {third_detail}"
    );
}

#[test]
fn d6_two_dialogues_never_share_history() {
    let stack = Stack::start("d6-isolation", false);
    let alpha = stack.create_session();
    let beta = stack.create_session();

    let alpha_first = stack.start_turn("[remember] alpha-42", "d6-iso-a1", &alpha);
    stack.wait_status(&alpha_first, "completed");
    let beta_first = stack.start_turn("[remember] beta-77", "d6-iso-b1", &beta);
    stack.wait_status(&beta_first, "completed");

    let mark = stack.traced_requests().len();
    let alpha_second = stack.start_turn("[recall] alpha-42", "d6-iso-a2", &alpha);
    let alpha_detail = stack.wait_status(&alpha_second, "completed");
    assert_eq!(
        body_text(&alpha_detail),
        "Помню: alpha-42",
        "{alpha_detail}"
    );
    let beta_second = stack.start_turn("[recall] beta-77", "d6-iso-b2", &beta);
    let beta_detail = stack.wait_status(&beta_second, "completed");
    assert_eq!(body_text(&beta_detail), "Помню: beta-77", "{beta_detail}");

    let requests = stack.trace_after(mark);
    assert_eq!(requests.len(), 2, "{requests:?}");
    for request in requests {
        let sent = traced_contents(&request);
        let names_alpha = sent.contains("alpha-42");
        let names_beta = sent.contains("beta-77");
        // Each request carries exactly its own dialogue's marker, never the other's.
        assert_ne!(names_alpha, names_beta, "crossed history: {sent}");
    }

    // Explicitly asking the beta dialogue about the alpha fact must not find it.
    let beta_cross = stack.start_turn("[recall] alpha-42", "d6-iso-b3", &beta);
    let beta_cross_detail = stack.wait_status(&beta_cross, "completed");
    assert_eq!(
        body_text(&beta_cross_detail),
        "Не помню: alpha-42",
        "{beta_cross_detail}"
    );
}

#[test]
fn d6_one_active_turn_per_dialogue_and_no_lost_context() {
    let stack = Stack::start("d6-busy", false);
    let session_id = stack.create_session();
    let first = stack.start_turn("[slow] [remember] alpha-42", "d6-busy-1", &session_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    while stack.detail(&first)["status"] != "running" {
        assert!(Instant::now() < deadline, "the slow turn never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("d6-busy-2"),
        &serde_json::json!({"message": "[recall] alpha-42", "session_id": session_id}).to_string(),
    );
    assert_eq!(status, 409, "a second turn must be refused: {body}");
    let value: Value = serde_json::from_str(&body).expect("JSON error");
    assert_eq!(value["error"]["code"], "session_busy", "{value}");

    stack.wait_status(&first, "completed");
    let second = stack.start_turn("[recall] alpha-42", "d6-busy-3", &session_id);
    let second_detail = stack.wait_status(&second, "completed");
    assert_eq!(
        body_text(&second_detail),
        "Помню: alpha-42",
        "the refused request must not damage the committed context: {second_detail}"
    );
}

#[test]
fn d6_global_limit_refusal_does_not_reserve_the_dialogue() {
    let stack = Stack::start_limited("d6-limit", 1);
    let alpha = stack.create_session();
    let beta = stack.create_session();
    let runs_before = run_dirs(&stack);

    let alpha_run = stack.start_turn("[slow] [remember] alpha-42", "d6-limit-a1", &alpha);

    // The first refusal used to leave `beta` in `session_active`: the second request below was a
    // bogus 409, and beta stayed locked until the server restarted. Two attempts make the leak
    // observable even if a future change accidentally serializes only the first one.
    for attempt in 0..2 {
        let (status, body) = stack.post(
            "/api/v1/runs",
            Some(&format!("d6-limit-b{attempt}")),
            &serde_json::json!({
                "message": "[recall] alpha-42",
                "session_id": beta,
            })
            .to_string(),
        );
        assert_eq!(status, 429, "attempt {attempt}: {body}");
        let value: Value = serde_json::from_str(&body).expect("limit error JSON");
        assert_eq!(value["error"]["code"], "too_many_runs", "{value}");
    }
    assert_eq!(
        run_dirs(&stack),
        runs_before + 1,
        "a refused request must not create a run directory"
    );
    let untouched = stack.session(&beta);
    assert_eq!(untouched["turn_count"], 0, "{untouched}");
    assert_eq!(
        untouched["turns"].as_array().map(Vec::len),
        Some(0),
        "{untouched}"
    );

    let alpha_detail = stack.wait_status(&alpha_run, "completed");
    assert!(
        body_text(&alpha_detail).contains("Запомнил: alpha-42"),
        "{alpha_detail}"
    );
    // `status` is "running" while the reservation is held, so this waits for the guard release
    // rather than racing the terminal status against it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while stack.session(&alpha)["status"] == "running" {
        assert!(Instant::now() < deadline, "alpha never released its turn");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mark = stack.traced_requests().len();
    let beta_remember = stack.start_turn("[remember] beta-77", "d6-limit-b2", &beta);
    let beta_remember_detail = stack.wait_status(&beta_remember, "completed");
    assert!(
        body_text(&beta_remember_detail).contains("Запомнил: beta-77"),
        "beta must run after the refusals: {beta_remember_detail}"
    );
    let beta_requests = stack.trace_after(mark);
    let first_beta = beta_requests
        .first()
        .expect("beta request reached the stub");
    assert!(
        !traced_contents(first_beta).contains("alpha-42"),
        "beta inherited alpha's history: {first_beta}"
    );
    assert_eq!(stack.session(&beta)["turn_count"], 1);

    // Beta can continue with its own history after the refused attempts.
    let beta_recall = stack.start_turn("[recall] beta-77", "d6-limit-b3", &beta);
    let beta_recall_detail = stack.wait_status(&beta_recall, "completed");
    assert_eq!(body_text(&beta_recall_detail), "Помню: beta-77");
    assert_eq!(stack.session(&beta)["turn_count"], 2);
}

#[test]
fn d6_simultaneous_requests_reserve_exactly_one_turn() {
    use std::sync::{Arc, Barrier};

    let stack = Stack::start("d6-race", false);
    let session_id = stack.create_session();
    let url = format!("{}/api/v1/runs", stack.base_url);
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for index in 0..2 {
        let barrier = Arc::clone(&barrier);
        let url = url.clone();
        let session_id = session_id.clone();
        handles.push(std::thread::spawn(move || {
            let key = format!("d6-race-{index}");
            let body = serde_json::json!({
                "message": "[slow] [remember] alpha-42",
                "session_id": session_id,
            })
            .to_string();
            barrier.wait();
            request(
                "POST",
                &url,
                &[
                    ("Content-Type", "application/json"),
                    ("Idempotency-Key", &key),
                    ("X-Harness-CSRF", "1"),
                ],
                Some(&body),
            )
        }));
    }
    barrier.wait();
    let results: Vec<(u16, String)> = handles
        .into_iter()
        .map(|handle| handle.join().expect("request thread"))
        .collect();
    let mut accepted = results.iter().filter(|(status, _)| *status == 202);
    let (_, body) = accepted
        .next()
        .unwrap_or_else(|| panic!("one request must start: {results:?}"));
    assert!(
        accepted.next().is_none(),
        "only one simultaneous request may own the turn: {results:?}"
    );
    let started: Value = serde_json::from_str(body).expect("start JSON");
    let run_id = started["run_id"].as_str().expect("run_id").to_string();

    let (status, body) = results
        .iter()
        .find(|(status, _)| *status != 202)
        .unwrap_or_else(|| panic!("the other request must be refused: {results:?}"));
    assert_eq!(*status, 409, "{body}");
    let refused: Value = serde_json::from_str(body).expect("refusal JSON");
    assert_eq!(refused["error"]["code"], "session_busy", "{refused}");

    stack.wait_status(&run_id, "completed");
    let next = stack.start_turn("[recall] alpha-42", "d6-race-3", &session_id);
    let next_detail = stack.wait_status(&next, "completed");
    assert_eq!(
        body_text(&next_detail),
        "Помню: alpha-42",
        "the winning turn must still commit its context: {next_detail}"
    );
}

#[test]
fn d6_cancelled_turn_is_not_committed() {
    let stack = Stack::start("d6-cancel", false);
    let session_id = stack.create_session();
    let run = stack.start_turn("[slow] [remember] alpha-42", "d6-cancel-1", &session_id);
    let (status, body) = stack.post(&format!("/api/v1/runs/{run}/cancel"), None, "{}");
    assert!(status == 200 || status == 202, "cancel: {body}");
    stack.wait_status(&run, "cancelled");
    let detail = stack.session(&session_id);
    assert_eq!(
        detail["turn_count"], 0,
        "a cancelled turn is not a dialogue turn: {detail}"
    );
    assert_eq!(detail["turns"].as_array().unwrap().len(), 0, "{detail}");

    let next = stack.start_turn("[recall] alpha-42", "d6-cancel-2", &session_id);
    let next_detail = stack.wait_status(&next, "completed");
    assert_eq!(
        body_text(&next_detail),
        "Не помню: alpha-42",
        "{next_detail}"
    );
}

#[test]
fn d6_corrupt_dialogue_state_fails_closed() {
    let stack = Stack::start("d6-corrupt", false);
    let session_id = stack.create_session();
    let path = stack
        .root
        .join("runs/sessions")
        .join(&session_id)
        .join("session.json");
    std::fs::write(&path, "{ this is not json").expect("corrupt record");

    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("d6-corrupt-1"),
        &serde_json::json!({"message": "[recall] alpha-42", "session_id": session_id}).to_string(),
    );
    assert_eq!(status, 409, "start under corrupt state must fail: {body}");
    let value: Value = serde_json::from_str(&body).expect("JSON error");
    assert_eq!(
        value["error"]["code"], "session_state_unreadable",
        "{value}"
    );

    let (status, body) = stack.get(&format!("/api/v1/sessions/{session_id}"));
    assert_eq!(status, 409, "detail must not fake an empty talk: {body}");
    let listed = stack.sessions();
    let entry = listed
        .iter()
        .find(|item| item["session_id"] == session_id)
        .unwrap_or_else(|| panic!("a corrupt dialogue is still listed: {listed:?}"));
    assert_eq!(entry["state"], "unreadable", "{entry}");
    assert_eq!(entry["status"], "unreadable", "{entry}");
}

#[test]
fn d6_legacy_standalone_run_is_readable_but_not_continuable() {
    let stack = Stack::start("d6-legacy", false);
    let run_id = stack.start_run("[remember] alpha-42", "d6-legacy-1");
    stack.wait_status(&run_id, "completed");

    let detail = stack.detail(&run_id);
    assert_eq!(detail["legacy"], true, "{detail}");
    assert!(detail["session_id"].is_null(), "{detail}");

    let sessions = stack.sessions();
    let legacy = sessions
        .iter()
        .find(|item| item["session_id"] == run_id)
        .unwrap_or_else(|| panic!("legacy run is listed as a one-turn dialogue: {sessions:?}"));
    assert_eq!(legacy["legacy"], true, "{legacy}");
    assert_eq!(legacy["turn_count"], 1, "{legacy}");
    assert_eq!(legacy["run_id"], run_id, "{legacy}");

    let session = stack.session(&run_id);
    assert_eq!(session["legacy"], true, "{session}");
    assert_eq!(session["turns"].as_array().unwrap().len(), 1, "{session}");
    // The one turn must keep its own run id so open/diff/undo stay bound to the artifact.
    assert_eq!(session["turns"][0]["run_id"], run_id, "{session}");

    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("d6-legacy-2"),
        &serde_json::json!({"message": "[recall] alpha-42", "session_id": run_id}).to_string(),
    );
    assert_eq!(status, 404, "a one-shot run cannot be continued: {body}");
    let value: Value = serde_json::from_str(&body).expect("JSON error");
    assert_eq!(value["error"]["code"], "session_not_found", "{value}");
}

#[test]
fn d6_dialogue_id_cannot_traverse() {
    let stack = Stack::start("d6-traversal", false);
    let (status, body) = stack.post(
        "/api/v1/runs",
        Some("d6-traversal-1"),
        &serde_json::json!({"message": "hello", "session_id": "../outside"}).to_string(),
    );
    assert_eq!(status, 422, "{body}");
    let value: Value = serde_json::from_str(&body).expect("JSON error");
    assert_eq!(value["error"]["code"], "invalid_session_id", "{value}");
}

// ---------------------------------------------------------------------------------------------
// LAB-R01: the Laboratory is a read-only window on real evidence.
// ---------------------------------------------------------------------------------------------

/// A manifest that claims `status=verified` but lists no evidence: the shape the review called
/// out. `experiment::verify` must reject it, and the overview must not count it as verified.
fn forged_experiment_manifest(status: &str, notes: &str) -> String {
    serde_json::json!({
        "schema_version": 1,
        "baseline_id": "0".repeat(64),
        "candidate_id": "a".repeat(64),
        "evidence": [],
        "producer": {"mode": "stub", "requests": 0},
        "budget": {
            "limits": {
                "wall_secs": 60,
                "files": 256,
                "requests": 64,
                "disk_bytes": 16_777_216u64,
                "spend_cents": 0,
            },
            "used": {
                "time_secs": 0,
                "files": 0,
                "requests": 0,
                "disk_bytes": 0,
                "spend_cents": 0,
            },
        },
        "taint": [],
        "status": status,
        "verdict": {"gate": "PASS"},
        "created_at": "2026-11-12T00:00:00Z",
        "notes": notes,
    })
    .to_string()
}

fn write_forged_experiment(stack: &Stack, id: &str, status: &str) -> PathBuf {
    let directory = stack.root.join("runs").join(id).join("experiment");
    std::fs::create_dir_all(&directory).expect("create experiment fixture");
    std::fs::write(
        directory.join("experiment.json"),
        forged_experiment_manifest(status, "forged fixture"),
    )
    .expect("write experiment fixture");
    directory
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// A self-consistent bundle without a provider receipt: valid local hashes, plan, empty base tree
/// and forged real-mode fields. This must reach `LOCAL_EVIDENCE_CONSISTENT`, never
/// `PROVIDER_VERIFIED` or the old `VERIFIED_REAL`.
fn write_forged_real_pilot(stack: &Stack, run_id: &str) -> PathBuf {
    let pilot_dir = stack.root.join("runs").join(run_id).join("pilot");
    std::fs::create_dir_all(pilot_dir.join("trees/base/.harness")).expect("create pilot tree");
    let plan = json!({
        "schema_version": 1,
        "kind": "harness2.pilot-plan",
        "id": "lab-r03-forged-pilot",
        "title": "forged local evidence",
        "workspace": "fixture",
        "tasks": {
            "origin": {"prompt": "origin", "check": {}},
            "held_out": {"prompt": "held out", "check": {}},
            "next": {"prompt": "next", "check": {}}
        },
        "budgets": {}
    });
    let plan_bytes = serde_json::to_vec_pretty(&plan).expect("plan JSON");
    std::fs::write(pilot_dir.join("plan.json"), &plan_bytes).expect("write plan");
    let base_tree = harness2::tree::Tree::load(&pilot_dir.join("trees/base/.harness"))
        .expect("load empty base tree");
    let base_id = harness2::improve::version_id(&base_tree);
    let zero = "0".repeat(64);
    let manifest = json!({
        "schema_version": 1,
        "kind": "harness2.pilot",
        "pilot_id": "lab-r03-forged-pilot",
        "run_id": run_id,
        "mode": "real",
        "status": "completed",
        "created_at": "2026-11-15T00:00:00Z",
        "real_pilot": "RUN",
        "plan": {
            "path": "plan.json",
            "sha256": sha256_hex(&plan_bytes),
            "id": "lab-r03-forged-pilot"
        },
        "inputs": {
            "workspace_sha256": zero,
            "instructions_sha256": zero,
            "base_tree_id": base_id,
            "base_manifest_sha256": zero,
            "trusted_before": {
                "tree_id": base_id,
                "manifest_sha256": zero,
                "instructions_sha256": zero
            },
            "trusted_after": {
                "tree_id": base_id,
                "manifest_sha256": zero,
                "instructions_sha256": zero
            }
        },
        "trees": {"base": base_id},
        "phases": [],
        "checks": [{
            "task": "origin",
            "side": "base",
            "tree_id": base_id,
            "root": "base",
            "passed": true,
            "problems": [],
            "changed": []
        }],
        "budgets": {
            "max_steps": 8,
            "max_runs": 4,
            "max_requests": 1,
            "max_tokens": 1000,
            "max_spend_cents": 1,
            "max_wall_secs": 60
        },
        "usage": {
            "requests": 1,
            "prompt_tokens": 123,
            "completion_tokens": 45,
            "tokens": 168,
            "cost_usd": 0.001,
            "cost_reported": true
        },
        "owner": {
            "provider": "forged-provider",
            "model": "forged-model",
            "endpoint": "https://provider.invalid/v1",
            "approval_id": "forged-approval",
            "approval_sha256": zero
        },
        "artifacts": [{
            "path": "plan.json",
            "sha256": sha256_hex(&plan_bytes),
            "size": plan_bytes.len()
        }],
        "taint": [],
        "trust": "local",
        "quarantine": {"state": "none", "reason": "disposable fixture"},
        "limitations": []
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).expect("manifest JSON");
    std::fs::write(pilot_dir.join("pilot.json"), &manifest_bytes).expect("write pilot manifest");
    std::fs::write(
        pilot_dir.join("pilot.sha256"),
        format!("{}  pilot.json\n", sha256_hex(&manifest_bytes)),
    )
    .expect("write sidecar");
    pilot_dir
}

fn lab_json_list(stack: &Stack, path: &str) -> Value {
    let (status, body) = stack.get(path);
    assert_eq!(status, 200, "{path}: {body}");
    serde_json::from_str(&body).expect("JSON laboratory response")
}

#[test]
fn lab_r01_laboratory_api_is_read_only_real_and_fail_closed() {
    let stack = Stack::start("lab-r01", false);
    let trusted = [
        ".harness/harness.yaml",
        ".harness/permissions.yaml",
        "AGENTS.md",
    ];
    let before: Vec<Vec<u8>> = trusted
        .iter()
        .map(|path| std::fs::read(stack.root.join(path)).expect("read trusted file"))
        .collect();

    let (status, body) = stack.get("/api/v1/laboratory/overview");
    assert_eq!(status, 200, "overview: {body}");
    let overview: Value = serde_json::from_str(&body).expect("JSON overview");
    assert_eq!(overview["owner_gate"]["state"], "BLOCKED", "{overview}");
    assert_eq!(overview["owner_gate"]["trusted_write"], false, "{overview}");
    assert_eq!(overview["m9d_real"]["state"], "NOT_RUN", "{overview}");
    assert_eq!(overview["m9d_real"]["real_pilot_runs"], 0, "{overview}");
    assert!(overview["counts"]["experiments"].is_u64(), "{overview}");

    // An offline pilot is evidence on disk, not a real M9-D run. The overview must keep
    // M9D_REAL=NOT_RUN until a manifest really records a non-offline pilot.
    let pilot_dir = stack.root.join("runs/lab-r01-offline/pilot");
    std::fs::create_dir_all(&pilot_dir).expect("create pilot fixture");
    let pilot_manifest = pilot_dir.join("pilot.json");
    std::fs::write(&pilot_manifest, r#"{"real_pilot":"NOT_RUN_OWNER_BUDGET"}"#)
        .expect("write offline pilot fixture");
    let (status, body) = stack.get("/api/v1/laboratory/overview");
    assert_eq!(status, 200, "overview with offline pilot: {body}");
    let overview: Value = serde_json::from_str(&body).expect("JSON overview");
    assert_eq!(overview["counts"]["pilot_runs"], 1, "{overview}");
    assert_eq!(overview["m9d_real"]["real_pilot_runs"], 0, "{overview}");
    assert_eq!(overview["m9d_real"]["state"], "NOT_RUN", "{overview}");

    std::fs::write(&pilot_manifest, r#"{"real_pilot":"REAL"}"#).expect("write real pilot fixture");
    let (status, body) = stack.get("/api/v1/laboratory/overview");
    assert_eq!(status, 200, "overview with forged real pilot: {body}");
    let overview: Value = serde_json::from_str(&body).expect("JSON overview");
    assert_eq!(overview["counts"]["pilot_runs"], 1, "{overview}");
    // `real_pilot` in pilot.json is a claim. This fixture has no verifiable evidence at all, so
    // the overview must report the claim and keep verified real runs at zero.
    assert_eq!(overview["m9d_real"]["real_pilot_runs"], 0, "{overview}");
    assert_eq!(overview["m9d_real"]["unverified_claims"], 1, "{overview}");
    assert_eq!(
        overview["m9d_real"]["state"], "CLAIM_UNVERIFIED",
        "{overview}"
    );

    // A whole self-consistent bundle still lacks a provider receipt: it must be described as
    // locally consistent, not as a verified real run, and it must never unlock the owner gate.
    let forged_run = "lab-r03-forged-pilot";
    let forged_dir = write_forged_real_pilot(&stack, forged_run);
    let (status, body) = stack.get("/api/v1/laboratory/overview");
    assert_eq!(status, 200, "overview with forged bundle: {body}");
    let overview: Value = serde_json::from_str(&body).expect("JSON overview");
    assert_eq!(
        overview["m9d_real"]["state"], "LOCAL_EVIDENCE_CONSISTENT",
        "{overview}"
    );
    assert_eq!(
        overview["m9d_real"]["local_evidence_consistent"], 1,
        "{overview}"
    );
    // The earlier `runs/lab-r01-offline` fixture still carries its bare `real_pilot` claim, so it
    // remains one unverified claim beside the locally consistent forged bundle.
    assert_eq!(overview["m9d_real"]["unverified_claims"], 1, "{overview}");
    assert_eq!(overview["m9d_real"]["real_pilot_runs"], 0, "{overview}");
    assert_eq!(
        overview["m9d_real"]["provider_verified_runs"], 0,
        "{overview}"
    );
    assert_eq!(
        overview["m9d_real"]["provider_attestation"], "NOT_SUPPORTED",
        "{overview}"
    );
    assert_eq!(overview["owner_gate"]["state"], "BLOCKED", "{overview}");
    assert_eq!(overview["owner_gate"]["trusted_write"], false, "{overview}");
    assert!(
        !overview.to_string().contains("VERIFIED_REAL"),
        "no provider attestation exists: {overview}"
    );

    // A corrupt sidecar makes the same claims locally inconsistent, so they stay unverified.
    std::fs::write(forged_dir.join("pilot.sha256"), "0".repeat(64)).expect("corrupt sidecar");
    let (status, body) = stack.get("/api/v1/laboratory/overview");
    assert_eq!(status, 200, "overview with corrupt sidecar: {body}");
    let overview: Value = serde_json::from_str(&body).expect("JSON overview");
    assert_eq!(
        overview["m9d_real"]["state"], "CLAIM_UNVERIFIED",
        "{overview}"
    );
    assert_eq!(
        overview["m9d_real"]["local_evidence_consistent"], 0,
        "{overview}"
    );
    // Corrupting the sidecar makes the forged bundle unverified too, so both pilot records are now
    // unverified claims.
    assert_eq!(overview["m9d_real"]["unverified_claims"], 2, "{overview}");
    assert_eq!(
        overview["m9d_real"]["provider_verified_runs"], 0,
        "{overview}"
    );

    std::fs::remove_dir_all(forged_dir).expect("remove forged pilot fixture");
    std::fs::remove_dir_all(stack.root.join("runs/lab-r01-offline")).expect("remove pilot fixture");

    for path in [
        "/api/v1/laboratory/experiments",
        "/api/v1/laboratory/reviews",
        "/api/v1/laboratory/audit",
        "/api/v1/laboratory/quarantine",
    ] {
        let (status, body) = stack.get(path);
        assert_eq!(status, 200, "{path}: {body}");
        let value: Value = serde_json::from_str(&body).expect("JSON laboratory list");
        assert!(
            value["experiments"].is_array()
                || value["reviews"].is_array()
                || value["entries"].is_array(),
            "{path}: {value}"
        );
    }

    // No mutation endpoint is exposed under /laboratory, even with a valid CSRF header.
    let (status, body) = stack.post("/api/v1/laboratory/overview", None, "{}");
    assert_eq!(status, 405, "laboratory must not accept writes: {body}");

    // Traversal is rejected by the existing safe-run boundary, not answered from disk.
    for path in [
        "/api/v1/laboratory/experiments/..%2F..%2Fetc",
        "/api/v1/laboratory/reviews/..%2F..%2Fetc",
        "/api/v1/laboratory/quarantine/..%2F..%2Fetc",
    ] {
        let (status, body) = stack.get(path);
        assert!(
            status == 400 || status == 404 || status == 409,
            "{path} must not read outside the project: {status} {body}"
        );
    }

    // The owner-gated mutation still refuses without a session; the read API did not widen it.
    let (status, body) = stack.post(
        "/api/v1/promotion/run-lab-r01/approve",
        Some("lab-r01-decision"),
        &serde_json::json!({"candidate_id": "x", "review_id": "x", "decision": "approve"})
            .to_string(),
    );
    assert!(
        status == 401 || status == 403,
        "owner mutation must stay closed: {status} {body}"
    );

    for (path, expected) in trusted.iter().zip(before) {
        let after = std::fs::read(stack.root.join(path)).expect("read trusted file");
        assert_eq!(after, expected, "{path} changed during read-only requests");
    }
}

/// P1-1: the overview's Verified number is `experiment::verify`, not a self-declared status. Two
/// manifests claim `verified` with no evidence: each list item stays unverified, the aggregate
/// stays zero, and the untrusted claim is reported instead of silently dropped.
#[test]
fn lab_r02_verified_overview_requires_real_verification() {
    let stack = Stack::start("lab-r02-verified", false);
    write_forged_experiment(&stack, "lab-r02-forged-a", "verified");
    write_forged_experiment(&stack, "lab-r02-forged-b", "verified");

    let list = lab_json_list(&stack, "/api/v1/laboratory/experiments");
    assert_eq!(list["total"], 2, "{list}");
    assert_eq!(list["truncated"], false, "{list}");
    let experiments = list["experiments"].as_array().expect("experiments array");
    assert_eq!(experiments.len(), 2, "{list}");
    for experiment in experiments {
        assert_eq!(experiment["status"], "verified", "{experiment}");
        assert_eq!(experiment["verified"], false, "{experiment}");
        assert!(
            !experiment["problems"]
                .as_array()
                .expect("problems array")
                .is_empty(),
            "{experiment}"
        );
    }

    let overview = lab_json_list(&stack, "/api/v1/laboratory/overview");
    assert_eq!(overview["counts"]["experiments"], 2, "{overview}");
    assert_eq!(overview["counts"]["experiments_measured"], 2, "{overview}");
    assert_eq!(overview["counts"]["verified_experiments"], 0, "{overview}");
    assert_eq!(
        overview["counts"]["self_declared_verified_experiments"], 2,
        "{overview}"
    );
    let warnings = overview["warnings"].to_string();
    assert!(
        warnings.contains("declare status=verified without verified evidence"),
        "{overview}"
    );

    for id in ["lab-r02-forged-a", "lab-r02-forged-b"] {
        let (status, body) = stack.get(&format!("/api/v1/laboratory/experiments/{id}"));
        assert_eq!(status, 200, "{id}: {body}");
        let detail: Value = serde_json::from_str(&body).expect("JSON detail");
        assert_eq!(detail["experiment"]["verified"], false, "{detail}");
    }
}

/// P2-1: a capped list says how many items really exist, and every list endpoint exposes the same
/// `limit`. The cap itself stays 50, so the extra 2 of 52 are reported, never invented.
#[test]
fn lab_r02_list_totals_are_honest_under_the_50_item_cap() {
    let stack = Stack::start("lab-r02-totals", false);
    for index in 0..52 {
        write_forged_experiment(&stack, &format!("lab-r02-page-{index:02}"), "verified");
    }

    let list = lab_json_list(&stack, "/api/v1/laboratory/experiments");
    assert_eq!(list["limit"], 50, "{list}");
    assert_eq!(list["total"], 52, "{list}");
    assert_eq!(list["measured"], 50, "{list}");
    assert_eq!(list["truncated"], true, "{list}");
    assert_eq!(
        list["experiments"].as_array().expect("array").len(),
        50,
        "{list}"
    );

    let overview = lab_json_list(&stack, "/api/v1/laboratory/overview");
    assert_eq!(overview["counts"]["experiments"], 52, "{overview}");
    assert_eq!(overview["counts"]["experiments_measured"], 50, "{overview}");
    assert_eq!(overview["counts"]["verified_experiments"], 0, "{overview}");
    assert!(
        overview["warnings"]
            .to_string()
            .contains("showing 50 of 52"),
        "{overview}"
    );

    let reviews = lab_json_list(&stack, "/api/v1/laboratory/reviews");
    assert_eq!(reviews["limit"], 50, "{reviews}");
    assert_eq!(reviews["total"], 0, "{reviews}");
    assert_eq!(reviews["truncated"], false, "{reviews}");

    let quarantine = lab_json_list(&stack, "/api/v1/laboratory/quarantine");
    assert_eq!(quarantine["limit"], 50, "{quarantine}");
    assert_eq!(quarantine["total"], 0, "{quarantine}");
    assert_eq!(quarantine["truncated"], false, "{quarantine}");
}

/// P2-4: the Laboratory reads experiment evidence only from a real directory directly inside the
/// run. A direct symlink, a symlinked run and a symlinked manifest all stay outside the project
/// and are refused before any content is returned.
#[cfg(unix)]
#[test]
fn lab_r02_experiment_evidence_cannot_escape_the_project() {
    use std::os::unix::fs::symlink;

    let stack = Stack::start("lab-r02-symlink", false);
    let outside = stack._dir.path.join("outside");
    let outside_experiment = outside.join("experiment");
    std::fs::create_dir_all(&outside_experiment).expect("create outside fixture");
    std::fs::write(
        outside_experiment.join("experiment.json"),
        forged_experiment_manifest("verified", "outside-secret"),
    )
    .expect("write outside manifest");
    let outside_run = outside.join("run");
    std::fs::create_dir_all(outside_run.join("experiment")).expect("create outside run");
    std::fs::write(
        outside_run.join("experiment/experiment.json"),
        forged_experiment_manifest("verified", "outside-secret"),
    )
    .expect("write outside run manifest");

    // 1. A direct `experiment` symlink pointing at the outside directory.
    let direct = stack.root.join("runs/lab-r02-direct");
    std::fs::create_dir_all(&direct).expect("create run");
    symlink(&outside_experiment, direct.join("experiment")).expect("link experiment");
    // 2. The whole run directory is a symlink.
    symlink(&outside_run, stack.root.join("runs/lab-r02-runlink")).expect("link run");
    // 3. A real experiment directory whose manifest is a symlink.
    let nested = write_forged_experiment(&stack, "lab-r02-manifest-link", "verified");
    std::fs::remove_file(nested.join("experiment.json")).expect("remove manifest");
    symlink(
        outside_experiment.join("experiment.json"),
        nested.join("experiment.json"),
    )
    .expect("link manifest");

    for id in ["lab-r02-direct", "lab-r02-runlink", "lab-r02-manifest-link"] {
        let (status, body) = stack.get(&format!("/api/v1/laboratory/experiments/{id}"));
        assert_eq!(status, 404, "{id} must be refused: {body}");
        assert!(!body.contains("outside-secret"), "{id}: {body}");
    }

    let list = lab_json_list(&stack, "/api/v1/laboratory/experiments");
    assert_eq!(list["total"], 0, "{list}");
    assert_eq!(
        list["experiments"].as_array().expect("array").len(),
        0,
        "{list}"
    );
    let overview = lab_json_list(&stack, "/api/v1/laboratory/overview");
    assert_eq!(overview["counts"]["experiments"], 0, "{overview}");
}
