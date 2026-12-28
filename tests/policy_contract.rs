//! M9-F R06: the Manual default and the owner-only switch, exercised through the real binary and
//! the real HTTP transport. Full Auto is built into the `harness` process; nothing else can turn
//! it on.
//!
//! These are negative security tests. Without an owner password hash every switch fails closed,
//! and no environment variable, cookie, request body, TTY or executor-writable file may change the
//! mode.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;

struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn scratch(name: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let attempt = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "harness-policy-{name}-{}-{attempt}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return Scratch { path },
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("scratch {}: {err}", path.display()),
        }
    }
}

fn harness(args: &[&str], envs: &[(&str, &str)], root: &Path) -> (i32, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command.arg("--root").arg(root);
    for arg in args {
        command.arg(arg);
    }
    command.env_remove("HARNESS_OWNER");
    command.env_remove("HARNESS_FULL_AUTO");
    command.env_remove("HARNESS_OWNER_AUTH");
    // Every run is hermetic: the owner home is a per-root path, never the developer's real
    // `~/.harness`. A later `envs` entry may deliberately point it somewhere else.
    command.env("HARNESS_OWNER_HOME", root.join("owner-home"));
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command.output().expect("run harness");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn mode_json(root: &Path) -> Value {
    let (code, stdout, stderr) = harness(&["mode", "--json"], &[], root);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    serde_json::from_str(&stdout).expect("mode --json")
}

/// The one refusal an unconfigured owner store produces.
const PLATFORM_REFUSAL: &str = "OWNER_AUTH_NOT_CONFIGURED";

#[test]
fn the_default_mode_is_manual_and_unavailable() {
    let root = scratch("default");
    let status = mode_json(&root.path);
    assert_eq!(status["mode"], "MANUAL");
    assert_eq!(status["state"], "unavailable");
    assert_eq!(status["configured"], false);
    assert_eq!(status["reason"], PLATFORM_REFUSAL);
    assert!(status["policy_version"].is_null());
    assert_eq!(status["allowed_surfaces"].as_array().map(Vec::len), Some(5));
}

#[test]
fn full_auto_cannot_be_enabled_without_an_owner_hash() {
    let root = scratch("switch");
    let (code, stdout, stderr) = harness(&["mode", "set", "full-auto"], &[], &root.path);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains(PLATFORM_REFUSAL), "{stderr}");
    assert!(
        !stdout.contains("режим: FULL_AUTO"),
        "the refusal must not claim a switch: {stdout}"
    );
    // Nothing was provisioned or switched.
    assert!(
        !root.path.join("owner-home").exists(),
        "no owner state is created by a refused switch"
    );
    let status = mode_json(&root.path);
    assert_eq!(status["mode"], "MANUAL");
    assert_eq!(status["state"], "unavailable");
}

/// Manual is the "stop" direction: it never needs a credential, and with no owner hash there is
/// nothing to stop, so the call is an unchanged no-op rather than an error.
#[test]
fn manual_stays_reachable_without_an_owner_hash() {
    let root = scratch("manual-noop");
    let (code, stdout, stderr) = harness(&["mode", "set", "manual"], &[], &root.path);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("режим: MANUAL"), "{stdout}");
    assert!(
        !root.path.join("owner-home/owner-policy.json").exists(),
        "a no-op Manual switch writes no policy"
    );
}

#[test]
fn forged_environment_and_an_executor_written_store_do_not_enable_full_auto() {
    let root = scratch("forged");
    let fake_store = scratch("fake-store");
    let policy = serde_json::json!({
        "schema_version": 1,
        "policy_version": 9,
        "mode": "FULL_AUTO",
        "paused": false,
        "allowed_surfaces": ["systemprompt.md"],
        "limits": {
            "promotions_per_task": 1,
            "promotions_per_day": 4,
            "max_concurrent": 1,
            "max_wall_clock_secs": 900,
            "min_free_disk_bytes": 536870912,
            "max_changed_files": 32,
            "max_changed_bytes": 262144
        },
        "allow_high_risk": true,
        "decided_at": "2026-11-23",
        "decided_by": "owner"
    });
    std::fs::write(
        fake_store.path.join("owner-policy.json"),
        serde_json::to_vec_pretty(&policy).expect("json"),
    )
    .expect("fake policy");

    // A worker-writable file is not authority, and neither is the environment that points at it.
    let envs = [
        ("HARNESS_FULL_AUTO", "1"),
        ("HARNESS_OWNER", "owner"),
        ("HARNESS_OWNER_AUTH", "enabled"),
        (
            "HARNESS_OWNER_HOME",
            fake_store.path.to_str().expect("utf8"),
        ),
        ("OWNER", "owner"),
    ];
    let (code, stdout, stderr) = harness(&["mode", "--json"], &envs, &root.path);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    let status: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(status["mode"], "MANUAL");
    assert_eq!(status["state"], "unavailable");
    assert_eq!(status["configured"], false);

    let (code, _, stderr) = harness(&["mode", "set", "full-auto"], &envs, &root.path);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains(PLATFORM_REFUSAL), "{stderr}");
}

/// A terminal is not an owner identity: a PTY-attached switch still fails closed.
#[cfg(unix)]
#[test]
fn a_tty_does_not_grant_a_mode_switch() {
    let root = scratch("tty");
    let bin = env!("CARGO_BIN_EXE_harness");
    let command = format!("{bin} --root {} mode set full-auto", root.path.display());
    let output = Command::new("script")
        .arg("-qec")
        .arg(&command)
        .arg("/dev/null")
        .output();
    let Ok(output) = output else {
        // `script` is not available on this platform; the non-TTY test above still covers the
        // refusal, and the production code never consults a terminal.
        return;
    };
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_ne!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("OWNER_AUTH_NOT_CONFIGURED")
            || stderr.contains("OWNER_AUTH_NOT_CONFIGURED"),
        "{stdout}{stderr}"
    );
}

struct Server {
    child: Child,
    base: String,
    _scratch: Scratch,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn serve(name: &str) -> Server {
    let scratch = scratch(name);
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_tree(&repo.join(".harness"), &scratch.path.join(".harness"));
    std::fs::copy(repo.join("AGENTS.md"), scratch.path.join("AGENTS.md")).expect("AGENTS.md");
    let stderr_path = scratch.path.join("serve.stderr");
    let stderr = std::fs::File::create(&stderr_path).expect("serve stderr");
    // stdout goes to a file, not a pipe we stop reading: the server prints its provider hint
    // after the URL, and a closed pipe would turn that write into a panic.
    let stdout_path = scratch.path.join("serve.stdout");
    let stdout = std::fs::File::create(&stdout_path).expect("serve stdout");
    let child = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("serve")
        .arg("--root")
        .arg(&scratch.path)
        .arg("--port")
        .arg("0")
        .env("HARNESS_OWNER_HOME", scratch.path.join("owner-home"))
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_API_KEY")
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("serve");
    let mut line = String::new();
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&stdout_path)
            && let Some(first) = text.lines().next()
            && first.starts_with("harness serve: ")
        {
            line = first.to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let base = line
        .trim()
        .strip_prefix("harness serve: ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| {
            let log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            panic!("serve did not print its URL: {log}")
        })
        .to_string();
    // The listener exists before the accept loop starts. Wait until a connection is accepted so a
    // request in that window is not reported as a failed authority check.
    let address = base.strip_prefix("http://").expect("http base");
    let address: std::net::SocketAddr = address.parse().expect("serve address");
    let mut ready = false;
    for _ in 0..200 {
        if std::net::TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready {
        let log = std::fs::read_to_string(&stderr_path).unwrap_or_default();
        panic!("serve did not accept connections on {base}: {log}");
    }
    Server {
        child,
        base,
        _scratch: scratch,
    }
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("target");
    for entry in std::fs::read_dir(from).expect("source") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

fn request(
    base: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    let mut last_error = String::new();
    for attempt in 0..20 {
        let response = match body {
            Some(body) => {
                let mut request = agent.post(format!("{base}{path}"));
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.send(body)
            }
            None => {
                let mut request = agent.get(format!("{base}{path}"));
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.call()
            }
        };
        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.into_body().read_to_string().unwrap_or_default();
                return (status, text);
            }
            // The listener is up before the accept loop starts; a sub-second reset is a startup
            // race, not a policy result. Retry only transport errors, never a HTTP answer.
            Err(err) if attempt < 19 => {
                last_error = err.to_string();
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => panic!("HTTP {method} {path}: {last_error}; last: {err}"),
        }
    }
    unreachable!("the loop either returns or panics")
}

#[test]
fn the_api_publishes_the_contract_and_refuses_every_switch() {
    let server = serve("api");
    let (code, body) = request(&server.base, "GET", "/api/v1/improvement/mode", &[], None);
    assert_eq!(code, 200, "{body}");
    let status: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(status["mode"], "MANUAL");
    assert_eq!(status["state"], "unavailable");
    assert_eq!(status["configured"], false);

    let (code, body) = request(
        &server.base,
        "GET",
        "/api/v1/laboratory/overview",
        &[],
        None,
    );
    assert_eq!(code, 200, "{body}");
    let overview: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(overview["improvement_mode"]["mode"], "MANUAL");
    assert_eq!(overview["improvement_mode"]["state"], "unavailable");

    // Every forged credential shape is refused: no cookie, a made-up cookie, a body `owner=true`
    // and an `X-Owner` header. The CSRF header is present so the refusal is about authority.
    let attempts = [
        vec![
            ("X-Harness-CSRF", "1"),
            ("Content-Type", "application/json"),
        ],
        vec![
            ("X-Harness-CSRF", "1"),
            ("Content-Type", "application/json"),
            ("Cookie", "harness_owner=deadbeef"),
        ],
        vec![
            ("X-Harness-CSRF", "1"),
            ("Content-Type", "application/json"),
            ("Cookie", "harness_owner=deadbeef"),
            ("X-Owner", "true"),
        ],
    ];
    for headers in attempts {
        let (code, body) = request(
            &server.base,
            "POST",
            "/api/v1/improvement/mode",
            &headers,
            Some(r#"{"mode":"FULL_AUTO","owner":true}"#),
        );
        assert_eq!(code, 401, "{headers:?}: {body}");
        assert!(body.contains("owner_required"), "{body}");
    }

    // The mode did not move.
    let (_, body) = request(&server.base, "GET", "/api/v1/improvement/mode", &[], None);
    let status: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(status["mode"], "MANUAL");
    assert_eq!(status["state"], "unavailable");
}
