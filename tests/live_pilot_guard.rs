//! Offline tests for the M4/R01 live-pilot guard: the hard request cap, the explicit opt-in, the
//! redacted journal and the offline preflight.
//!
//! Every endpoint here is a loopback stub and every test that runs the CLI is a separate process
//! with an environment of its own. No test reaches a real model, and a request that the cap
//! refuses must not create a socket at all.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use harness2::provider::{Message, Provider};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "harness-live-pilot-{name}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch root");
    root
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

/// A loopback endpoint that answers one request at a time and counts the ones it saw. The reply is
/// a function of the request number, so a retry can answer differently from the first attempt.
struct TestServer {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(reply: impl Fn(usize) -> (u16, &'static str, String) + Send + 'static) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // A listener in nonblocking mode may hand out a nonblocking socket on
                        // Windows; the request reader needs a blocking one.
                        let _ = stream.set_nonblocking(false);
                        let _ = read_request(&mut stream);
                        let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                        let (status, content_type, body) = reply(number);
                        let reason = if status == 200 { "OK" } else { "ERROR" };
                        let response = format!(
                            "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\n\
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
            count,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

fn completion(text: &str) -> String {
    serde_json::json!({
        "choices": [{
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }]
    })
    .to_string()
}

fn ok_reply() -> (u16, &'static str, String) {
    (200, "application/json", completion("ok"))
}

fn log_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn a_zero_budget_refuses_before_a_socket_exists() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let dir = scratch("zero");
    let log = dir.join("requests.jsonl");

    let provider = Provider::new(format!("http://{addr}/v1"), "secret-key", "test-model")
        .with_request_budget(0, Some(log.clone()));
    let error = provider
        .chat(&[Message::user("привет")])
        .expect_err("нулевой бюджет не пускает запрос");

    assert!(
        harness2::provider::is_request_cap_stop(&error),
        "ошибка должна называть предел: {error}"
    );
    assert_eq!(provider.model_requests(), 0);
    assert!(
        listener.accept().is_err(),
        "при нулевом бюджете соединения быть не должно"
    );
    let journal = log_text(&log);
    assert!(journal.contains("\"outcome\":\"denied\""), "{journal}");
    assert!(
        !journal.contains("secret-key"),
        "ключ не должен попадать в журнал: {journal}"
    );
    assert!(
        !journal.contains("привет"),
        "сообщения не должны попадать в журнал: {journal}"
    );
}

#[test]
fn a_cap_allows_n_requests_and_refuses_n_plus_one() {
    let server = TestServer::start(|_| ok_reply());
    let dir = scratch("cap");
    let log = dir.join("requests.jsonl");
    let provider = Provider::new(server.url.clone(), "k", "m").with_request_budget(2, Some(log));

    provider
        .chat(&[Message::user("первый")])
        .expect("первый запрос разрешён");
    provider
        .chat(&[Message::user("второй")])
        .expect("второй запрос разрешён");
    let error = provider
        .chat(&[Message::user("третий")])
        .expect_err("третий запрос запрещён");

    assert!(harness2::provider::is_request_cap_stop(&error), "{error}");
    assert_eq!(provider.model_requests(), 2);
    assert_eq!(server.shutdown(), 2, "третий запрос не дошёл до сети");
}

#[test]
fn a_retry_spends_one_request_from_the_same_cap() {
    let server = TestServer::start(|number| {
        if number == 1 {
            (503, "text/plain", "занято".to_string())
        } else {
            ok_reply()
        }
    });
    let dir = scratch("retry");
    let log = dir.join("requests.jsonl");
    let provider = Provider::new(server.url.clone(), "k", "m").with_request_budget(1, Some(log));

    let error = provider
        .chat(&[Message::user("привет")])
        .expect_err("повтор уже не помещается в бюджет");
    assert!(
        harness2::provider::is_request_cap_stop(&error),
        "остановка должна называть предел: {error}"
    );
    assert_eq!(server.shutdown(), 1, "повтор не должен был уйти в сеть");
}

#[test]
fn every_clone_spends_from_one_counter() {
    let server = TestServer::start(|_| ok_reply());
    let dir = scratch("clone");
    let log = dir.join("requests.jsonl");
    let provider = Provider::new(server.url.clone(), "k", "m").with_request_budget(1, Some(log));

    provider
        .clone()
        .chat(&[Message::user("роль")])
        .expect("первый запрос разрешён");
    let error = provider
        .chat(&[Message::user("другая роль")])
        .expect_err("счётчик общий для клонов");

    assert!(harness2::provider::is_request_cap_stop(&error), "{error}");
    assert_eq!(server.shutdown(), 1);
}

#[test]
fn two_roles_spend_from_one_counter() {
    let server = TestServer::start(|_| ok_reply());
    let dir = scratch("roles");
    let log = dir.join("requests.jsonl");
    let provider = Provider::new(server.url.clone(), "k", "m").with_request_budget(1, Some(log));

    harness2::provider::with_purpose("editor-inv", || provider.chat(&[Message::user("роль")]))
        .expect("первая роль укладывается в бюджет");
    let error = harness2::provider::with_purpose("composer", || {
        provider.chat(&[Message::user("другая роль")])
    })
    .expect_err("вторая роль обязана увидеть тот же исчерпанный счётчик");

    assert!(harness2::provider::is_request_cap_stop(&error), "{error}");
    assert_eq!(server.shutdown(), 1);
}

#[test]
fn the_journal_names_the_role_and_the_step() {
    let server = TestServer::start(|_| ok_reply());
    let dir = scratch("purpose");
    let log = dir.join("requests.jsonl");
    let provider =
        Provider::new(server.url.clone(), "k", "m").with_request_budget(4, Some(log.clone()));

    harness2::provider::with_purpose("editor-inv", || {
        provider.chat(&[Message::user("шаг один")])?;
        provider.chat(&[Message::user("шаг два")])
    })
    .expect("два запроса роли");

    let journal = log_text(&log);
    assert!(journal.contains("\"purpose\":\"editor-inv\""), "{journal}");
    assert!(journal.contains("\"purpose_step\":1"), "{journal}");
    assert!(journal.contains("\"purpose_step\":2"), "{journal}");
    assert!(journal.contains("\"outcome\":\"ok\""), "{journal}");
    // Why the answer ended is evidence: a `length` here means the text was a prefix.
    assert!(journal.contains("\"finish_reason\":\"stop\""), "{journal}");
    assert!(
        !journal.contains("Bearer") && !journal.contains("/v1"),
        "адрес и заголовки не пишутся: {journal}"
    );
    server.shutdown();
}

#[test]
fn a_provider_that_reports_no_price_is_not_reported_as_free() {
    let server = TestServer::start(|_| ok_reply());
    let dir = scratch("cost");
    let log = dir.join("requests.jsonl");
    let provider =
        Provider::new(server.url.clone(), "k", "m").with_request_budget(1, Some(log.clone()));

    provider.chat(&[Message::user("привет")]).expect("ответ");
    let line = provider.usage().line();
    assert!(line.contains("стоимость неизвестна"), "{line}");
    assert!(!line.contains('$'), "ноль не выдумывается: {line}");
    let journal = log_text(&log);
    assert!(
        journal.contains("\"prompt_tokens\":null"),
        "токены без данных — null, а не ноль: {journal}"
    );
    server.shutdown();
}

// ---------------------------------------------------------------------------
// The CLI: preflight and STOP. Both run in a child process with their own environment.

const FIXTURE: &str = "tests/fixtures/m4-live-pilot/project";

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("copy target");
    for entry in std::fs::read_dir(from).expect("read fixture") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

fn fixture_copy(name: &str) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let root = scratch(name).join("checkout");
    copy_dir(&source, &root);
    root
}

fn harness(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command.arg("--root").arg(root);
    for name in [
        "HARNESS_BASE_URL",
        "HARNESS_MODEL",
        "HARNESS_API_KEY",
        "HARNESS_MAX_MODEL_REQUESTS",
        "HARNESS_LIVE_PILOT_ALLOW",
        "HARNESS_MODEL_LOG",
        "HARNESS_MAX_TOKENS",
        "HARNESS_HTTP_TIMEOUT",
    ] {
        command.env_remove(name);
    }
    command
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(mut command: Command) -> Run {
    let output = command.output().expect("run harness");
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

fn pilot_command(root: &Path, _suite: &str, log: &Path) -> Command {
    let mut command = harness(root);
    command
        .arg("improve")
        .arg("--preflight")
        .arg("--task-file")
        .arg(root.join("TASK.md"))
        .arg("--eval-suite")
        .arg(root.join("suite.json"))
        .args(["--max-eval-cases", "1", "--max-steps", "12"]);
    command
        .env("HARNESS_BASE_URL", "http://127.0.0.1:9/v1")
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "secret-key")
        .env("HARNESS_MAX_MODEL_REQUESTS", "40")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1")
        .env("HARNESS_MODEL_LOG", log);
    command
}

#[test]
fn preflight_is_go_and_makes_no_request() {
    let root = fixture_copy("preflight-go");
    let log = root.join("artifacts/model-requests.jsonl");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");

    let mut command = pilot_command(&root, "suite.json", &log);
    command.env("HARNESS_BASE_URL", format!("http://{addr}/v1"));
    let result = run(command);

    assert_eq!(
        result.code, 0,
        "stdout: {}\nstderr: {}",
        result.stdout, result.stderr
    );
    assert!(result.stdout.contains("Итог: GO"), "{}", result.stdout);
    assert!(
        result.stdout.contains("не сделано"),
        "план обязан сказать, что запросов не было: {}",
        result.stdout
    );
    assert!(
        result.stdout.contains("not_contains"),
        "suite с отрицательным утверждением должна быть названа: {}",
        result.stdout
    );
    assert!(
        listener.accept().is_err(),
        "preflight не должен обращаться к эндпоинту"
    );
}

#[test]
fn preflight_without_an_explicit_permission_is_no_go() {
    let root = fixture_copy("preflight-no-opt-in");
    let log = root.join("artifacts/model-requests.jsonl");
    let mut command = pilot_command(&root, "suite.json", &log);
    command
        .env_remove("HARNESS_LIVE_PILOT_ALLOW")
        .env_remove("HARNESS_MAX_MODEL_REQUESTS");
    let result = run(command);
    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert!(result.stdout.contains("NO-GO"), "{}", result.stdout);
    assert!(
        result.stdout.contains("нет явного разрешения"),
        "{}",
        result.stdout
    );
}

#[test]
fn a_cap_without_permission_is_refused_before_anything_runs() {
    let root = fixture_copy("preflight-cap-only");
    let log = root.join("artifacts/model-requests.jsonl");
    let mut command = pilot_command(&root, "suite.json", &log);
    command.env_remove("HARNESS_LIVE_PILOT_ALLOW");
    let result = run(command);
    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("без явного разрешения")
            || result.stderr.contains("без явного разрешения"),
        "stdout: {}\nstderr: {}",
        result.stdout,
        result.stderr
    );
}

#[test]
fn an_invalid_permission_value_is_refused() {
    let root = fixture_copy("preflight-bad-allow");
    let log = root.join("artifacts/model-requests.jsonl");
    let mut command = pilot_command(&root, "suite.json", &log);
    command.env("HARNESS_LIVE_PILOT_ALLOW", "maybe");
    let result = run(command);
    assert_eq!(result.code, 1, "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("недопустимое значение")
            || result.stderr.contains("недопустимое значение"),
        "stdout: {}\nstderr: {}",
        result.stdout,
        result.stderr
    );
}

#[test]
fn preflight_refuses_a_checkout_that_is_a_git_repository() {
    let root = fixture_copy("preflight-git");
    std::fs::create_dir_all(root.join(".git")).expect(".git marker");
    let log = root.join("artifacts/model-requests.jsonl");
    let result = run(pilot_command(&root, "suite.json", &log));
    assert_eq!(result.code, 1, "stdout: {}", result.stdout);
    assert!(result.stdout.contains("git-checkout"), "{}", result.stdout);
}

#[test]
fn the_cli_stops_inconclusive_when_the_cap_is_reached() {
    let root = fixture_copy("cli-stop");
    let log = root.join("artifacts/model-requests.jsonl");
    let baseline = std::fs::read(root.join(".harness/systemprompt.md")).expect("baseline");
    // The endpoint answers a stream request with plain JSON: the client counts that request, then
    // falls back to the plain path, and the cap refuses the fallback before it creates a socket.
    let server = TestServer::start(|number| {
        assert_eq!(number, 1, "the cap must stop the second request");
        ok_reply()
    });
    let root_task = root.join("TASK.md");
    let root_suite = root.join("suite.json");
    let mut command = harness(&root);
    command
        .arg("improve")
        .arg("--task-file")
        .arg(root_task)
        .arg("--eval-suite")
        .arg(root_suite)
        .args(["--max-eval-cases", "1", "--max-steps", "12"])
        .env("HARNESS_BASE_URL", server.url.clone())
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "secret-key")
        .env("HARNESS_MAX_MODEL_REQUESTS", "1")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1")
        .env("HARNESS_MODEL_LOG", &log);
    let result = run(command);

    assert_eq!(
        result.code, 1,
        "stdout: {}\nstderr: {}",
        result.stdout, result.stderr
    );
    assert!(
        result.stderr.contains("INCONCLUSIVE"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(server.shutdown(), 1, "в сеть ушёл ровно один запрос");
    assert_eq!(
        std::fs::read(root.join(".harness/systemprompt.md")).expect("after"),
        baseline,
        "остановка по бюджету не меняет рабочий harness"
    );
    let journal = log_text(&log);
    assert!(
        journal.contains("\"outcome\":\"denied\""),
        "журнал обязан записать отказ: {journal}"
    );
}

// ---------------------------------------------------------------------------
// P1: diagnostics may name the endpoint origin, never the query token or the response body.

fn sentinel_server() -> TestServer {
    TestServer::start(|_| {
        (
            500,
            "text/plain",
            "sentinel-secret echoed from the provider error body".to_string(),
        )
    })
}

#[test]
fn a_safe_endpoint_drops_userinfo_path_query_and_fragment() {
    assert_eq!(
        harness2::provider::safe_endpoint(
            "https://user:pass@api.example.com/v1?token=sentinel#frag"
        ),
        "https://api.example.com"
    );
    assert_eq!(
        harness2::provider::safe_endpoint("http://127.0.0.1:8080/v1?token=sentinel"),
        "http://127.0.0.1:8080"
    );
    assert_eq!(harness2::provider::safe_endpoint("not a url"), "endpoint");
}

#[test]
fn a_plain_http_error_hides_the_query_token_and_the_body() {
    let server = sentinel_server();
    let dir = scratch("plain-secret");
    let log = dir.join("requests.jsonl");
    let endpoint = format!("{}?token=sentinel-secret", server.url);
    let provider = Provider::new(endpoint, "sentinel-secret-key", "test-model")
        .with_request_budget(10, Some(log.clone()));

    let error = provider
        .chat(&[Message::user("привет")])
        .expect_err("500 — это ошибка");
    assert!(
        error.contains("HTTP 500"),
        "статус должен быть виден: {error}"
    );
    assert!(
        !error.contains("sentinel-secret"),
        "секрет в ошибке: {error}"
    );
    assert!(!error.contains("echoed"), "тело ответа в ошибке: {error}");

    let journal = log_text(&log);
    assert!(!journal.contains("sentinel-secret"), "{journal}");
    assert!(!journal.contains("echoed"), "{journal}");
    server.shutdown();
}

#[test]
fn a_streaming_failure_hides_the_query_token_and_still_falls_back_safely() {
    let server = sentinel_server();
    let dir = scratch("stream-secret");
    let log = dir.join("requests.jsonl");
    let endpoint = format!("{}?token=sentinel-secret", server.url);
    let provider = Provider::new(endpoint, "k", "m").with_request_budget(10, Some(log.clone()));

    let failure = provider
        .chat_streaming(&[Message::user("привет")], &mut |_| {}, &|| false)
        .expect_err("300/500 не поток");
    let why = match failure {
        harness2::provider::StreamError::Unsupported(why) => why,
        other => panic!("ожидался Unsupported, получено {other:?}"),
    };
    assert!(why.contains("HTTP 500"), "{why}");
    assert!(!why.contains("sentinel-secret"), "{why}");
    assert!(!why.contains("echoed"), "{why}");

    let error = provider
        .chat(&[Message::user("привет")])
        .expect_err("обычный путь тоже получает 500");
    assert!(error.contains("HTTP 500"), "{error}");
    assert!(!error.contains("sentinel-secret"), "{error}");
    assert!(!error.contains("echoed"), "{error}");
    assert!(!log_text(&log).contains("sentinel-secret"));
    server.shutdown();
}

#[test]
fn a_token_in_the_endpoint_still_reaches_the_endpoint_unchanged() {
    let server = TestServer::start(|_| ok_reply());
    let provider = Provider::new(format!("{}?token=sentinel-secret", server.url), "k", "m");
    provider
        .chat(&[Message::user("привет")])
        .expect("обычный ответ не зависит от формы URL");
    assert_eq!(server.shutdown(), 1);
}

#[test]
fn the_cli_keeps_the_token_out_of_stdout_and_stderr() {
    let root = fixture_copy("cli-secret");
    let server = sentinel_server();
    let endpoint = format!("{}?token=sentinel-secret", server.url);
    let mut command = harness(&root);
    command
        .arg("improve")
        .arg("--task-file")
        .arg(root.join("TASK.md"))
        .arg("--eval-suite")
        .arg(root.join("suite.json"))
        .args(["--max-eval-cases", "1", "--max-steps", "12"])
        .env("HARNESS_BASE_URL", endpoint)
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "sentinel-secret-key")
        .env("HARNESS_MAX_MODEL_REQUESTS", "10")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1")
        .env("HARNESS_MODEL_LOG", root.join("requests.jsonl"));
    let result = run(command);

    let both = format!("{}\n{}", result.stdout, result.stderr);
    assert!(!both.contains("sentinel-secret"), "{both}");
    assert!(!both.contains("echoed"), "тело ответа в CLI: {both}");
    assert!(
        result.stderr.contains("HTTP 500") || result.stdout.contains("HTTP 500"),
        "статус должен быть информативен: {both}"
    );
    let journal = log_text(&root.join("requests.jsonl"));
    assert!(!journal.contains("sentinel-secret"), "{journal}");
    server.shutdown();
}

#[cfg(unix)]
#[test]
fn the_pilot_wrapper_keeps_the_token_out_of_its_artifacts() {
    let root = scratch("wrapper-secret");
    let artifacts = root.join("artifacts");
    let server = sentinel_server();
    let endpoint = format!("{}?token=sentinel-secret", server.url);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/m4-r01-live-pilot.sh");
    let mut command = Command::new("bash");
    command
        .arg(script)
        .args(["--run", "--artifacts"])
        .arg(&artifacts)
        .env("M4_R01_OWNER_APPROVED", "1")
        .env("M4_R01_HARNESS_BIN", env!("CARGO_BIN_EXE_harness"))
        .env("M4_R01_WALL_TIMEOUT", "20")
        .env("HARNESS_BASE_URL", endpoint)
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "sentinel-secret-key")
        .env("HARNESS_MAX_MODEL_REQUESTS", "10")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1");
    command.env_remove("HARNESS_MODEL_LOG");
    let result = run(command);

    assert!(
        !result.stdout.contains("sentinel-secret"),
        "{}",
        result.stdout
    );
    assert!(
        !result.stderr.contains("sentinel-secret"),
        "{}",
        result.stderr
    );
    assert_ne!(
        result.code, 0,
        "упавший improve не должен выглядеть успехом"
    );
    for name in [
        "preflight.out",
        "preflight.err",
        "improve.out",
        "improve.err",
        "proposal-show.out",
        "proposal-show.err",
        "summary.txt",
        "model-requests.jsonl",
    ] {
        let text = std::fs::read_to_string(artifacts.join(name)).unwrap_or_default();
        assert!(
            !text.contains("sentinel-secret"),
            "{name} carries the token:\n{text}"
        );
    }
    let summary = std::fs::read_to_string(artifacts.join("summary.txt")).expect("summary");
    assert!(summary.contains("status: STOP/INCONCLUSIVE"), "{summary}");
    assert!(
        summary.contains("proposal_accept: not performed"),
        "{summary}"
    );
    server.shutdown();
}

// ---------------------------------------------------------------------------
// P2: the wrapper's wall-time is a hard kill, not a polite request.

#[cfg(unix)]
fn wall_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/m4-r01-wall-time.sh")
}

#[cfg(unix)]
#[test]
fn the_wall_time_helper_kills_a_child_that_ignores_interrupt() {
    let started = std::time::Instant::now();
    let output = Command::new("bash")
        .arg(wall_script())
        .args(["1", "bash", "-c", "trap '' INT; sleep 30"])
        .output()
        .expect("run wall-time helper");
    let waited = started.elapsed();
    let code = output.status.code();
    assert!(
        code == Some(124) || code == Some(137),
        "timeout exit code, got {code:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        waited < Duration::from_secs(15),
        "helper waited {waited:?} for a child ignoring INT"
    );
    assert!(
        waited >= Duration::from_secs(1),
        "helper killed before the limit: {waited:?}"
    );
}

#[cfg(unix)]
#[test]
fn the_wall_time_helper_refuses_an_invalid_limit() {
    for invalid in ["0", "3601", "abc", "-1"] {
        let output = Command::new("bash")
            .arg(wall_script())
            .args([invalid, "true"])
            .output()
            .expect("run wall-time helper");
        assert_eq!(output.status.code(), Some(2), "{invalid}");
    }
}

#[cfg(unix)]
#[test]
fn the_pilot_wrapper_refuses_an_unbounded_wall_timeout_before_any_request() {
    let root = fixture_copy("wrapper-wall");
    let artifacts = root.join("artifacts");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/m4-r01-live-pilot.sh");
    let mut command = Command::new("bash");
    command
        .arg(script)
        .args(["--run", "--artifacts"])
        .arg(&artifacts)
        .env("M4_R01_OWNER_APPROVED", "1")
        .env("M4_R01_HARNESS_BIN", env!("CARGO_BIN_EXE_harness"))
        .env("M4_R01_WALL_TIMEOUT", "forever")
        .env("HARNESS_BASE_URL", "http://127.0.0.1:9/v1")
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "k")
        .env("HARNESS_MAX_MODEL_REQUESTS", "10")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1");
    let result = run(command);
    assert_eq!(
        result.code, 2,
        "stdout: {}\nstderr: {}",
        result.stdout, result.stderr
    );
    assert!(
        result.stderr.contains("M4_R01_WALL_TIMEOUT"),
        "{}",
        result.stderr
    );
    assert!(
        !artifacts.join("improve.out").exists(),
        "the run must not start with an invalid wall limit"
    );
}

#[cfg(unix)]
fn silent_endpoint() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent stub");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let _ = read_request(&mut stream);
                std::thread::sleep(Duration::from_secs(30));
            });
        }
    });
    format!("http://{addr}/v1")
}

#[cfg(unix)]
#[test]
fn the_pilot_wrapper_records_a_wall_time_stop_without_accepting() {
    let root = scratch("wrapper-wall-stop");
    let artifacts = root.join("artifacts");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/m4-r01-live-pilot.sh");
    let started = std::time::Instant::now();
    let mut command = Command::new("bash");
    command
        .arg(script)
        .args(["--run", "--artifacts"])
        .arg(&artifacts)
        .env("M4_R01_OWNER_APPROVED", "1")
        .env("M4_R01_HARNESS_BIN", env!("CARGO_BIN_EXE_harness"))
        .env("M4_R01_WALL_TIMEOUT", "2")
        .env("HARNESS_BASE_URL", silent_endpoint())
        .env("HARNESS_MODEL", "test-model")
        .env("HARNESS_API_KEY", "k")
        .env("HARNESS_MAX_MODEL_REQUESTS", "10")
        .env("HARNESS_LIVE_PILOT_ALLOW", "1");
    command.env_remove("HARNESS_MODEL_LOG");
    let result = run(command);
    let waited = started.elapsed();

    assert!(
        result.code == 124 || result.code == 137 || result.code == 1,
        "unexpected wrapper exit {}: {}",
        result.code,
        result.stderr
    );
    assert!(
        waited < Duration::from_secs(30),
        "wall-time did not bound: {waited:?}"
    );
    let summary = std::fs::read_to_string(artifacts.join("summary.txt")).expect("summary");
    assert!(summary.contains("wall_killed: yes"), "{summary}");
    assert!(summary.contains("status: STOP/INCONCLUSIVE"), "{summary}");
    assert!(
        summary.contains("proposal_accept: not performed"),
        "{summary}"
    );
    assert!(
        !artifacts.join("accepted").exists(),
        "the wrapper must never accept"
    );
}
