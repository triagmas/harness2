//! R02.1 / L02: a real tool call, offline, observed from the binary to the run record.
//!
//! The model is a deterministic loopback HTTP stub: it returns one `tool` block on its first
//! answer and a final answer on the next request. Everything between the two is the real path of
//! the lab: `harness run` routes a skill, the provider parses the block, the permission rules
//! decide, the Rust dispatcher reads a file inside a disposable fixture root, and the run record
//! stores name, arguments, verdict and output. No cloud endpoint or real key is involved.
//!
//! The denial case is separate on purpose: a refused call must still be parsed and recorded, but
//! must not reach the dispatcher, so a run that claims `denied` without the step is not evidence.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A fresh temporary directory owned by the test; removed on drop.
struct ScratchDir {
    path: PathBuf,
}

impl Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Creates a directory that did not exist before, retrying with a new name on collision.
fn scratch(name: &str) -> ScratchDir {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "harness-tool-e2e-{name}-{}-{id}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return ScratchDir { path },
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("create scratch root {}: {err}", path.display()),
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => seen.extend_from_slice(&chunk[..read]),
        }
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length = text
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().to_string())
                })
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            if seen.len() >= head_end + 4 + length {
                break;
            }
        }
    }
    seen
}

/// A loopback endpoint that answers with the text the closure picks for request number `n`.
///
/// The answer is delivered as an SSE stream, so the provider uses exactly one request per model
/// turn: a JSON answer to a streaming request would be retried the plain way and the script would
/// see two requests where the harness made one.
struct TestServer {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(reply: impl Fn(usize) -> String + Send + 'static) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&bodies);
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut number = 0usize;
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // A nonblocking listener can hand out a nonblocking socket on Windows.
                        let _ = stream.set_nonblocking(false);
                        let request = read_request(&mut stream);
                        number += 1;
                        let text = String::from_utf8_lossy(&request).to_string();
                        if let Some(body) = text.find("\r\n\r\n").map(|at| &text[at + 4..])
                            && let Ok(mut bodies) = recorded.lock()
                        {
                            bodies.push(body.to_string());
                        }
                        let answer = reply(number);
                        let chunk = serde_json::json!({
                            "choices": [{"delta": {"content": answer}}]
                        });
                        let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        TestServer {
            url: format!("http://{addr}/v1"),
            bodies,
            stop,
            handle: Some(handle),
        }
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies
            .lock()
            .map(|bodies| bodies.clone())
            .unwrap_or_default()
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.bodies().len()
    }
}

const TOOL_GUIDANCE: &str = r#"# Инструменты

Проси инструмент блоком ```tool с JSON внутри:

```tool
{"name": "read", "arguments": {"path": "src/notes.txt"}}
```

Ответ без такого блока — финальный. Путь относительный, от корня проекта.
"#;

const SKILL: &str = r#"---
name: notes-check
description: Проверка заметок проекта
triggers: заметки, строки
---

Прочитай `src/notes.txt` и назови его содержимое.
"#;

fn fixture(name: &str, permissions: &str) -> ScratchDir {
    let root = scratch(name);
    let harness = root.join(".harness");
    std::fs::create_dir_all(harness.join("skills/notes-check")).expect("skill dir");
    std::fs::create_dir_all(harness.join("tool_descriptions")).expect("tool dir");
    std::fs::create_dir_all(root.join("src")).expect("src dir");
    std::fs::write(
        root.join("AGENTS.md"),
        "# fixture\n\nПроект для offline-теста.\n",
    )
    .expect("instructions");
    std::fs::write(
        root.join("src/notes.txt"),
        "первая строка\nвторая строка\nтретья строка\n",
    )
    .expect("notes");
    std::fs::write(root.join("src/secret.txt"), "совершенно секретная строка\n").expect("secret");
    std::fs::write(
        harness.join("systemprompt.md"),
        "# Система\n\nТы работаешь через инструменты.\n",
    )
    .expect("system prompt");
    std::fs::write(
        harness.join("tool_descriptions/tool_guidance.md"),
        TOOL_GUIDANCE,
    )
    .expect("tool guidance");
    std::fs::write(harness.join("skills/notes-check/SKILL.md"), SKILL).expect("skill");
    std::fs::write(harness.join("permissions.yaml"), permissions).expect("permissions");
    std::fs::write(
        harness.join("harness.yaml"),
        "name: tool-call-e2e\n\
         always_on:\n\
         \x20 - systemprompt.md\n\
         \x20 - tool_descriptions/tool_guidance.md\n\
         always_on_max: 8000\n\
         skills_dir: skills\n\
         sub_agents_dir: sub_agents\n\
         scripts_dir: scripts\n\
         project_instructions: AGENTS.md\n\
         router_max_skills: 3\n\
         context_budget_tokens: 32000\n\
         context_keep_recent: 6\n\
         provider:\n\
         \x20 api_key_env: HARNESS_API_KEY\n",
    )
    .expect("manifest");
    root
}

fn run_harness(root: &Path, url: &str, message: &str) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    for name in [
        "HARNESS_BASE_URL",
        "HARNESS_MODEL",
        "HARNESS_API_KEY",
        "HARNESS_MAX_MODEL_REQUESTS",
        "HARNESS_LIVE_PILOT_ALLOW",
        "HARNESS_MODEL_LOG",
    ] {
        command.env_remove(name);
    }
    command
        .arg("run")
        .arg("--root")
        .arg(root)
        .arg("--message")
        .arg(message)
        .arg("--no-ask")
        .args(["--max-steps", "4"])
        .env("HARNESS_BASE_URL", url)
        .env("HARNESS_MODEL", "r021-offline-stub")
        .env("HARNESS_API_KEY", "offline-test-key");
    command.output().expect("run harness")
}

/// The one turn of the one run: `runs/<id>/rollouts/001.md`.
fn rollout(root: &Path) -> String {
    let runs = root.join("runs");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&runs)
        .expect("runs dir")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(dirs.len(), 1, "expected one run under {}", runs.display());
    std::fs::read_to_string(dirs.remove(0).join("rollouts/001.md")).expect("rollout")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

const ALLOW_ALL_READ: &str = "allow:\n  - \"read:*\"\ndeny: []\n";

#[test]
fn a_real_tool_call_runs_and_is_recorded() {
    let root = fixture("allowed", ALLOW_ALL_READ);
    let server = TestServer::start(|number| match number {
        1 => "Проверю файл.\n\n```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \
              \"src/notes.txt\"}}\n```\n"
            .to_string(),
        _ => "В src/notes.txt три строки: первая, вторая и третья.".to_string(),
    });
    let output = run_harness(
        &root,
        &server.url,
        "Проверь заметки и прочитай src/notes.txt",
    );
    let bodies = server.bodies();
    let requests = server.shutdown();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );
    assert!(
        text(&output.stdout).contains("router → notes-check"),
        "the local router must pick the skill: {}",
        text(&output.stdout)
    );

    let rollout = rollout(&root);
    assert!(
        rollout.contains("## Роутер\n\nrouter → notes-check"),
        "{rollout}"
    );
    assert!(
        rollout.contains("## Шаг 1: read src/notes.txt"),
        "the call and its name are not in the record:\n{rollout}"
    );
    assert!(
        rollout.contains("Решение прав: allow; выполнено"),
        "the permission verdict is not in the record:\n{rollout}"
    );
    assert!(
        rollout.contains("\"path\": \"src/notes.txt\""),
        "the arguments are not in the record:\n{rollout}"
    );
    assert!(
        rollout.contains("третья строка"),
        "the real tool output is not in the record:\n{rollout}"
    );
    assert!(
        rollout.contains("## Ответ\n\nВ src/notes.txt три строки"),
        "the final answer is not in the record:\n{rollout}"
    );
    let tool_calls = rollout.matches("## Шаг ").count();
    assert!(tool_calls >= 1, "tool_calls = {tool_calls}, expected >= 1");

    assert_eq!(requests, 2, "one tool step, one final answer");
    assert!(
        bodies[0].contains("notes-check") && bodies[0].contains("Прочитай `src/notes.txt`"),
        "the routed skill body must reach the model:\n{}",
        bodies[0]
    );
    assert!(
        bodies[1].contains("Tool result (read)") && bodies[1].contains("третья строка"),
        "the dispatcher's output must come back to the model:\n{}",
        bodies[1]
    );
}

#[test]
fn a_denied_tool_call_is_recorded_and_does_not_read_the_file() {
    let root = fixture(
        "denied",
        "allow:\n  - \"read:*\"\ndeny:\n  - \"read:src/secret.txt\"\n",
    );
    let server = TestServer::start(|number| match number {
        1 => "Проверю файл.\n\n```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \
              \"src/secret.txt\"}}\n```\n"
            .to_string(),
        _ => "Чтение запрещено правилами проекта: проверить не удалось.".to_string(),
    });
    let output = run_harness(&root, &server.url, "Проверь заметки и скажи, что в них");
    let bodies = server.bodies();
    let requests = server.shutdown();

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );

    let rollout = rollout(&root);
    assert!(
        rollout.contains("## Шаг 1: read src/secret.txt"),
        "a refused call is still a parsed call and must be recorded:\n{rollout}"
    );
    assert!(
        rollout.contains("Решение прав: deny; не выполнено"),
        "the denial must be the recorded verdict:\n{rollout}"
    );
    assert!(
        rollout.contains("\"path\": \"src/secret.txt\""),
        "the refused arguments are not in the record:\n{rollout}"
    );
    assert!(
        !rollout.contains("совершенно секретная строка"),
        "a denied read must not expose the file:\n{rollout}"
    );
    assert!(
        rollout.contains("## Ответ\n\nЧтение запрещено правилами проекта: проверить не удалось."),
        "{rollout}"
    );
    let tool_calls = rollout.matches("## Шаг ").count();
    assert!(tool_calls >= 1, "tool_calls = {tool_calls}, expected >= 1");

    assert_eq!(requests, 2, "one tool step, one final answer");
    assert!(
        bodies[1].contains("denied") && !bodies[1].contains("совершенно секретная строка"),
        "the model must be told `denied`, and not the contents:\n{}",
        bodies[1]
    );
}
