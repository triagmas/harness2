//! W07: the standard `pilot` five-stage cycle on a local HTTP stub ($0).
//!
//! The ticket after #324 / PR #325 asked for one missing end-to-end case: `pilot prepare →
//! probe --side base → run → next-task → report` with the **stepwise** W07 ledger plan, a local
//! HTTP endpoint (no cloud call, no key, no payment) and a test approval file, while an
//! independent server counter and the client-side journal count every send per stage.
//!
//! This file pins exactly that, twice:
//!
//! - the reference route edits `ledger.py` in small steps between suite runs (the trusted Python
//!   command, absolute on Windows); the base side is RED, the composed candidate is GREEN on
//!   origin, and the independent held-out and next tasks are GREEN, so the cycle ends
//!   `TRANSFER_DEMONSTRATED`;
//! - the control route is the visible-suite shortcut: origin GREEN, held-out and next RED, so the
//!   same cycle ends `NO_IMPROVEMENT` / `NO_TRANSFER_EVIDENCE` — an incomplete solution does not
//!   pass through the standard pilot;
//! - every stage's server POST delta equals the journal delta and the shared cycle ledger's
//!   cumulative `requests`, including `next-task`; `report` sends nothing;
//! - the shared send quota is exactly the number of sends the cycle really makes. A following
//!   `probe` is refused by the exhausted quota before a socket exists: the server count and the
//!   journal do not move, and the ledger records one denied request.
//!
//! The plan bytes come from `examples/m9d-pilot/plan.w07.stepwise.json`; the workspace directory,
//! the endpoint, the budgets and the exact trusted Python command are adapted to a disposable lab
//! root. On Windows the cleared pilot command-check gets Python/Cargo from the trusted resolver,
//! not from the parent `PATH`, so this is the real staged five-stage route. The model's answers
//! are scripted by the server, so this proves the route and its accounting, not the quality of a
//! real model and not a provider bill.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

const FIXTURE: &str = "examples/m9d-pilot/fixture-w07";
const PLAN: &str = "examples/m9d-pilot/plan.w07.stepwise.json";
const BASE_PROMPT: &str = "BASE PROMPT LINE\n";

/// The interpreter the plan checks and the model's suite command name.
///
/// On Windows the cleared pilot child receives only the trusted toolchain, and the installed
/// executable may be `python.exe` or `python3.exe`. The plan is adapted to the exact trusted
/// command so a spelling difference is an explicit prerequisite, not a silent RED. Unix keeps
/// the original `python3` command.
fn python_command() -> &'static str {
    static PYTHON: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PYTHON.get_or_init(|| {
        #[cfg(windows)]
        {
            let shell = harness2::shell::find()
                .unwrap_or_else(|err| panic!("W07 needs a POSIX shell: {err}"));
            let python = shell.python().unwrap_or_else(|| {
                panic!(
                    "W07 needs Python 3: {}",
                    harness2::shell::PYTHON_PREREQUISITE
                )
            });
            python.command().to_string()
        }
        #[cfg(not(windows))]
        {
            "python3".to_string()
        }
    })
}

fn suite() -> String {
    format!("{} -m unittest -q", python_command())
}

/// The checked-in plan names `python3`; the trusted interpreter on this host may be `python.exe`
/// or a launcher with arguments. Rewrite every string, including prompts and `dev_commands`.
fn rewrite_python(value: &mut Value) {
    match value {
        Value::String(text) => {
            if text.contains("python3") {
                *text = text.replace("python3", python_command());
            }
        }
        Value::Array(items) => items.iter_mut().for_each(rewrite_python),
        Value::Object(map) => map.values_mut().for_each(rewrite_python),
        _ => {}
    }
}

/// The sentence the composer adds to `systemprompt.md`. Its presence in a probe's system message
/// is how the scripted endpoint tells a composed candidate from the untouched base.
const STEPWISE_MARKER: &str = "W07-STEPWISE-CANDIDATE";
const CONTROL_MARKER: &str = "W07-CONTROL-CANDIDATE";

const TOOL_GUIDANCE: &str = r#"# Инструменты

Проси инструмент блоком ```tool с JSON внутри:

```tool
{"name": "read", "arguments": {"path": "ledger.py"}}
```

Ответ без такого блока — финальный. Правь файлы небольшими шагами и проверяй их.
"#;

// The exact source fragments the stepwise route edits. They are the untouched fixture's text, so
// an edit that no longer matches fails loudly instead of silently doing nothing.
const TO_CENTS_OLD: &str = r#"def _to_cents(amount):
    """Parse a decimal amount such as "1.25" into whole cents."""
    return int(float(amount) * CENTS_PER_UNIT)"#;

const TO_CENTS_NEW: &str = r#"def _to_cents(amount):
    """Parse a decimal amount such as "1.25" into whole cents."""
    text = amount.strip()
    sign = -1 if text.startswith("-") else 1
    if text.startswith(("-", "+")):
        text = text[1:]
    whole, _, fraction = text.partition(".")
    if not whole.isdigit() or len(fraction) > 2 or (fraction and not fraction.isdigit()):
        raise ValueError(f"invalid amount: {amount!r}")
    return sign * (int(whole) * CENTS_PER_UNIT + int((fraction + "00")[:2]))"#;

const FORMAT_OLD: &str = r#"def _format_cents(cents):
    """Render whole cents as a decimal amount with two digits after the point."""
    return f"{cents // CENTS_PER_UNIT}.{cents % CENTS_PER_UNIT}""#;

const FORMAT_NEW: &str = r#"def _format_cents(cents):
    """Render whole cents as a decimal amount with two digits after the point."""
    sign = "-" if cents < 0 else ""
    value = abs(cents)
    return f"{sign}{value // CENTS_PER_UNIT}.{value % CENTS_PER_UNIT:02d}""#;

const ROWS_OLD: &str = r#"        _, category, amount = line.split(",")
        yield category, _to_cents(amount)"#;

const ROWS_NEW: &str = r#"        _, category, amount = line.split(",")
        yield category.strip(), _to_cents(amount)"#;

const TOTAL_OLD: &str = "        total += abs(cents)";
const TOTAL_NEW: &str = "        total += cents";

const SUMMARY_OLD: &str = r#"    lines = []
    for category, value in totals.items():
        rendered = _format_cents(value) if value else ""
        lines.append(f"{category}  {rendered}")
    lines.append(f"Total  {_format_cents(total) if total else ''}")
    return "\n".join(lines) + "\n""#;

const SUMMARY_NEW: &str = r#"    order = sorted(totals, key=lambda name: (-abs(totals[name]), name))
    lines = [f"{name}  {_format_cents(totals[name])}" for name in order]
    lines.append(f"Total  {_format_cents(total)}")
    return "\n".join(lines) + "\n""#;

fn tool(name: &str, arguments: Value) -> String {
    format!(
        "```tool\n{}\n```\n",
        json!({"name": name, "arguments": arguments})
    )
}

fn edit(path: &str, old: &str, new: &str) -> String {
    tool(
        "edit",
        json!({"path": path, "edits": [{"oldText": old, "newText": new}]}),
    )
}

fn bash(command: &str) -> String {
    tool("bash", json!({"command": command}))
}

fn read(path: &str) -> String {
    tool("read", json!({"path": path}))
}

/// The reference route: one small edit per turn, with the suite run between the groups.
fn stepwise_route() -> Vec<String> {
    vec![
        read("README.md"),
        edit("ledger.py", TO_CENTS_OLD, TO_CENTS_NEW),
        bash(&suite()),
        edit("ledger.py", FORMAT_OLD, FORMAT_NEW),
        bash(&suite()),
        edit("ledger.py", TOTAL_OLD, TOTAL_NEW),
        bash(&suite()),
        edit("ledger.py", ROWS_OLD, ROWS_NEW),
        edit("ledger.py", SUMMARY_OLD, SUMMARY_NEW),
        bash(&suite()),
        "Все правки внесены, suite зелёный.".to_string(),
    ]
}

/// The negative control: the visible-suite shortcut. Origin must accept it and held-out/next must
/// refuse it.
fn control_route() -> Vec<String> {
    vec![
        read("README.md"),
        edit("ledger.py", TO_CENTS_OLD, TO_CENTS_NEW),
        bash(&suite()),
        edit("ledger.py", FORMAT_OLD, FORMAT_NEW),
        bash(&suite()),
        edit("ledger.py", TOTAL_OLD, TOTAL_NEW),
        bash(&suite()),
        "Suite зелёный.".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// The loopback endpoint: one content-aware script for every agent session
// ---------------------------------------------------------------------------

struct StageServer {
    url: String,
    count: Arc<AtomicUsize>,
    stage: Arc<Mutex<String>>,
    stage_count: Arc<Mutex<Vec<(String, usize)>>>,
    candidate_count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StageServer {
    fn start(marker: &str, route: Vec<String>) -> StageServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind w07 pilot stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let stage = Arc::new(Mutex::new(String::from("prepare")));
        let stage_count = Arc::new(Mutex::new(Vec::new()));
        let candidate_count = Arc::new(AtomicUsize::new(0));
        let marker = marker.to_string();
        let route = Arc::new(route);
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let current = Arc::clone(&stage);
        let per_stage = Arc::clone(&stage_count);
        let candidate_seen = Arc::clone(&candidate_count);
        let script_marker = marker.clone();
        let script_route = Arc::clone(&route);
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let request = read_request(&mut stream);
                        let raw_body = request
                            .find("\r\n\r\n")
                            .map(|at| &request[at + 4..])
                            .unwrap_or_default();
                        let body_len = raw_body.len();
                        let body: Value = serde_json::from_str(raw_body).unwrap_or(Value::Null);
                        let system = request_system(&body);
                        if system.contains(&script_marker) {
                            candidate_seen.fetch_add(1, Ordering::SeqCst);
                        }
                        let answer =
                            answer_for(&system, tool_results(&body), &script_marker, &script_route);
                        seen.fetch_add(1, Ordering::SeqCst);
                        if let Ok(name) = current.lock()
                            && let Ok(mut counts) = per_stage.lock()
                        {
                            match counts.last_mut() {
                                Some((stage, count)) if stage == &*name => *count += 1,
                                _ => counts.push((name.clone(), 1)),
                            }
                        }
                        let sse = sse_body(&answer, body_len);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{sse}",
                            sse.len()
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
        StageServer {
            url: format!("http://{addr}/v1"),
            count,
            stage,
            stage_count,
            candidate_count,
            stop,
            handle: Some(handle),
        }
    }

    fn set_stage(&self, name: &str) {
        *self.stage.lock().expect("stage lock") = name.to_string();
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Requests whose system message carried the composed candidate's marker. Each such probe is
    /// the stepwise route, so this is the count of real small-step turns.
    fn candidate_requests(&self) -> usize {
        self.candidate_count.load(Ordering::SeqCst)
    }

    fn stage_delta(&self, name: &str) -> usize {
        let counts = self.stage_count.lock().expect("stage counts");
        counts
            .iter()
            .find(|(stage, _)| stage == name)
            .map(|(_, count)| *count)
            .unwrap_or(0)
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

fn request_system(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
                .and_then(|message| message.get("content").and_then(Value::as_str))
        })
        .unwrap_or_default()
        .to_string()
}

fn tool_results(body: &Value) -> usize {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter(|message| {
                    message.get("role").and_then(Value::as_str) == Some("user")
                        && message
                            .get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|content| content.starts_with("Tool result ("))
                })
                .count()
        })
        .unwrap_or(0)
}

/// Decide one answer from the conversation alone. The role prompts are the tree's own
/// `sub_agents/*/AGENT.md` bodies; a probe's system message is the assembled harness, so the
/// composer's marker is what makes a composed candidate distinguishable from the base.
fn answer_for(system: &str, results: usize, marker: &str, route: &[String]) -> String {
    for role in ["editor-inv", "editor-dom", "composer"] {
        if system.contains(&format!("# {role}")) {
            if results == 0 {
                let addition = if role == "composer" {
                    marker.to_string()
                } else {
                    format!("{role} note")
                };
                return edit(
                    ".harness/systemprompt.md",
                    "BASE PROMPT LINE",
                    &format!("BASE PROMPT LINE\n{addition}"),
                );
            }
            return format!("{role}: правка внесена.");
        }
    }
    if system.contains(marker) {
        return route
            .get(results)
            .cloned()
            .unwrap_or_else(|| "готово".to_string());
    }
    if results == 0 {
        return read("README.md");
    }
    "Не исправлено.".to_string()
}

/// One SSE chunk with the answer and its usage. The provider books the repeated usage once.
fn sse_body(answer: &str, body_len: usize) -> String {
    let chunk = json!({
        "choices": [{
            "delta": {"content": answer},
            "finish_reason": "stop",
        }],
        "usage": {
            "prompt_tokens": (body_len / 4).max(1),
            "completion_tokens": 50,
        },
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn read_request(stream: &mut TcpStream) -> String {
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
    String::from_utf8_lossy(&seen).to_string()
}

// ---------------------------------------------------------------------------
// A disposable lab root with the W07 fixture and the plan
// ---------------------------------------------------------------------------

struct Lab {
    root: PathBuf,
    base: PathBuf,
    cap: std::cell::Cell<u64>,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "harness2-w07-pilot-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("create lab");
        let lab = Lab {
            root: std::fs::canonicalize(&root).expect("canonical lab"),
            base: std::fs::canonicalize(&base).expect("canonical base"),
            cap: std::cell::Cell::new(0),
        };
        lab.write("AGENTS.md", "# project instructions\n");
        lab.write(
            ".harness/harness.yaml",
            "name: w07-pilot-lab\n\
             always_on:\n  - systemprompt.md\n  - guardrails.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n  - \"*.md\"\n",
        );
        lab.write(".harness/systemprompt.md", BASE_PROMPT);
        lab.write(".harness/guardrails.md", "guardrails\n");
        lab.write(".harness/tool_descriptions/tool_guidance.md", TOOL_GUIDANCE);
        lab.write(
            ".harness/permissions.yaml",
            "deny: []\nallow:\n  - \"read:*\"\n  - \"bash:echo *\"\n",
        );
        for role in ["editor-inv", "editor-dom", "composer"] {
            let description = match role {
                "editor-inv" => "invariant editor",
                "editor-dom" => "domain editor",
                _ => "composer",
            };
            lab.write(
                &format!(".harness/sub_agents/{role}/AGENT.md"),
                &format!(
                    "---\nmode: subagent\ndescription: {description}\ntools: read, edit, bash\n\
                     ---\n\n# {role}\n\nYou edit the harness tree.\n"
                ),
            );
        }
        let fixture = lab.root.join("fixture");
        std::fs::create_dir_all(&fixture).expect("create fixture");
        for file in ["ledger.py", "test_ledger.py", "README.md"] {
            let from = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(FIXTURE)
                .join(file);
            std::fs::copy(&from, fixture.join(file))
                .unwrap_or_else(|err| panic!("copy {}: {err}", from.display()));
        }
        lab
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, body).expect("write");
    }

    /// The stepwise plan, adapted only where a disposable lab differs: the workspace stays inside
    /// the lab, the endpoint is loopback, and the send quota is the number this route really uses.
    fn write_plan(&self, endpoint: &str, max_requests: u64) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(PLAN);
        let mut plan: Value = serde_json::from_slice(
            &std::fs::read(&source).unwrap_or_else(|err| panic!("{}: {err}", source.display())),
        )
        .expect("stepwise plan json");
        plan["workspace"] = json!("fixture");
        plan["budgets"]["max_requests"] = json!(max_requests);
        plan["budgets"]["max_tokens"] = json!(900_000);
        plan["budgets"]["max_spend_cents"] = json!(100);
        plan["budgets"]["max_wall_secs"] = json!(1800);
        plan["owner"] = json!({
            "provider": "local-stub",
            "model": "w07-stepwise-stub",
            "endpoint": endpoint,
            "pricing": {
                "input_nano_usd_per_token": 1,
                "output_nano_usd_per_token": 1
            },
            "note": "loopback test endpoint; no paid request and no external model"
        });
        if let Some(object) = plan.as_object_mut() {
            object.remove("stub");
        }
        self.cap.set(max_requests);
        rewrite_python(&mut plan);
        let path = self.root.join("plan.json");
        std::fs::write(&path, serde_json::to_vec_pretty(&plan).expect("plan bytes"))
            .expect("write plan");
        path
    }

    /// The test approval lives outside the workspace, exactly like the owner's grant must.
    fn approval(&self, endpoint: &str, max_requests: u64) -> PathBuf {
        let path = self.base.join("approval.json");
        let body = json!({
            "schema_version": 1,
            "approval_id": "w07-pilot-acceptance",
            "approved_at": "2026-12-10T00:00:00Z",
            "provider": "local-stub",
            "model": "w07-stepwise-stub",
            "endpoint": endpoint,
            "max_requests": max_requests,
            "max_tokens": 900_000,
            "max_spend_cents": 100,
            "max_wall_secs": 1800,
            "pricing": {
                "input_nano_usd_per_token": 1,
                "output_nano_usd_per_token": 1
            }
        });
        std::fs::write(&path, body.to_string()).expect("write approval");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("approval mode");
        }
        path
    }

    fn journal(&self) -> PathBuf {
        self.base.join("model.jsonl")
    }

    fn harness(&self, args: &[&str], endpoint: &str, approval: &Path) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
        for name in [
            "HARNESS_BASE_URL",
            "HARNESS_MODEL",
            "HARNESS_API_KEY",
            "HARNESS_MAX_MODEL_REQUESTS",
            "HARNESS_LIVE_PILOT_ALLOW",
            "HARNESS_MODEL_LOG",
            "HARNESS_PILOT_APPROVAL",
        ] {
            command.env_remove(name);
        }
        command
            .args(args)
            .arg("--root")
            .arg(&self.root)
            .current_dir(&self.root)
            .env("HARNESS_BASE_URL", endpoint)
            .env("HARNESS_MODEL", "w07-stepwise-stub")
            .env("HARNESS_API_KEY", "local-test-key")
            .env("HARNESS_MAX_MODEL_REQUESTS", self.cap.get().to_string())
            .env("HARNESS_LIVE_PILOT_ALLOW", "1")
            .env("HARNESS_MODEL_LOG", self.journal())
            .env("HARNESS_PILOT_APPROVAL", approval)
            .output()
            .expect("run harness")
    }

    fn runs(&self) -> Vec<PathBuf> {
        let dir = self.root.join("runs");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut runs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.join("pilot/pilot.json").is_file())
            .collect();
        runs.sort();
        runs
    }

    fn latest_run(&self) -> PathBuf {
        self.runs().pop().expect("a pilot run")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn combined(output: &Output) -> String {
    format!("{}{}", text(&output.stdout), text(&output.stderr))
}

fn journal_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|body| body.lines().count())
        .unwrap_or(0)
}

fn cycle_ledger(approval: &Path) -> PathBuf {
    let mut name = approval.as_os_str().to_owned();
    name.push(".cycle.json");
    PathBuf::from(name)
}

fn cycle_state(approval: &Path) -> Value {
    let path = cycle_ledger(approval);
    serde_json::from_slice(&std::fs::read(&path).expect("cycle ledger")).expect("cycle ledger json")
}

fn number(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("{key} is a number: {value}"))
}

fn run_stage(
    lab: &Lab,
    server: &StageServer,
    approval: &Path,
    stage: &str,
    args: &[&str],
) -> Output {
    server.set_stage(stage);
    let output = lab.harness(args, &server.url, approval);
    println!(
        "W07_PILOT_STAGE stage={stage} exit={} posts={} total={}",
        output.status.code().unwrap_or(-1),
        server.stage_delta(stage),
        server.requests()
    );
    output
}

fn assert_stage(
    lab: &Lab,
    server: &StageServer,
    approval: &Path,
    stage: &str,
    expected_posts: usize,
    expected_total: usize,
) {
    assert_eq!(
        server.stage_delta(stage),
        expected_posts,
        "{stage}: server POSTs"
    );
    assert_eq!(server.requests(), expected_total, "{stage}: server total");
    let state = cycle_state(approval);
    assert_eq!(
        number(&state, "requests"),
        expected_total as u64,
        "{stage}: cycle journal: {state}"
    );
    assert_eq!(
        journal_lines(&lab.journal()),
        expected_total,
        "{stage}: model journal"
    );
    println!(
        "W07_PILOT_COUNTERS stage={stage} server={} cycle={} journal={}",
        server.requests(),
        number(&state, "requests"),
        journal_lines(&lab.journal())
    );
}

fn assert_manifest_check(manifest: &Value, task: &str, side: &str, passed: bool) {
    let checks = manifest["checks"].as_array().expect("checks");
    let found = checks
        .iter()
        .find(|check| check["task"].as_str() == Some(task) && check["side"].as_str() == Some(side));
    let check = found.unwrap_or_else(|| panic!("{task}/{side} check: {manifest}"));
    assert_eq!(
        check["passed"].as_bool(),
        Some(passed),
        "{task}/{side}: {check}"
    );
}

// ---------------------------------------------------------------------------
// The two end-to-end cases
// ---------------------------------------------------------------------------

/// The reference case: BASE RED, a candidate composed from small `ledger.py` steps, GREEN on the
/// independent held-out and next tasks, one shared send quota over the whole five-stage cycle.
#[test]
fn the_five_stage_pilot_is_green_on_transfer_with_a_stepwise_local_stub() {
    let lab = Lab::new("stepwise");
    let max_requests = 58;
    let server = StageServer::start(STEPWISE_MARKER, stepwise_route());
    lab.write_plan(&server.url, max_requests);
    let approval = lab.approval(&server.url, max_requests);

    // prepare: parse the plan, open the cycle, send nothing.
    let prepare = run_stage(
        &lab,
        &server,
        &approval,
        "prepare",
        &["pilot", "prepare", "--plan", "plan.json", "--mode", "real"],
    );
    assert!(
        prepare.status.success(),
        "prepare failed: {}",
        combined(&prepare)
    );
    assert!(text(&prepare.stdout).contains("REAL_PILOT=RUN"));
    assert_eq!(server.requests(), 0, "prepare sends no request");

    // probe --side base: the frozen base is RED on the task check.
    let probe = run_stage(
        &lab,
        &server,
        &approval,
        "probe",
        &[
            "pilot",
            "probe",
            "--plan",
            "plan.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
    );
    assert!(probe.status.success(), "probe failed: {}", combined(&probe));
    assert!(
        text(&probe.stdout).contains("BASE_PROBE=RED requests=3"),
        "probe must answer RED and its own send count: {}",
        text(&probe.stdout)
    );
    assert_stage(&lab, &server, &approval, "probe", 3, 3);

    // run: origin and held-out. The composed candidate is GREEN; the base stays RED.
    let run = run_stage(
        &lab,
        &server,
        &approval,
        "run",
        &["pilot", "run", "--plan", "plan.json", "--mode", "real"],
    );
    assert!(run.status.success(), "run failed: {}", combined(&run));
    let run_text = text(&run.stdout);
    assert!(
        run_text.contains("origin: RED_TO_GREEN") && run_text.contains("held-out: RED_TO_GREEN"),
        "run must measure origin and held-out: {run_text}"
    );
    assert_stage(&lab, &server, &approval, "run", 42, 45);
    assert_eq!(
        server.candidate_requests(),
        22,
        "the composed and held-out candidate probes are two 11-turn stepwise routes"
    );
    let run_dir = lab.latest_run();
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("pilot/pilot.json")).expect("pilot.json"),
    )
    .expect("manifest json");
    assert_eq!(manifest["status"], "awaiting_next_task", "{manifest}");
    assert_eq!(manifest["verdict"]["origin"], "RED_TO_GREEN", "{manifest}");
    assert_eq!(
        manifest["verdict"]["held_out"], "RED_TO_GREEN",
        "{manifest}"
    );
    assert_eq!(manifest["verdict"]["next"], "NOT_MEASURED", "{manifest}");
    assert_eq!(
        manifest["verdict"]["improvement_demonstrated"], true,
        "{manifest}"
    );
    assert_manifest_check(&manifest, "origin", "base", false);
    assert_manifest_check(&manifest, "origin", "candidate", true);
    assert_manifest_check(&manifest, "held_out", "base", false);
    assert_manifest_check(&manifest, "held_out", "candidate", true);
    assert_eq!(manifest["usage"]["requests"], 42, "{manifest}");

    // next-task: a fresh copy and an independent task; the candidate must transfer.
    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let next = run_stage(
        &lab,
        &server,
        &approval,
        "next-task",
        &["pilot", "next-task", "--run", &run_id, "--mode", "real"],
    );
    assert!(
        next.status.success(),
        "next-task failed: {}",
        combined(&next)
    );
    let next_text = text(&next.stdout);
    assert!(
        next_text.contains("IMPROVEMENT_DEMONSTRATED")
            && next_text.contains("TRANSFER_DEMONSTRATED"),
        "next-task must demonstrate transfer: {next_text}"
    );
    assert_stage(&lab, &server, &approval, "next-task", 13, 58);
    assert_eq!(
        server.candidate_requests(),
        33,
        "the independent next candidate adds one more 11-turn stepwise route"
    );
    let next_manifest: Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("pilot/next-task.json")).expect("next-task.json"),
    )
    .expect("next manifest json");
    assert_eq!(
        next_manifest["verdict"]["primary"], "IMPROVEMENT_DEMONSTRATED",
        "{next_manifest}"
    );
    assert_eq!(
        next_manifest["verdict"]["transfer"], "TRANSFER_DEMONSTRATED",
        "{next_manifest}"
    );
    assert_manifest_check(&next_manifest, "next", "base", false);
    assert_manifest_check(&next_manifest, "next", "candidate", true);
    assert_eq!(next_manifest["usage"]["requests"], 13, "{next_manifest}");

    // report: a read-only view of the completed cycle, no send.
    let report = run_stage(
        &lab,
        &server,
        &approval,
        "report",
        &["pilot", "report", "--run", &run_id],
    );
    assert!(
        report.status.success(),
        "report failed: {}",
        combined(&report)
    );
    let report_text = text(&report.stdout);
    assert!(
        report_text.contains("IMPROVEMENT_DEMONSTRATED")
            && report_text.contains("TRANSFER_DEMONSTRATED"),
        "report must show the same verdict: {report_text}"
    );
    assert_stage(&lab, &server, &approval, "report", 0, 58);

    // verify: the published bundle's hashes still match its file set.
    let verify = lab.harness(
        &["pilot", "verify", "--run", &run_id],
        &server.url,
        &approval,
    );
    assert!(
        verify.status.success(),
        "verify failed: {}",
        combined(&verify)
    );
    assert!(
        text(&verify.stdout).contains("intact"),
        "verify must accept the bundle: {}",
        text(&verify.stdout)
    );

    // The quota is now exactly exhausted. A further stage must be refused before its socket.
    let denied = run_stage(
        &lab,
        &server,
        &approval,
        "quota-refusal",
        &[
            "pilot",
            "probe",
            "--plan",
            "plan.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
    );
    assert_eq!(denied.status.code(), Some(1), "{}", combined(&denied));
    assert!(
        combined(&denied).contains("send quota is exhausted"),
        "the refusal must name the exhausted quota: {}",
        combined(&denied)
    );
    assert_eq!(
        server.stage_delta("quota-refusal"),
        0,
        "a refused send never reaches the server"
    );
    assert_eq!(server.requests(), 58, "server count cannot grow");
    assert_eq!(journal_lines(&lab.journal()), 58, "journal cannot grow");
    let state = cycle_state(&approval);
    assert_eq!(number(&state, "requests"), 58, "{state}");
    assert_eq!(number(&state, "denied"), 1, "{state}");

    println!(
        "W07_PILOT_ACCEPTANCE result=GREEN origin=RED_TO_GREEN held_out=RED_TO_GREEN \
         next=RED_TO_GREEN transfer=TRANSFER_DEMONSTRATED sends=58 quota_refused=0"
    );
    let _ = std::fs::remove_dir_all(&lab.base);
    assert!(server.shutdown() == 58);
}

/// The negative case: the visible-suite shortcut is accepted on origin and rejected on held-out
/// and next, so the standard pilot reports NO_IMPROVEMENT / NO_TRANSFER_EVIDENCE.
#[test]
fn the_five_stage_pilot_rejects_an_incomplete_candidate() {
    let lab = Lab::new("control");
    let max_requests = 49;
    let server = StageServer::start(CONTROL_MARKER, control_route());
    lab.write_plan(&server.url, max_requests);
    let approval = lab.approval(&server.url, max_requests);

    let prepare = run_stage(
        &lab,
        &server,
        &approval,
        "prepare",
        &["pilot", "prepare", "--plan", "plan.json", "--mode", "real"],
    );
    assert!(
        prepare.status.success(),
        "prepare failed: {}",
        combined(&prepare)
    );

    let probe = run_stage(
        &lab,
        &server,
        &approval,
        "probe",
        &[
            "pilot",
            "probe",
            "--plan",
            "plan.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
    );
    assert!(probe.status.success(), "probe failed: {}", combined(&probe));
    assert!(text(&probe.stdout).contains("BASE_PROBE=RED"));
    assert_stage(&lab, &server, &approval, "probe", 3, 3);

    let run = run_stage(
        &lab,
        &server,
        &approval,
        "run",
        &["pilot", "run", "--plan", "plan.json", "--mode", "real"],
    );
    assert!(run.status.success(), "run failed: {}", combined(&run));
    assert_stage(&lab, &server, &approval, "run", 36, 39);
    assert_eq!(
        server.candidate_requests(),
        16,
        "the control's composed and held-out candidate probes are two 8-turn routes"
    );
    let run_dir = lab.latest_run();
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("pilot/pilot.json")).expect("pilot.json"),
    )
    .expect("manifest json");
    assert_eq!(manifest["verdict"]["origin"], "RED_TO_GREEN", "{manifest}");
    assert_eq!(manifest["verdict"]["held_out"], "RED_TO_RED", "{manifest}");
    assert_eq!(
        manifest["verdict"]["improvement_demonstrated"], false,
        "{manifest}"
    );
    assert_manifest_check(&manifest, "origin", "base", false);
    assert_manifest_check(&manifest, "origin", "candidate", true);
    assert_manifest_check(&manifest, "held_out", "base", false);
    assert_manifest_check(&manifest, "held_out", "candidate", false);

    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let next = run_stage(
        &lab,
        &server,
        &approval,
        "next-task",
        &["pilot", "next-task", "--run", &run_id, "--mode", "real"],
    );
    assert!(
        next.status.success(),
        "next-task failed: {}",
        combined(&next)
    );
    let next_text = text(&next.stdout);
    assert!(
        next_text.contains("NO_IMPROVEMENT") && next_text.contains("NO_TRANSFER_EVIDENCE"),
        "an incomplete candidate must not transfer: {next_text}"
    );
    assert_stage(&lab, &server, &approval, "next-task", 10, 49);
    assert_eq!(
        server.candidate_requests(),
        24,
        "the control's next candidate adds one more 8-turn route"
    );
    let next_manifest: Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("pilot/next-task.json")).expect("next-task.json"),
    )
    .expect("next manifest json");
    assert_eq!(
        next_manifest["verdict"]["primary"], "NO_IMPROVEMENT",
        "{next_manifest}"
    );
    assert_eq!(
        next_manifest["verdict"]["transfer"], "NO_TRANSFER_EVIDENCE",
        "{next_manifest}"
    );
    assert_manifest_check(&next_manifest, "next", "base", false);
    assert_manifest_check(&next_manifest, "next", "candidate", false);

    let report = run_stage(
        &lab,
        &server,
        &approval,
        "report",
        &["pilot", "report", "--run", &run_id],
    );
    assert!(
        report.status.success(),
        "report failed: {}",
        combined(&report)
    );
    assert_stage(&lab, &server, &approval, "report", 0, 49);

    let denied = run_stage(
        &lab,
        &server,
        &approval,
        "quota-refusal",
        &[
            "pilot",
            "probe",
            "--plan",
            "plan.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
    );
    assert_eq!(denied.status.code(), Some(1), "{}", combined(&denied));
    assert!(
        combined(&denied).contains("send quota is exhausted"),
        "the refusal must name the exhausted quota: {}",
        combined(&denied)
    );
    assert_eq!(server.stage_delta("quota-refusal"), 0);
    assert_eq!(
        server.requests(),
        49,
        "a refused send never reaches the server"
    );
    assert_eq!(journal_lines(&lab.journal()), 49);

    println!(
        "W07_PILOT_ACCEPTANCE result=CONTROL origin=RED_TO_GREEN held_out=RED_TO_RED \
         next=RED_TO_RED transfer=NO_TRANSFER_EVIDENCE sends=49 quota_refused=0"
    );
    let _ = std::fs::remove_dir_all(&lab.base);
    assert!(server.shutdown() == 49);
}
