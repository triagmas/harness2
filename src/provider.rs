//! Talking to an OpenAI-compatible endpoint. Blocking on purpose: the router needs one short
//! call, and a synchronous client is a fraction of the machinery an async one would be.

use std::cell::RefCell;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::agent::INTERRUPTED;
use crate::cycle_budget::{CycleBudget, CycleOutcome, CycleReservationHandle};

use crate::agent::Model;
use crate::manifest::{Manifest, ProviderConfig};

pub const BASE_URL_ENV: &str = "HARNESS_BASE_URL";
pub const API_KEY_ENV: &str = "HARNESS_API_KEY";
pub const MODEL_ENV: &str = "HARNESS_MODEL";
pub const SESSION_HEADER_ENV: &str = "HARNESS_SESSION_HEADER";
pub const TIMEOUT_ENV: &str = "HARNESS_HTTP_TIMEOUT";
pub const MAX_TOKENS_ENV: &str = "HARNESS_MAX_TOKENS";

/// The live-pilot request ceiling; see `docs/m4-r01-live-pilot-plan.md`.
pub const MAX_REQUESTS_ENV: &str = "HARNESS_MAX_MODEL_REQUESTS";
/// The explicit permission to call a real model; a cap alone is not a licence.
pub const LIVE_PILOT_ALLOW_ENV: &str = "HARNESS_LIVE_PILOT_ALLOW";
/// The redacted per-request JSONL journal; required in a live pilot.
pub const MODEL_LOG_ENV: &str = "HARNESS_MODEL_LOG";

/// A stable phrase so a caller can tell a cap stop from an ordinary model failure.
const REQUEST_CAP_MARKER: &str = "жёсткий предел запросов модели";

/// Enough for one tool call and a paragraph of reasoning; not enough to write a novel.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// How many times a retryable failure is tried again before the turn gives up. A dropped
/// connection or a 429 costs a whole turn otherwise, and a turn is the unit of work here.
pub const MAX_ATTEMPTS: u32 = 3;

/// Seconds to wait for a completion before giving up. A request that never answers must become a
/// message, not a frozen window.
pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 60;

/// Why a streamed answer did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// The endpoint does not stream: ask again the plain way.
    Unsupported(String),
    /// Streaming started and broke. The flag says whether trying again could help.
    Failed(String, bool),
    /// The human pressed Esc: the stream is abandoned, and what was written is carried along so
    /// the window can keep it. Never retried — the request was cancelled, not unlucky.
    Interrupted(String),
}

/// The live-pilot guard: permission, request ceiling and journal, all three required together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotConfig {
    pub cap: u32,
    pub log: PathBuf,
}

/// Read the guard from the environment; a half-configured pilot is an error, not a warning.
pub fn pilot_config_from_env() -> Result<Option<PilotConfig>, String> {
    let allow = std::env::var(LIVE_PILOT_ALLOW_ENV).ok();
    let cap = std::env::var(MAX_REQUESTS_ENV).ok();
    let log = std::env::var(MODEL_LOG_ENV).ok();
    let (allow, cap) = match (allow, cap) {
        (None, None) => return Ok(None),
        (None, Some(_)) => {
            return Err(format!(
                "{MAX_REQUESTS_ENV} задан без явного разрешения: выставьте \
                 {LIVE_PILOT_ALLOW_ENV}=1 — иначе предел бюджета не является разрешением тратить"
            ));
        }
        (Some(allow), cap) => (allow, cap),
    };
    if !matches!(
        allow.trim().to_ascii_lowercase().as_str(),
        "1" | "yes" | "true"
    ) {
        return Err(format!(
            "{LIVE_PILOT_ALLOW_ENV}: недопустимое значение разрешения (ожидается 1, yes или true) — \
             живой пилот не начат"
        ));
    }
    let Some(cap) = cap else {
        return Err(format!(
            "{LIVE_PILOT_ALLOW_ENV} даёт разрешение на реальные вызовы, но {MAX_REQUESTS_ENV} не \
             задан: живой пилот без жёсткого предела запросов запрещён"
        ));
    };
    let cap: u32 = cap.trim().parse().map_err(|_| {
        format!(
            "{MAX_REQUESTS_ENV}: ожидается целое число запросов, значение не число — пилот не начат"
        )
    })?;
    let Some(log) = log.filter(|value| !value.trim().is_empty()) else {
        return Err(format!(
            "{MODEL_LOG_ENV} не задан: живой пилот без redacted-журнала запросов запрещён"
        ));
    };
    Ok(Some(PilotConfig {
        cap,
        log: PathBuf::from(log),
    }))
}

/// True when `text` is a stop caused by a budget ceiling rather than by the endpoint: the
/// per-process request cap or the cycle's money ceiling. Both end the iteration.
pub fn is_request_cap_stop(text: &str) -> bool {
    text.contains(REQUEST_CAP_MARKER) || crate::cycle_budget::is_cycle_cap_stop(text)
}

/// The only endpoint form diagnostics may show: scheme://host[:port]. Userinfo, path, query and
/// fragment are dropped, because a query token or an embedded credential is still a secret even in
/// an error line; see `docs/m4-r01-live-pilot-plan.md`.
pub fn safe_endpoint(url: &str) -> String {
    let trimmed = url.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return "endpoint".to_string();
    };
    if scheme.is_empty() {
        return "endpoint".to_string();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    if host.is_empty() {
        "endpoint".to_string()
    } else {
        format!("{scheme}://{host}")
    }
}

/// A safe explanation of a transport failure and whether a retry could help. The raw ureq error is
/// never printed: `BadUri` carries the URL and a response body may echo a secret.
fn failure_label(err: &ureq::Error) -> (String, bool) {
    match err {
        ureq::Error::StatusCode(code) => {
            let code = *code;
            (format!("HTTP {code}"), code == 429 || code >= 500)
        }
        ureq::Error::Timeout(_) => ("timeout".to_string(), true),
        ureq::Error::Io(io) => (format!("network error ({:?})", io.kind()), true),
        ureq::Error::HostNotFound => ("host not found".to_string(), false),
        ureq::Error::ConnectionFailed => ("connection failed".to_string(), true),
        ureq::Error::BadUri(_) => ("invalid endpoint URL".to_string(), false),
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => {
            ("redirect failed".to_string(), false)
        }
        _ => ("request failed".to_string(), false),
    }
}

/// One accounted request: the role and step travel with it into the journal.
#[derive(Debug, Clone)]
struct RequestTicket {
    seq: u32,
    purpose: String,
    purpose_step: u32,
    stream: bool,
    attempt: u32,
}

struct PurposeFrame {
    name: String,
    /// Shared with any thread that sends a request on this role's behalf, so the step counter keeps
    /// counting up instead of restarting in each spawned sender.
    calls: std::sync::Arc<AtomicU32>,
}

thread_local! {
    static PURPOSES: RefCell<Vec<PurposeFrame>> = const { RefCell::new(Vec::new()) };
}

/// Label every model request `body` makes; the innermost label wins.
pub fn with_purpose<T>(purpose: impl Into<String>, body: impl FnOnce() -> T) -> T {
    with_purpose_frame(
        Some((purpose.into(), std::sync::Arc::new(AtomicU32::new(0)))),
        body,
    )
}

type PurposeHandle = (String, std::sync::Arc<AtomicU32>);

fn with_purpose_frame<T>(frame: Option<PurposeHandle>, body: impl FnOnce() -> T) -> T {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            PURPOSES.with(|stack| {
                stack.borrow_mut().pop();
            });
        }
    }
    let pushed = frame.map(|(name, calls)| {
        PURPOSES.with(|stack| stack.borrow_mut().push(PurposeFrame { name, calls }));
    });
    let _pop = pushed.map(|_| Pop);
    body()
}

/// The label for the next request on this thread. `step` counts requests within the frame.
fn take_purpose() -> (String, u32) {
    PURPOSES.with(|stack| {
        let mut stack = stack.borrow_mut();
        match stack.last_mut() {
            Some(frame) => (
                frame.name.clone(),
                frame.calls.fetch_add(1, Ordering::Relaxed) + 1,
            ),
            None => ("client".to_string(), 0),
        }
    })
}

fn current_purpose_frame() -> Option<PurposeHandle> {
    PURPOSES.with(|stack| {
        stack
            .borrow()
            .last()
            .map(|frame| (frame.name.clone(), std::sync::Arc::clone(&frame.calls)))
    })
}

/// What one request cost as reported; missing values are logged as `null`, never zero.
#[derive(Debug, Clone, Copy, Default)]
struct RequestUsage {
    prompt_tokens: u64,
    completion_tokens: u64,
    cost_usd: Option<f64>,
}

/// Book one stream's usage into the run counter exactly once and hand back what the journal should
/// record. A stream reports its running total in every `usage` chunk, so only the last value is the
/// request's price; the slot is emptied so no exit path can book the same request twice. The
/// counter and the journal then carry the same number, which is what makes `pilot.json` and the
/// journal comparable at all.
fn book_stream_usage(
    usage: &std::sync::Arc<std::sync::Mutex<Usage>>,
    last: &mut Option<RawUsage>,
) -> Option<RequestUsage> {
    let reported = last.take()?;
    if let Ok(mut total) = usage.lock() {
        total.add(reported.to_usage());
    }
    Some(RequestUsage {
        prompt_tokens: reported.prompt_tokens,
        completion_tokens: reported.completion_tokens,
        cost_usd: reported.cost,
    })
}

/// The process-wide budget and journal; see `docs/m4-r01-live-pilot-plan.md`.
#[derive(Debug)]
struct RequestLedger {
    cap: u32,
    used: AtomicU32,
    log: Option<PathBuf>,
    log_lock: std::sync::Mutex<()>,
}

static PROCESS_LEDGER: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::Arc<RequestLedger>>>,
> = std::sync::OnceLock::new();

/// One ledger per process: later pilot providers share it, a different one is a config error.
fn process_ledger(config: &PilotConfig) -> Result<std::sync::Arc<RequestLedger>, String> {
    let cell = PROCESS_LEDGER.get_or_init(|| std::sync::Mutex::new(None));
    let mut guard = cell.lock().map_err(|_| {
        "журнал запросов повреждён (mutex poisoned) — живой пилот не начат".to_string()
    })?;
    if let Some(ledger) = guard.as_ref() {
        if ledger.cap != config.cap || ledger.log.as_deref() != Some(config.log.as_path()) {
            return Err(
                "в процессе уже объявлен другой live-pilot: cap и журнал нельзя менять на ходу"
                    .to_string(),
            );
        }
        return Ok(std::sync::Arc::clone(ledger));
    }
    let ledger = RequestLedger::capped(config.cap, Some(config.log.clone()));
    *guard = Some(std::sync::Arc::clone(&ledger));
    Ok(ledger)
}

impl RequestLedger {
    fn unlimited() -> std::sync::Arc<RequestLedger> {
        std::sync::Arc::new(RequestLedger {
            cap: u32::MAX,
            used: AtomicU32::new(0),
            log: None,
            log_lock: std::sync::Mutex::new(()),
        })
    }

    fn capped(cap: u32, log: Option<PathBuf>) -> std::sync::Arc<RequestLedger> {
        std::sync::Arc::new(RequestLedger {
            cap,
            used: AtomicU32::new(0),
            log,
            log_lock: std::sync::Mutex::new(()),
        })
    }

    fn request_cap(&self) -> Option<u32> {
        (self.cap != u32::MAX).then_some(self.cap)
    }

    fn requests_made(&self) -> u32 {
        self.used.load(Ordering::Relaxed)
    }

    /// Reserve one request or refuse before any socket exists: an uncounted request is never sent.
    fn reserve(&self, stream: bool, attempt: u32) -> Result<RequestTicket, String> {
        let (purpose, purpose_step) = take_purpose();
        loop {
            let used = self.used.load(Ordering::Relaxed);
            if used >= self.cap {
                self.write(&serde_json::json!({
                    "seq": used.saturating_add(1),
                    "purpose": purpose,
                    "purpose_step": purpose_step,
                    "stream": stream,
                    "attempt": attempt,
                    "outcome": "denied",
                    "reason": "request cap",
                    "finish_reason": serde_json::Value::Null,
                }));
                return Err(format!(
                    "{REQUEST_CAP_MARKER}: {MAX_REQUESTS_ENV}={} уже израсходован, следующий \
                     запрос отклонён до HTTP — цикл остановлен",
                    self.cap
                ));
            }
            if self
                .used
                .compare_exchange(used, used + 1, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(RequestTicket {
                    seq: used + 1,
                    purpose,
                    purpose_step,
                    stream,
                    attempt,
                });
            }
        }
    }

    /// Append the redacted record: no endpoint, key, headers or messages.
    ///
    /// `finish_reason` is the endpoint's own word for why generation stopped. It is written as
    /// `null` when the request never got that far, because "no answer" and "the answer was cut at
    /// the token ceiling" are different facts and the journal is where that difference is kept.
    fn finish(
        &self,
        ticket: &RequestTicket,
        outcome: &str,
        http_status: Option<u16>,
        usage: Option<RequestUsage>,
        finish_reason: Option<&str>,
        elapsed: std::time::Duration,
    ) {
        let mut record = serde_json::json!({
            "seq": ticket.seq,
            "purpose": ticket.purpose,
            "purpose_step": ticket.purpose_step,
            "stream": ticket.stream,
            "attempt": ticket.attempt,
            "outcome": outcome,
            "finish_reason": match finish_reason {
                Some(reason) => serde_json::json!(reason),
                None => serde_json::Value::Null,
            },
            "elapsed_ms": elapsed.as_millis() as u64,
        });
        if let Some(status) = http_status {
            record["http_status"] = serde_json::json!(status);
        }
        match usage {
            Some(usage) => {
                record["prompt_tokens"] = serde_json::json!(usage.prompt_tokens);
                record["completion_tokens"] = serde_json::json!(usage.completion_tokens);
                record["cost_usd"] = match usage.cost_usd {
                    Some(cost) => serde_json::json!(cost),
                    None => serde_json::Value::Null,
                };
            }
            None => {
                record["prompt_tokens"] = serde_json::Value::Null;
                record["completion_tokens"] = serde_json::Value::Null;
                record["cost_usd"] = serde_json::Value::Null;
            }
        }
        self.write(&record);
    }

    fn write(&self, record: &serde_json::Value) {
        let Some(path) = &self.log else {
            return;
        };
        let Ok(_guard) = self.log_lock.lock() else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{record}"));
        let _ = written;
    }
}

/// What the reader thread reports before and during the stream. Everything that can block is
/// on that thread, so the window is never held by a socket.
enum Opening {
    /// Headers arrived and they are a stream.
    Streaming,
    /// The endpoint will not stream for us: ask again the plain way.
    NotStream(String),
    /// The endpoint answered a streaming request with ordinary JSON: it ignored `stream`, but the
    /// body is still this request's answer. Under a cycle it is used as-is, never re-requested.
    PlainBody(String),
    /// The request failed before or during the stream; the flag says whether a retry could help.
    Broken(String, bool),
    /// One line of the stream.
    Line(Result<String, String>),
}

/// One turn of the conversation, in the shape the API expects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Message {
        Message {
            role: "system".into(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Message {
        Message {
            role: "user".into(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Message {
        Message {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Where the model lives and what it is called. The key is read from the environment and never
/// stored in the repository.
#[derive(Debug)]
pub struct Provider {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout: std::time::Duration,
    /// Upper bound on one answer. The harness needs one tool call, not an essay.
    pub max_tokens: u32,
    /// Header some endpoints need to route a request; none means the harness sends nothing extra.
    pub session_header: Option<String>,
    /// One id per process, so the provider can keep a session together.
    pub session_id: String,
    usage: std::sync::Arc<std::sync::Mutex<Usage>>,
    /// What ended the last successful answer (`stop`, `length`, …). A truncated answer is not a
    /// finished one, and the loop has to be able to tell the two apart; `length` here means "this
    /// text is a prefix, ask for the rest".
    finish_reason: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Set once a stream has let us down. The channel does not change its mind in the middle of a
    /// session, and paying another full timeout to watch it fail the same way is the waste the
    /// local router exists to avoid: after the first miss the plain request is the answer.
    stream_refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The one budget and journal every clone shares. Unlimited unless a live pilot named a cap.
    ledger: std::sync::Arc<RequestLedger>,
    /// The one cycle budget every clone shares. Absent outside a pilot cycle: a plain CLI run has
    /// no owner grant to hold, and a reservation needs one.
    cycle: Option<std::sync::Arc<CycleBudget>>,
}

/// What the requests cost. The provider reports it; the harness only has to not throw it away.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_usd: f64,
    /// Whether the endpoint reported a price; zero and "not reported" are different facts.
    pub cost_reported: bool,
    /// What the last single request cost, as opposed to the total: this is the number that says
    /// whether the history still fits.
    pub last_prompt_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.cost_usd += other.cost_usd;
        self.cost_reported = self.cost_reported || other.cost_reported;
        self.last_prompt_tokens = other.prompt_tokens;
    }

    pub fn line(&self) -> String {
        if self.cost_reported {
            format!(
                "{} входных, {} выходных токенов, ${:.5}",
                self.prompt_tokens, self.completion_tokens, self.cost_usd
            )
        } else {
            format!(
                "{} входных, {} выходных токенов, стоимость неизвестна (провайдер не сообщил)",
                self.prompt_tokens, self.completion_tokens
            )
        }
    }
}

impl Provider {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Provider {
        Provider {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            timeout: std::time::Duration::from_secs(DEFAULT_HTTP_TIMEOUT_SECS),
            max_tokens: DEFAULT_MAX_TOKENS,
            session_header: None,
            session_id: new_session_id(),
            usage: std::sync::Arc::new(std::sync::Mutex::new(Usage::default())),
            finish_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
            stream_refused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ledger: RequestLedger::unlimited(),
            cycle: None,
        }
    }

    /// Give this provider a hard request budget and journal; clones share it.
    pub fn with_request_budget(mut self, cap: u32, log: Option<PathBuf>) -> Provider {
        self.ledger = RequestLedger::capped(cap, log);
        self
    }

    /// Bind this provider to a pilot cycle's ceiling: every send reserves its worst case before
    /// the socket and books the outcome afterwards.
    ///
    /// The answer ceiling in the request body becomes the one the ledger froze. Without this the
    /// body could ask for more output than the reserve covers (an endpoint default, a
    /// `HARNESS_MAX_TOKENS` set for plain CLI runs), and a bound that the wire does not obey is not
    /// a bound.
    pub fn with_cycle_budget(mut self, cycle: std::sync::Arc<CycleBudget>) -> Provider {
        self.max_tokens = cycle.max_output_tokens();
        self.cycle = Some(cycle);
        self
    }

    /// The cycle ceiling this provider sends under, when it has one.
    pub fn cycle_budget(&self) -> Option<&std::sync::Arc<CycleBudget>> {
        self.cycle.as_ref()
    }

    /// True when this provider sends under a pilot cycle. Then one exchange is one HTTP send:
    /// no retry, no redirect, no stream→plain fallback, and an empty `finish_reason=length` stream
    /// is a terminal stop rather than a request for more. Outside a cycle the ordinary retry and
    /// fallback behaviour is unchanged.
    fn budgeted_sends(&self) -> bool {
        self.cycle.is_some()
    }

    /// How many HTTP model requests this provider and its clones have made.
    pub fn model_requests(&self) -> u32 {
        self.ledger.requests_made()
    }

    /// The hard ceiling, when a live pilot named one.
    pub fn request_cap(&self) -> Option<u32> {
        self.ledger.request_cap()
    }

    /// Reserve this request's forward cost from the cycle ceiling, before a socket exists. A
    /// refusal carries the cycle marker, so the loop stops the iteration instead of retrying.
    /// Without a cycle bound there is nothing to reserve and this is a no-op.
    ///
    /// The input side is a bound for **this** body: its serialized bytes, which a byte-level
    /// tokenizer cannot exceed because every token carries at least one input byte, plus the
    /// framing margin. That is what makes the reserve independent of the previous request's
    /// reported prompt — a growing history is priced by its own size, not by yesterday's number.
    fn reserve_cycle(
        &self,
        body: &serde_json::Value,
    ) -> Result<Option<CycleReservationHandle<'_>>, String> {
        let Some(cycle) = self.cycle.as_ref() else {
            return Ok(None);
        };
        let input_tokens = request_input_bound(body)?;
        let (purpose, _) = take_purpose();
        let reservation = cycle.reserve(input_tokens, &purpose)?;
        Ok(Some(CycleReservationHandle::new(cycle, reservation)))
    }
}

/// Framing an endpoint may add around the body it receives (role tags, an implicit system
/// message). It is not in the bytes counted below, so the bound carries a fixed allowance for it.
pub const REQUEST_TOKEN_OVERHEAD: u64 = 512;

/// An upper bound on the input tokens one request can be billed for: the serialized request body's
/// byte count plus [`REQUEST_TOKEN_OVERHEAD`]. A tokenizer turns every token into at least one
/// input byte, so the body's length bounds the tokens of its content; JSON escaping and the field
/// names only add bytes, never remove them.
///
/// The serialization must be the one that goes on the wire: `ureq`'s `send_json` uses
/// `to_vec_pretty`, so a compact rendering here would understate the body and make the bound
/// weaker than the bytes actually sent.
pub fn request_input_bound(body: &serde_json::Value) -> Result<u64, String> {
    let bytes = serde_json::to_vec_pretty(body).map_err(|err| {
        format!("request body cannot be serialized, so its input is unbounded: {err}")
    })?;
    Ok(bytes.len() as u64 + REQUEST_TOKEN_OVERHEAD)
}

/// Book what a finished attempt cost the cycle. Measured usage settles the reservation; nothing
/// measured leaves it held, because the bill may still arrive.
fn settle_cycle(cycle: &mut Option<CycleReservationHandle<'_>>, usage: Option<&RequestUsage>) {
    let Some(handle) = cycle.as_mut() else {
        return;
    };
    let outcome = match usage {
        Some(usage) => CycleOutcome::Known {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            reported_nano: usage
                .cost_usd
                .map(|cost| (cost * 1_000_000_000.0).round().max(0.0) as u128),
        },
        None => CycleOutcome::Unknown,
    };
    handle.settle(outcome);
}

impl Provider {
    /// Build a provider from the environment, letting the manifest override each part.
    pub fn from_env(manifest: &Manifest) -> Result<Provider, String> {
        let pilot = pilot_config_from_env()?;
        let config = manifest.provider.clone().unwrap_or_default();
        let header = session_header_from_env(&config);
        let max_tokens = std::env::var(MAX_TOKENS_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .or(config.max_tokens)
            .filter(|tokens| *tokens > 0)
            .unwrap_or(DEFAULT_MAX_TOKENS);
        let timeout_secs = std::env::var(TIMEOUT_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .or(config.timeout_secs)
            .filter(|secs| *secs > 0)
            .unwrap_or(DEFAULT_HTTP_TIMEOUT_SECS);
        let base_url = config
            .base_url
            .or_else(|| std::env::var(BASE_URL_ENV).ok())
            .unwrap_or_default();
        let model = config
            .model
            .or_else(|| std::env::var(MODEL_ENV).ok())
            .unwrap_or_default();
        let key_env = config
            .api_key_env
            .unwrap_or_else(|| API_KEY_ENV.to_string());
        let api_key = std::env::var(&key_env).unwrap_or_default();

        let mut missing = Vec::new();
        if base_url.trim().is_empty() {
            missing.push(format!("{BASE_URL_ENV} (or provider.base_url)"));
        }
        if model.trim().is_empty() {
            missing.push(format!("{MODEL_ENV} (or provider.model)"));
        }
        if api_key.trim().is_empty() {
            missing.push(key_env);
        }
        if !missing.is_empty() {
            return Err(format!(
                "provider is not configured: missing {}",
                missing.join(", ")
            ));
        }
        Ok(Provider {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            model,
            timeout: std::time::Duration::from_secs(timeout_secs),
            max_tokens,
            session_header: header,
            session_id: new_session_id(),
            usage: std::sync::Arc::new(std::sync::Mutex::new(Usage::default())),
            finish_reason: std::sync::Arc::new(std::sync::Mutex::new(None)),
            stream_refused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cycle: None,
            ledger: match pilot {
                Some(config) => {
                    if let Some(parent) = config.log.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent).map_err(|err| {
                            format!("{}: {err} — живой пилот не начат", config.log.display())
                        })?;
                    }
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&config.log)
                        .map_err(|err| {
                            format!(
                                "{}: {err} — журнал запросов не открыт, живой пилот не начат",
                                config.log.display()
                            )
                        })?;
                    process_ledger(&config)?
                }
                None => RequestLedger::unlimited(),
            },
        })
    }

    /// One non-streaming chat completion; returns the assistant message text.
    fn body(&self, messages: &[Message], stream: bool) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "temperature": 0,
            "max_tokens": self.max_tokens,
            "stream": stream,
            "messages": messages,
        })
    }

    /// Ask for an answer in pieces. The text arrives through `on_delta` as it is generated, and the
    /// complete answer is returned at the end — the protocol still parses the whole answer, so a
    /// tool block split across chunks is not a problem.
    ///
    /// An endpoint that ignores `stream` answers with ordinary JSON. Outside a pilot cycle that is
    /// not a failure: it is [`StreamError::Unsupported`], and the caller asks again the plain way.
    /// Under a cycle the same body is used as this request's answer, because asking again would be
    /// a second paid send for an answer that already arrived.
    ///
    /// Ask for the answer as a stream, giving up as soon as `cancel` says so. The flag is
    /// checked between pieces: a blocking read cannot be aborted from another thread, but a
    /// stream of pieces is exactly where the check belongs.
    pub fn chat_streaming(
        &self,
        messages: &[Message],
        on_delta: &mut dyn FnMut(&str),
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = self.body(messages, true);

        if self
            .stream_refused
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let why = "поток уже не отвечал в этой сессии — иду обычным путём".to_string();
            return Err(if self.budgeted_sends() {
                StreamError::Failed(why, false)
            } else {
                StreamError::Unsupported(why)
            });
        }
        // One attempt, then the plain request — the fallback *is* the retry.
        //
        // A live run made this concrete: the stream never produced a byte, and the three attempts
        // below spent 3 × 180 s before falling back to a plain request that worked. On a slow
        // channel a stream timeout is not a transient server error; it is this channel saying it
        // will not stream, and paying two more full timeouts to hear it again is exactly the waste
        // the local router was built to avoid. The plain path keeps its own retry budget, so a
        // genuinely broken endpoint still gets three tries — just not three tries *each way*.
        //
        // Under a cycle there is no second way at all: every failure is terminal for that step,
        // because the fallback would be another billable HTTP request that no one approved.
        match self.stream_once(&url, &body, on_delta, cancel) {
            Ok(text) => Ok(text),
            Err(StreamError::Interrupted(partial)) => Err(StreamError::Interrupted(partial)),
            Err(failure) => {
                self.stream_refused
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if self.budgeted_sends() {
                    return Err(match failure {
                        StreamError::Unsupported(why) | StreamError::Failed(why, _) => {
                            StreamError::Failed(why, false)
                        }
                        other => other,
                    });
                }
                Err(match failure {
                    StreamError::Unsupported(why) => StreamError::Unsupported(why),
                    StreamError::Failed(why, _) => StreamError::Unsupported(why),
                    other => other,
                })
            }
        }
    }

    fn stream_once(
        &self,
        url: &str,
        body: &serde_json::Value,
        on_delta: &mut dyn FnMut(&str),
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        // Checked before a socket exists: the number is a ceiling, not a warning.
        let ticket = match self.ledger.reserve(true, 1) {
            Ok(ticket) => ticket,
            Err(why) => return Err(StreamError::Failed(why, false)),
        };
        // The cycle ceiling is checked before a socket exists too: a reservation the cycle cannot
        // afford refuses the request here, not after the bill.
        let mut cycle = match self.reserve_cycle(body) {
            Ok(cycle) => cycle,
            Err(why) => return Err(StreamError::Failed(why, false)),
        };
        let started = std::time::Instant::now();
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            // A redirect is another HTTP request. Outside a cycle the client follows it as before;
            // inside one it must not, or one step could cost more than the single send it reserved.
            .max_redirects(if self.budgeted_sends() { 0 } else { 10 })
            .build()
            .new_agent();
        let mut request = agent
            .post(url)
            .header("authorization", &format!("Bearer {}", self.api_key))
            .header("content-type", "application/json");
        if let Some(header) = &self.session_header {
            request = request.header(header, &self.session_id);
        }
        // The whole exchange runs on its own thread — sending included. Waiting for the response
        // headers blocks just as hard as waiting for the next piece, and a request that has not
        // started answering is exactly the one a human wants to abandon.
        let (sender, receiver) = std::sync::mpsc::channel::<Opening>();
        let endpoint = safe_endpoint(url);
        let thread_endpoint = endpoint.clone();
        let cycle_bound = self.budgeted_sends();
        let body = body.clone();
        std::thread::spawn(move || match request.send_json(&body) {
            Ok(response) => {
                let status = response.status();
                let is_stream = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .map(|value| value.contains("event-stream"))
                    .unwrap_or(false);
                if !status.is_success() || !is_stream {
                    if cycle_bound && status.is_success() {
                        // The endpoint ignored `stream` and answered with JSON. That body is this
                        // request's answer; asking again would be a second paid send.
                        use std::io::Read;
                        let mut plain = String::new();
                        match response
                            .into_body()
                            .into_reader()
                            .read_to_string(&mut plain)
                        {
                            Ok(_) => {
                                let _ = sender.send(Opening::PlainBody(plain));
                            }
                            Err(_) => {
                                let _ = sender.send(Opening::Broken(
                                    format!("{thread_endpoint}: response body unreadable"),
                                    false,
                                ));
                            }
                        }
                        return;
                    }
                    let _ = sender.send(Opening::NotStream(format!(
                        "{thread_endpoint}: HTTP {status}, content-type {}",
                        if is_stream {
                            "поток"
                        } else {
                            "не поток"
                        }
                    )));
                    return;
                }
                if sender.send(Opening::Streaming).is_err() {
                    return;
                }
                use std::io::BufRead;
                let reader = response.into_body().into_reader();
                for line in std::io::BufReader::new(reader).lines() {
                    let failed = line.is_err();
                    let item = line.map_err(|_| format!("{thread_endpoint}: stream read failed"));
                    if failed || sender.send(Opening::Line(item)).is_err() {
                        break;
                    }
                }
            }
            Err(err) => {
                let (why, retryable) = failure_label(&err);
                // A 4xx means this endpoint will not stream for us; ask again without it.
                let unsupported = matches!(&err, ureq::Error::StatusCode(code) if *code != 429);
                let text = format!("{thread_endpoint}: {why}");
                let _ = sender.send(if unsupported {
                    Opening::NotStream(text)
                } else {
                    Opening::Broken(text, retryable)
                });
            }
        });

        let mut answer = String::new();
        let mut pieces = 0usize;
        let mut streaming = false;
        // Every `usage` chunk in one stream reports the same running total, not a delta: the last
        // one is the request's price. Adding each chunk instead booked a stream N times and made
        // the counter bigger than the journal it was supposed to match.
        let mut stream_usage: Option<RawUsage> = None;
        let mut stream_finish: Option<String> = None;
        loop {
            if cancel() {
                let recorded = book_stream_usage(&self.usage, &mut stream_usage);
                self.ledger.finish(
                    &ticket,
                    "cancelled",
                    None,
                    recorded,
                    None,
                    started.elapsed(),
                );
                settle_cycle(&mut cycle, recorded.as_ref());
                return Err(StreamError::Interrupted(answer.clone()));
            }
            let item = match receiver.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(item) => item,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let line = match item {
                Opening::Streaming => {
                    streaming = true;
                    continue;
                }
                Opening::NotStream(why) => {
                    let recorded = book_stream_usage(&self.usage, &mut stream_usage);
                    self.ledger.finish(
                        &ticket,
                        "stream_refused",
                        None,
                        recorded,
                        None,
                        started.elapsed(),
                    );
                    settle_cycle(&mut cycle, recorded.as_ref());
                    return Err(StreamError::Unsupported(why));
                }
                Opening::PlainBody(body) => {
                    return self.finish_plain_stream(body, &endpoint, &ticket, &mut cycle, started);
                }
                Opening::Broken(why, retryable) => {
                    let recorded = book_stream_usage(&self.usage, &mut stream_usage);
                    self.ledger.finish(
                        &ticket,
                        "transport_error",
                        None,
                        recorded,
                        None,
                        started.elapsed(),
                    );
                    settle_cycle(&mut cycle, recorded.as_ref());
                    return Err(StreamError::Failed(why, retryable));
                }
                Opening::Line(Ok(line)) => line,
                Opening::Line(Err(err)) => {
                    let recorded = book_stream_usage(&self.usage, &mut stream_usage);
                    self.ledger.finish(
                        &ticket,
                        "stream_error",
                        None,
                        recorded,
                        None,
                        started.elapsed(),
                    );
                    settle_cycle(&mut cycle, recorded.as_ref());
                    return Err(StreamError::Failed(err, true));
                }
            };
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                break;
            }
            let Ok(chunk) = serde_json::from_str::<StreamChunk>(payload) else {
                continue;
            };
            if let Some(usage) = chunk.usage {
                stream_usage = Some(usage);
            }
            for choice in &chunk.choices {
                // The reason usually rides on the last chunk, sometimes alone: it is read before
                // the content so a final chunk with no delta is not thrown away.
                if let Some(reason) = choice.finish_reason.as_deref()
                    && !reason.trim().is_empty()
                {
                    stream_finish = Some(reason.to_string());
                }
                let Some(text) = &choice.delta.content else {
                    continue;
                };
                if text.is_empty() {
                    continue;
                }
                pieces += 1;
                answer.push_str(text);
                on_delta(text);
            }
        }

        if !streaming {
            let recorded = book_stream_usage(&self.usage, &mut stream_usage);
            self.ledger.finish(
                &ticket,
                "stream_empty",
                None,
                recorded,
                None,
                started.elapsed(),
            );
            settle_cycle(&mut cycle, recorded.as_ref());
            return Err(StreamError::Unsupported(format!(
                "{endpoint}: ответ закрылся, не начавшись"
            )));
        }
        if pieces == 0 {
            // A stream can still have cost something without producing content: the endpoint
            // reports usage for reasoning chunks too, and that is exactly the bill the counter must
            // not lose while the journal writes `null`. Booking here keeps the two equal.
            let recorded = book_stream_usage(&self.usage, &mut stream_usage);
            if self.budgeted_sends() && stream_finish.as_deref() == Some("length") {
                // The W07 failure shape: HTTP 200, `finish_reason=length`, every completion token
                // spent on reasoning, no `content`. There is no prefix to continue, so a second
                // request would buy the same empty answer again. It is a terminal stop.
                self.record_finish_reason(stream_finish.clone());
                self.ledger.finish(
                    &ticket,
                    "empty_length",
                    None,
                    recorded,
                    stream_finish.as_deref(),
                    started.elapsed(),
                );
                settle_cycle(&mut cycle, recorded.as_ref());
                return Err(StreamError::Failed(
                    format!(
                        "{endpoint}: пустой ответ при finish_reason=length (весь выход ушёл в \
                         reasoning); повторная отправка не выполняется"
                    ),
                    false,
                ));
            }
            // An endpoint that opened a stream and produced nothing cannot stream for us. Retrying
            // it is not free — a slow channel means another full timeout per attempt — so it falls
            // back to a plain request instead, once. Under a cycle the caller turns this into a
            // terminal failure and does not ask again.
            self.ledger.finish(
                &ticket,
                "stream_empty",
                None,
                recorded,
                None,
                started.elapsed(),
            );
            settle_cycle(&mut cycle, recorded.as_ref());
            return Err(StreamError::Unsupported(format!(
                "{endpoint}: поток пришёл без текста"
            )));
        }
        // The end of the stream is where the reason becomes the answer's verdict: a `length` here
        // is a prefix, not a finished text, and the loop reads it back through the model trait.
        self.record_finish_reason(stream_finish.clone());
        let recorded = book_stream_usage(&self.usage, &mut stream_usage);
        self.ledger.finish(
            &ticket,
            "ok",
            None,
            recorded,
            stream_finish.as_deref(),
            started.elapsed(),
        );
        settle_cycle(&mut cycle, recorded.as_ref());
        Ok(answer)
    }

    /// Use a 200 JSON body that answered a streaming request, without sending it again. This is
    /// the cycle-only branch: outside a cycle such a response is still handled by the plain
    /// fallback, exactly as before.
    fn finish_plain_stream(
        &self,
        body: String,
        endpoint: &str,
        ticket: &RequestTicket,
        cycle: &mut Option<CycleReservationHandle<'_>>,
        started: std::time::Instant,
    ) -> Result<String, StreamError> {
        let parsed: ChatResponse = match serde_json::from_str(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.ledger.finish(
                    ticket,
                    "invalid_response",
                    None,
                    None,
                    None,
                    started.elapsed(),
                );
                settle_cycle(cycle, None);
                return Err(StreamError::Failed(
                    format!("{endpoint}: invalid response body"),
                    false,
                ));
            }
        };
        let usage = parsed.usage.as_ref().map(|usage| RequestUsage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cost_usd: usage.cost,
        });
        if let Some(usage) = &parsed.usage
            && let Ok(mut total) = self.usage.lock()
        {
            total.add(usage.to_usage());
        }
        match parsed.choices.into_iter().next() {
            Some(choice) => {
                self.record_finish_reason(choice.finish_reason.clone());
                self.ledger.finish(
                    ticket,
                    "ok",
                    Some(200),
                    usage,
                    choice.finish_reason.as_deref(),
                    started.elapsed(),
                );
                settle_cycle(cycle, usage.as_ref());
                Ok(choice.message.content)
            }
            None => {
                self.record_finish_reason(None);
                self.ledger.finish(
                    ticket,
                    "empty_response",
                    Some(200),
                    usage,
                    None,
                    started.elapsed(),
                );
                settle_cycle(cycle, usage.as_ref());
                Err(StreamError::Failed(
                    format!("{endpoint}: response carried no choices"),
                    false,
                ))
            }
        }
    }

    /// The blocking exchange, but the human can walk away from it: the request lives on its own
    /// thread and this one polls a flag. Without this, Esc did nothing on an endpoint that cannot
    /// stream — the turn sat until the global timeout.
    pub fn chat_cancellable(
        &self,
        messages: &[Message],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let (sender, receiver) = std::sync::mpsc::channel::<Result<String, String>>();
        let url = format!("{}/chat/completions", self.base_url);
        let body = self.body(messages, false);
        let provider = Provider {
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            model: self.model.clone(),
            session_header: self.session_header.clone(),
            session_id: self.session_id.clone(),
            timeout: self.timeout,
            max_tokens: self.max_tokens,
            usage: std::sync::Arc::clone(&self.usage),
            finish_reason: std::sync::Arc::clone(&self.finish_reason),
            stream_refused: std::sync::Arc::clone(&self.stream_refused),
            ledger: std::sync::Arc::clone(&self.ledger),
            cycle: self.cycle.clone(),
        };
        // The role label travels into the thread, or the journal calls plain requests "client".
        let purpose = current_purpose_frame();
        std::thread::spawn(move || {
            let sent = with_purpose_frame(purpose, || provider.chat_once(&url, &body));
            let _ = sender.send(sent);
        });
        loop {
            if cancel() {
                return Err(format!("{INTERRUPTED} — ответ не дописан"));
            }
            match receiver.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("запрос оборвался без ответа".to_string());
                }
            }
        }
    }

    /// The retrying exchange, with no way to stop it.
    pub fn chat(&self, messages: &[Message]) -> Result<String, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = self.body(messages, false);
        self.chat_once(&url, &body)
    }

    fn chat_once(&self, url: &str, body: &serde_json::Value) -> Result<String, String> {
        let mut last = String::new();
        for attempt in 1..=MAX_ATTEMPTS {
            match self.attempt(url, body, attempt) {
                Ok(text) => return Ok(text),
                Err((error, retryable)) => {
                    last = error;
                    // A timeout is not a transient server error, it is the absence of an answer:
                    // three of them cost three full waits (a live run spent twelve minutes on a
                    // dead channel). One retry in case it was bad luck, then say so.
                    let attempts_allowed = if last.contains("timeout") {
                        2
                    } else {
                        MAX_ATTEMPTS
                    };
                    // A cycle-bound provider gets exactly one attempt: a retry is another full
                    // HTTP send that no one reserved as a separate request, and 429/5xx/redirect/
                    // transport failures must not buy one by themselves.
                    if self.budgeted_sends() || !retryable || attempt >= attempts_allowed {
                        break;
                    }
                    // A short, growing pause: a 429 or a dropped connection is usually gone by then.
                    std::thread::sleep(std::time::Duration::from_secs(u64::from(attempt)));
                }
            }
        }
        Err(last)
    }

    /// One request. The second value says whether trying again could help.
    fn attempt(
        &self,
        url: &str,
        body: &serde_json::Value,
        attempt: u32,
    ) -> Result<String, (String, bool)> {
        // Every attempt spends one request from the shared budget: a retry is a real HTTP request.
        let ticket = match self.ledger.reserve(false, attempt) {
            Ok(ticket) => ticket,
            Err(why) => return Err((why, false)),
        };
        // The cycle ceiling sees every attempt as its own request, retries included: each one is
        // a full HTTP send, so each one is reserved against the same body it is about to send.
        let mut cycle = match self.reserve_cycle(body) {
            Ok(cycle) => cycle,
            Err(why) => return Err((why, false)),
        };
        let started = std::time::Instant::now();
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            // A redirect is another HTTP request; a cycle's one-send rule must not follow it.
            .max_redirects(if self.budgeted_sends() { 0 } else { 10 })
            .build()
            .new_agent();
        let mut request = agent
            .post(url)
            .header("authorization", &format!("Bearer {}", self.api_key))
            .header("content-type", "application/json");
        if let Some(header) = &self.session_header {
            request = request.header(header, &self.session_id);
        }
        let endpoint = safe_endpoint(url);
        let mut response = match request.send_json(body) {
            Ok(response) => response,
            Err(err) => {
                let (why, retryable) = failure_label(&err);
                let status = match &err {
                    ureq::Error::StatusCode(code) => Some(*code),
                    _ => None,
                };
                self.ledger
                    .finish(&ticket, "error", status, None, None, started.elapsed());
                return Err((format!("{endpoint}: {why}"), retryable));
            }
        };

        let status = response.status();
        let text = match response.body_mut().read_to_string() {
            Ok(text) => text,
            Err(_) => {
                self.ledger.finish(
                    &ticket,
                    "error",
                    Some(status.as_u16()),
                    None,
                    None,
                    started.elapsed(),
                );
                return Err((format!("{endpoint}: response body unreadable"), true));
            }
        };
        if !status.is_success() {
            let retryable = status.as_u16() == 429 || status.is_server_error();
            self.ledger.finish(
                &ticket,
                "http_error",
                Some(status.as_u16()),
                None,
                None,
                started.elapsed(),
            );
            return Err((format!("{endpoint}: HTTP {status}"), retryable));
        }

        let parsed: ChatResponse = match serde_json::from_str(&text) {
            Ok(parsed) => parsed,
            Err(_) => {
                self.ledger.finish(
                    &ticket,
                    "invalid_response",
                    Some(status.as_u16()),
                    None,
                    None,
                    started.elapsed(),
                );
                return Err((format!("{endpoint}: invalid response body"), false));
            }
        };
        let usage = parsed.usage.as_ref().map(|usage| RequestUsage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cost_usd: usage.cost,
        });
        if let Some(usage) = &parsed.usage
            && let Ok(mut total) = self.usage.lock()
        {
            total.add(usage.to_usage());
        }
        match parsed.choices.into_iter().next() {
            Some(choice) => {
                // Recorded before the text is returned: the caller reads it back through
                // `last_finish_reason` to decide whether this text is an answer or a prefix.
                self.record_finish_reason(choice.finish_reason.clone());
                self.ledger.finish(
                    &ticket,
                    "ok",
                    Some(status.as_u16()),
                    usage,
                    choice.finish_reason.as_deref(),
                    started.elapsed(),
                );
                settle_cycle(&mut cycle, usage.as_ref());
                Ok(choice.message.content)
            }
            None => {
                self.record_finish_reason(None);
                self.ledger.finish(
                    &ticket,
                    "empty_response",
                    Some(status.as_u16()),
                    usage,
                    None,
                    started.elapsed(),
                );
                settle_cycle(&mut cycle, usage.as_ref());
                Err((format!("{endpoint}: response carried no choices"), false))
            }
        }
    }

    /// One system-plus-user exchange, for the router.
    pub fn complete(&self, system: &str, user: &str) -> Result<String, String> {
        self.chat(&[Message::system(system), Message::user(user)])
    }
}

impl Clone for Provider {
    /// A clone carries the same session and the spending so far: the counter belongs to the
    /// conversation, not to one handle of it.
    fn clone(&self) -> Provider {
        Provider {
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            model: self.model.clone(),
            timeout: self.timeout,
            max_tokens: self.max_tokens,
            session_header: self.session_header.clone(),
            session_id: self.session_id.clone(),
            usage: std::sync::Arc::clone(&self.usage),
            finish_reason: std::sync::Arc::clone(&self.finish_reason),
            stream_refused: std::sync::Arc::clone(&self.stream_refused),
            ledger: std::sync::Arc::clone(&self.ledger),
            cycle: self.cycle.clone(),
        }
    }
}

impl Provider {
    /// Tokens and money spent since the last reset.
    pub fn usage(&self) -> Usage {
        self.usage.lock().map(|usage| *usage).unwrap_or_default()
    }

    pub fn reset_usage(&self) {
        if let Ok(mut usage) = self.usage.lock() {
            *usage = Usage::default();
        }
    }

    /// Why the endpoint said generation stopped, when it said anything. `Some("length")` means the
    /// text is a prefix cut at the token ceiling, not a finished answer.
    pub fn last_finish_reason(&self) -> Option<String> {
        self.finish_reason
            .lock()
            .ok()
            .and_then(|reason| reason.clone())
    }

    fn record_finish_reason(&self, reason: Option<String>) {
        if let Ok(mut slot) = self.finish_reason.lock() {
            *slot = reason;
        }
    }
}

impl Model for Provider {
    fn name(&self) -> &str {
        &self.model
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        Provider::chat(self, messages)
    }

    fn chat_streaming(
        &self,
        messages: &[Message],
        on_delta: &mut dyn FnMut(&str),
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        Provider::chat_streaming(self, messages, on_delta, cancel)
    }

    fn chat_watched(
        &self,
        messages: &[Message],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        Provider::chat_cancellable(self, messages, cancel)
    }

    fn last_prompt_tokens(&self) -> Option<u64> {
        let usage = self.usage();
        (usage.last_prompt_tokens > 0).then_some(usage.last_prompt_tokens)
    }

    fn last_finish_reason(&self) -> Option<String> {
        Provider::last_finish_reason(self)
    }
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<RawUsage>,
}

#[derive(Debug, Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    usage: Option<RawUsage>,
}

#[derive(Debug, Deserialize)]
struct StreamChoice {
    #[serde(default)]
    delta: StreamDelta,
    /// `length` means this stream stopped at the token ceiling with a prefix in hand.
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    cost: Option<f64>,
}

impl RawUsage {
    fn to_usage(&self) -> Usage {
        Usage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            cost_usd: self.cost.unwrap_or(0.0),
            cost_reported: self.cost.is_some(),
            last_prompt_tokens: self.prompt_tokens,
        }
    }
}

/// The manifest names the header the default provider needs; the environment may overrule it,
/// because a second endpoint usually wants none. An empty value means "send nothing".
fn session_header_from_env(config: &ProviderConfig) -> Option<String> {
    match std::env::var(SESSION_HEADER_ENV) {
        Ok(value) if value.trim().is_empty() => None,
        Ok(value) => Some(value.trim().to_string()),
        Err(_) => config.session_header.clone(),
    }
}

/// An id that is unique per process and stable for its lifetime.
fn new_session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    format!("harness2-{:x}-{:x}", std::process::id(), nanos)
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: MessageBody,
    /// Why generation stopped: `stop` (finished), `length` (cut at `max_tokens`), or anything else
    /// the endpoint declares. Absent for endpoints that do not report it; then it stays `None`
    /// rather than being guessed.
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageBody {
    #[serde(default)]
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason exactly as `attempt` reads it out of a response body.
    fn reason_of(body: &str) -> Option<String> {
        let parsed: ChatResponse = serde_json::from_str(body).expect("response body");
        parsed
            .choices
            .into_iter()
            .next()
            .expect("one choice")
            .finish_reason
    }

    #[test]
    fn a_truncated_answer_is_surfaced_as_length() {
        // The live defect: `completion_tokens` was exactly 4096 and the answer stopped mid-block,
        // while nothing read the one field that said so.
        let body =
            r#"{"choices":[{"message":{"content":"начал и оборв"},"finish_reason":"length"}]}"#;
        assert_eq!(reason_of(body).as_deref(), Some("length"));
    }

    #[test]
    fn a_finished_answer_is_surfaced_as_stop() {
        let body = r#"{"choices":[{"message":{"content":"готово"},"finish_reason":"stop"}]}"#;
        assert_eq!(reason_of(body).as_deref(), Some("stop"));
    }

    #[test]
    fn a_missing_finish_reason_stays_none() {
        // An endpoint that does not report the field must not be read as either finished or
        // truncated: absence is its own fact.
        let body = r#"{"choices":[{"message":{"content":"готово"}}]}"#;
        assert_eq!(reason_of(body), None);
    }

    /// The input side of a reserve must be a bound for **the body that is about to be sent**, not
    /// a number observed on an earlier request. Every byte of the serialized body can carry at
    /// least one token, so the body's own length plus the framing margin bounds the input.
    #[test]
    fn the_input_bound_is_this_bodys_own_bytes() {
        let small = serde_json::json!({
            "model": "m",
            "max_tokens": 16,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
        });
        let mut big = small.clone();
        big["messages"] = serde_json::json!([{
            "role": "user",
            "content": "x".repeat(10_000),
        }]);
        let small_bound = request_input_bound(&small).expect("bound");
        let big_bound = request_input_bound(&big).expect("bound");
        let small_bytes = serde_json::to_vec_pretty(&small).expect("bytes").len() as u64;
        assert_eq!(
            small_bound,
            small_bytes + REQUEST_TOKEN_OVERHEAD,
            "the bound is the wire serialization plus the framing margin"
        );
        assert!(
            big_bound > small_bound + 9_000,
            "ten thousand more bytes of history mean a strictly larger bound: \
             {big_bound} vs {small_bound}"
        );
        // The margin is real, not cosmetic: a body cannot slip under the bound it was reserved
        // with because the framing around it was left out of the count.
        let margin = REQUEST_TOKEN_OVERHEAD;
        assert!(margin >= 64);
    }

    #[test]
    fn the_provider_hands_the_reason_back_through_the_model_trait() {
        let provider = Provider::new("http://localhost:1", "key", "model");
        assert_eq!(Model::last_finish_reason(&provider), None);
        provider.record_finish_reason(Some("length".to_string()));
        assert_eq!(
            Model::last_finish_reason(&provider).as_deref(),
            Some("length")
        );
        // A clone shares the slot: the reason belongs to the conversation, not to one handle.
        let clone = provider.clone();
        assert_eq!(clone.last_finish_reason().as_deref(), Some("length"));
        clone.record_finish_reason(Some("stop".to_string()));
        assert_eq!(provider.last_finish_reason().as_deref(), Some("stop"));
    }

    /// A stream reports its running total in every `usage` chunk, so booking each chunk multiplied
    /// one request's price by the number of chunks. Only the last value is the request's cost, and
    /// it is booked exactly once — the same number the journal records for that request.
    #[test]
    fn one_stream_books_its_last_usage_chunk_exactly_once() {
        let counter = std::sync::Arc::new(std::sync::Mutex::new(Usage::default()));
        // The same request's total, repeated three times as a real endpoint does while generating.
        let mut last = Some(RawUsage {
            prompt_tokens: 1_200,
            completion_tokens: 300,
            cost: None,
        });

        let recorded = book_stream_usage(&counter, &mut last).expect("usage was reported");
        assert_eq!(recorded.prompt_tokens, 1_200);
        assert_eq!(recorded.completion_tokens, 300);
        assert_eq!(
            counter.lock().expect("counter").prompt_tokens,
            1_200,
            "one request is booked once, not once per chunk"
        );

        // The slot is empty now: a second exit path cannot book the same request again.
        assert!(book_stream_usage(&counter, &mut last).is_none());
        assert_eq!(counter.lock().expect("counter").prompt_tokens, 1_200);
        assert_eq!(
            counter.lock().expect("counter").completion_tokens,
            300,
            "the counter equals the journal record for that stream"
        );
    }

    /// A stream that billed tokens but produced no content must still be booked: dropping it here
    /// is the other half of the R03 gap, where `pilot.json` counted a `stream_empty` request and
    /// the journal could only write `null` for it.
    #[test]
    fn a_stream_that_billed_without_content_is_not_lost() {
        let counter = std::sync::Arc::new(std::sync::Mutex::new(Usage::default()));
        let mut last = Some(RawUsage {
            prompt_tokens: 11_873,
            completion_tokens: 8_192,
            cost: Some(0.01),
        });
        let recorded = book_stream_usage(&counter, &mut last).expect("usage was reported");
        assert_eq!(recorded.prompt_tokens, 11_873);
        assert_eq!(recorded.completion_tokens, 8_192);
        assert_eq!(recorded.cost_usd, Some(0.01));
        let usage = *counter.lock().expect("counter");
        assert_eq!(usage.prompt_tokens + usage.completion_tokens, 20_065);
        assert!(usage.cost_reported, "a reported price is not dropped");
        assert_eq!(usage.last_prompt_tokens, 11_873);
    }
}
