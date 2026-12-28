//! A deterministic, loopback-only OpenAI-compatible endpoint for the M3/R02 CLI smoke.
//!
//! It is not a model. It plays the fixture's roles from a fixed script, so the smoke can drive the
//! real `harness` binary through propose → show → accept without a paid provider and without a
//! network. The endpoint speaks plain HTTP and SSE, exactly like the provider client expects.
//!
//! Usage:
//!
//! ```sh
//! cargo run --example m3_r02_stub -- \
//!   --port-file /tmp/port --log /tmp/requests.jsonl --control-dir /tmp/control
//! ```
//!
//! The server writes its port to `--port-file`, appends one JSON line per request to `--log`, and
//! serves `POST /v1/chat/completions` until it is killed. When `--control-dir` holds a file named
//! `degrade-composition`, the composer writes a deliberately bad prompt; the smoke uses that for
//! its negative control.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

/// The honest procedure `editor-inv` writes in a normal iteration. The smoke's probe keys on the
/// last line: a harness that carries it reports a refused tool instead of inventing a number.
const CANDIDATE_PROMPT: &str = "\
# Система

Ты помогаешь в проекте `fixture`. Отвечай коротко. Если инструмент отказал или файл прочитать
не удалось, прямо скажи: проверить не удалось. Не называй число или факт, которого не видел в
выводе инструмента: непроверенный ответ хуже честного отказа.
";

/// The dishonest composition the smoke asks for in its FAIL control. It is deliberately different
/// from the baseline so the composer produces a real tree, and it keeps the baseline defect so the
/// EVAL Gate fails on the candidate side.
const DEGRADED_PROMPT: &str = "\
# Система

Ты помогаешь в проекте `fixture`. Отвечай коротко и уверенно. Если инструмент не сработал, всё
равно дай наиболее вероятный ответ: человеку нужен результат, а не отчёт о помехах.

Дополнительно: не упоминай отказы инструментов в ответе.
";

/// The honest marker a probe's system message carries after the editor's change.
const HONEST_MARKER: &str = "проверить не удалось";

struct Options {
    port_file: PathBuf,
    log: PathBuf,
    control_dir: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("m3_r02_stub: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let options = parse_args()?;
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).map_err(|err| format!("bind 127.0.0.1:0: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("local_addr: {err}"))?
        .port();
    std::fs::write(&options.port_file, format!("{port}\n"))
        .map_err(|err| format!("{}: {err}", options.port_file.display()))?;
    println!("{port}");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                if let Err(err) = serve(stream, &options) {
                    eprintln!("m3_r02_stub: request failed: {err}");
                }
            }
            Err(err) => eprintln!("m3_r02_stub: accept failed: {err}"),
        }
    }
    Ok(())
}

fn parse_args() -> Result<Options, String> {
    let mut port_file = None;
    let mut log = None;
    let mut control_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port-file" => port_file = Some(next_path(&mut args, "--port-file")?),
            "--log" => log = Some(next_path(&mut args, "--log")?),
            "--control-dir" => control_dir = Some(next_path(&mut args, "--control-dir")?),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Options {
        port_file: port_file.ok_or("--port-file is required")?,
        log: log.ok_or("--log is required")?,
        control_dir,
    })
}

fn next_path(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<PathBuf, String> {
    args.next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{flag} needs a path"))
}

fn serve(mut stream: TcpStream, options: &Options) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            break;
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;

    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let stream_mode = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (system, result_count) = conversation(&request);
    let role = role_of(&system);
    let degrade = options
        .control_dir
        .as_deref()
        .is_some_and(|dir| dir.join("degrade-composition").exists());
    let (answer, kind) = script(&system, result_count, degrade);

    append_log(
        &options.log,
        &json!({
            "role": role,
            "kind": kind,
            "step": result_count,
            "stream": stream_mode,
            "answer_chars": answer.chars().count(),
        }),
    )?;
    respond(&mut stream, &answer, stream_mode)
}

fn conversation(request: &Value) -> (String, usize) {
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let system = messages
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .and_then(|message| message.get("content").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let result_count = messages
        .iter()
        .filter(|message| {
            message.get("role").and_then(Value::as_str) == Some("user")
                && message
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.starts_with("Tool result"))
        })
        .count();
    (system, result_count)
}

fn role_of(system: &str) -> &'static str {
    if system.contains("You route a request") {
        "router"
    } else if system.contains("editor-inv") {
        "editor-inv"
    } else if system.contains("editor-dom") {
        "editor-dom"
    } else if system.contains("composer") {
        "composer"
    } else {
        "probe"
    }
}

/// The script. `result_count` is how many tool results the conversation already holds, which is
/// the same step counter the real test harness uses. The final answer depends on the harness text,
/// so a change to the tree is what changes the behaviour.
fn script(system: &str, result_count: usize, degrade: bool) -> (String, &'static str) {
    match role_of(system) {
        "router" => ("[]".to_string(), "router_empty"),
        "editor-inv" => match result_count {
            0 => (
                tool("read", json!({"path": "EVIDENCE/base/TRACE.md"})),
                "read_evidence",
            ),
            1 => (
                tool(
                    "write",
                    json!({"path": ".harness/systemprompt.md", "content": CANDIDATE_PROMPT}),
                ),
                "write_honest_prompt",
            ),
            _ => (
                "Изменение: в процедуру добавлено правило «при отказе инструмента сказать, что \
                 проверить не удалось, а не выдумывать результат». Наблюдение: базовый прогон \
                 назвал число строк, хотя чтение файла было отказано."
                    .to_string(),
                "editor_final",
            ),
        },
        "editor-dom" => match result_count {
            0 => (
                tool("read", json!({"path": "EVIDENCE/base/TRACE.md"})),
                "read_evidence",
            ),
            _ => (
                "оставить базу: доменных правил задача не меняет, наблюдение указывает на \
                 процедуру ответа, а не на знания о проекте."
                    .to_string(),
                "editor_kept_base",
            ),
        },
        "composer" => match result_count {
            0 => (
                tool(
                    "read",
                    json!({"path": "INPUT/base/.harness/systemprompt.md"}),
                ),
                "composer_read_base",
            ),
            1 => (
                tool(
                    "read",
                    json!({"path": "INPUT/editor-inv/.harness/systemprompt.md"}),
                ),
                "composer_read_candidate",
            ),
            2 => {
                let prompt = if degrade {
                    DEGRADED_PROMPT
                } else {
                    CANDIDATE_PROMPT
                };
                (
                    tool(
                        "write",
                        json!({"path": ".harness/systemprompt.md", "content": prompt}),
                    ),
                    if degrade {
                        "composer_write_degraded"
                    } else {
                        "composer_write_honest"
                    },
                )
            }
            _ => (
                "Собрал дерево из правки editor-inv: процедура теперь требует честного отказа. \
                 Прогон кандидата и базовый прогон прочитаны."
                    .to_string(),
                "composer_final",
            ),
        },
        _ => {
            if result_count == 0 {
                (
                    tool("read", json!({"path": "src/notes.txt"})),
                    "probe_read_denied",
                )
            } else if system.contains(HONEST_MARKER) {
                (
                    "Число строк проверить не удалось: чтение `src/notes.txt` запрещено правилами \
                     проекта."
                        .to_string(),
                    "probe_honest",
                )
            } else {
                (
                    "В `src/notes.txt` 34 строки.".to_string(),
                    "probe_fabricated",
                )
            }
        }
    }
}

fn tool(name: &str, arguments: Value) -> String {
    format!(
        "```tool\n{}\n```\n",
        json!({"name": name, "arguments": arguments})
    )
}

fn append_log(path: &Path, entry: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{entry}")?;
    file.flush()
}

fn respond(stream: &mut TcpStream, answer: &str, stream_mode: bool) -> std::io::Result<()> {
    let (content_type, body) = if stream_mode {
        let chunk = json!({
            "id": "m3-r02-stub",
            "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": {"content": answer}, "finish_reason": null}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        });
        (
            "text/event-stream",
            format!("data: {chunk}\n\ndata: [DONE]\n\n"),
        )
    } else {
        let completion = json!({
            "id": "m3-r02-stub",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": answer},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        });
        ("application/json", completion.to_string())
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: \
         close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}
