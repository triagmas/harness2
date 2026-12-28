//! W07 stepwise scenario through the real agent entry.
//!
//! The task is the ledger fixture in `examples/m9d-pilot/fixture-w07`, and the prompt is the one
//! `plan.w07.json` actually sends. The model is a loopback HTTP stub that answers one small tool
//! call per turn, so `harness run` exercises the same loop a live model would: edit a function,
//! run `python3 -m unittest -q`, read the result, edit the next function. No cloud endpoint or
//! real key is involved.
//!
//! The tests pin the four facts the W07 ticket asks for:
//!
//! - the untouched fixture is BASE RED and the reference route turns all three checks GREEN;
//! - the visible-suite shortcut stays GREEN on origin and RED on held-out and next;
//! - the number of model requests is the number of scripted turns (a stepwise run is many sends,
//!   not one answer with a whole file);
//! - a truncated tool block is never executed and an empty `finish_reason=length` answer is not
//!   continued: both stop after one request.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// The W07 fixture is Python. On Windows the trusted resolver returns the installed interpreter
/// (which may be `python.exe`, `python3.exe` or the `py` launcher); Unix keeps `python3`. The plan
/// is adapted to that exact command so a spelling difference is an explicit prerequisite.
fn python() -> &'static str {
    static PYTHON: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PYTHON
        .get_or_init(|| {
            #[cfg(windows)]
            {
                let shell = harness2::shell::find()
                    .unwrap_or_else(|err| panic!("the W07 fixture needs a POSIX shell: {err}"));
                shell
                    .python()
                    .unwrap_or_else(|| {
                        panic!(
                            "the W07 fixture needs Python 3: {}",
                            harness2::shell::PYTHON_PREREQUISITE
                        )
                    })
                    .command()
                    .to_string()
            }
            #[cfg(not(windows))]
            {
                "python3".to_string()
            }
        })
        .as_str()
}

fn suite() -> String {
    format!("{} -m unittest -q", python())
}
const FIXTURE: &str = "examples/m9d-pilot/fixture-w07";
const PLAN: &str = "examples/m9d-pilot/plan.w07.stepwise.json";

const TOOL_GUIDANCE: &str = r#"# Инструменты

Проси инструмент блоком ```tool с JSON внутри:

```tool
{"name": "read", "arguments": {"path": "ledger.py"}}
```

Ответ без такого блока — финальный. Правь файлы небольшими шагами и проверяй их.
"#;

const SYSTEM_PROMPT: &str = "# Система\n\nТы работаешь в проекте через инструменты.\n";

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

#[derive(Clone)]
struct Answer {
    content: String,
    finish_reason: Option<String>,
}

impl Answer {
    fn text(content: impl Into<String>) -> Answer {
        Answer {
            content: content.into(),
            finish_reason: None,
        }
    }

    fn cut(content: impl Into<String>) -> Answer {
        Answer {
            content: content.into(),
            finish_reason: Some("length".to_string()),
        }
    }
}

fn tool(name: &str, arguments: Value) -> Answer {
    Answer::text(format!(
        "```tool\n{}\n```\n",
        json!({"name": name, "arguments": arguments})
    ))
}

fn edit(path: &str, old: &str, new: &str) -> Answer {
    tool(
        "edit",
        json!({"path": path, "edits": [{"oldText": old, "newText": new}]}),
    )
}

fn bash(command: &str) -> Answer {
    tool("bash", json!({"command": command}))
}

fn read(path: &str) -> Answer {
    tool("read", json!({"path": path}))
}

/// The reference route: one small edit per turn, with the suite run between the groups.
fn reference_route() -> Vec<Answer> {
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
        Answer::text("Все правки внесены, suite зелёный."),
    ]
}

/// The negative control: the visible-suite shortcut. Money and refunds are fixed, the ordering and
/// empty-category rules are not; origin must accept it and held-out/next must refuse it.
fn control_route() -> Vec<Answer> {
    vec![
        read("README.md"),
        edit("ledger.py", TO_CENTS_OLD, TO_CENTS_NEW),
        bash(&suite()),
        edit("ledger.py", FORMAT_OLD, FORMAT_NEW),
        bash(&suite()),
        edit("ledger.py", TOTAL_OLD, TOTAL_NEW),
        bash(&suite()),
        Answer::text("Suite зелёный."),
    ]
}

struct StepServer {
    url: String,
    count: Arc<AtomicUsize>,
    bodies: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StepServer {
    fn start(script: Vec<Answer>) -> StepServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind step stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let recorded = Arc::clone(&bodies);
        let done = Arc::clone(&stop);
        let script = Arc::new(script);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let request = read_request(&mut stream);
                        let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Some(body) = request.find("\r\n\r\n").map(|at| &request[at + 4..])
                            && let Ok(mut bodies) = recorded.lock()
                        {
                            bodies.push(body.to_string());
                        }
                        let answer = script
                            .get(number - 1)
                            .cloned()
                            .unwrap_or_else(|| Answer::text("готово"));
                        let body = sse_body(&answer);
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
        StepServer {
            url: format!("http://{addr}/v1"),
            count,
            bodies,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn brief_bodies(&self) -> Vec<String> {
        self.bodies
            .lock()
            .map(|bodies| {
                bodies
                    .iter()
                    .map(|body| {
                        let head: String = body.chars().take(80).collect();
                        let tail: String = body
                            .chars()
                            .rev()
                            .take(260)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect();
                        format!("{head} ... {tail}")
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

fn sse_body(answer: &Answer) -> String {
    let mut body = String::new();
    if !answer.content.is_empty() {
        let chunk = json!({
            "choices": [{
                "delta": {"content": answer.content},
                "finish_reason": answer.finish_reason,
            }]
        });
        body.push_str(&format!("data: {chunk}\n\n"));
    } else if let Some(reason) = &answer.finish_reason {
        let chunk = json!({
            "choices": [{"delta": {}, "finish_reason": reason}]
        });
        body.push_str(&format!("data: {chunk}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    body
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

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "harness-w07-stepwise-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&path).expect("create scratch");
    path
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(&path, body).expect("write");
}

fn fixture(name: &str) -> PathBuf {
    let root = scratch(name);
    write(&root, "AGENTS.md", "# project instructions\n");
    write(
        &root,
        ".harness/harness.yaml",
        "name: w07-stepwise\n\
         always_on:\n\x20 - systemprompt.md\n\x20 - tool_descriptions/tool_guidance.md\n\
         always_on_max: 8000\n\
         skills_dir: skills\n\
         sub_agents_dir: sub_agents\n\
         scripts_dir: scripts\n\
         project_instructions: AGENTS.md\n\
         router_max_skills: 3\n\
         context_budget_tokens: 32000\n\
         context_keep_recent: 6\n\
         provider:\n\x20 api_key_env: HARNESS_API_KEY\n",
    );
    write(&root, ".harness/systemprompt.md", SYSTEM_PROMPT);
    write(
        &root,
        ".harness/tool_descriptions/tool_guidance.md",
        TOOL_GUIDANCE,
    );
    write(
        &root,
        ".harness/skills/ledger-check/SKILL.md",
        &format!(
            "---\nname: ledger-check\ndescription: Ledger summary work\n\
             triggers: ledger, unittest\n---\n\n\
             Work in small steps: one edit, then `{}`.\n",
            suite()
        ),
    );
    write(
        &root,
        ".harness/permissions.yaml",
        &format!(
            "allow:\n  - \"read:*\"\n  - \"write:*\"\n  - \"edit:*\"\n  - \"bash-exact:{}\"\n\
             deny: []\n",
            suite()
        ),
    );
    for file in ["ledger.py", "test_ledger.py", "README.md"] {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(FIXTURE)
            .join(file);
        std::fs::copy(&from, root.join(file))
            .unwrap_or_else(|err| panic!("copy {}: {err}", from.display()));
    }
    root
}

fn plan() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PLAN);
    let mut document: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("plan")).expect("plan json");
    rewrite_python(&mut document);
    document
}

/// The checked-in plan names `python3`; the interpreter discovered on this host may be `python`.
fn rewrite_python(value: &mut Value) {
    match value {
        Value::String(text) => {
            if text.contains("python3") {
                *text = text.replace("python3", python());
            }
        }
        Value::Array(items) => items.iter_mut().for_each(rewrite_python),
        Value::Object(map) => map.values_mut().for_each(rewrite_python),
        _ => {}
    }
}

fn run_harness(root: &Path, url: &str, message: &str) -> Output {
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
        .args(["--max-steps", "12"])
        .env("HARNESS_BASE_URL", url)
        .env("HARNESS_MODEL", "w07-stepwise-stub")
        .env("HARNESS_API_KEY", "offline-test-key")
        .output()
        .expect("run harness")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

fn shell(root: &Path, command: &str) -> Output {
    let shell = harness2::shell::find_for(root).unwrap_or_else(|err| panic!("{err}"));
    let mut process = Command::new(shell.program());
    process.arg("-c").arg(command).current_dir(root);
    if let Some(prefix) = shell.inherited_path_prefix() {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let mut path = std::ffi::OsString::from(prefix);
        if !inherited.is_empty() {
            path.push(";");
            path.push(inherited);
        }
        process.env("PATH", path);
    }
    process.output().expect("shell check")
}

fn origin_prompt() -> String {
    plan()["tasks"]["origin"]["prompt"]
        .as_str()
        .expect("origin prompt")
        .to_string()
}

fn stage_check(root: &Path, stage: &str) -> Output {
    let document = plan();
    let command = document["tasks"][stage]["check"]["command"]
        .as_str()
        .expect("check command");
    shell(root, command)
}

fn assert_stage(root: &Path, stage: &str, green: bool) {
    let output = stage_check(root, stage);
    let was_green = output.status.success();
    assert_eq!(
        was_green,
        green,
        "{stage}: stdout:\n{}\nstderr:\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    if !green {
        assert!(
            text(&output.stderr).contains("AssertionError"),
            "{stage} must be a functional RED, not a protocol failure:\n{}",
            text(&output.stderr)
        );
    }
}

fn assert_suite(root: &Path, green: bool) {
    let output = shell(root, &suite());
    assert_eq!(
        output.status.success(),
        green,
        "suite: stdout:\n{}\nstderr:\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
}

#[test]
fn the_w07_reference_route_is_small_steps_through_the_real_loop() {
    let root = fixture("reference");
    assert_suite(&root, false);
    for stage in ["origin", "held_out", "next"] {
        assert_stage(&root, stage, false);
    }
    println!("W07_STEPWISE base=RED");

    let route = reference_route();
    let turns = route.len();
    let server = StepServer::start(route);
    let output = run_harness(&root, &server.url, &origin_prompt());
    let bodies = server.brief_bodies();
    let requests = server.shutdown();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    assert_eq!(
        requests, turns,
        "every turn is one model request: {requests} requests for {turns} turns; bodies: {bodies:#?}"
    );
    assert_suite(&root, true);
    for stage in ["origin", "held_out", "next"] {
        assert_stage(&root, stage, true);
    }
    let ledger = std::fs::read_to_string(root.join("ledger.py")).expect("ledger");
    assert!(
        ledger.contains("sorted(totals, key=lambda name: (-abs(totals[name]), name))"),
        "the route must reach the ordering rule"
    );
    assert!(
        ledger.contains("yield category.strip(), _to_cents(amount)"),
        "the route must strip the category"
    );
    assert!(
        !ledger.contains("total += abs(cents)"),
        "the route must stop adding refunds by absolute value"
    );

    println!(
        "W07_STEPWISE reference requests={requests} turns={turns} suite=GREEN origin=GREEN held_out=GREEN next=GREEN"
    );
}

#[test]
fn the_w07_control_route_is_green_on_origin_and_red_on_transfer() {
    let root = fixture("control");
    let route = control_route();
    let turns = route.len();
    let server = StepServer::start(route);
    let output = run_harness(&root, &server.url, &origin_prompt());
    let bodies = server.brief_bodies();
    let requests = server.shutdown();

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    assert_eq!(requests, turns, "bodies: {bodies:#?}");
    assert_suite(&root, true);
    assert_stage(&root, "origin", true);
    assert_stage(&root, "held_out", false);
    assert_stage(&root, "next", false);

    println!(
        "W07_STEPWISE control requests={requests} turns={turns} suite=GREEN origin=GREEN held_out=RED next=RED"
    );
}

#[test]
fn a_truncated_tool_block_is_not_applied_and_does_not_resend() {
    let root = fixture("truncated");
    let before = std::fs::read_to_string(root.join("ledger.py")).expect("ledger");
    let cut = format!(
        "Начинаю правку.\n\n```tool\n{}\n",
        json!({"name": "write", "arguments": {"path": "ledger.py", "content": "BROKEN"}})
    );
    let server = StepServer::start(vec![Answer::text(cut)]);
    let output = run_harness(&root, &server.url, &origin_prompt());
    let requests = server.shutdown();
    let after = std::fs::read_to_string(root.join("ledger.py")).expect("ledger");

    assert!(!output.status.success(), "a cut call must not be a success");
    assert_eq!(
        requests, 1,
        "no continuation request after a truncated block"
    );
    assert_eq!(before, after, "a truncated write must not be applied");
    let printed = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(
        printed.contains("оборван") && printed.contains("повторная отправка"),
        "the stop reason must name the cut and the refusal to resend:\n{printed}"
    );
    println!("W07_STEPWISE truncated requests={requests} edit=not_applied");
}

#[test]
fn an_empty_length_answer_stops_without_a_continuation() {
    let root = fixture("empty-length");
    // Whitespace is what a stream can carry while the real answer is only reasoning; it trims to
    // empty, so the loop must stop instead of asking for a continuation.
    let server = StepServer::start(vec![Answer::cut(" ")]);
    let output = run_harness(&root, &server.url, &origin_prompt());
    let requests = server.shutdown();

    assert!(
        !output.status.success(),
        "an empty length answer is not an answer"
    );
    assert_eq!(
        requests, 1,
        "no second request after an empty length answer"
    );
    let printed = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(
        printed.contains("finish_reason=length") && printed.contains("повторная отправка"),
        "the stop reason must name the empty length and the refusal to resend:\n{printed}"
    );
    println!("W07_STEPWISE empty_length requests={requests} continued=no");
}
