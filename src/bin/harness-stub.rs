//! A deterministic, local OpenAI-compatible endpoint for offline demos and tests.
//!
//! This is not a provider fallback and never enters the production path: `harness serve` talks to
//! whatever `HARNESS_BASE_URL` names, and this binary is that endpoint only when a developer or a
//! test points it there. It answers from the conversation alone, so the same request always gets
//! the same answer and no key, cloud call or payment is involved.
//!
//! Script (deliberately tiny):
//! - no tool result yet: asks to `read` `AGENTS.md` (`STUB_TOOL_PATH`), or `bash` when the prompt
//!   carries `[denied]`;
//! - after a tool result: a final answer that names only what was actually read;
//! - `[slow]` in the prompt: one streamed piece, then a pause, so a test can cancel the run;
//! - `[fail]` in the prompt: HTTP 400, so a test can prove a failed run and recovery.
//! - `[env]` in the prompt: asks `bash` to print the provider variable, so a test can prove the
//!   tool child did not inherit it; a missing variable prints `tool-env:missing`.
//! - `[ask]` in the prompt: asks `bash` to append one byte to `permission-proof.txt`. The shipped
//!   rules do not allow that command, so the verdict is `Ask` and D3 must wait for a human.
//! - `[ask-long]` in the prompt: the same request as a command longer than the API preview, with
//!   an inert comment first and the proof-appending line only in the tail.
//! - `[diff]` in the prompt: asks `edit` on `known.txt`, so D4 can prove a real tracked change.
//! - `[subagent]` in the prompt: asks `task` for the shipped `reviewer` role.
//! - `[subagent-twice]`: two `task` calls for the same role, so a second invocation must not
//!   overwrite the first record.
//! - `[subagent-denied]`: a subagent asks `bash echo denied`, which the fixture denies; the run
//!   continues and the record says the call was refused.
//! - `[remember] <value>`: answers `Запомнил: <value>`. A later `[recall] <value>` answers
//!   `Помню: <value>` only when the previous user/assistant pair is actually in the request. This
//!   makes a second turn prove the first one reached the model, not just the browser.
//!
//! Usage: `harness-stub [--port <n>] [--tool-path <path>] [--trace <file>]`; prints the base URL it
//! listens on. `--trace` appends one JSON line per request with the messages that were sent, so an
//! offline test can inspect the exact history the harness built.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

/// Concurrent runs write to one trace file; a line must not be split between two requests.
static TRACE_LOCK: Mutex<()> = Mutex::new(());

fn main() {
    let mut port: u16 = 0;
    let mut tool_path = "AGENTS.md".to_string();
    let mut trace: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let Some(value) = args.next() else {
                    eprintln!("--port needs a value");
                    std::process::exit(2);
                };
                port = value.parse().unwrap_or_else(|_| {
                    eprintln!("--port needs a number, got {value:?}");
                    std::process::exit(2);
                });
            }
            "--tool-path" => {
                let Some(value) = args.next() else {
                    eprintln!("--tool-path needs a value");
                    std::process::exit(2);
                };
                tool_path = value;
            }
            "--trace" => {
                let Some(value) = args.next() else {
                    eprintln!("--trace needs a path");
                    std::process::exit(2);
                };
                trace = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                println!("harness-stub [--port <n>] [--tool-path <path>] [--trace <file>]");
                return;
            }
            other => {
                eprintln!("unknown argument {other:?}");
                std::process::exit(2);
            }
        }
    }

    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|err| {
        eprintln!("bind 127.0.0.1:{port}: {err}");
        std::process::exit(1);
    });
    let local = listener.local_addr().expect("local address");
    println!("stub: http://127.0.0.1:{}/v1", local.port());
    let _ = std::io::stdout().flush();

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let tool_path = tool_path.clone();
                let trace = trace.clone();
                std::thread::spawn(move || {
                    let _ = handle(stream, &tool_path, trace.as_deref());
                });
            }
            Err(err) => eprintln!("accept: {err}"),
        }
    }
}

fn handle(
    mut stream: TcpStream,
    tool_path: &str,
    trace: Option<&std::path::Path>,
) -> std::io::Result<()> {
    let request = read_request(&mut stream)?;
    let Some((head, body)) = request.split_once("\r\n\r\n") else {
        return respond_plain(&mut stream, 400, "bad request");
    };
    let body = body.as_bytes();
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let wants_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let contents = message_contents(&body);
    if contents.contains("[fail]") {
        return respond_plain(&mut stream, 400, "stub: requested failure");
    }
    let answer = answer_for(&contents, tool_path);
    if let Some(path) = trace {
        append_trace(path, &body, &answer);
    }

    if !wants_stream {
        return respond_json(&mut stream, &answer);
    }
    respond_stream(&mut stream, &answer, contents.contains("[slow]"))?;
    let _ = head;
    Ok(())
}

/// Append the exact request messages and the deterministic answer as one JSON line.
fn append_trace(path: &std::path::Path, body: &Value, answer: &str) {
    let line = json!({
        "messages": body.get("messages").cloned().unwrap_or(Value::Null),
        "answer": answer,
    });
    let _guard = TRACE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

fn marker_value(contents: &str, marker: &str) -> Option<String> {
    // The latest marker is the current request; earlier ones are history and must not shadow it.
    let after = contents.rsplit_once(marker)?.1;
    after
        .split_whitespace()
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn message_contents(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message.get("content").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn answer_for(contents: &str, tool_path: &str) -> String {
    let has_result = contents.contains("Tool result (");
    // The dialogue proof is answered before any tool script: it must depend on the history the
    // model actually received, and it needs no tools to do so.
    if let Some(value) = marker_value(contents, "[recall]") {
        return if contents.contains(&format!("Запомнил: {value}")) {
            format!("Помню: {value}")
        } else {
            format!("Не помню: {value}")
        };
    }
    if let Some(value) = marker_value(contents, "[remember]") {
        return format!("Запомнил: {value}");
    }
    if contents.contains("[subagent-twice]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "task",
                "arguments": {"name": "reviewer", "task": "первая проверка known.txt"}
            })),
            1 => tool_call(json!({
                "name": "task",
                "arguments": {"name": "reviewer", "task": "вторая проверка known.txt"}
            })),
            _ => "Готово: две проверки выполнены.".to_string(),
        };
    }
    if contents.contains("[diff-interleaved]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "one", "newText": "two"}]
                }
            })),
            1 => {
                // An untracked shell rewrite between two tracked calls: the tracker sees the gap,
                // and later tracked calls must not launder it back to `exact`. `>` would make the
                // command non-plain and turn a `bash:*` allow into `ask`; use an in-place edit.
                let command = if cfg!(windows) {
                    "powershell -NoProfile -Command \"Set-Content -NoNewline -Path known.txt -Value outside\""
                } else {
                    "sed -i 's/.*/outside/' known.txt"
                };
                tool_call(json!({
                    "name": "bash",
                    "arguments": {"command": command}
                }))
            }
            2 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "outside", "newText": "three"}]
                }
            })),
            3 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "three", "newText": "four"}]
                }
            })),
            _ => "Готово: файл правлен с внешним вмешательством в середине.".to_string(),
        };
    }
    if contents.contains("[subagent-slow]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "task",
                "arguments": {"name": "reviewer", "task": "[slow-nested] проверь known.txt"}
            })),
            _ => "Готово: вложенная проверка прервана границей прогона.".to_string(),
        };
    }
    // The nested run is the only one that sees this marker without the outer one. Its first answer
    // holds the run open long enough for the test to replace `subagents/` between begin and finish.
    if contents.contains("[slow-nested]") && !contents.contains("[subagent-slow]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "bash",
                "arguments": {"command": "sleep 2"}
            })),
            _ => "Готово: проверка завершена.".to_string(),
        };
    }
    if contents.contains("[diff-write-edit]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "write",
                "arguments": {"path": "known.txt", "content": "one\n"}
            })),
            1 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "one", "newText": "two"}]
                }
            })),
            _ => "Готово: файл перезаписан, затем отредактирован.".to_string(),
        };
    }
    if contents.contains("[diff-undo]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "beta", "newText": "BETA"}]
                }
            })),
            1 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "BETA", "newText": "beta"}]
                }
            })),
            _ => "Готово: правка отменена.".to_string(),
        };
    }
    if contents.contains("[diff-bash-after]") {
        return match contents.matches("Tool result (").count() {
            0 => tool_call(json!({
                "name": "edit",
                "arguments": {
                    "path": "known.txt",
                    "edits": [{"oldText": "beta", "newText": "BETA"}]
                }
            })),
            1 => {
                // `>` and `sed` are not equally portable: on Windows the shell is Git bash but its
                // `usr/bin` is not guaranteed on PATH, so use the PowerShell that is always there.
                let command = if cfg!(windows) {
                    "powershell -NoProfile -Command \"Set-Content -NoNewline -Path known.txt -Value outside\""
                } else {
                    "sed -i 's/.*/outside/' known.txt"
                };
                tool_call(json!({
                    "name": "bash",
                    "arguments": {"command": command}
                }))
            }
            _ => "Готово: файл изменён командой после правки.".to_string(),
        };
    }
    if contents.contains("[nested-denied]") && !has_result {
        return tool_call(json!({
            "name": "bash",
            "arguments": {"command": "echo denied"}
        }));
    }
    if has_result {
        if contents.contains("denied — ") {
            return "Готово: команда не выполнена, разрешение не получено.".to_string();
        }
        if contents.contains("[ask") {
            return "Готово: команда выполнена по разовому разрешению.".to_string();
        }
        return "Готово: прочитал AGENTS.md, ничего не менял. Это ответ локального стенда."
            .to_string();
    }
    if contents.contains("[diff]") {
        return tool_call(json!({
            "name": "edit",
            "arguments": {
                "path": "known.txt",
                "edits": [{"oldText": "beta", "newText": "BETA"}]
            }
        }));
    }
    if contents.contains("[subagent-denied]") {
        return tool_call(json!({
            "name": "task",
            "arguments": {"name": "reviewer", "task": "[nested-denied] проверь known.txt"}
        }));
    }
    if contents.contains("[subagent]") {
        return tool_call(json!({
            "name": "task",
            "arguments": {"name": "reviewer", "task": "проверь known.txt и верни отчёт"}
        }));
    }
    if contents.contains("[ask-long]") {
        // Longer than the 2000-character API preview: an inert comment keeps the cut invisible, and
        // the separate line is the part that would actually run. A UI that approves the preview
        // alone approves inert text and never sees the suffix.
        let command = format!(
            "true # {}\nprintf approved >> permission-proof.txt",
            "x".repeat(2_100)
        );
        return format!(
            "```tool\n{}\n```",
            json!({"name": "bash", "arguments": {"command": command}})
        );
    }
    if contents.contains("[ask-once]") {
        // The sleep holds the run open long enough that "the opposite decision is a conflict, not a
        // second chance" is checked before the finished run drops the request. Without it the test
        // races the cleanup and sometimes sees `permission_stale` instead.
        let command = "sleep 1; printf approved >> permission-proof.txt";
        return format!(
            "```tool\n{}\n```",
            json!({"name": "bash", "arguments": {"command": command}})
        );
    }
    if contents.contains("[ask]") {
        let command = "printf approved >> permission-proof.txt";
        return format!(
            "```tool\n{}\n```",
            json!({"name": "bash", "arguments": {"command": command}})
        );
    }
    if contents.contains("[env]") {
        let command = "printenv HARNESS_API_KEY || echo tool-env:missing";
        return format!(
            "```tool\n{}\n```",
            json!({"name": "bash", "arguments": {"command": command}})
        );
    }
    if contents.contains("[denied]") {
        return "```tool\n{\"name\":\"bash\",\"arguments\":{\"command\":\"echo denied\"}}\n```"
            .to_string();
    }
    format!(
        "```tool\n{}\n```",
        json!({"name": "read", "arguments": {"path": tool_path}})
    )
}

fn tool_call(value: Value) -> String {
    format!("```tool\n{value}\n```")
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        seen.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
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
            if seen.len() >= end + 4 + length {
                break;
            }
        }
    }
    Ok(String::from_utf8_lossy(&seen).to_string())
}

fn respond_json(stream: &mut TcpStream, answer: &str) -> std::io::Result<()> {
    let body = json!({
        "choices": [{"message": {"role": "assistant", "content": answer}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1}
    })
    .to_string();
    respond(
        stream,
        200,
        "application/json",
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .as_bytes(),
    )
}

fn respond_stream(stream: &mut TcpStream, answer: &str, slow: bool) -> std::io::Result<()> {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    // Split the answer so a client sees a real stream rather than one chunk that happens to be
    // labelled as one.
    // Chunk by characters, not bytes: splitting UTF-8 mid-codepoint would send U+FFFD.
    let chars: Vec<char> = answer.chars().collect();
    let pieces: Vec<String> = chars
        .chunks(48)
        .map(|chunk| chunk.iter().collect())
        .collect();
    for (index, piece) in pieces.iter().enumerate() {
        let event = json!({"choices": [{"delta": {"content": piece}}]});
        stream.write_all(format!("data: {event}\n\n").as_bytes())?;
        stream.flush()?;
        if slow && index == 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
    }
    stream.write_all(b"data: [DONE]\n\n")?;
    stream.flush()
}

fn respond_plain(stream: &mut TcpStream, status: u16, text: &str) -> std::io::Result<()> {
    let body = format!("{text}\n");
    respond(
        stream,
        status,
        "text/plain; charset=utf-8",
        format!(
            "HTTP/1.1 {status} Error\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .as_bytes(),
    )
}

fn respond(stream: &mut TcpStream, _status: u16, _kind: &str, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(bytes)?;
    stream.flush()
}
