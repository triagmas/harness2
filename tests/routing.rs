//! Routing a request to skills, and loading them: parse tolerance, the cap, and a real HTTP round
//! trip against a stub endpoint.

use std::io::Write;
use std::net::TcpListener;

use harness2::agent::Model;
use harness2::assemble::Skill;
use harness2::manifest::{Manifest, ProviderConfig};
use harness2::provider::{Provider, StreamError};
use harness2::router::{local, parse, select};
use harness2::skills::{load, render};
use harness2::tree::Tree;

fn skills() -> Vec<Skill> {
    vec![
        Skill {
            name: "cargo-checks".into(),
            description: "Проверка Rust-проекта: fmt, clippy, тесты".into(),
            triggers: vec!["cargo".into(), "clippy".into(), "тесты".into()],
        },
        Skill {
            name: "review".into(),
            description: "Ревью диффа перед коммитом".into(),
            triggers: vec!["ревью".into(), "дифф".into()],
        },
        Skill {
            name: "notes".into(),
            description: "Запись решения в заметки проекта".into(),
            triggers: vec!["заметки".into(), "решение".into()],
        },
    ]
}

/// A model that fails if anything asks it: the local match must cost no request at all.
struct NoModel;

impl Model for NoModel {
    fn chat(&self, _messages: &[harness2::provider::Message]) -> Result<String, String> {
        Err("модель зря дёрнули".to_string())
    }
}

#[test]
fn the_session_routes_trigger_words_without_touching_the_model() {
    let dir = std::env::temp_dir().join("harness-routing-local");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".harness/skills/cargo-checks")).expect("dirs");
    std::fs::write(
        dir.join(".harness/skills/cargo-checks/SKILL.md"),
        "---
name: cargo-checks
description: Проверка Rust-проекта
triggers: clippy, тесты
---

тело
",
    )
    .expect("skill");
    std::fs::write(
        dir.join(".harness/harness.yaml"),
        "name: local
always_on: []
skills_dir: skills
sub_agents_dir: sub_agents
scripts_dir: scripts
project_instructions: AGENTS.md
",
    )
    .expect("manifest");
    let session = harness2::session::Session::open(&dir).expect("session");

    let selection = session
        .route(&NoModel, "прогони clippy и тесты")
        .expect("локальный маршрут без запроса к модели");
    assert_eq!(selection.names(), vec!["cargo-checks"]);
}

#[test]
fn a_request_with_trigger_words_is_routed_without_a_request_to_the_model() {
    let selection =
        local(&skills(), "Проверь clippy и тесты, потом коммит").expect("локальное совпадение");
    assert_eq!(selection.names(), vec!["cargo-checks"]);
    assert!(
        selection.picks[0].reason.contains("clippy"),
        "причина называет слова: {:?}",
        selection.picks[0]
    );
}

#[test]
fn a_request_no_trigger_covers_goes_to_the_model() {
    assert_eq!(
        local(&skills(), "Расскажи, как устроен borrow checker"),
        None
    );
    assert_eq!(local(&skills(), "привет"), None);
}

#[test]
fn two_skills_matching_equally_go_to_the_model_instead_of_a_coin_flip() {
    let skills = vec![
        Skill {
            name: "first".into(),
            description: "первый".into(),
            triggers: vec!["проверка".into()],
        },
        Skill {
            name: "second".into(),
            description: "второй".into(),
            triggers: vec!["проверка".into()],
        },
    ];
    assert_eq!(local(&skills, "сделай проверку"), None);
}

#[test]
fn a_skill_without_triggers_never_matches_locally() {
    let skills = vec![Skill {
        name: "bare".into(),
        description: "описание без триггеров".into(),
        triggers: Vec::new(),
    }];
    assert_eq!(local(&skills, "описание без триггеров"), None);
}

fn manifest() -> Manifest {
    Manifest {
        name: "test".into(),
        always_on: vec!["systemprompt.md".into()],
        always_on_max: 8_000,
        skills_dir: "skills".into(),
        sub_agents_dir: "sub_agents".into(),
        scripts_dir: "scripts".into(),
        project_instructions: "AGENTS.md".into(),
        provider: None,
        router_max_skills: 3,
        context_budget_tokens: harness2::manifest::DEFAULT_CONTEXT_BUDGET_TOKENS,
        context_keep_recent: harness2::manifest::DEFAULT_CONTEXT_KEEP_RECENT,
        editable: Vec::new(),
    }
}

#[test]
fn a_plain_json_answer_is_read() {
    let raw = r#"[{"name":"cargo-checks","reason":"asks to verify the build"}]"#;
    let selection = parse(raw, &skills(), 3);
    assert_eq!(selection.names(), vec!["cargo-checks"]);
    assert_eq!(selection.picks[0].reason, "asks to verify the build");
}

#[test]
fn a_fenced_answer_with_prose_around_it_is_read() {
    let raw = "Sure, here you go:\n```json\n[{\"name\": \"review\", \"reason\": \"a diff is involved\"}]\n```\n";
    assert_eq!(parse(raw, &skills(), 3).names(), vec!["review"]);
}

#[test]
fn bare_names_are_accepted_without_a_reason() {
    let raw = r#"["notes"]"#;
    let selection = parse(raw, &skills(), 3);
    assert_eq!(selection.names(), vec!["notes"]);
    assert!(selection.picks[0].reason.is_empty());
}

#[test]
fn unknown_and_duplicate_names_are_dropped() {
    let raw = r#"[{"name":"nope","reason":"invented"},{"name":"review","reason":"a"},{"name":"review","reason":"b"}]"#;
    let selection = parse(raw, &skills(), 3);
    assert_eq!(selection.names(), vec!["review"]);
    assert_eq!(selection.unknown, vec!["nope"]);
}

#[test]
fn the_cap_keeps_the_most_relevant_first() {
    let raw = r#"[{"name":"cargo-checks","reason":"1"},{"name":"review","reason":"2"},{"name":"notes","reason":"3"}]"#;
    let selection = parse(raw, &skills(), 2);
    assert_eq!(selection.names(), vec!["cargo-checks", "review"]);
}

#[test]
fn garbage_is_an_empty_selection_not_a_panic() {
    assert!(parse("I cannot help with that.", &skills(), 3).is_empty());
    assert!(parse("[]", &skills(), 3).is_empty());
    assert!(parse("[{\"name\":", &skills(), 3).is_empty());
}

#[test]
fn loading_a_skill_drops_frontmatter_and_lists_its_helpers() {
    let mut tree = Tree::default();
    tree.insert(
        "skills/cargo-checks/SKILL.md",
        "---\nname: cargo-checks\ndescription: Checks\n---\n\nRun the checks.\n",
    )
    .unwrap();
    tree.insert(
        "skills/cargo-checks/scripts/verify.py",
        "\"\"\"Verify.\"\"\"\n",
    )
    .unwrap();

    let loaded = load(&tree, &manifest(), &["cargo-checks".to_string()]);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].body, "Run the checks.");
    assert_eq!(
        loaded[0].scripts,
        vec!["skills/cargo-checks/scripts/verify.py"]
    );

    let rendered = render(&loaded);
    assert!(rendered.starts_with("## Loaded skills"), "{rendered}");
    assert!(rendered.contains("### cargo-checks"), "{rendered}");
    assert!(!rendered.contains("description:"), "{rendered}");
}

#[test]
fn asking_for_a_skill_that_does_not_exist_loads_nothing() {
    let tree = Tree::default();
    assert!(load(&tree, &manifest(), &["ghost".to_string()]).is_empty());
}

#[test]
fn an_unreachable_provider_is_an_error_not_a_hang() {
    let provider = Provider::new("http://127.0.0.1:1", "test", "test");
    let error = select(&provider, &skills(), "проверь сборку", 3).unwrap_err();
    assert!(!error.is_empty());
}

#[test]
fn a_provider_that_never_answers_times_out_instead_of_hanging() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    // Accept and then say nothing at all: the worst case a client can meet.
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        std::thread::sleep(std::time::Duration::from_secs(10));
        drop(stream);
    });

    let mut provider = Provider::new(format!("http://{addr}"), "k", "m");
    provider.timeout = std::time::Duration::from_millis(500);
    let started = std::time::Instant::now();
    let error = select(&provider, &skills(), "проверь сборку", 3).unwrap_err();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "waited {:?}",
        started.elapsed()
    );
    assert!(!error.is_empty());
}

/// A server that opens a stream and then only sends SSE keep-alive comments: the connection is
/// warm, nothing is ever answered. This is what a stalled channel looks like from inside.
fn keepalive_server() -> String {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut seen = Vec::new();
        let mut chunk = [0u8; 2048];
        while let Ok(read) = stream.read(&mut chunk) {
            if read == 0 {
                break;
            }
            seen.extend_from_slice(&chunk[..read]);
            if String::from_utf8_lossy(&seen).contains("\r\n\r\n") {
                break;
            }
        }
        let head =
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        for _ in 0..100 {
            if stream.write_all(b": ping\n\n").is_err() {
                return;
            }
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
    format!("http://{addr}/v1")
}

#[test]
fn a_stream_that_only_keeps_itself_alive_is_abandoned_after_one_timeout() {
    // The live case: the stream never produced a byte, and three attempts spent 3 × 180 s before
    // falling back to a plain request that worked. One attempt, then the fallback.
    let base = keepalive_server();
    let mut provider = Provider::new(base, "k", "m");
    provider.timeout = std::time::Duration::from_millis(500);

    let started = std::time::Instant::now();
    let failure = provider
        .chat_streaming(
            &[harness2::provider::Message::user("привет")],
            &mut |_| {},
            &|| false,
        )
        .expect_err("потока нет");
    let waited = started.elapsed();

    assert!(
        matches!(failure, StreamError::Unsupported(_)),
        "поток не состоялся — обычный запрос догонит: {failure:?}"
    );
    assert!(
        waited < std::time::Duration::from_millis(2500),
        "одна попытка, а не три: ждали {waited:?}"
    );
}

#[test]
fn once_a_stream_has_failed_the_session_does_not_try_it_again() {
    // The channel does not change its mind mid-session. Paying a full timeout per turn to watch it
    // fail the same way is the waste the local router exists to avoid.
    let base = silent_server();
    let mut provider = Provider::new(base, "k", "m");
    provider.timeout = std::time::Duration::from_millis(400);

    let first = provider.chat_streaming(
        &[harness2::provider::Message::user("привет")],
        &mut |_| {},
        &|| false,
    );
    assert!(first.is_err(), "первая попытка честно пробует поток");

    let started = std::time::Instant::now();
    let second = provider.chat_streaming(
        &[harness2::provider::Message::user("привет")],
        &mut |_| {},
        &|| false,
    );
    let waited = started.elapsed();
    match second {
        Err(StreamError::Unsupported(why)) => {
            assert!(why.contains("уже не отвечал"), "{why}");
        }
        other => panic!("ожидался отказ без сети, получено {other:?}"),
    }
    assert!(
        waited < std::time::Duration::from_millis(100),
        "вторая попытка не ходит в сеть: ждали {waited:?}"
    );
}

#[test]
fn a_silent_server_is_given_up_on_after_one_retry_not_three() {
    // A dead channel once cost twelve minutes: three timeouts of four minutes each. A timeout is
    // the absence of an answer, so it gets one retry and then the harness says so.
    let base = silent_server();
    let mut provider = Provider::new(base, "k", "m");
    provider.timeout = std::time::Duration::from_millis(500);

    let started = std::time::Instant::now();
    let error = provider
        .chat(&[harness2::provider::Message::user("привет")])
        .expect_err("ответа нет");
    let waited = started.elapsed();

    assert!(!error.is_empty(), "причина названа: {error}");
    assert!(
        waited < std::time::Duration::from_millis(3200),
        "одна повторная попытка, а не две: ждали {waited:?}"
    );
}

#[test]
fn a_real_round_trip_sends_the_index_and_returns_a_selection() {
    let (base_url, request) = stub_server(
        r#"{"choices":[{"message":{"content":"[{\"name\":\"cargo-checks\",\"reason\":\"asks to verify a build\"}]"}}]}"#,
    );

    let provider = Provider::new(base_url, "secret-key", "test-model");
    let selection = select(&provider, &skills(), "проверь сборку", 3).expect("selection");

    assert_eq!(selection.names(), vec!["cargo-checks"]);
    let seen = request.join().expect("server thread");
    assert!(seen.starts_with("POST /chat/completions"), "{seen}");
    assert!(seen.contains("Bearer secret-key"), "{seen}");
    assert!(seen.contains("test-model"), "{seen}");
    assert!(seen.contains("\"max_tokens\": 4096"), "{seen}");
    assert!(
        seen.contains("cargo-checks: Проверка Rust-проекта"),
        "{seen}"
    );
}

#[test]
fn the_session_header_is_sent_when_the_manifest_names_one() {
    let (base_url, request) = stub_server(r#"{"choices":[{"message":{"content":"[]"}}]}"#);
    let mut provider = Provider::new(base_url, "k", "m");
    provider.session_header = Some("x-opencode-session".into());
    provider.session_id = "harness2-test".into();

    select(&provider, &skills(), "проверь сборку", 3).expect("selection");
    let seen = request.join().expect("server thread");
    assert!(seen.contains("x-opencode-session: harness2-test"), "{seen}");
}

#[test]
fn the_reported_usage_is_kept_and_adds_up() {
    let (base_url, _request) = stub_server(
        r#"{"choices":[{"message":{"content":"[]"}}],
            "usage":{"prompt_tokens":120,"completion_tokens":8,"cost":0.00042}}"#,
    );
    let provider = Provider::new(base_url, "k", "m");

    select(&provider, &skills(), "проверь сборку", 3).expect("selection");

    let usage = provider.usage();
    assert_eq!(usage.prompt_tokens, 120);
    assert_eq!(usage.completion_tokens, 8);
    assert!(
        (usage.cost_usd - 0.00042).abs() < 1e-9,
        "{}",
        usage.cost_usd
    );
    assert!(usage.line().contains("120"), "{}", usage.line());

    let mut total = usage;
    total.add(usage);
    assert_eq!(total.prompt_tokens, 240);
    assert!(
        (total.cost_usd - 0.00084).abs() < 1e-9,
        "{}",
        total.cost_usd
    );

    provider.reset_usage();
    assert_eq!(provider.usage().prompt_tokens, 0);
}

#[test]
fn provider_settings_come_from_the_manifest_when_given() {
    let mut manifest = manifest();
    manifest.provider = Some(ProviderConfig {
        base_url: Some("http://example.invalid/v1".into()),
        model: Some("m".into()),
        api_key_env: Some("HARNESS_TEST_KEY_THAT_IS_NOT_SET".into()),
        session_header: None,
        timeout_secs: None,
        max_tokens: None,
    });
    let error = Provider::from_env(&manifest).unwrap_err();
    assert!(
        error.contains("HARNESS_TEST_KEY_THAT_IS_NOT_SET"),
        "{error}"
    );
}

/// Read one HTTP request, headers and body, so a mock can close without resetting the client:
/// a close that leaves the request body unread resets the connection on Windows, and the client
/// then fails before it reads the answer.
fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
    use std::io::Read;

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

/// A one-shot HTTP server that answers any request with `body` and hands back what it saw.
fn stub_server(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let seen = read_request(&mut stream);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
        String::from_utf8_lossy(&seen).to_string()
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn a_server_error_is_tried_again_before_the_turn_fails() {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let requests = std::thread::spawn(move || {
        let mut count = 0;
        for status in ["503 Service Unavailable", "200 OK"] {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_request(&mut stream);
            let body = if status.starts_with("200") {
                r#"{"choices":[{"message":{"content":"готово"}}]}"#
            } else {
                "занято"
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).expect("write");
            count += 1;
        }
        count
    });

    let provider = Provider::new(format!("http://{addr}"), "k", "m");
    let text = provider
        .chat(&[harness2::provider::Message::user("привет")])
        .expect("chat");
    assert_eq!(text, "готово");
    assert_eq!(requests.join().expect("server thread"), 2);
}

#[test]
fn the_timeout_comes_from_the_manifest_when_given() {
    let mut manifest = manifest();
    manifest.provider = Some(ProviderConfig {
        base_url: Some("http://127.0.0.1:1".into()),
        model: Some("m".into()),
        api_key_env: Some("HARNESS_TEST_KEY_THAT_IS_NOT_SET".into()),
        session_header: None,
        timeout_secs: Some(180),
        max_tokens: None,
    });
    let error = Provider::from_env(&manifest).unwrap_err();
    assert!(
        error.contains("HARNESS_TEST_KEY_THAT_IS_NOT_SET"),
        "{error}"
    );
}

/// A server that answers one request as a stream of events, the way a real endpoint does.
/// A stream that arrives slowly, so a cancel has a window to land between two pieces.
/// A server that takes the request and then says nothing: the wait a human most wants to end.
fn silent_server() -> String {
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = read_request(&mut stream);
        std::thread::sleep(std::time::Duration::from_secs(5));
    });
    format!("http://{addr}/v1")
}

fn slow_sse_server() -> String {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = read_request(&mut stream);
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            )
            .expect("headers");
        stream
            .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"\xd0\xbf\xd0\xb5\xd1\x80\xd0\xb2\xd1\x8b\xd0\xb9\"}}]}\n\n")
            .expect("first");
        stream.flush().expect("flush");
        std::thread::sleep(std::time::Duration::from_millis(600));
        let _ = stream.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"\xd0\xb2\xd1\x82\xd0\xbe\xd1\x80\xd0\xbe\xd0\xb9\"}}]}\n\n");
        let _ = stream.write_all(b"data: [DONE]\n\n");
        let _ = stream.flush();
    });
    format!("http://{addr}/v1")
}

fn sse_server() -> String {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = read_request(&mut stream);
        let events = [
            r#"data: {"choices":[{"delta":{"content":"```tool\n"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"{\"name\":\"read\"}"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"\n```"}}],"usage":{"prompt_tokens":42,"completion_tokens":7}}"#,
            "data: [DONE]",
        ];
        let body = format!("{}\n\n", events.join("\n\n"));
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).expect("write");
    });
    format!("http://{addr}")
}

#[test]
fn a_streamed_answer_is_rebuilt_from_its_pieces() {
    let provider = Provider::new(sse_server(), "k", "m");
    let mut pieces = Vec::new();
    let answer = provider
        .chat_streaming(
            &[harness2::provider::Message::user("привет")],
            &mut |piece| pieces.push(piece.to_string()),
            &|| false,
        )
        .expect("stream");

    assert_eq!(pieces.len(), 3, "{pieces:?}");
    assert!(answer.starts_with("```tool"), "{answer}");
    assert_eq!(provider.usage().prompt_tokens, 42);
    assert_eq!(provider.usage().last_prompt_tokens, 42);
}

#[test]
fn an_endpoint_that_ignores_streaming_is_not_an_error() {
    let (base_url, _request) =
        stub_server(r#"{"choices":[{"message":{"content":"обычный ответ"}}]}"#);
    let provider = Provider::new(base_url, "k", "m");
    let failure = provider
        .chat_streaming(
            &[harness2::provider::Message::user("привет")],
            &mut |_| {},
            &|| false,
        )
        .expect_err("потока нет");
    assert!(
        matches!(failure, StreamError::Unsupported(_)),
        "{failure:?}"
    );
}

#[test]
fn pressing_esc_abandons_the_stream_and_keeps_what_was_written() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let base = slow_sse_server();
    let provider = harness2::provider::Provider::new(&base, "key", "test-model");
    let cancel = Arc::new(AtomicBool::new(false));
    let raiser = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            cancel.store(true, Ordering::SeqCst);
        })
    };

    let started = std::time::Instant::now();
    let result = provider.chat_streaming(
        &[harness2::provider::Message::user("привет")],
        &mut |_| {},
        &|| cancel.load(Ordering::SeqCst),
    );
    raiser.join().expect("raiser");

    match result {
        Err(harness2::provider::StreamError::Interrupted(partial)) => {
            assert_eq!(partial, "первый", "недописанный ответ сохраняется");
        }
        other => panic!("ожидалось прерывание, а пришло {other:?}"),
    }
    assert!(
        started.elapsed() < std::time::Duration::from_millis(600),
        "ожидание не должно тянуться до конца потока: {:?}",
        started.elapsed()
    );
}

#[test]
fn esc_ends_the_wait_for_a_server_that_has_not_started_answering() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let base = silent_server();
    let provider = harness2::provider::Provider::new(&base, "key", "test-model");
    let cancel = Arc::new(AtomicBool::new(false));
    let raiser = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            cancel.store(true, Ordering::SeqCst);
        })
    };

    let started = std::time::Instant::now();
    let result = provider.chat_streaming(
        &[harness2::provider::Message::user("привет")],
        &mut |_| {},
        &|| cancel.load(Ordering::SeqCst),
    );
    raiser.join().expect("raiser");
    let waited = started.elapsed();

    assert!(
        matches!(result, Err(harness2::provider::StreamError::Interrupted(_))),
        "ожидалось прерывание, а пришло {result:?}"
    );
    assert!(
        waited < std::time::Duration::from_secs(2),
        "ожидание заголовков не должно держать ход: {waited:?}"
    );
}

#[test]
fn esc_ends_a_plain_request_too() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // The endpoint that cannot stream: the plain path is the only one left, and Esc used to do
    // nothing there — the turn sat until the global timeout.
    let base = silent_server();
    let provider = harness2::provider::Provider::new(&base, "key", "test-model");
    let cancel = Arc::new(AtomicBool::new(false));
    let raiser = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            cancel.store(true, Ordering::SeqCst);
        })
    };

    let started = std::time::Instant::now();
    let result = harness2::agent::Model::chat_watched(
        &provider,
        &[harness2::provider::Message::user("привет")],
        &|| cancel.load(Ordering::SeqCst),
    );
    raiser.join().expect("raiser");
    let waited = started.elapsed();

    let error = result.expect_err("прервано, а не ответ");
    assert!(error.starts_with("прервано"), "{error}");
    assert!(
        waited < std::time::Duration::from_secs(2),
        "ожидание ответа не должно держать ход: {waited:?}"
    );
}

#[test]
fn a_broken_stream_is_a_failure_not_a_silent_empty_answer() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut chunk = [0u8; 2048];
        let _ = stream.read(&mut chunk);
        // A stream that opens and then says nothing at all.
        let reply = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        stream.write_all(reply.as_bytes()).expect("write");
    });

    let provider = Provider::new(format!("http://{addr}"), "k", "m");
    let failure = provider
        .chat_streaming(
            &[harness2::provider::Message::user("привет")],
            &mut |_| {},
            &|| false,
        )
        .expect_err("пустой поток");
    assert!(
        matches!(failure, StreamError::Unsupported(_)),
        "{failure:?}"
    );
}

#[test]
fn the_provider_streams_through_the_model_trait() {
    // Reaching the model as `&dyn Model` is how the agent loop sees it. A streaming method that
    // exists on the struct but is not wired into the trait is invisible there — which is exactly
    // how this broke once.
    let provider = Provider::new(sse_server(), "k", "m");
    let model: &dyn harness2::Model = &provider;

    let mut pieces = 0;
    let answer = model
        .chat_streaming(
            &[harness2::provider::Message::user("привет")],
            &mut |_| pieces += 1,
            &|| false,
        )
        .expect("stream");

    assert!(pieces > 1, "поток пришёл одним куском: {pieces}");
    assert!(answer.starts_with("```tool"), "{answer}");
    assert_eq!(model.last_prompt_tokens(), Some(42));
}
