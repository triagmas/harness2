//! The local HTTP transport for the WebUI (D2).
//!
//! The server is a transport, not a second core: a request opens the same [`Session`] the CLI
//! opens, routes with the same router, runs the same [`Agent`] with the same permissions, and
//! records the same evidence in `runs/<id>/`. What it adds is a versioned JSON/SSE surface, an
//! append-only event journal that survives a reload, and a loopback-only guard.
//!
//! The contract lives in `docs/webui-d2/api-contract.md`; this file is the single implementation
//! of it.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tower_http::services::{ServeDir, ServeFile};

use crate::agent::{Agent, Answer, ApprovalRequest, Approver, Conversation, Event, Model};
use crate::dialogue::{self, Dialogue, SESSIONS_DIR};
use crate::permissions::Verdict;
use crate::provider::Provider;
use crate::runs::{RUNS_DIR, Run};
use crate::session::Session;
use crate::tools::ToolContext;

/// The only API version D2 serves. It is part of every route and of the health answer.
pub const API_VERSION: &str = "1";

/// A request that carries a tool the rules do not allow stays blocked. The UI may show the card,
/// but nothing runs: D2 has no confirmation channel, so it fails closed instead of guessing yes.
///
/// D3 adds that channel: an `Ask` call is journaled as `permission.requested` and the run thread
/// waits, off the async runtime, for one decision bound to that request. A `Deny` rule is still
/// refused inside the core before any approval is consulted, and `Allow` never asks.
const MAX_MESSAGE_CHARS: usize = 4_000;
const MAX_IDEMPOTENCY_CHARS: usize = 128;
const MAX_EVENT_OUTPUT_CHARS: usize = 8_000;
/// How much of the model-supplied argument a permission request shows. The transport truncates;
/// the full parsed argument is still the one the approved call executes.
const MAX_PERMISSION_PREVIEW_CHARS: usize = 2_000;
/// Default time a pending approval may stay unanswered. Expiry is a denial, not a retry.
const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::from_secs(120);
/// How often a waiting approver re-checks cancellation and its deadline. Waiting on the condvar
/// with a bounded timeout keeps cancellation and graceful shutdown responsive without busy-looping.
const PERMISSION_POLL: Duration = Duration::from_millis(100);
const EVENT_CHANNEL_CAPACITY: usize = 1_024;
/// Upper bound for an ignored request body that is still read before answering.
const MAX_IGNORED_BODY_BYTES: usize = 64 * 1024;
/// How long an ignored request body may take before the server stops waiting for it.
const IGNORED_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// The exclusive project lock. It lives in `runs/` (next to the journal it protects) and is held
/// for the whole life of the server; the OS releases it when the process dies, so a crash does
/// not leave a lock a restart cannot take.
const SERVE_LOCK_FILE: &str = ".serve.lock";

/// Every switch the transport has. Defaults are the safe ones: loopback, one thing at a time is
/// not required, but a bounded number of concurrent runs is.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub root: PathBuf,
    pub host: IpAddr,
    pub port: u16,
    /// Built WebUI (`web/dist`). Absent means the API only; the answer says so instead of
    /// pretending an interface exists.
    pub web_dir: Option<PathBuf>,
    pub max_concurrent_runs: usize,
    pub max_steps: usize,
    /// How long an `Ask` call may wait for a human decision before it is denied.
    pub permission_timeout: Duration,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions {
            root: PathBuf::from("."),
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 8787,
            web_dir: None,
            max_concurrent_runs: 2,
            max_steps: 8,
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
        }
    }
}

/// A persisted event. `id` and `seq` are the same number: the SSE `id:` field has to be a resume
/// token, and the JSON body has to be readable without the transport.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    pub id: u64,
    pub run_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub seq: u64,
    pub ts: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RequestFile {
    message: String,
    idempotency_key: String,
    created_at: String,
    #[serde(default)]
    model: String,
    /// The dialogue this run belongs to. Absent on runs from before D6 and on deliberate
    /// one-shot requests; such a run is readable, but it is not a continuation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StatusFile {
    status: String,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    final_text: Option<String>,
    #[serde(default)]
    hit_cap: bool,
}

struct RunControl {
    cancel: Arc<AtomicBool>,
    tx: broadcast::Sender<RunEvent>,
}

/// What a human may say about one pending `Ask` call. There is deliberately no "always": D3 offers
/// exactly the two answers a single request can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionDecision {
    AllowOnce,
    Deny,
}

impl PermissionDecision {
    fn parse(value: &str) -> Option<PermissionDecision> {
        match value {
            "allow_once" => Some(PermissionDecision::AllowOnce),
            "deny" => Some(PermissionDecision::Deny),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            PermissionDecision::AllowOnce => "allow_once",
            PermissionDecision::Deny => "deny",
        }
    }

    fn answer(self) -> Answer {
        match self {
            PermissionDecision::AllowOnce => Answer::Run,
            PermissionDecision::Deny => Answer::Skip,
        }
    }
}

/// One pending question, keyed in [`AppState::permissions`] by an unpredictable request id. The
/// decision lives behind its own lock; resolving it never holds the registry lock while notifying.
#[derive(Debug)]
enum PermissionResolution {
    Pending,
    Resolved { decision: PermissionDecision },
}

#[derive(Debug)]
struct PendingPermission {
    run_id: String,
    request_id: String,
    tool: String,
    summary: String,
    /// Server-derived, bounded preview of the parsed argument: never a second, guessed call.
    preview: String,
    /// Whether `preview` had to be truncated. A truncated preview is not an approval basis: the
    /// UI has to reveal the full `arguments` before it offers the decision.
    preview_truncated: bool,
    arguments: Value,
    deadline: Instant,
    deadline_iso: String,
    /// The run's cancel flag, read under the decision lock so an allow cannot commit after the
    /// run was cancelled.
    cancel: Arc<AtomicBool>,
    /// The journal receives the terminal resolution before that decision is published.
    sink: Arc<EventSink>,
    state: Mutex<PermissionResolution>,
    decided: Condvar,
}

impl PendingPermission {
    /// Publish the single terminal decision. The journal append runs while the state lock is held
    /// and before the state changes: a resolve that answers 200 names a decision the journal
    /// already holds, and the waiting run cannot observe a decision the journal never got.
    fn commit(
        &self,
        state: &mut PermissionResolution,
        decision: PermissionDecision,
        reason: &str,
    ) -> Result<(), String> {
        debug_assert!(matches!(state, PermissionResolution::Pending));
        self.sink.emit(
            "permission.resolved",
            json!({
                "run_id": self.run_id,
                "request_id": self.request_id,
                "tool": self.tool,
                "summary": self.summary,
                "arguments": self.arguments,
                "decision": decision.as_str(),
                "reason": reason,
                "deadline": self.deadline_iso,
            }),
        )?;
        *state = PermissionResolution::Resolved { decision };
        Ok(())
    }
}

/// Why a request can no longer accept a decision. All three share `409 permission_stale`, but the
/// response reason, the journal and the UI keep an expired request distinct from a cancelled run
/// and from an id the registry never held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StaleReason {
    Expired,
    Cancelled,
    Unknown,
}

impl StaleReason {
    fn as_str(self) -> &'static str {
        match self {
            StaleReason::Expired => "expired",
            StaleReason::Cancelled => "cancelled",
            StaleReason::Unknown => "unknown",
        }
    }

    fn message(self) -> &'static str {
        match self {
            StaleReason::Expired => {
                "the request expired before this decision was committed; the tool did not run"
            }
            StaleReason::Cancelled => {
                "the run was cancelled before this decision was committed; the tool did not run"
            }
            StaleReason::Unknown => {
                "the request is not pending for this run (it may have expired, been cancelled, or never existed)"
            }
        }
    }
}

/// The result of one resolve call. A repeated identical decision is idempotent and does not wake
/// the run twice; any other decision for the same request is a conflict, not an override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionOutcome {
    Resolved,
    AlreadyResolved,
    Conflict,
    Stale(StaleReason),
}

/// The thread that answers an `Ask` call. It blocks the run thread — not an async handler — until
/// the matching request is resolved, the run is cancelled, or its deadline expires. Every other
/// path is a denial, so a missing browser, a lost SSE stream or a hung UI cannot execute a tool.
struct WebApprover {
    permissions: Arc<Mutex<HashMap<String, Arc<PendingPermission>>>>,
    run_id: String,
    sink: Arc<EventSink>,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
    /// Per-run counter mixed into the request id; ids are also seeded from the OS and the clock.
    issued: u64,
}

impl WebApprover {
    /// Register the request before announcing it: a browser that answers as soon as the event
    /// arrives must find the server-side state. If the journal rejects the event, nothing waits
    /// and the call is denied — fail closed, never an invisible pending tool.
    fn ask(&mut self, request: &ApprovalRequest<'_>) -> Answer {
        self.issued += 1;
        let request_id = permission_request_id(&self.run_id, self.issued);
        let (preview, preview_truncated) = permission_preview(request.tool, request.arguments);
        let pending = Arc::new(PendingPermission {
            run_id: self.run_id.clone(),
            request_id: request_id.clone(),
            tool: request.tool.to_string(),
            summary: request.summary.to_string(),
            preview,
            preview_truncated,
            arguments: request.arguments.clone(),
            deadline: Instant::now() + self.timeout,
            deadline_iso: iso_after(self.timeout),
            cancel: Arc::clone(&self.cancel),
            sink: Arc::clone(&self.sink),
            state: Mutex::new(PermissionResolution::Pending),
            decided: Condvar::new(),
        });
        match self.permissions.lock() {
            Ok(mut map) => {
                map.insert(request_id.clone(), Arc::clone(&pending));
            }
            Err(_) => return Answer::Skip,
        }
        if let Err(err) = self.sink.emit(
            "permission.requested",
            json!({
                "run_id": self.run_id,
                "request_id": request_id,
                "tool": request.tool,
                "summary": request.summary,
                "preview": pending.preview,
                "preview_truncated": pending.preview_truncated,
                "arguments": request.arguments,
                "verdict": "ask",
                "deadline": pending.deadline_iso,
                "timeout_seconds": self.timeout.as_secs(),
            }),
        ) {
            if let Ok(mut map) = self.permissions.lock() {
                map.remove(&request_id);
            }
            eprintln!(
                "serve {}: permission request not journaled: {err}",
                self.run_id
            );
            return Answer::Skip;
        }

        let mut state = match pending.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        loop {
            // Cancellation and the deadline beat any pending decision. They are checked before a
            // committed decision is read: an allow that committed just before the run was
            // cancelled must still not execute, and `claim` records that suppression.
            let cancelled = self.cancel.load(Ordering::SeqCst);
            let expired = Instant::now() >= pending.deadline;
            if cancelled || expired {
                drop(state);
                let reason = if cancelled { "cancelled" } else { "timeout" };
                return self.claim(&pending, reason);
            }
            match &*state {
                PermissionResolution::Resolved { decision, .. } => {
                    let decision = *decision;
                    drop(state);
                    return self.gate(&pending, decision);
                }
                PermissionResolution::Pending => {}
            }
            let remaining = pending.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                continue;
            }
            let wait = remaining.min(PERMISSION_POLL);
            state = match pending.decided.wait_timeout(state, wait) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    /// Deny unless somebody already decided. Timeout and cancellation are safe defaults rather
    /// than questions of their own, so they are the only writers here that do not come from a
    /// human answer.
    fn claim(&self, pending: &PendingPermission, reason: &str) -> Answer {
        let mut state = match pending.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        let resolved = match &*state {
            PermissionResolution::Resolved { decision, .. } => Some(*decision),
            PermissionResolution::Pending => None,
        };
        match resolved {
            Some(decision) => {
                drop(state);
                self.gate(pending, decision)
            }
            None => {
                if let Err(err) = pending.commit(&mut state, PermissionDecision::Deny, reason) {
                    eprintln!(
                        "serve {}: permission resolution not journaled: {err}",
                        self.run_id
                    );
                    return Answer::Skip;
                }
                drop(state);
                Answer::Skip
            }
        }
    }

    /// The final gate between a committed decision and execution. A decision that committed after
    /// cancellation or expiry cannot be "unresolved" any more — the journal holds it — but it must
    /// not execute. The suppression is journaled so the record never claims an allow ran.
    fn gate(&self, pending: &PendingPermission, decision: PermissionDecision) -> Answer {
        if decision == PermissionDecision::AllowOnce {
            let cancelled = self.cancel.load(Ordering::SeqCst);
            let expired = !cancelled && Instant::now() >= pending.deadline;
            if cancelled || expired {
                let reason = if cancelled { "cancelled" } else { "timeout" };
                if let Err(err) = pending.sink.emit(
                    "permission.suppressed",
                    json!({
                        "run_id": pending.run_id,
                        "request_id": pending.request_id,
                        "tool": pending.tool,
                        "arguments": pending.arguments,
                        "decision": decision.as_str(),
                        "reason": reason,
                    }),
                ) {
                    eprintln!(
                        "serve {}: permission suppression not journaled: {err}",
                        self.run_id
                    );
                }
                return Answer::Skip;
            }
        }
        decision.answer()
    }
}

impl Approver for WebApprover {
    fn approve(&mut self, request: &ApprovalRequest<'_>) -> Answer {
        self.ask(request)
    }
}

/// Apply one decision under the request's decision lock. The cancel/deadline check and the commit
/// form one critical section with a single priority: cancellation and expiry beat any decision, so
/// a late `allow_once` can never commit and never executes.
fn resolve_pending(
    permissions: &Mutex<HashMap<String, Arc<PendingPermission>>>,
    run_id: &str,
    request_id: &str,
    decision: PermissionDecision,
) -> Result<PermissionOutcome, String> {
    let entry = permissions
        .lock()
        .ok()
        .and_then(|map| map.get(request_id).cloned());
    let Some(entry) = entry else {
        return Ok(PermissionOutcome::Stale(StaleReason::Unknown));
    };
    if entry.run_id != run_id {
        return Ok(PermissionOutcome::Stale(StaleReason::Unknown));
    }
    let mut state = match entry.state.lock() {
        Ok(state) => state,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let PermissionResolution::Resolved { decision: existing } = &*state {
        return Ok(if *existing == decision {
            PermissionOutcome::AlreadyResolved
        } else {
            PermissionOutcome::Conflict
        });
    }
    // The entry is still `Pending`. Cancellation and the deadline are read here, under the same
    // lock the commit takes; both beat the allow, and a request that lost is left for the run
    // thread to claim as a denial rather than being revived here.
    if entry.cancel.load(Ordering::SeqCst) {
        return Ok(PermissionOutcome::Stale(StaleReason::Cancelled));
    }
    if Instant::now() >= entry.deadline {
        return Ok(PermissionOutcome::Stale(StaleReason::Expired));
    }
    let reason = match decision {
        PermissionDecision::AllowOnce => "user_allow_once",
        PermissionDecision::Deny => "user_denied",
    };
    entry.commit(&mut state, decision, reason)?;
    drop(state);
    entry.decided.notify_all();
    Ok(PermissionOutcome::Resolved)
}

/// Request ids are mixed from OS-seeded `RandomState`, the run id, the per-run counter and the
/// clock. The id is also bound to server-side state: the resolve endpoint only answers a request
/// the registry currently holds for that run. Loopback is not authentication, so an id must not be
/// derivable from a run id or a step number.
fn permission_request_id(run_id: &str, issued: u64) -> String {
    use std::hash::{BuildHasher, Hasher};
    let seed = std::collections::hash_map::RandomState::new();
    let mut id = String::from("perm_");
    for salt in 0u64..2 {
        let mut hasher = seed.build_hasher();
        hasher.write(run_id.as_bytes());
        hasher.write_u64(issued);
        hasher.write_u64(salt);
        hasher.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default(),
        );
        id.push_str(&format!("{:016x}", hasher.finish()));
    }
    id
}

fn valid_request_id(value: &str) -> bool {
    value.len() == 37
        && value.starts_with("perm_")
        && value[5..].chars().all(|c| c.is_ascii_hexdigit())
}

/// The preview is derived from the parsed, already validated argument of the exact call. It is
/// bounded here and rendered as text by the UI; the model's own prose is never the approval data.
/// The boolean says the preview is incomplete, so a client must show the full `arguments` before it
/// offers a decision instead of treating the cut text as the whole call.
fn permission_preview(tool: &str, arguments: &Value) -> (String, bool) {
    let raw = match tool {
        "bash" => arguments
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => arguments
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
    .unwrap_or_else(|| arguments.to_string());
    if raw.chars().count() > MAX_PERMISSION_PREVIEW_CHARS {
        let mut preview: String = raw.chars().take(MAX_PERMISSION_PREVIEW_CHARS).collect();
        preview.push_str("\n… [truncated]");
        (preview, true)
    } else {
        (raw, false)
    }
}

fn iso_after(seconds: Duration) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    iso_from_seconds(now.saturating_add(seconds.as_secs()))
}

struct AppState {
    root: PathBuf,
    runs_root: PathBuf,
    /// `runs/sessions/`, proven at startup to be a real directory inside `runs_root`.
    sessions_root: PathBuf,
    web_dir: Option<PathBuf>,
    model: String,
    provider_ready: bool,
    max_concurrent_runs: usize,
    max_steps: usize,
    active: Arc<Mutex<HashMap<String, Arc<RunControl>>>>,
    idempotent: Mutex<HashMap<String, String>>,
    /// One creation at a time keeps the idempotency check and the run directory in step.
    creation: Mutex<()>,
    /// Dialogues with an active turn. One server owns one project (`ProjectLock`), so the turn
    /// guard can live in memory: a second request for the same dialogue is refused until the
    /// first turn reaches a terminal status and drops its guard.
    session_active: Mutex<HashSet<String>>,
    /// Pending `Ask` calls by request id. Bounded by the number of questions the runs ask; entries
    /// are dropped when their run ends, so a finished run cannot be approved afterwards.
    permissions: Arc<Mutex<HashMap<String, Arc<PendingPermission>>>>,
    permission_timeout: Duration,
    /// Environment variable names whose values never reach a tool shell.
    blocked_env: Vec<String>,
    /// Known provider credentials, redacted from the transport journal and SSE frames.
    secrets: Vec<String>,
    /// One restore at a time, checked under `creation` together with the active-run check. It stays
    /// true for the whole blocking restore so a new run cannot start into a half-restored tree.
    undo_in_progress: AtomicBool,
    /// Held for the whole server life; dropping it releases the project to the next process.
    _project_lock: ProjectLock,
    /// Owner sessions opened in this process after a successful password check. In memory only:
    /// the browser gets the per-session CSRF value, never the session id.
    owner_sessions: Mutex<OwnerHttpSession>,
}

/// One owner session per WebUI process. A password entry opens it; the CSRF cookie names it.
struct OwnerHttpSession {
    csrf: Option<String>,
    expires: Option<std::time::Instant>,
}

/// Known provider credential values, read once at startup for transport redaction.
///
/// A short value is not redacted: replacing every one-character string would corrupt ordinary
/// output, and a real key is long. This is a guard for the configured credential, not a promise
/// that arbitrary user file content is secret.
fn provider_secrets(manifest: &crate::manifest::Manifest) -> Vec<String> {
    crate::tools::blocked_env_names(manifest)
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| value.chars().count() >= 4)
        .collect()
}

/// Exclusive ownership of `runs/` for the lifetime of a `harness serve` process.
///
/// A second server for the same project must fail before it can recover, close or list anything:
/// the first process owns the statuses and the journal. `try_lock` is the OS lock (flock on Unix,
/// LockFileEx on Windows), so a killed process releases it without leaving a stale marker.
struct ProjectLock {
    _file: std::fs::File,
}

impl ProjectLock {
    fn acquire(runs_root: &Path) -> Result<ProjectLock, String> {
        // `prepare_runs_root` already proved this is a real directory inside the project; the
        // lock must not be the thing that creates (or follows) the root.
        let path = runs_root.join(SERVE_LOCK_FILE);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|err| format!("serve lock {}: {err}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(ProjectLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(format!(
                "another `harness serve` already owns this project ({}); refusing to touch its runs — stop the other server first",
                runs_root.display()
            )),
            Err(std::fs::TryLockError::Error(err)) => {
                Err(format!("serve lock {}: {err}", path.display()))
            }
        }
    }
}

/// Known configured credential values, removed from anything the transport persists or serves.
///
/// The boundary is honest: only the values of the configured provider credential names are
/// replaced, and only as a literal substring. Arbitrary secrets a user typed into a project file
/// are not magically recognised. The original message stays in memory for execution; the copy in
/// `request.json`, the journal, SSE, status and evidence is the redacted one.
fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut redacted = text.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            redacted = redacted.replace(secret, "[redacted]");
        }
    }
    redacted
}

/// Is this directory entry a link that could redirect the runs root?
///
/// On Unix that is a symlink. On Windows a junction/mount point is a reparse point too, and
/// `symlink_metadata` is the API that exposes it without following it.
#[cfg(unix)]
fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Create or accept the project's `runs/` root, and prove it belongs to the project.
///
/// The invariant is checked before any lock, recovery, list or read: `canonical(runs)` must be a
/// direct child of the canonical project root and the entry itself must not be a symlink, junction
/// or other reparse point. A pre-created `<project>/runs -> <outside>` therefore fails startup
/// instead of becoming the trusted root, and nothing outside the project is created or touched.
/// The server never removes the user's directory or link: refusing is the whole action.
fn prepare_runs_root(project_root: &Path) -> Result<PathBuf, String> {
    let runs_root = project_root.join(RUNS_DIR);
    match std::fs::symlink_metadata(&runs_root) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) {
                return Err(format!(
                    "{RUNS_DIR}/ is a symlink or reparse point; refusing to follow it as the runs \
                     root — remove or relocate the link yourself"
                ));
            }
            if !metadata.is_dir() {
                return Err(format!("{RUNS_DIR}/ exists but is not a directory"));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // `create_dir`, not `create_dir_all`: the parent is the already canonical project
            // root, and a race that creates the entry as a link must not be followed.
            std::fs::create_dir(&runs_root)
                .map_err(|err| format!("{}: {err}", runs_root.display()))?;
        }
        Err(err) => return Err(format!("{}: {err}", runs_root.display())),
    }
    let canonical = runs_root
        .canonicalize()
        .map_err(|err| format!("{}: {err}", runs_root.display()))?;
    if canonical.parent() != Some(project_root)
        || canonical.file_name() != Some(std::ffi::OsStr::new(RUNS_DIR))
    {
        return Err(format!(
            "{RUNS_DIR}/ does not resolve to a directory directly inside the project root; \
             refusing to use it"
        ));
    }
    Ok(canonical)
}

/// Start the server and block until it is stopped. The returned error is a startup error: once
/// the listener answers, a broken run is reported per run, not by taking the whole server down.
pub fn serve(options: ServeOptions) -> Result<(), String> {
    validate_host(options.host)?;
    let root = options
        .root
        .canonicalize()
        .map_err(|err| format!("{}: {err}", options.root.display()))?;
    let session = Session::open(&root)?;
    let provider = Provider::from_env(&session.manifest);
    let provider_ready = provider.is_ok();
    let model = provider
        .as_ref()
        .map(|provider| provider.model.clone())
        .unwrap_or_default();
    drop(provider);
    let web_dir = match options.web_dir {
        Some(dir) if dir.join("index.html").is_file() => Some(dir),
        Some(dir) => {
            eprintln!(
                "web: {} has no index.html — serving the API only",
                dir.display()
            );
            None
        }
        None => None,
    };

    // The runs root is proven to belong to the canonical project root before any lock, recovery,
    // list or read; a pre-created symlink out of the project fails startup here.
    let runs_root = prepare_runs_root(&root)?;
    // Ownership comes before every mutation, and before bind: a second server with the same root
    // (even on another port) must not mark the first one's live runs as failed.
    let project_lock = ProjectLock::acquire(&runs_root)?;
    // The dialogue store is a reserved directory inside `runs/`. Proving it once at startup means
    // no request can later follow a planted `runs/sessions` link out of the project.
    let sessions_root = dialogue::prepare_sessions_root(&runs_root)?;
    let blocked_env = crate::tools::blocked_env_names(&session.manifest);
    let secrets = provider_secrets(&session.manifest);
    let state = Arc::new(AppState {
        runs_root: runs_root.clone(),
        sessions_root,
        root,
        web_dir,
        model,
        provider_ready,
        max_concurrent_runs: options.max_concurrent_runs.max(1),
        max_steps: options.max_steps.max(1),
        active: Arc::new(Mutex::new(HashMap::new())),
        idempotent: Mutex::new(load_idempotency_index(&runs_root)),
        creation: Mutex::new(()),
        session_active: Mutex::new(HashSet::new()),
        permissions: Arc::new(Mutex::new(HashMap::new())),
        permission_timeout: options.permission_timeout.max(Duration::from_secs(1)),
        blocked_env,
        secrets,
        undo_in_progress: AtomicBool::new(false),
        _project_lock: project_lock,
        owner_sessions: Mutex::new(OwnerHttpSession {
            csrf: None,
            expires: None,
        }),
    });

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("runtime: {err}"))?;
    runtime.block_on(async move {
        let listener = TcpListener::bind(SocketAddr::new(options.host, options.port))
            .await
            .map_err(|err| format!("bind {}:{}: {err}", options.host, options.port))?;
        // A run that was `running` when the previous process died did not complete. Say so once,
        // after the listener and the project lock both proved this process is the only owner.
        close_orphaned_runs(&state.runs_root);
        let addr = listener
            .local_addr()
            .map_err(|err| format!("local address: {err}"))?;
        let app = router(state.clone());
        println!(
            "harness serve: http://{} (api v{API_VERSION}, root {})",
            display_addr(addr),
            state.root.display()
        );
        if !state.provider_ready {
            println!(
                "provider: not configured — run creation will answer 503 until an \
                 OpenAI-compatible endpoint is set"
            );
        }
        // Cancel active runs as soon as shutdown starts: an open SSE stream otherwise keeps
        // graceful shutdown waiting until the run finishes on its own.
        let active = Arc::clone(&state.active);
        let shutdown = async move {
            shutdown_signal().await;
            cancel_active(&active);
        };
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(|err| format!("server: {err}"))?;
        cancel_active(&state.active);
        Ok(())
    })
}

fn cancel_active(active: &Mutex<HashMap<String, Arc<RunControl>>>) {
    for control in active
        .lock()
        .map(|map| map.values().cloned().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        control.cancel.store(true, Ordering::SeqCst);
    }
}

fn display_addr(addr: SocketAddr) -> String {
    match addr {
        SocketAddr::V4(_) => format!("{addr}"),
        SocketAddr::V6(addr) => format!("[{}]:{}", addr.ip(), addr.port()),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/api/v1/health", get(health))
        .route("/api/v1/runs", get(list_runs).post(create_run))
        .route("/api/v1/runs/{id}", get(run_detail))
        .route("/api/v1/sessions", get(list_sessions).post(create_session))
        .route("/api/v1/sessions/{id}", get(session_detail))
        .route("/api/v1/runs/{id}/events", get(run_events))
        .route("/api/v1/runs/{id}/changes", get(run_changes))
        .route("/api/v1/runs/{id}/subagents", get(run_subagents))
        .route("/api/v1/runs/{id}/undo", get(run_undo))
        .route("/api/v1/runs/{id}/cancel", post(cancel_run))
        .route("/api/v1/undo", get(list_undo))
        .route("/api/v1/undo/{snapshot_id}", get(undo_detail))
        .route("/api/v1/undo/{snapshot_id}/restore", post(restore_undo))
        .route("/api/v1/promotion/session", get(promotion_session))
        .route("/api/v1/promotion/login", post(promotion_login))
        .route("/api/v1/promotion", get(promotion_list))
        .route("/api/v1/promotion/audit", get(promotion_audit))
        .route(
            "/api/v1/improvement/mode",
            get(improvement_mode).post(improvement_mode_set),
        )
        .route("/api/v1/pilot/runs", get(pilot_runs))
        .route("/api/v1/pilot/runs/{id}", get(pilot_run))
        .route("/api/v1/laboratory/overview", get(laboratory_overview))
        .route(
            "/api/v1/laboratory/experiments",
            get(laboratory_experiments),
        )
        .route(
            "/api/v1/laboratory/experiments/{run}",
            get(laboratory_experiment),
        )
        .route("/api/v1/laboratory/reviews", get(laboratory_reviews))
        .route("/api/v1/laboratory/reviews/{run}", get(laboratory_review))
        .route("/api/v1/laboratory/audit", get(laboratory_audit))
        .route("/api/v1/laboratory/quarantine", get(laboratory_quarantine))
        .route(
            "/api/v1/laboratory/quarantine/{candidate}",
            get(laboratory_quarantine_detail),
        )
        .route("/api/v1/promotion/{run}", get(promotion_review))
        .route("/api/v1/promotion/{run}/approve", post(promotion_approve))
        .route("/api/v1/promotion/{run}/reject", post(promotion_reject))
        .route(
            "/api/v1/runs/{id}/permissions/{request_id}/resolve",
            post(resolve_permission),
        )
        .route("/api/{*rest}", any(api_not_found))
        .layer(middleware::from_fn(guard))
        .with_state(state.clone());

    match &state.web_dir {
        Some(dir) => {
            let index = dir.join("index.html");
            api.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)))
        }
        None => api,
    }
}

/// Host and Origin are the same-origin boundary. A loopback bind is not enough on its own: a
/// browser on the same machine can still be steered by a page from anywhere, so mutations demand
/// a custom header (which a cross-origin form cannot set without a preflight the server never
/// answers) and an Origin that matches the Host.
async fn guard(request: axum::extract::Request, next: Next) -> Response {
    let method = request.method().clone();
    let headers = request.headers().clone();
    if let Some(rejection) = guard_rejection(&method, &headers) {
        discard_body(request.into_body()).await;
        return rejection;
    }
    next.run(request).await
}

fn guard_rejection(method: &Method, headers: &HeaderMap) -> Option<Response> {
    if let Err(message) = check_host(headers) {
        return Some(api_error(StatusCode::FORBIDDEN, "bad_host", message));
    }
    if let Err(message) = check_origin(method, headers) {
        return Some(api_error(StatusCode::FORBIDDEN, "bad_origin", message));
    }
    if is_mutation(method) {
        let csrf = headers
            .get("x-harness-csrf")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if csrf != "1" {
            return Some(api_error(
                StatusCode::FORBIDDEN,
                "csrf_required",
                "mutating requests need the X-Harness-CSRF: 1 header",
            ));
        }
    }
    None
}

fn is_mutation(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn check_host(headers: &HeaderMap) -> Result<(), String> {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| "Host header is required".to_string())?;
    let name = host_name(host);
    if is_loopback_name(&name) {
        Ok(())
    } else {
        Err("the server only answers loopback Host names".to_string())
    }
}

fn check_origin(method: &Method, headers: &HeaderMap) -> Result<(), String> {
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        // Same-origin GETs, curl and the CLI omit Origin. A mutation without Origin is allowed
        // only because the CSRF header above cannot be set by a cross-origin page.
        return Ok(());
    };
    if origin == "null" {
        return Err("opaque origins are not allowed".to_string());
    }
    let Some(rest) = origin.split_once("://").map(|(_, rest)| rest) else {
        return Err("malformed Origin".to_string());
    };
    let origin_host = rest.split('/').next().unwrap_or_default();
    let host_header = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if origin_host.eq_ignore_ascii_case(host_header) {
        Ok(())
    } else {
        let _ = method;
        Err("Origin does not match Host".to_string())
    }
}

fn host_name(value: &str) -> String {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        if let Some((name, _)) = rest.split_once(']') {
            return format!("[{name}]");
        }
        return value.to_string();
    }
    value
        .rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map(|(name, _)| name.to_string())
        .unwrap_or_else(|| value.to_string())
}

fn is_loopback_name(name: &str) -> bool {
    matches!(name, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

fn validate_host(host: IpAddr) -> Result<(), String> {
    let loopback = match host {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => ip == Ipv6Addr::LOCALHOST || ip.is_loopback(),
    };
    if loopback {
        Ok(())
    } else {
        Err(format!(
            "{host} is not loopback: D2 refuses to expose the agent outside this machine"
        ))
    }
}

/// The owner cookie. It is set only by `promotion_login`, which consumes a token minted in the
/// owner's terminal; no request body can name an owner.
const OWNER_COOKIE: &str = "harness_owner";

fn owner_token(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all("cookie") {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for pair in value.split(';') {
            let pair = pair.trim();
            if let Some(token) = pair
                .strip_prefix(OWNER_COOKIE)
                .and_then(|rest| rest.strip_prefix('='))
            {
                let token = token.trim();
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

// The error is an already-built HTTP response; boxing it would only move the allocation to every
// caller for a path that returns it directly.
#[allow(clippy::result_large_err)]
fn promotion_auth(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::promotion::OwnerSession, Response> {
    let token = owner_token(headers).ok_or_else(|| {
        api_error(
            StatusCode::UNAUTHORIZED,
            "owner_required",
            "OWNER_AUTH_NOT_CONFIGURED: owner authority не настроена; web-login/approve закрыты",
        )
    })?;
    crate::promotion::verify_session(&state.root, &token).map_err(promotion_error)
}

fn promotion_error(err: crate::promotion::Error) -> Response {
    let status = match err.kind {
        crate::promotion::ErrorKind::Usage => StatusCode::BAD_REQUEST,
        crate::promotion::ErrorKind::Refused => StatusCode::CONFLICT,
        crate::promotion::ErrorKind::OwnerRequired => StatusCode::UNAUTHORIZED,
        crate::promotion::ErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let code = match err.kind {
        crate::promotion::ErrorKind::Usage => "promotion_usage",
        crate::promotion::ErrorKind::Refused => "promotion_refused",
        crate::promotion::ErrorKind::OwnerRequired => "owner_required",
        crate::promotion::ErrorKind::Internal => "promotion_internal",
    };
    api_error(status, code, err.message)
}

/// `GET /api/v1/improvement/mode` — the sanitized M9-F contract. The in-process owner store answers
/// it: Manual/unavailable until the owner opts in. It names no credential and it changes nothing.
async fn improvement_mode(State(state): State<Arc<AppState>>) -> Response {
    Json(current_mode_status(&state)).into_response()
}

fn current_mode_status(state: &AppState) -> crate::policy::Status {
    crate::full_auto::status(&state.root)
}

#[derive(Deserialize)]
struct ImprovementModeBody {
    mode: String,
    /// Read from a password field in the browser. It is never logged and never stored.
    #[serde(default)]
    password: String,
    /// The per-session anti-CSRF value. On the first call the server mints it; the browser sends it
    /// back for the rest of the session.
    #[serde(default)]
    csrf: Option<String>,
}

const OWNER_CSRF_COOKIE: &str = "harness_owner_csrf";

fn owner_csrf(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all("cookie") {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for pair in value.split(';') {
            let pair = pair.trim();
            if let Some(value) = pair
                .strip_prefix(OWNER_CSRF_COOKIE)
                .and_then(|rest| rest.strip_prefix('='))
            {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

/// A fresh CSRF value for one browser session. It is not a credential: it only binds the cookie to
/// the server-side owner session opened by a verified password.
fn new_owner_csrf() -> String {
    let mut bytes = [0u8; 16];
    if crate::owner::fill_random(&mut bytes).is_err() {
        return String::new();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `POST /api/v1/improvement/mode` — the owner-only switch, executed in this process. The password
/// is verified against the Argon2id hash in the owner home; without a hash the call fails closed.
/// Entering Full Auto needs the password; returning to Manual never does.
async fn improvement_mode_set(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ImprovementModeBody>,
) -> Response {
    let Some(mode) = crate::policy::Mode::parse(&body.mode) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "mode_usage",
            "mode must be manual or full-auto",
        );
    };
    let supplied_csrf = body.csrf.clone().or_else(|| owner_csrf(&headers));
    if mode == crate::policy::Mode::FullAuto && body.password.is_empty() {
        // A live session may be reused, but only one that this process opened after a password.
        let live = supplied_csrf.as_ref().is_some_and(|csrf| {
            state.owner_sessions.lock().ok().is_some_and(|session| {
                session.csrf.as_deref() == Some(csrf.as_str())
                    && session
                        .expires
                        .is_some_and(|at| at > std::time::Instant::now())
            })
        });
        if !live {
            return api_error(
                StatusCode::UNAUTHORIZED,
                "owner_required",
                "the owner password is required to switch to Full Auto",
            );
        }
    }
    let password = body.password.clone();
    let root = state.root.clone();
    let result = tokio::task::spawn_blocking(
        move || -> Result<crate::policy::Status, crate::owner::OwnerError> {
            let password = if mode == crate::policy::Mode::FullAuto {
                Some(password.as_str())
            } else {
                None
            };
            crate::full_auto::set_mode(&root, mode, password)
        },
    )
    .await;
    let status = match result {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => return owner_error(err),
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mode_join",
                format!("mode task failed: {err}"),
            );
        }
    };
    let csrf = supplied_csrf.unwrap_or_else(new_owner_csrf);
    if csrf.is_empty() {
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "csrf_unavailable",
            "could not mint a CSRF token",
        );
    }
    if let Ok(mut session) = state.owner_sessions.lock() {
        session.csrf = Some(csrf.clone());
        session.expires = Some(std::time::Instant::now() + std::time::Duration::from_secs(900));
    }
    let mut response = Json(serde_json::json!({
        "status": status,
        "csrf": csrf,
    }))
    .into_response();
    let cookie =
        format!("{OWNER_CSRF_COOKIE}={csrf}; Path=/; HttpOnly; SameSite=Strict; Max-Age=900");
    if let Ok(value) = cookie.parse() {
        response.headers_mut().insert("set-cookie", value);
    }
    response
}

/// Map one in-process owner refusal to the stable HTTP contract.
fn owner_error(err: crate::owner::OwnerError) -> Response {
    let status = match err.code {
        crate::owner::OWNER_AUTH_FAILED => StatusCode::UNAUTHORIZED,
        crate::owner::OWNER_AUTH_NOT_CONFIGURED => StatusCode::PRECONDITION_REQUIRED,
        "POLICY_PAUSED" => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    api_error(status, err.code, err.message)
}

async fn promotion_session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(token) = owner_token(&headers) else {
        return Json(json!({
            "authenticated": false,
            "owner": null,
            "expires_at": null,
        }))
        .into_response();
    };
    match crate::promotion::verify_session(&state.root, &token) {
        Ok(session) => Json(json!({
            "authenticated": true,
            "owner": session.owner,
            "expires_at": session.expires_at,
            "channel": session.channel,
        }))
        .into_response(),
        Err(_) => Json(json!({
            "authenticated": false,
            "owner": null,
            "expires_at": null,
        }))
        .into_response(),
    }
}

#[derive(Deserialize)]
struct PromotionLoginBody {
    login: String,
}

async fn promotion_login(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PromotionLoginBody>,
) -> Response {
    match crate::promotion::login_web(&state.root, &body.login) {
        Ok(web) => {
            let cookie = format!(
                "{OWNER_COOKIE}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=1800",
                web.token
            );
            let mut response = Json(json!({
                "authenticated": true,
                "owner": web.session.owner,
                "expires_at": web.session.expires_at,
            }))
            .into_response();
            if let Ok(value) = cookie.parse() {
                response.headers_mut().insert("set-cookie", value);
            }
            response
        }
        Err(err) => promotion_error(err),
    }
}

async fn promotion_list(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(response) = promotion_auth(&state, &headers) {
        return response;
    }
    match crate::promotion::list(&state.root) {
        Ok(candidates) => Json(json!({"candidates": candidates})).into_response(),
        Err(err) => promotion_error(err),
    }
}

async fn promotion_audit(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(response) = promotion_auth(&state, &headers) {
        return response;
    }
    match crate::promotion::audit_entries(&state.root, 100) {
        Ok(entries) => Json(json!({"entries": entries})).into_response(),
        Err(err) => promotion_error(err),
    }
}

async fn promotion_review(
    State(state): State<Arc<AppState>>,
    AxumPath(run): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = promotion_auth(&state, &headers) {
        return response;
    }
    match crate::promotion::review(&state.root, &run) {
        Ok(review) => Json(json!({"review": review})).into_response(),
        Err(err) => promotion_error(err),
    }
}

#[derive(Deserialize)]
struct PromotionApproveBody {
    review_id: String,
    candidate_id: String,
    decision: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    confirm_high_risk: Option<String>,
}

async fn promotion_approve(
    State(state): State<Arc<AppState>>,
    AxumPath(run): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<PromotionApproveBody>,
) -> Response {
    if let Err(response) = promotion_auth(&state, &headers) {
        return response;
    }
    let token = owner_token(&headers).unwrap_or_default();
    match body.decision.as_str() {
        "approve" => {
            let approval = match crate::promotion::approve_web(
                &state.root,
                &token,
                &body.review_id,
                &run,
                &body.candidate_id,
                body.confirm_high_risk.as_deref(),
            ) {
                Ok(approval) => approval,
                Err(err) => return promotion_error(err),
            };
            match crate::promotion::promote(&state.root, &run, Some(&body.candidate_id), &approval)
            {
                Ok(outcome) => Json(outcome).into_response(),
                Err(err) => promotion_error(err),
            }
        }
        "reject" => {
            let reason = body.reason.as_deref().unwrap_or("").trim();
            if reason.is_empty() {
                return api_error(
                    StatusCode::BAD_REQUEST,
                    "promotion_usage",
                    "reject needs a non-empty reason",
                );
            }
            match crate::promotion::reject_web(
                &state.root,
                &token,
                &run,
                &body.review_id,
                &body.candidate_id,
                reason,
            ) {
                Ok(outcome) => Json(outcome).into_response(),
                Err(err) => promotion_error(err),
            }
        }
        other => api_error(
            StatusCode::BAD_REQUEST,
            "promotion_usage",
            format!("unknown decision `{other}`: use approve or reject"),
        ),
    }
}

#[derive(Deserialize)]
struct PromotionRejectBody {
    review_id: String,
    candidate_id: String,
    reason: String,
}

async fn promotion_reject(
    State(state): State<Arc<AppState>>,
    AxumPath(run): AxumPath<String>,
    headers: HeaderMap,
    Json(body): Json<PromotionRejectBody>,
) -> Response {
    let token = match promotion_auth(&state, &headers) {
        Ok(_) => owner_token(&headers).unwrap_or_default(),
        Err(response) => return response,
    };
    match crate::promotion::reject_web(
        &state.root,
        &token,
        &run,
        &body.review_id,
        &body.candidate_id,
        &body.reason,
    ) {
        Ok(outcome) => Json(outcome).into_response(),
        Err(err) => promotion_error(err),
    }
}

fn api_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message.into()}})),
    )
        .into_response()
}

/// Read a body the endpoint ignores before answering; see `docs/webui-d2/api-contract.md`.
async fn discard_body(body: axum::body::Body) {
    let _ = tokio::time::timeout(
        IGNORED_BODY_READ_TIMEOUT,
        axum::body::to_bytes(body, MAX_IGNORED_BODY_BYTES),
    )
    .await;
}

async fn api_not_found(method: Method, uri: axum::http::Uri, body: axum::body::Body) -> Response {
    // The web shell has client-side routes, but an unknown /api path must stay a JSON 404 rather
    // than fall through to `index.html`.
    discard_body(body).await;
    api_error(
        StatusCode::NOT_FOUND,
        "not_found",
        format!("no route for {method} {}", uri.path()),
    )
}

pub(crate) fn iso_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    iso_from_seconds(seconds)
}

fn iso_from_seconds(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        (rest % 3_600) / 60,
        rest % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn validate_run_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("run id must be 1..=64 characters".to_string());
    }
    if id.starts_with('.')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("run id contains characters outside [A-Za-z0-9._-]".to_string());
    }
    Ok(())
}

/// The one canonical `runs/` root every operation compares against. A failed canonicalisation
/// leaves the path unchanged, so callers fail closed instead of widening the boundary.
fn canonical_runs_root(runs_root: &Path) -> PathBuf {
    runs_root
        .canonicalize()
        .unwrap_or_else(|_| runs_root.to_path_buf())
}

/// Resolve one run directory without following a link out of `runs/`.
///
/// `list_run_summaries`, the idempotency index and orphan recovery each walk the directory
/// themselves; they all come through here, so a crafted `runs/<id> -> /outside` can be neither
/// read nor rewritten. `symlink_metadata` is checked before `canonicalize`, so a link is not even
/// treated as a run directory.
pub(crate) fn safe_run_dir(runs_root: &Path, id: &str) -> Result<PathBuf, String> {
    validate_run_id(id)?;
    let dir = runs_root.join(id);
    let metadata =
        std::fs::symlink_metadata(&dir).map_err(|_| format!("run {id} does not exist"))?;
    if !metadata.file_type().is_dir() {
        return Err(format!("run {id} does not exist"));
    }
    let canonical = dir
        .canonicalize()
        .map_err(|err| format!("run {id}: {err}"))?;
    if !canonical.starts_with(canonical_runs_root(runs_root)) {
        return Err(format!("run {id} is outside {RUNS_DIR}"));
    }
    Ok(canonical)
}

/// Read one file from a run directory without following a symlink. The directory is already
/// canonical and inside `runs/`; this closes the other half of the traversal — a link at
/// `status.json`, `request.json` or `events.jsonl` that points outside.
fn read_run_file(dir: &Path, name: &str) -> Option<String> {
    let path = dir.join(name);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn run_dir(runs_root: &Path, id: &str) -> Result<PathBuf, String> {
    safe_run_dir(runs_root, id)
}

fn read_status(dir: &Path) -> Option<StatusFile> {
    let text = read_run_file(dir, "status.json")?;
    serde_json::from_str(&text).ok()
}

/// Read the journal leniently, for list/detail where one damaged line must not hide the rest.
fn read_events(dir: &Path) -> Vec<RunEvent> {
    let Some(text) = read_run_file(dir, "events.jsonl") else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// A journal is a sequence, not a set: replay may skip nothing and invent nothing.
///
/// Every run starts at `seq=1`, `id` must agree with `seq` (that is the SSE resume token), and
/// every event must name the run being streamed. A valid-looking file with 1 and 3 is a gap, not a
/// continuous replay, so it is rejected as a whole rather than shortened silently.
fn validate_journal(events: &[RunEvent], run_id: &str) -> Result<(), String> {
    for (index, event) in events.iter().enumerate() {
        let expected = index as u64 + 1;
        if event.run_id != run_id {
            return Err(format!(
                "journal integrity: event {expected} belongs to run {:?}, not {run_id:?}",
                event.run_id
            ));
        }
        if event.seq != expected || event.id != expected {
            return Err(format!(
                "journal integrity: expected seq {} id {}, found seq {} id {}",
                expected, expected, event.seq, event.id
            ));
        }
    }
    Ok(())
}

/// Read the journal strictly, for SSE recovery: a gap, a duplicate, an out-of-order event or a
/// foreign run id must not be papered over with a silently shortened replay. `after=0` may find
/// no journal yet (a run that has not emitted an event); anything else is an error the stream
/// reports as recoverable.
fn read_events_after(dir: &Path, run_id: &str, after: u64) -> Result<Vec<RunEvent>, String> {
    let path = dir.join("events.jsonl");
    let text = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            std::fs::read_to_string(&path).map_err(|err| format!("events.jsonl: {err}"))?
        }
        Ok(_) => return Err("events.jsonl is not a regular file".to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && after == 0 => {
            return Ok(Vec::new());
        }
        Err(err) => return Err(format!("events.jsonl: {err}")),
    };
    let mut events = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let event: RunEvent = serde_json::from_str(line)
            .map_err(|err| format!("events.jsonl line {}: {err}", index + 1))?;
        events.push(event);
    }
    validate_journal(&events, run_id)?;
    let total = events.len() as u64;
    if after > total {
        return Err(format!(
            "resume token {after} is beyond the journal ({total} event(s))"
        ));
    }
    Ok(events
        .into_iter()
        .filter(|event| event.seq > after)
        .collect())
}

fn write_status(dir: &Path, status: &StatusFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(status).map_err(|err| err.to_string())?;
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, text).map_err(|err| format!("status.json: {err}"))?;
    if std::fs::rename(&tmp, dir.join("status.json")).is_err() {
        // Windows cannot replace an existing file with rename; removing first is the portable
        // path and the file is a status hint, not a transaction log.
        let _ = std::fs::remove_file(dir.join("status.json"));
        std::fs::rename(&tmp, dir.join("status.json"))
            .map_err(|err| format!("status.json: {err}"))?;
    }
    Ok(())
}

/// What the list shows for a run whose `status.json` is missing (a CLI run, or D1 evidence).
/// Nothing is invented beyond what the record says: a completed rollout has a `.done` marker.
fn inferred_status(dir: &Path) -> (String, Option<String>, bool) {
    let rollouts = dir.join("rollouts");
    let has_done = std::fs::read_dir(&rollouts)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "done"))
        })
        .unwrap_or(false);
    let has_rollout = std::fs::read_dir(&rollouts)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    if has_done {
        ("completed".to_string(), None, false)
    } else if has_rollout {
        ("cancelled".to_string(), None, false)
    } else {
        ("unknown".to_string(), None, false)
    }
}

fn load_idempotency_index(runs_root: &Path) -> HashMap<String, String> {
    let mut index = HashMap::new();
    let Ok(entries) = std::fs::read_dir(runs_root) else {
        return index;
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if id == SESSIONS_DIR {
            continue;
        }
        let Ok(dir) = safe_run_dir(runs_root, &id) else {
            continue;
        };
        let Some(text) = read_run_file(&dir, "request.json") else {
            continue;
        };
        let Ok(request) = serde_json::from_str::<RequestFile>(&text) else {
            continue;
        };
        index.insert(request.idempotency_key, id);
    }
    index
}

fn close_orphaned_runs(runs_root: &Path) {
    let Ok(entries) = std::fs::read_dir(runs_root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if id == SESSIONS_DIR {
            continue;
        }
        let Ok(dir) = safe_run_dir(runs_root, &id) else {
            continue;
        };
        let Some(mut status) = read_status(&dir) else {
            continue;
        };
        if status.status == "running" {
            status.status = "failed".to_string();
            status.updated_at = iso_now();
            status.error = Some(
                "the server stopped while this run was active; it did not complete".to_string(),
            );
            let _ = write_status(&dir, &status);
        }
    }
}

async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let active = state.active.lock().map(|map| map.len()).unwrap_or_default();
    Json(json!({
        "status": "ok",
        "api_version": API_VERSION,
        "version": env!("CARGO_PKG_VERSION"),
        "project": state.root.file_name().and_then(|name| name.to_str()).unwrap_or("project"),
        "model": state.model,
        "provider": {"configured": state.provider_ready},
        "runs": {"active": active, "max_concurrent": state.max_concurrent_runs},
        "permissions": {
            "mode": "ask_each_time",
            "timeout_seconds": state.permission_timeout.as_secs(),
        },
        "webui": {"built": state.web_dir.is_some()},
    }))
}

/// `GET /api/v1/pilot/runs` — M9-D pilot runs, read through the same report the CLI uses.
///
/// There is no apply, approve or promote endpoint here: the pilot page is a read-only window on
/// evidence, and promotion of a harness tree stays with the M9-C owner gate.
async fn pilot_runs(State(state): State<Arc<AppState>>) -> Response {
    let Ok(entries) = std::fs::read_dir(&state.runs_root) else {
        return Json(json!({"runs": [], "paused": true})).into_response();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|id| {
            state
                .runs_root
                .join(id)
                .join("pilot")
                .join("pilot.json")
                .is_file()
        })
        .collect();
    ids.sort();
    ids.reverse();
    let mut runs = Vec::new();
    for id in ids {
        match crate::pilot::report(&state.root, &id) {
            Ok(view) => runs.push(json!({
                "run_id": id,
                "status": view.status,
                "mode": view.mode,
                "real_pilot": view.real_pilot,
                "pilot_id": view.pilot_id,
                "title": view.title,
                "primary": view.primary,
                "transfer": view.transfer,
                "origin": view.origin,
                "held_out": view.held_out,
                "next": view.next,
                "gate_passed": view.gate_passed,
                "improvement_demonstrated": view.improvement_demonstrated,
                "requests": view.usage.requests,
                "tokens": view.usage.tokens,
                "cost_usd": view.usage.cost_usd,
                "artifacts": view.artifacts,
                "verified": view.provenance_complete,
            })),
            Err(failure) => runs.push(json!({
                "run_id": id,
                "status": "damaged",
                "error": failure.message,
                "verified": false,
            })),
        }
    }
    Json(json!({"runs": runs})).into_response()
}

/// `GET /api/v1/pilot/runs/{id}` — one verified report plus an explicit verification verdict.
async fn pilot_run(State(state): State<Arc<AppState>>, AxumPath(id): AxumPath<String>) -> Response {
    match crate::pilot::report(&state.root, &id) {
        Ok(view) => {
            let verify = crate::pilot::verify(&state.root, &id)
                .map(|report| json!(report))
                .unwrap_or_else(|failure| json!({"ok": false, "problems": [failure.message]}));
            Json(json!({"report": view, "verify": verify})).into_response()
        }
        Err(failure) => api_error(StatusCode::CONFLICT, "pilot_damaged", failure.message),
    }
}

// ---------------------------------------------------------------------------------------------
// LAB-R01: read-only Laboratory API
// ---------------------------------------------------------------------------------------------

/// One page of the local Laboratory is small on purpose: every source is scanned on demand and a
/// corrupt entry is reported, never repaired or hidden.
const LAB_MAX_ITEMS: usize = 50;
const LAB_MANIFEST_MAX_BYTES: u64 = 4 * 1024 * 1024;
const LAB_PLAN_MAX_BYTES: u64 = 256 * 1024;

fn read_lab_file(path: &Path, max: u64, label: &str) -> Result<Vec<u8>, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|err| format!("{label}: {}", err.kind()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{label}: not a regular file"));
    }
    if metadata.len() > max {
        return Err(format!("{label}: larger than {max} bytes"));
    }
    std::fs::read(path).map_err(|err| format!("{label}: {err}"))
}

fn lab_json(path: &Path, max: u64, label: &str) -> Result<Value, String> {
    let bytes = read_lab_file(path, max, label)?;
    serde_json::from_slice(&bytes).map_err(|err| format!("{label}: {err}"))
}

/// Resolve `runs/<id>/experiment` only when it is a real directory directly inside the run.
/// A symlink (direct or intermediate) is refused before any file is opened, so the read-only API
/// cannot be pointed at evidence outside the project. `experiment::verify` applies the same
/// containment check; this is the earlier guard for the metadata and list views.
fn lab_experiment_dir(run_dir: &Path) -> Result<PathBuf, String> {
    let directory = run_dir.join(crate::experiment::EXPERIMENT_DIR);
    let metadata = std::fs::symlink_metadata(&directory)
        .map_err(|err| format!("experiment: {}", err.kind()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("experiment: not a regular directory".to_string());
    }
    let canonical =
        std::fs::canonicalize(&directory).map_err(|err| format!("experiment: {err}"))?;
    if canonical.parent() != Some(run_dir) {
        return Err("experiment: escapes the run directory".to_string());
    }
    Ok(canonical)
}

fn lab_experiment_value(root: &Path, id: &str, with_plan: bool) -> Result<Value, String> {
    let runs_root = root.join(RUNS_DIR);
    let run_dir = safe_run_dir(&runs_root, id)?;
    let experiment_dir = lab_experiment_dir(&run_dir)?;
    let manifest_path = experiment_dir.join(crate::experiment::MANIFEST_FILE_NAME);
    let manifest: crate::experiment::ExperimentManifest = serde_json::from_slice(&read_lab_file(
        &manifest_path,
        LAB_MANIFEST_MAX_BYTES,
        "experiment manifest",
    )?)
    .map_err(|err| format!("experiment manifest: {err}"))?;
    let plan = lab_json(
        &experiment_dir.join("plan.json"),
        LAB_PLAN_MAX_BYTES,
        "experiment plan",
    )
    .ok();
    let plan_task = plan
        .as_ref()
        .and_then(|value| value.get("task"))
        .and_then(Value::as_str)
        .map(|text| text.chars().take(240).collect::<String>());
    let plan_id = plan
        .as_ref()
        .and_then(|value| value.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let verify = crate::experiment::verify(root, id);
    let (verified, problems) = match verify {
        Ok(outcome) => (outcome.problems.is_empty(), outcome.problems),
        Err(crate::experiment::VerifyError::Usage(message)) => (false, vec![message]),
        Err(crate::experiment::VerifyError::Invalid(problems)) => (false, problems),
    };
    let mut value = json!({
        "run_id": id,
        "plan_id": plan_id,
        "title": plan_task.clone().unwrap_or_else(|| manifest.notes.clone()),
        "task": plan_task,
        "created_at": manifest.created_at,
        "status": manifest.status,
        "verdict": manifest.verdict,
        "baseline_id": manifest.baseline_id,
        "candidate_id": manifest.candidate_id,
        "parent_candidate_id": manifest.parent_candidate_id,
        "suite": manifest.suite,
        "producer": manifest.producer,
        "budget": manifest.budget,
        "taint": manifest.taint,
        "evidence": manifest.evidence.len(),
        "notes": manifest.notes,
        "verified": verified,
        "problems": problems,
        "source": "runs/<id>/experiment/experiment.json",
    });
    if with_plan {
        value["plan"] = plan.unwrap_or(Value::Null);
        value["manifest"] = json!(manifest);
    }
    Ok(value)
}

/// One scanned page of M9-A manifests. `total` is the real number of candidates, `items` only what
/// the single response carries; the caller must never present `items.len()` as the total.
struct LabExperiments {
    items: Vec<Value>,
    total: usize,
    warnings: Vec<String>,
}

fn lab_experiment_present(runs_root: &Path, id: &str) -> bool {
    let Ok(run_dir) = safe_run_dir(runs_root, id) else {
        return false;
    };
    let Ok(experiment_dir) = lab_experiment_dir(&run_dir) else {
        return false;
    };
    std::fs::symlink_metadata(experiment_dir.join(crate::experiment::MANIFEST_FILE_NAME))
        .is_ok_and(|metadata| metadata.file_type().is_file())
}

fn lab_experiments(root: &Path) -> LabExperiments {
    let runs_root = root.join(RUNS_DIR);
    let Ok(entries) = std::fs::read_dir(&runs_root) else {
        return LabExperiments {
            items: Vec::new(),
            total: 0,
            warnings: Vec::new(),
        };
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_string();
            (id != SESSIONS_DIR).then_some(id)
        })
        .filter(|id| lab_experiment_present(&runs_root, id))
        .collect();
    ids.sort();
    ids.reverse();
    let total = ids.len();
    ids.truncate(LAB_MAX_ITEMS);
    let mut experiments = Vec::new();
    let mut warnings = Vec::new();
    for id in ids {
        match lab_experiment_value(root, &id, false) {
            Ok(value) => experiments.push(value),
            Err(message) => warnings.push(format!("{id}: {message}")),
        }
    }
    LabExperiments {
        items: experiments,
        total,
        warnings,
    }
}

/// M9-D evidence counts. A `real_pilot` string in `pilot.json` is only a claim; the overview
/// separates a claim from locally consistent evidence. Neither is a provider attestation.
struct LabPilotCounts {
    total: usize,
    local_evidence_consistent: usize,
    unverified_claims: usize,
}

/// A locally consistent bundle proves only that the hashes, plan, trees and report agree with the
/// claims written by the same local producer. `usage.requests` and `owner` are editable manifest
/// fields, not a provider receipt; this function must never be read as `PROVIDER_VERIFIED`.
fn pilot_local_evidence_consistent(report: &crate::pilot::ReportView) -> bool {
    report.provenance_complete
        && report.mode.eq_ignore_ascii_case("real")
        && report.real_pilot.eq_ignore_ascii_case("RUN")
        && report.usage.requests > 0
        && report.owner.is_some()
}

fn count_pilot_runs(root: &Path) -> LabPilotCounts {
    let runs_root = root.join(RUNS_DIR);
    let Ok(entries) = std::fs::read_dir(&runs_root) else {
        return LabPilotCounts {
            total: 0,
            local_evidence_consistent: 0,
            unverified_claims: 0,
        };
    };
    let mut counts = LabPilotCounts {
        total: 0,
        local_evidence_consistent: 0,
        unverified_claims: 0,
    };
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(run_dir) = safe_run_dir(&runs_root, &id) else {
            continue;
        };
        let pilot_dir = run_dir.join(crate::pilot::PILOT_DIR);
        let Ok(metadata) = std::fs::symlink_metadata(&pilot_dir) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let Ok(value) = lab_json(
            &pilot_dir.join("pilot.json"),
            LAB_MANIFEST_MAX_BYTES,
            "pilot manifest",
        ) else {
            continue;
        };
        counts.total += 1;
        let claimed = value
            .get("real_pilot")
            .and_then(Value::as_str)
            .is_some_and(|mode| {
                !mode.eq_ignore_ascii_case("offline")
                    && !mode.to_ascii_uppercase().starts_with("NOT_RUN")
            });
        if !claimed {
            continue;
        }
        if crate::pilot::report(root, &id)
            .is_ok_and(|report| pilot_local_evidence_consistent(&report))
        {
            counts.local_evidence_consistent += 1;
        } else {
            counts.unverified_claims += 1;
        }
    }
    counts
}

/// `GET /api/v1/laboratory/overview` — counts and explicit security states. It reads real
/// artifacts only; a missing/corrupt source becomes a warning, never an invented zero.
async fn laboratory_overview(State(state): State<Arc<AppState>>) -> Response {
    let runs = std::fs::read_dir(&state.runs_root)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter(|entry| entry.file_name() != SESSIONS_DIR)
                .count()
        })
        .unwrap_or(0);
    let page = lab_experiments(&state.root);
    let mut warnings = page.warnings;
    let verified = page
        .items
        .iter()
        .filter(|value| value.get("verified").and_then(Value::as_bool) == Some(true))
        .count();
    let self_declared = page
        .items
        .iter()
        .filter(|value| {
            value.get("status").and_then(Value::as_str) == Some("verified")
                && value.get("verified").and_then(Value::as_bool) != Some(true)
        })
        .count();
    if page.total > page.items.len() {
        warnings.push(format!(
            "experiments: showing {} of {} (the rest are not measured)",
            page.items.len(),
            page.total
        ));
    }
    if self_declared > 0 {
        warnings.push(format!(
            "experiments: {self_declared} manifest(s) declare status=verified without verified evidence"
        ));
    }
    let inconclusive = page
        .items
        .iter()
        .filter(|value| {
            value
                .get("verdict")
                .and_then(|verdict| verdict.get("gate"))
                .and_then(Value::as_str)
                == Some("INCONCLUSIVE")
        })
        .count();
    let reviews = match crate::promotion::list(&state.root) {
        Ok(candidates) => candidates.len(),
        Err(err) => {
            warnings.push(format!("reviews: {}", err.message));
            0
        }
    };
    let quarantine = match crate::quarantine::list(&state.root) {
        Ok(report) => report.entries.len(),
        Err(err) => {
            warnings.push(format!("quarantine: {}", err.message()));
            0
        }
    };
    let pilot_counts = count_pilot_runs(&state.root);
    Json(json!({
        "schema_version": 1,
        "generated_at": crate::runs::rfc3339_now(),
        "counts": {
            "runs": runs,
            "experiments": page.total,
            "experiments_measured": page.items.len(),
            "verified_experiments": verified,
            "self_declared_verified_experiments": self_declared,
            "inconclusive_experiments": inconclusive,
            "reviews": reviews,
            "quarantine": quarantine,
            "pilot_runs": pilot_counts.total,
        },
        "owner_gate": {
            "state": "BLOCKED",
            "trusted_write": false,
            "reason": "OWNER_AUTH_NOT_CONFIGURED: внешняя owner authority не развёрнута",
        },
        "improvement_mode": current_mode_status(&state),
        "m9d_real": {
            "state": if pilot_counts.local_evidence_consistent > 0 {
                "LOCAL_EVIDENCE_CONSISTENT"
            } else if pilot_counts.unverified_claims > 0 {
                "CLAIM_UNVERIFIED"
            } else {
                "NOT_RUN"
            },
            "local_evidence_consistent": pilot_counts.local_evidence_consistent,
            "unverified_claims": pilot_counts.unverified_claims,
            // Compatibility field only: it must not be read as an independent provider proof.
            "real_pilot_runs": 0,
            "provider_verified_runs": 0,
            "provider_attestation": "NOT_SUPPORTED",
            "note": "Local hashes/plan/trees are consistent with the declared fields, but no provider attestation is implemented; local files never set PROVIDER_VERIFIED (LAB-R01/R02/R03 do not run real pilots)",
        },
        "warnings": warnings,
    }))
    .into_response()
}

/// `GET /api/v1/laboratory/experiments` — real M9-A manifests, verified against their evidence.
async fn laboratory_experiments(State(state): State<Arc<AppState>>) -> Response {
    let page = lab_experiments(&state.root);
    Json(json!({
        "experiments": page.items,
        "warnings": page.warnings,
        "total": page.total,
        "measured": page.items.len(),
        "truncated": page.total > page.items.len(),
        "source": "runs/*/experiment/experiment.json",
        "limit": LAB_MAX_ITEMS,
    }))
    .into_response()
}

/// `GET /api/v1/laboratory/experiments/{run}` — one M9-A manifest, plan and verification verdict.
async fn laboratory_experiment(
    State(state): State<Arc<AppState>>,
    AxumPath(run): AxumPath<String>,
) -> Response {
    match lab_experiment_value(&state.root, &run, true) {
        Ok(value) => Json(json!({"experiment": value})).into_response(),
        Err(message) => api_error(StatusCode::NOT_FOUND, "laboratory_not_found", message),
    }
}

/// `GET /api/v1/laboratory/reviews` — read-only M9-C review list. No owner session and no write:
/// the trusted mutation endpoints remain owner-gated and fail closed.
async fn laboratory_reviews(State(state): State<Arc<AppState>>) -> Response {
    match crate::promotion::list(&state.root) {
        Ok(mut candidates) => {
            let total = candidates.len();
            candidates.truncate(LAB_MAX_ITEMS);
            Json(json!({
                "reviews": candidates,
                "total": total,
                "measured": total.min(LAB_MAX_ITEMS),
                "truncated": total > LAB_MAX_ITEMS,
                "source": "runs/*/recursion",
                "limit": LAB_MAX_ITEMS,
                "trusted_write": false,
            }))
            .into_response()
        }
        Err(err) => promotion_error(err),
    }
}

/// `GET /api/v1/laboratory/reviews/{run}` — one read-only M9-C review, diff and evidence.
async fn laboratory_review(
    State(state): State<Arc<AppState>>,
    AxumPath(run): AxumPath<String>,
) -> Response {
    match crate::promotion::review(&state.root, &run) {
        Ok(review) => Json(json!({"review": review, "trusted_write": false})).into_response(),
        Err(err) => promotion_error(err),
    }
}

/// `GET /api/v1/laboratory/audit` — the M9-C audit tail, read-only.
async fn laboratory_audit(State(state): State<Arc<AppState>>) -> Response {
    match crate::promotion::audit_entries(&state.root, 100) {
        Ok(entries) => Json(json!({"entries": entries, "limit": 100})).into_response(),
        Err(err) => promotion_error(err),
    }
}

/// `GET /api/v1/laboratory/quarantine` — M9-B entries with their verification state.
async fn laboratory_quarantine(State(state): State<Arc<AppState>>) -> Response {
    match crate::quarantine::list(&state.root) {
        Ok(mut report) => {
            let total = report.entries.len();
            report.entries.truncate(LAB_MAX_ITEMS);
            Json(json!({
                "schema_version": report.schema_version,
                "entries": report.entries,
                "total": total,
                "measured": total.min(LAB_MAX_ITEMS),
                "truncated": total > LAB_MAX_ITEMS,
                "limit": LAB_MAX_ITEMS,
            }))
            .into_response()
        }
        Err(err) => api_error(StatusCode::CONFLICT, "laboratory_quarantine", err.message()),
    }
}

/// `GET /api/v1/laboratory/quarantine/{candidate}` — one record plus an optional quoted preview.
/// A preview is plain text from `quarantine::preview`; it is never executed or injected as HTML.
async fn laboratory_quarantine_detail(
    State(state): State<Arc<AppState>>,
    AxumPath(candidate): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let (manifest, entry_state) = match crate::quarantine::show(&state.root, &candidate) {
        Ok(value) => value,
        Err(err) => {
            return api_error(
                StatusCode::NOT_FOUND,
                "laboratory_quarantine",
                err.message(),
            );
        }
    };
    let query = params.get("q").map(String::as_str).unwrap_or("");
    let limit = params
        .get("limit")
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(4)
        .clamp(1, 8);
    let (preview, preview_error) =
        match crate::quarantine::preview(&state.root, &candidate, query, limit) {
            Ok(snippets) => (json!(snippets), Value::Null),
            Err(err) => (json!([]), json!(err.message())),
        };
    Json(json!({
        "candidate_id": candidate,
        "state": entry_state,
        "manifest": manifest,
        "preview": preview,
        "preview_error": preview_error,
        "trusted_write": false,
    }))
    .into_response()
}

async fn list_runs(State(state): State<Arc<AppState>>) -> Response {
    let runs = list_run_summaries(&state.runs_root);
    Json(json!({"runs": runs, "source": RUNS_DIR})).into_response()
}

fn list_run_summaries(runs_root: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(runs_root) else {
        return Vec::new();
    };
    let mut runs: Vec<Value> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_string();
            if id == SESSIONS_DIR {
                return None;
            }
            let dir = safe_run_dir(runs_root, &id).ok()?;
            let request = read_run_file(&dir, "request.json")
                .and_then(|text| serde_json::from_str::<RequestFile>(&text).ok());
            let status = read_status(&dir);
            let (status_text, error, hit_cap) = match &status {
                Some(status) => (status.status.clone(), status.error.clone(), status.hit_cap),
                None => inferred_status(&dir),
            };
            let events = read_events(&dir);
            let step_count = events
                .iter()
                .filter(|event| event.kind == "tool.completed")
                .count();
            let title = request
                .as_ref()
                .map(|request| title_of(&request.message))
                .unwrap_or_else(|| format!("CLI run {id}"));
            let preview = status
                .as_ref()
                .and_then(|status| status.final_text.clone())
                .map(|text| title_of(&text))
                .unwrap_or_else(|| {
                    request
                        .as_ref()
                        .map(|request| request.message.clone())
                        .unwrap_or_default()
                });
            let updated_at = status
                .as_ref()
                .map(|status| status.updated_at.clone())
                .or_else(|| request.as_ref().map(|request| request.created_at.clone()))
                .unwrap_or_default();
            Some(json!({
                "run_id": id,
                "title": title,
                "preview": preview,
                "status": status_text,
                "updated_at": updated_at,
                "created_at": request.as_ref().map(|request| request.created_at.clone()),
                "step_count": step_count,
                "event_count": events.len(),
                "hit_cap": hit_cap,
                "error": error,
                "session_id": request.as_ref().and_then(|request| request.session_id.clone()),
                "source": if request.is_some() { "api" } else { "cli" },
            }))
        })
        .collect();
    runs.sort_by(|a, b| {
        b["run_id"]
            .as_str()
            .unwrap_or_default()
            .cmp(a["run_id"].as_str().unwrap_or_default())
    });
    runs
}

fn title_of(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let trimmed = line.trim();
    let mut title: String = trimmed.chars().take(80).collect();
    if trimmed.chars().count() > 80 {
        title.push('…');
    }
    title
}

fn run_detail_value(runs_root: &Path, id: &str) -> Result<Value, String> {
    let dir = run_dir(runs_root, id)?;
    let request = read_run_file(&dir, "request.json")
        .and_then(|text| serde_json::from_str::<RequestFile>(&text).ok());
    let status = read_status(&dir);
    let events = read_events(&dir);
    let last_seq = events.iter().map(|event| event.seq).max().unwrap_or(0);
    let title = request
        .as_ref()
        .map(|request| title_of(&request.message))
        .unwrap_or_else(|| format!("CLI run {id}"));
    let preview = status
        .as_ref()
        .and_then(|status| status.final_text.clone())
        .map(|text| title_of(&text))
        .or_else(|| request.as_ref().map(|request| request.message.clone()))
        .unwrap_or_default();
    let updated_at = status
        .as_ref()
        .map(|status| status.updated_at.clone())
        .or_else(|| request.as_ref().map(|request| request.created_at.clone()))
        .unwrap_or_default();
    let (status_text, error, hit_cap, final_text) = match status {
        Some(status) => (
            status.status,
            status.error,
            status.hit_cap,
            status.final_text,
        ),
        None => {
            let (status, error, hit_cap) = inferred_status(&dir);
            (status, error, hit_cap, None)
        }
    };
    Ok(json!({
        "run_id": id,
        "title": title,
        "preview": preview,
        "status": status_text,
        "message": request.as_ref().map(|request| request.message.clone()),
        "created_at": request.as_ref().map(|request| request.created_at.clone()),
        "updated_at": updated_at,
        "model": request.as_ref().map(|request| request.model.clone()).unwrap_or_default(),
        "error": error,
        "final_text": final_text,
        "hit_cap": hit_cap,
        "event_count": events.len(),
        "last_seq": last_seq,
        "session_id": request.as_ref().and_then(|request| request.session_id.clone()),
        "legacy": request
            .as_ref()
            .map(|request| request.session_id.is_none())
            .unwrap_or(true),
        "source": if request.is_some() { "api" } else { "cli" },
        "step_count": events.iter().filter(|event| event.kind == "tool.completed").count(),
        "events": events,
    }))
}

async fn run_detail(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match run_detail_value(&state.runs_root, &id) {
        Ok(value) => Json(value).into_response(),
        Err(message) => api_error(StatusCode::NOT_FOUND, "run_not_found", message),
    }
}

/// Runs linked to one dialogue, oldest first, so a reader can append them in order.
fn session_run_summaries(runs_root: &Path, session_id: &str) -> Vec<Value> {
    let mut runs: Vec<Value> = list_run_summaries(runs_root)
        .into_iter()
        .filter(|run| run.get("session_id").and_then(Value::as_str) == Some(session_id))
        .collect();
    runs.reverse();
    runs
}

fn session_title(runs: &[Value]) -> String {
    runs.first()
        .and_then(|run| run.get("title").and_then(Value::as_str))
        .filter(|title| !title.is_empty())
        .unwrap_or("Новый диалог")
        .to_string()
}

fn session_preview(runs: &[Value]) -> String {
    runs.last()
        .and_then(|run| run.get("preview").and_then(Value::as_str))
        .filter(|preview| !preview.is_empty())
        .unwrap_or("Пока нет сообщений")
        .to_string()
}

fn session_summary_value(dialogue: &Dialogue, runs: &[Value], active: bool) -> Value {
    let last = runs.last();
    let status = if active {
        "running"
    } else {
        last.and_then(|run| run.get("status").and_then(Value::as_str))
            .unwrap_or("idle")
    };
    let updated_at = last
        .and_then(|run| run.get("updated_at").and_then(Value::as_str))
        .filter(|value| *value > dialogue.updated_at.as_str())
        .unwrap_or(dialogue.updated_at.as_str());
    json!({
        "session_id": dialogue.session_id,
        "title": session_title(runs),
        "preview": session_preview(runs),
        "status": status,
        "created_at": dialogue.created_at,
        "updated_at": updated_at,
        // A failed or cancelled run is visible through its own endpoint, but it never became a
        // dialogue turn and must not grow the talk.
        "turn_count": dialogue.turns,
        "last_run_id": dialogue
            .last_run_id
            .clone()
            .or_else(|| last.and_then(|run| run.get("run_id").and_then(Value::as_str)).map(str::to_string)),
        "legacy": false,
        "state": "readable",
    })
}

fn legacy_session_summary(run: &Value) -> Value {
    json!({
        "session_id": run.get("run_id").cloned().unwrap_or(Value::Null),
        // The detail view needs the run id to fetch the journal of this one-turn dialogue.
        "run_id": run.get("run_id").cloned().unwrap_or(Value::Null),
        "title": run.get("title").cloned().unwrap_or_else(|| json!("Запуск")),
        "preview": run.get("preview").cloned().unwrap_or(Value::Null),
        "status": run.get("status").cloned().unwrap_or_else(|| json!("unknown")),
        "created_at": run.get("created_at").cloned().unwrap_or(Value::Null),
        "updated_at": run.get("updated_at").cloned().unwrap_or(Value::Null),
        "turn_count": 1,
        "last_run_id": run.get("run_id").cloned().unwrap_or(Value::Null),
        "legacy": true,
        "state": "readable",
    })
}

fn broken_session_summary(session_id: &str, error: &str, runs: &[Value], active: bool) -> Value {
    let last = runs.last();
    json!({
        "session_id": session_id,
        "title": session_title(runs),
        "preview": "Сохранённое состояние диалога не читается",
        "status": if active { "running" } else { "unreadable" },
        "created_at": runs
            .first()
            .and_then(|run| run.get("created_at").cloned())
            .unwrap_or(Value::Null),
        "updated_at": last
            .and_then(|run| run.get("updated_at").cloned())
            .unwrap_or(Value::Null),
        "turn_count": runs.len(),
        "last_run_id": last
            .and_then(|run| run.get("run_id").cloned())
            .unwrap_or(Value::Null),
        "legacy": false,
        "state": "unreadable",
        "error": error,
    })
}

async fn list_sessions(State(state): State<Arc<AppState>>) -> Response {
    let runs = list_run_summaries(&state.runs_root);
    let mut by_session: HashMap<String, Vec<Value>> = HashMap::new();
    let mut legacy = Vec::new();
    for run in runs {
        match run.get("session_id").and_then(Value::as_str) {
            Some(session_id) => by_session
                .entry(session_id.to_string())
                .or_default()
                .push(run),
            None => legacy.push(run),
        }
    }
    let active = state
        .session_active
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let mut sessions = Vec::new();
    for entry in dialogue::scan(&state.sessions_root) {
        match entry {
            dialogue::Entry::Readable(dialogue) => {
                let mut linked = by_session.remove(&dialogue.session_id).unwrap_or_default();
                linked.reverse();
                sessions.push(session_summary_value(
                    &dialogue,
                    &linked,
                    active.contains(&dialogue.session_id),
                ));
            }
            dialogue::Entry::Unreadable { session_id, error } => {
                let mut linked = by_session.remove(&session_id).unwrap_or_default();
                linked.reverse();
                sessions.push(broken_session_summary(
                    &session_id,
                    &error,
                    &linked,
                    active.contains(&session_id),
                ));
            }
        }
    }
    // A run whose dialogue record vanished must not disappear from the sidebar: it is shown as a
    // broken dialogue and can still be read through the run endpoint.
    for (session_id, mut linked) in by_session {
        linked.reverse();
        sessions.push(broken_session_summary(
            &session_id,
            "the dialogue record is missing",
            &linked,
            active.contains(&session_id),
        ));
    }
    for run in legacy {
        sessions.push(legacy_session_summary(&run));
    }
    sessions.sort_by(|a, b| {
        b["updated_at"]
            .as_str()
            .unwrap_or_default()
            .cmp(a["updated_at"].as_str().unwrap_or_default())
            .then_with(|| {
                b["session_id"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(a["session_id"].as_str().unwrap_or_default())
            })
    });
    Json(json!({"sessions": sessions, "source": SESSIONS_DIR})).into_response()
}

async fn create_session(State(state): State<Arc<AppState>>, body: axum::body::Body) -> Response {
    discard_body(body).await;
    let result = tokio::task::spawn_blocking({
        let state = Arc::clone(&state);
        move || {
            let _creation = state
                .creation
                .lock()
                .map_err(|_| "creation lock poisoned".to_string())?;
            let id = dialogue::new_id(&state.sessions_root, &crate::runs::timestamp_now())?;
            let dialogue = dialogue::create(&state.sessions_root, &id, &iso_now())?;
            Ok::<Dialogue, String>(dialogue)
        }
    })
    .await;
    match result {
        Ok(Ok(dialogue)) => (
            StatusCode::CREATED,
            Json(session_summary_value(&dialogue, &[], false)),
        )
            .into_response(),
        Ok(Err(message)) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_create_failed",
            message,
        ),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_create_failed",
            format!("session create task failed: {err}"),
        ),
    }
}

async fn session_detail(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    match dialogue::read(&state.sessions_root, &id) {
        Ok(dialogue) => {
            let turns: Vec<Value> = session_run_summaries(&state.runs_root, &id)
                .into_iter()
                .filter(|run| matches!(run["status"].as_str(), Some("completed" | "running")))
                .collect();
            let active = state
                .session_active
                .lock()
                .map(|guard| guard.contains(&id))
                .unwrap_or(false);
            let mut value = session_summary_value(&dialogue, &turns, active);
            value["turns"] = json!(turns);
            Json(value).into_response()
        }
        Err(dialogue::ReadError::NotFound) => {
            // A run from before D6 is still a readable one-turn dialogue, but it cannot be
            // continued: its request never carried a dialogue id.
            let Ok(run) = run_detail_value(&state.runs_root, &id) else {
                return api_error(
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    format!("dialogue {id} does not exist"),
                );
            };
            if !run.get("legacy").and_then(Value::as_bool).unwrap_or(false) {
                return api_error(
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    format!("dialogue {id} has no record and is not a legacy run"),
                );
            }
            let summary = legacy_session_summary(&run);
            let mut value = summary.clone();
            value["turns"] = json!([summary]);
            Json(value).into_response()
        }
        Err(dialogue::ReadError::Unreadable(error)) => api_error(
            StatusCode::CONFLICT,
            "session_state_unreadable",
            format!(
                "the saved state of dialogue {id} cannot be read ({error}); refusing to pretend it \
                 is empty"
            ),
        ),
    }
}

/// The browser list is bounded separately from the artifact: the run keeps every attributed file it
/// is allowed to, while the screen gets a page it can render, with an explicit `truncated` flag.
const MAX_UI_FILES: usize = 100;
const MAX_UI_UNATTRIBUTED: usize = 100;
const MAX_UI_SUBAGENTS: usize = 100;
const MAX_UI_DIFF_CHARS: usize = 32_000;
const MAX_UI_DIFF_TOTAL_CHARS: usize = 400_000;

fn run_status_text(dir: &Path) -> String {
    read_status(dir)
        .map(|status| status.status)
        .unwrap_or_else(|| inferred_status(dir).0)
}

fn push_note(value: &mut Value, note: String) {
    match value.get_mut("notes").and_then(Value::as_array_mut) {
        Some(notes) => notes.push(Value::String(note)),
        None => {
            value["notes"] = json!([note]);
        }
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `GET /api/v1/runs/{id}/changes` — the artifact is the only source. Every path in it must still
/// be a relative project path; a crafted run directory cannot make the API list an absolute one.
fn changes_view(runs_root: &Path, id: &str) -> Result<Value, String> {
    let dir = run_dir(runs_root, id)?;
    let status = run_status_text(&dir);
    let terminal = status != "running";
    let Some(mut value) =
        crate::changes::read_artifact(&dir).map_err(|err| format!("run {id}: {err}"))?
    else {
        return Ok(json!({
            "schema": crate::changes::SCHEMA,
            "run_id": id,
            "state": "unavailable",
            "reason": "this run has no changes.json: it predates D4 change tracking or the artifact was removed",
            "coverage": {
                "write_edit": "unavailable",
                "bash": "unavailable",
                "scan": "unavailable",
                "external": "unavailable",
            },
            "summary": {},
            "files": [],
            "unattributed": [],
            "notes": [],
            "errors": [],
            "truncated": false,
        }));
    };
    if value.get("schema").and_then(Value::as_str) != Some(crate::changes::SCHEMA) {
        return Err(format!(
            "run {id}: changes.json does not carry {}",
            crate::changes::SCHEMA
        ));
    }
    if value.get("run_id").and_then(Value::as_str) != Some(id) {
        return Err(format!(
            "run {id}: changes.json belongs to another run; it is not shown here"
        ));
    }
    value["run_id"] = json!(id);
    if value.get("state").and_then(Value::as_str) == Some("running") && terminal {
        value["state"] = json!("interrupted");
        push_note(
            &mut value,
            format!(
                "the run is {status} but the final scan never committed; this is the last live snapshot"
            ),
        );
    }

    let mut dropped_paths = 0usize;
    if let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) {
        files.retain(|file| {
            let path = file.get("path").and_then(Value::as_str).unwrap_or_default();
            let path_ok = crate::changes::stored_path(path).as_deref() == Some(path);
            let old_ok = file
                .get("old_path")
                .and_then(Value::as_str)
                .map(|old| crate::changes::stored_path(old).as_deref() == Some(old))
                .unwrap_or(true);
            if !path_ok || !old_ok {
                dropped_paths += 1;
            }
            path_ok && old_ok
        });
    }
    if let Some(entries) = value.get_mut("unattributed").and_then(Value::as_array_mut) {
        entries.retain(|entry| {
            let path = entry
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let path_ok = crate::changes::stored_path(path).as_deref() == Some(path);
            let old_ok = entry
                .get("old_path")
                .and_then(Value::as_str)
                .map(|old| crate::changes::stored_path(old).as_deref() == Some(old))
                .unwrap_or(true);
            if !path_ok || !old_ok {
                dropped_paths += 1;
            }
            path_ok && old_ok
        });
    }
    if dropped_paths > 0 {
        push_note(
            &mut value,
            format!(
                "{dropped_paths} artifact path(s) were not relative project paths and are omitted"
            ),
        );
    }

    let total = value
        .get("files")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let shown = total.min(MAX_UI_FILES);
    let mut budget = MAX_UI_DIFF_TOTAL_CHARS;
    let mut diff_truncated = false;
    if let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) {
        for file in files.iter_mut().take(shown) {
            let Some(diff) = file.get("diff").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let length = diff.chars().count();
            if length > budget || length > MAX_UI_DIFF_CHARS {
                let limit = MAX_UI_DIFF_CHARS.min(budget);
                let kept = truncate_chars(&diff, limit);
                file["diff"] = json!(format!("{kept}\n… [diff truncated for the browser]\n"));
                file["diff_truncated"] = json!(true);
                diff_truncated = true;
                budget = budget.saturating_sub(limit);
            } else {
                budget = budget.saturating_sub(length);
            }
            if file.get("diff_truncated").and_then(Value::as_bool) == Some(true) {
                diff_truncated = true;
            }
        }
        files.truncate(shown);
    }
    let unattributed_total = value
        .get("unattributed")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let unattributed_shown = unattributed_total.min(MAX_UI_UNATTRIBUTED);
    if let Some(entries) = value.get_mut("unattributed").and_then(Value::as_array_mut) {
        entries.truncate(unattributed_shown);
    }
    let truncated = total > shown
        || unattributed_total > unattributed_shown
        || diff_truncated
        || value.get("truncated").and_then(Value::as_bool) == Some(true);
    value["truncated"] = json!(truncated);
    value["view"] = json!({
        "files_total": total,
        "files_shown": shown,
        "unattributed_total": unattributed_total,
        "unattributed_shown": unattributed_shown,
        "diff_truncated": diff_truncated,
        "limits": {
            "files": MAX_UI_FILES,
            "unattributed": MAX_UI_UNATTRIBUTED,
            "diff_chars": MAX_UI_DIFF_CHARS,
            "diff_total_chars": MAX_UI_DIFF_TOTAL_CHARS,
        },
    });
    Ok(value)
}

async fn run_changes(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(message) = run_dir(&state.runs_root, &id) {
        return api_error(StatusCode::NOT_FOUND, "run_not_found", message);
    }
    match changes_view(&state.runs_root, &id) {
        Ok(value) => Json(value).into_response(),
        Err(message) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "changes_unreadable",
            message,
        ),
    }
}

/// `GET /api/v1/runs/{id}/subagents` — structured records written by `task` calls. A record still
/// marked `running` in a finished run is reported as `interrupted`: the invocation did not report,
/// and the screen must not show a spinner forever.
fn subagents_view(runs_root: &Path, id: &str) -> Result<Value, String> {
    let dir = run_dir(runs_root, id)?;
    let status = run_status_text(&dir);
    let terminal = status != "running";
    let (mut records, mut errors) =
        crate::subagents::read_records(&dir).map_err(|err| format!("run {id}: {err}"))?;
    let legacy = crate::subagents::has_legacy_transcripts(&dir)?;
    let before_binding = records.len();
    records.retain(|record| record.get("run_id").and_then(Value::as_str) == Some(id));
    if records.len() != before_binding {
        errors.push("a subagent record claimed another run_id; it is not shown here".to_string());
    }
    if records.is_empty() && legacy {
        return Ok(json!({
            "schema": crate::subagents::SUBAGENTS_SCHEMA,
            "run_id": id,
            "state": "unavailable",
            "reason": "this run has only the legacy markdown transcript (D3 or earlier); structured subagent records start with D4",
            "records": [],
            "summary": {},
            "errors": [],
            "truncated": false,
            "legacy_markdown": true,
        }));
    }
    for record in &mut records {
        if record.get("status").and_then(Value::as_str) == Some("running") && terminal {
            record["status"] = json!("interrupted");
            if record.get("error").map(Value::is_null).unwrap_or(true) {
                record["error"] = json!(format!(
                    "the run ended with status {status} before this invocation reported"
                ));
            }
        }
        for field in ["deliverable", "transcript"] {
            if let Some(path) = record.get(field).and_then(Value::as_str)
                && crate::changes::stored_path(path).as_deref() != Some(path)
            {
                record[field] = Value::Null;
                errors.push(format!(
                    "a subagent record carried {field} outside the run directory; the path is hidden"
                ));
            }
        }
    }
    let total = records.len();
    if total > MAX_UI_SUBAGENTS {
        records.truncate(MAX_UI_SUBAGENTS);
        errors.push(format!(
            "more than {MAX_UI_SUBAGENTS} invocations; the list is truncated"
        ));
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut roles: Vec<String> = Vec::new();
    let mut steps = 0u64;
    let mut duration = 0u64;
    for record in &records {
        let record_status = record
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        *counts.entry(record_status).or_default() += 1;
        if let Some(role) = record.get("role").and_then(Value::as_str)
            && !roles.iter().any(|known| known == role)
        {
            roles.push(role.to_string());
        }
        if let Some(step_count) = record.get("step_count").and_then(Value::as_u64) {
            steps += step_count;
        }
        if let Some(millis) = record.get("duration_ms").and_then(Value::as_u64) {
            duration += millis;
        }
    }
    roles.sort();
    let state = if errors.is_empty() {
        if records.is_empty() { "empty" } else { "ok" }
    } else {
        "partial"
    };
    Ok(json!({
        "schema": crate::subagents::SUBAGENTS_SCHEMA,
        "run_id": id,
        "state": state,
        "reason": Value::Null,
        "records": records,
        "summary": {
            "total": total,
            "shown": total.min(MAX_UI_SUBAGENTS),
            "running": counts.get("running").copied().unwrap_or(0),
            "completed": counts.get("completed").copied().unwrap_or(0),
            "failed": counts.get("failed").copied().unwrap_or(0),
            "cancelled": counts.get("cancelled").copied().unwrap_or(0),
            "incomplete": counts.get("incomplete").copied().unwrap_or(0),
            "interrupted": counts.get("interrupted").copied().unwrap_or(0),
            "steps": steps,
            "duration_ms": duration,
            "roles": roles,
        },
        "errors": errors,
        "truncated": total > MAX_UI_SUBAGENTS,
        "legacy_markdown": legacy,
    }))
}

async fn run_subagents(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if let Err(message) = run_dir(&state.runs_root, &id) {
        return api_error(StatusCode::NOT_FOUND, "run_not_found", message);
    }
    match subagents_view(&state.runs_root, &id) {
        Ok(value) => Json(value).into_response(),
        Err(message) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "subagents_unreadable",
            message,
        ),
    }
}

/// Everything the undo surface may write is decided under this guard: while it lives, a new run
/// is refused instead of starting into a tree that is being restored.
struct UndoBusyGuard(Arc<AppState>);

impl Drop for UndoBusyGuard {
    fn drop(&mut self) {
        self.0.undo_in_progress.store(false, Ordering::SeqCst);
    }
}

fn undo_harness_root(state: &AppState) -> PathBuf {
    state.root.join(crate::manifest::HARNESS_DIR)
}

fn undo_busy(state: &AppState) -> crate::undo_api::Busy {
    let active_run_id = state
        .active
        .lock()
        .ok()
        .and_then(|active| active.keys().next().cloned());
    let permission_pending = state
        .permissions
        .lock()
        .map(|permissions| !permissions.is_empty())
        .unwrap_or(false);
    crate::undo_api::Busy {
        active_run_id,
        permission_pending,
        undo_in_progress: state.undo_in_progress.load(Ordering::SeqCst),
    }
}

/// A snapshot id is a filename and a git reference component. Anything else is not looked up.
fn valid_snapshot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
}

/// A preview token is exactly one SHA-256 digest in lowercase hex. Anything else cannot name the
/// state the detail returned, so it is refused before the working tree is read.
fn valid_preview_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// `GET /api/v1/undo` — the list the browser shows. `valid` is a cheap structural check; the
/// detail proves every byte before it says `can_restore`.
async fn list_undo(State(state): State<Arc<AppState>>) -> Response {
    let root = state.root.clone();
    let runs_root = state.runs_root.clone();
    let busy = undo_busy(&state);
    let revision = crate::undo::index_revision(&undo_harness_root(&state));
    let value = crate::undo_api::list_value(&root, &runs_root, &busy, &revision);
    Json(value).into_response()
}

/// `GET /api/v1/undo/{snapshot_id}` — one point, fully verified, with the composition the warning
/// must show before a human confirms.
async fn undo_detail(
    State(state): State<Arc<AppState>>,
    AxumPath(snapshot_id): AxumPath<String>,
) -> Response {
    if !valid_snapshot_id(&snapshot_id) {
        return api_error(
            StatusCode::NOT_FOUND,
            "snapshot_not_found",
            format!("snapshot {snapshot_id:?} does not exist"),
        );
    }
    let harness_root = undo_harness_root(&state);
    let Some(entry) = crate::undo::find(&harness_root, &snapshot_id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "snapshot_not_found",
            format!("snapshot {snapshot_id} is no longer in the list"),
        );
    };
    let busy = undo_busy(&state);
    let revision = crate::undo::index_revision(&harness_root);
    let value =
        crate::undo_api::detail_value(&state.root, &state.runs_root, &busy, &entry, &revision);
    Json(value).into_response()
}

/// `GET /api/v1/runs/{id}/undo` — the snapshot this run started from and what an undo would do.
async fn run_undo(State(state): State<Arc<AppState>>, AxumPath(id): AxumPath<String>) -> Response {
    let Ok(dir) = run_dir(&state.runs_root, &id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "run_not_found",
            format!("run {id} does not exist"),
        );
    };
    let busy = undo_busy(&state);
    let running = state
        .active
        .lock()
        .map(|active| active.contains_key(&id))
        .unwrap_or(false);
    let value = crate::undo_api::run_value(&state.root, &id, &dir, &busy, running);
    Json(value).into_response()
}

#[derive(Debug, Deserialize)]
struct RestoreUndoBody {
    confirm: bool,
    expected_snapshot_id: String,
    expected_storage_id: String,
    expected_index_revision: String,
    expected_preview_token: String,
    #[serde(default)]
    expected_run_id: Option<String>,
}

/// Paths the browser may not write directly: they are the trusted harness and memory. Undo is a
/// rollback, but a rollback into these paths still needs the owner's promotion gate.
fn trusted_restore_path(path: &str) -> bool {
    let path = path.trim_start_matches("./");
    path == "AGENTS.md"
        || path == "LongTermMEMORY.md"
        || path == ".harness"
        || path.starts_with(".harness/")
        || path == "library"
        || path.starts_with("library/")
}

/// `POST /api/v1/undo/{snapshot_id}/restore` — restore exactly the snapshot the client previewed.
///
/// The path names the snapshot; the body repeats its identity, its storage id, the list revision
/// and the preview token. A moved list, a replaced reference, changed working-tree bytes, or a
/// copy whose bytes changed all fail closed before a write.
async fn restore_undo(
    State(state): State<Arc<AppState>>,
    AxumPath(snapshot_id): AxumPath<String>,
    Json(body): Json<RestoreUndoBody>,
) -> Response {
    if !body.confirm {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "confirmation_required",
            "restore requires an explicit confirmation",
        );
    }
    if !valid_preview_token(&body.expected_preview_token) {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "preview_token_required",
            "restore requires the preview token returned with the detail",
        );
    }
    if !valid_snapshot_id(&snapshot_id) {
        return api_error(
            StatusCode::NOT_FOUND,
            "snapshot_not_found",
            format!("snapshot {snapshot_id:?} does not exist"),
        );
    }
    let harness_root = undo_harness_root(&state);
    let Some(entry) = crate::undo::find(&harness_root, &snapshot_id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "snapshot_not_found",
            format!("snapshot {snapshot_id} is no longer in the list"),
        );
    };
    // The browser is not an owner. A rollback may legitimately touch the trusted tree, but that
    // write has to go through the same owner gate as promotion, not through the undo API.
    let preview = match crate::undo::preview(&entry, &state.root) {
        Ok(preview) => preview,
        Err(message) => {
            return api_error(StatusCode::CONFLICT, "undo_failed", message);
        }
    };
    if let Some(file) = preview
        .files
        .iter()
        .find(|file| trusted_restore_path(&file.path))
    {
        return api_error(
            StatusCode::CONFLICT,
            "owner_required",
            format!(
                "restore touches the trusted path `{}`; the WebUI does not write `.harness/`, `AGENTS.md`, `LongTermMEMORY.md` or `library/`. Use the owner promotion/CLI path.",
                file.path
            ),
        );
    }
    let links = crate::undo_api::run_links(&state.runs_root);
    let link = links.get(&snapshot_id).cloned();
    if let Some(expected) = &body.expected_run_id
        && link.as_ref().map(|link| &link.run_id) != Some(expected)
    {
        return api_error(
            StatusCode::CONFLICT,
            "snapshot_changed",
            "the snapshot now belongs to another run",
        );
    }
    if body.expected_snapshot_id != snapshot_id || entry.id != body.expected_storage_id {
        return api_error(
            StatusCode::CONFLICT,
            "snapshot_changed",
            "the snapshot no longer matches what was previewed",
        );
    }
    let revision = crate::undo::index_revision(&harness_root);
    if revision != body.expected_index_revision {
        return api_error(
            StatusCode::CONFLICT,
            "index_changed",
            "the snapshot list changed after the preview; reload it before restoring",
        );
    }

    let creation = match state.creation.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => {
            return api_error(
                StatusCode::CONFLICT,
                "run_active",
                "another run is starting; wait for it and try again",
            );
        }
        Err(std::sync::TryLockError::Poisoned(_)) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "poisoned",
                "the project is in an unknown state; restart the server",
            );
        }
    };
    if state.undo_in_progress.load(Ordering::SeqCst) {
        return api_error(
            StatusCode::CONFLICT,
            "undo_in_progress",
            "another undo is already running",
        );
    }
    // A poisoned registry is an unknown state, not an empty one: restore must fail closed.
    {
        let active = match state.active.lock() {
            Ok(active) => active,
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "poisoned",
                    "the run registry is in an unknown state; restart the server",
                );
            }
        };
        if let Some(run_id) = active.keys().next().cloned() {
            return api_error(
                StatusCode::CONFLICT,
                "run_active",
                format!("run {run_id} is still executing; cancel or wait for it first"),
            );
        }
    }
    {
        let permissions = match state.permissions.lock() {
            Ok(permissions) => permissions,
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "poisoned",
                    "the permission registry is in an unknown state; restart the server",
                );
            }
        };
        if !permissions.is_empty() {
            return api_error(
                StatusCode::CONFLICT,
                "permission_pending",
                "a permission request is waiting for a decision",
            );
        }
    }
    // The first revision check above was optimistic. A run could add a snapshot between that check
    // and this lock, and `forget_from` would then remove a snapshot the human never previewed.
    // Re-read the index now that no run can start; a moved list is refused before any write.
    let revision = crate::undo::index_revision(&harness_root);
    if revision != body.expected_index_revision {
        return api_error(
            StatusCode::CONFLICT,
            "index_changed",
            "the snapshot list changed after the preview; reload it before restoring",
        );
    }
    // Set under the same lock `start_run` uses. From here the tree has one writer: this restore.
    state.undo_in_progress.store(true, Ordering::SeqCst);
    drop(creation);
    let _busy = UndoBusyGuard(Arc::clone(&state));

    let root = state.root.clone();
    let entry_for_task = entry.clone();
    let expected_preview_token = body.expected_preview_token.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        crate::undo::restore_checked(&entry_for_task, &root, &expected_preview_token)
    })
    .await;
    let report = match outcome {
        Ok(Ok(report)) => report,
        Ok(Err(crate::undo::RestoreFailure::Stale(message))) => {
            return api_error(StatusCode::CONFLICT, "preview_stale", message);
        }
        Ok(Err(crate::undo::RestoreFailure::Failed(message))) => {
            return api_error(StatusCode::CONFLICT, "undo_failed", message);
        }
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "undo_failed",
                format!("restore task failed: {err}"),
            );
        }
    };

    let forgotten = crate::undo::forget_from(&harness_root, &entry.label);
    // The revision must describe the list the client will read next, after this point is removed.
    let after_revision = crate::undo::index_revision(&harness_root);
    let record = crate::undo_api::undo_record(
        &entry,
        link.as_ref().map(|link| link.run_id.as_str()),
        &report,
        &after_revision,
        forgotten.is_ok(),
    );
    // The tree is restored at this point. A failed record or a list that still offers the point
    // must be an explicit error, never a success whose evidence is missing.
    let mut failures = Vec::new();
    if let Some(link) = &link {
        match safe_run_dir(&state.runs_root, &link.run_id) {
            Ok(dir) => {
                if let Err(err) = crate::runs::write_json(&dir.join("undo.json"), &record) {
                    failures.push(format!("run record: {err}"));
                }
            }
            Err(err) => failures.push(format!("run record: {err}")),
        }
    }
    if let Err(err) = forgotten {
        failures.push(format!("snapshot list: {err}"));
    }
    if !failures.is_empty() {
        let code = if failures
            .iter()
            .any(|failure| failure.starts_with("snapshot list"))
        {
            "undo_index_not_updated"
        } else {
            "undo_record_failed"
        };
        return api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            code,
            format!(
                "files are restored ({}), but the undo evidence is incomplete: {}",
                report.line(),
                failures.join("; ")
            ),
        );
    }
    Json(json!({
        "schema": crate::undo_api::SCHEMA,
        "status": "restored",
        "snapshot_id": entry.label,
        "storage_id": entry.id,
        "restored": report.restored,
        "removed": report.removed,
        "index_revision": after_revision,
        "undo": record,
    }))
    .into_response()
}

/// The resume token is `Last-Event-ID` when the browser reconnects, and the query parameter on a
/// first connection. Either may be absent; a present but malformed value is an explicit 400, not
/// a silent restart from zero that would replay a stream the client did not ask for.
fn resume_token(headers: &HeaderMap, query: &HashMap<String, String>) -> Result<u64, String> {
    let header = match headers.get("last-event-id") {
        Some(value) => Some(
            value
                .to_str()
                .map_err(|_| "Last-Event-ID is not valid text".to_string())?,
        ),
        None => None,
    };
    let raw = header.or_else(|| query.get("after").map(String::as_str));
    match raw {
        None => Ok(0),
        Some(value) => value.trim().parse::<u64>().map_err(|_| {
            format!("resume token {value:?} is not a non-negative integer sequence number")
        }),
    }
}

/// `GET /api/v1/runs/{id}/events` — replay, then live. Subscribing before the replay read closes
/// the gap: a finished run may lose its sender at any moment, and a reconnect must not miss the
/// terminal event just because it arrived during the request.
async fn run_events(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Ok(dir) = run_dir(&state.runs_root, &id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "run_not_found",
            format!("run {id} does not exist"),
        );
    };
    let sender = state
        .active
        .lock()
        .ok()
        .and_then(|map| map.get(&id).map(|control| control.tx.clone()));
    let receiver = sender.as_ref().map(|sender| sender.subscribe());
    let after = match resume_token(&headers, &query) {
        Ok(after) => after,
        Err(message) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_resume_token", message);
        }
    };
    let stream = event_stream(dir, id, after, receiver);

    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

/// Replay the journal, then follow the live sender.
///
/// The receiver is subscribed before this stream is built, so an event that lands during the
/// replay read is buffered rather than lost. A slow reader can still fall behind the broadcast
/// channel; `Lagged` is not a comment and not a hidden gap: the missing events are re-read from
/// `events.jsonl` after the last confirmed `seq`, in order, and de-duplicated against the live
/// queue by that same `seq`. If the journal cannot be read, the stream says so explicitly and
/// closes, so the browser reconnects with `Last-Event-ID` instead of trusting a false continuity.
#[derive(Debug)]
enum StreamItem {
    Event(RunEvent),
    Error { error: String, last_seq: u64 },
}

fn event_stream(
    dir: PathBuf,
    run_id: String,
    after: u64,
    receiver: Option<broadcast::Receiver<RunEvent>>,
) -> impl futures_util::Stream<Item = Result<SseEvent, std::convert::Infallible>> {
    use futures_util::StreamExt;
    run_event_stream(dir, run_id, after, receiver).map(|item| {
        Ok(match item {
            StreamItem::Event(event) => sse_event(&event),
            StreamItem::Error { error, last_seq } => stream_error_event(&error, last_seq),
        })
    })
}

fn run_event_stream(
    dir: PathBuf,
    run_id: String,
    after: u64,
    receiver: Option<broadcast::Receiver<RunEvent>>,
) -> impl futures_util::Stream<Item = StreamItem> {
    async_stream::stream! {
        let mut last = after;
        match read_events_after(&dir, &run_id, last) {
            Ok(replay) => {
                for event in replay {
                    if event.seq <= last {
                        continue;
                    }
                    last = event.seq;
                    yield StreamItem::Event(event);
                }
            }
            Err(error) => {
                yield StreamItem::Error { error, last_seq: last };
                return;
            }
        }
        let Some(mut receiver) = receiver else {
            return;
        };
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    if event.run_id != run_id {
                        yield StreamItem::Error {
                            error: format!(
                                "journal integrity: live event {} belongs to run {:?}, not {run_id:?}",
                                event.seq, event.run_id
                            ),
                            last_seq: last,
                        };
                        return;
                    }
                    if event.seq <= last {
                        continue;
                    }
                    if event.seq != last + 1 {
                        yield StreamItem::Error {
                            error: format!(
                                "journal integrity: live event seq {} follows {last}",
                                event.seq
                            ),
                            last_seq: last,
                        };
                        return;
                    }
                    last = event.seq;
                    yield StreamItem::Event(event);
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    match read_events_after(&dir, &run_id, last) {
                        Ok(missed) => {
                            for event in missed {
                                if event.seq <= last {
                                    continue;
                                }
                                if event.seq != last + 1 {
                                    yield StreamItem::Error {
                                        error: format!(
                                            "journal integrity: recovered event seq {} follows {last}",
                                            event.seq
                                        ),
                                        last_seq: last,
                                    };
                                    return;
                                }
                                last = event.seq;
                                yield StreamItem::Event(event);
                            }
                        }
                        Err(error) => {
                            eprintln!(
                                "sse: {skipped} event(s) lagged and the journal cannot be re-read: {error}"
                            );
                            yield StreamItem::Error { error, last_seq: last };
                            return;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
}

/// A named, recoverable stream error. It carries no `id:`, so the browser keeps its last
/// confirmed `Last-Event-ID` and retries from the first event that was not delivered.
fn stream_error_event(error: &str, last_seq: u64) -> SseEvent {
    SseEvent::default().event("stream.error").data(
        json!({
            "error": error,
            "recoverable": true,
            "last_seq": last_seq,
        })
        .to_string(),
    )
}

fn sse_event(event: &RunEvent) -> SseEvent {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    SseEvent::default()
        .event(event.kind.clone())
        .id(event.seq.to_string())
        .data(data)
}

#[derive(Debug, Deserialize)]
struct CreateRunBody {
    message: String,
    /// Continue this dialogue. Omitted means a standalone run, as every pre-D6 client sends.
    #[serde(default)]
    session_id: Option<String>,
}

async fn create_run(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateRunBody>,
) -> Response {
    if !state.provider_ready {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "provider_not_configured",
            "no OpenAI-compatible endpoint is configured; set HARNESS_BASE_URL, HARNESS_MODEL and \
             HARNESS_API_KEY (any local value for the offline stub)",
        );
    }
    let message = body.message.trim().to_string();
    if message.is_empty() || message.chars().count() > MAX_MESSAGE_CHARS {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_message",
            format!("message must be 1..={MAX_MESSAGE_CHARS} characters"),
        );
    }
    let session_id = body.session_id.as_ref().map(|id| id.trim().to_string());
    if let Some(id) = &session_id
        && let Err(message) = dialogue::validate_id(id)
    {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_session_id",
            message,
        );
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    if idempotency_key.len() < 8
        || idempotency_key.len() > MAX_IDEMPOTENCY_CHARS
        || !idempotency_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return api_error(
            StatusCode::BAD_REQUEST,
            "idempotency_key_required",
            "Idempotency-Key header is required (8..=128 of [A-Za-z0-9._:-])",
        );
    }

    let result = tokio::task::spawn_blocking({
        let state = Arc::clone(&state);
        let idempotency_key = idempotency_key.clone();
        move || start_run(&state, &message, &idempotency_key, session_id.as_deref())
    })
    .await;
    match result {
        Ok(Ok((run_id, created, status, session_id))) => (
            if created {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            },
            Json(json!({
                "run_id": run_id,
                "session_id": session_id,
                "created": created,
                "status": status,
                "events_url": format!("/api/v1/runs/{run_id}/events"),
            })),
        )
            .into_response(),
        Ok(Err((status, code, message))) => api_error(status, code, message),
        Err(err) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "start_failed",
            format!("run start task failed: {err}"),
        ),
    }
}

type StartError = (StatusCode, &'static str, String);

fn start_run(
    state: &Arc<AppState>,
    message: &str,
    idempotency_key: &str,
    session_id: Option<&str>,
) -> Result<(String, bool, String, Option<String>), StartError> {
    let _creation = state.creation.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "poisoned",
            "creation lock poisoned".to_string(),
        )
    })?;
    if let Some(existing) = state
        .idempotent
        .lock()
        .ok()
        .and_then(|index| index.get(idempotency_key).cloned())
    {
        // A repeat may only name the existing run for the same payload. A different message or a
        // different dialogue under the same key is a client bug, not a request to silently reuse
        // (or replace) the task.
        let dir = run_dir(&state.runs_root, &existing).map_err(|message| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "idempotency_unverifiable",
                format!("cannot verify the stored request for {existing}: {message}"),
            )
        })?;
        let persisted = read_run_file(&dir, "request.json")
            .and_then(|text| serde_json::from_str::<RequestFile>(&text).ok())
            .ok_or_else(|| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "idempotency_unverifiable",
                    format!("cannot verify the stored request for {existing}"),
                )
            })?;
        if persisted.message != redact_secrets(message, &state.secrets)
            || persisted.session_id.as_deref() != session_id
        {
            return Err((
                StatusCode::CONFLICT,
                "idempotency_conflict",
                format!(
                    "Idempotency-Key already belongs to run {existing} with a different message or \
                     dialogue; use a new key for a new task"
                ),
            ));
        }
        // A repeat names the existing run; its status is the run's, not a fresh `running` that
        // would make a completed run look alive again after a reload or a restart.
        let status = run_dir(&state.runs_root, &existing)
            .ok()
            .map(|dir| {
                read_status(&dir)
                    .map(|status| status.status)
                    .unwrap_or_else(|| inferred_status(&dir).0)
            })
            .unwrap_or_else(|| "unknown".to_string());
        return Ok((existing, false, status, persisted.session_id));
    }
    if state.undo_in_progress.load(Ordering::SeqCst) {
        return Err((
            StatusCode::CONFLICT,
            "undo_in_progress",
            "an undo is restoring the project; wait for it before starting a run".to_string(),
        ));
    }

    // A dialogue turn starts from the history that was committed after the previous successful
    // turn. A record that cannot be read is an error, never an empty conversation under an old id.
    let dialogue_seed = match session_id {
        Some(id) => {
            let record = dialogue::read(&state.sessions_root, id).map_err(|error| match error {
                dialogue::ReadError::NotFound => (
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    format!("dialogue {id} does not exist"),
                ),
                dialogue::ReadError::Unreadable(why) => (
                    StatusCode::CONFLICT,
                    "session_state_unreadable",
                    format!(
                        "the saved state of dialogue {id} cannot be read ({why}); refusing to \
                         start from an empty history — repair or remove that dialogue explicitly"
                    ),
                ),
            })?;
            let conversation = Conversation::from_history(record.messages.clone());
            Some((record, conversation))
        }
        None => None,
    };

    // Reserve the dialogue and own that reservation with RAII. Every fallible step before the
    // worker is spawned (the global run limit, a poisoned registry, thread creation) drops this
    // guard and releases the id; only a successfully spawned worker takes ownership and keeps it
    // for the run's whole life, including the case where the id handshake times out.
    let turn_guard = if let Some(id) = session_id {
        // Check and reserve under one lock: two simultaneous requests must not both observe an
        // idle dialogue and then both insert themselves.
        let mut turns = state.session_active.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "poisoned",
                "dialogue guard poisoned".to_string(),
            )
        })?;
        if turns.contains(id) {
            return Err((
                StatusCode::CONFLICT,
                "session_busy",
                format!(
                    "dialogue {id} already has an active turn; wait for it to finish or cancel it"
                ),
            ));
        }
        turns.insert(id.to_string());
        Some(SessionTurnGuard {
            state: Arc::clone(state),
            session_id: id.to_string(),
        })
    } else {
        None
    };

    let active = state.active.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "poisoned",
            "run registry poisoned".to_string(),
        )
    })?;
    if active.len() >= state.max_concurrent_runs {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_runs",
            format!(
                "{} run(s) already active; wait for one to finish or cancel it",
                active.len()
            ),
        ));
    }
    drop(active);

    let (id_tx, id_rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let state_for_thread = Arc::clone(state);
    let message_owned = message.to_string();
    let key_owned = idempotency_key.to_string();
    let session_owned = session_id.map(str::to_string);
    let spawned = std::thread::Builder::new().spawn(move || {
        run_thread(
            state_for_thread,
            message_owned,
            key_owned,
            session_owned,
            dialogue_seed,
            turn_guard,
            id_tx,
        )
    });
    if let Err(err) = spawned {
        // `spawn` consumes the closure; on failure dropping it has already released the guard.
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "run_start_failed",
            format!("cannot start the run thread: {err}"),
        ));
    }

    let run_id = match id_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(id)) => id,
        Ok(Err(message)) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "run_start_failed",
                message,
            ));
        }
        Err(_) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "run_start_timeout",
                "the run did not start within 10 seconds".to_string(),
            ));
        }
    };

    if let Ok(mut index) = state.idempotent.lock() {
        index.insert(idempotency_key.to_string(), run_id.clone());
    }
    Ok((
        run_id,
        true,
        "running".to_string(),
        session_id.map(str::to_string),
    ))
}

/// Releases the in-memory "one active turn per dialogue" reservation on every exit path.
struct SessionTurnGuard {
    state: Arc<AppState>,
    session_id: String,
}

impl Drop for SessionTurnGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.state.session_active.lock() {
            active.remove(&self.session_id);
        }
    }
}

/// The run itself. It owns a fresh [`Session`] so the API never shares a mutable core with another
/// request, and it drops to a plain thread: the harness core is blocking by design, and wrapping
/// it in async would add a second execution model rather than reuse the first.
fn run_thread(
    state: Arc<AppState>,
    message: String,
    idempotency_key: String,
    session_id: Option<String>,
    dialogue_seed: Option<(Dialogue, Conversation)>,
    turn_guard: Option<SessionTurnGuard>,
    id_tx: std::sync::mpsc::Sender<Result<String, String>>,
) {
    // Ownership was transferred by `start_run` only after the thread was created; dropping this
    // at the end of any exit path releases the dialogue reservation.
    let _turn_guard = turn_guard;
    let (mut dialogue, loaded_conversation) = match dialogue_seed {
        Some((record, conversation)) => (Some(record), Some(conversation)),
        None => (None, None),
    };
    let root = state.root.clone();
    let mut session = match Session::open(&root) {
        Ok(session) => session,
        Err(message) => {
            let _ = id_tx.send(Err(format!("cannot open the harness: {message}")));
            return;
        }
    };
    if let Some(conversation) = loaded_conversation {
        session.conversation = conversation;
    }
    let provider = match Provider::from_env(&session.manifest) {
        Ok(provider) => provider,
        Err(message) => {
            let _ = id_tx.send(Err(message));
            return;
        }
    };
    let mut evidence = match Run::start(&root, provider.name(), &session.tree) {
        Ok(run) => run,
        Err(message) => {
            let _ = id_tx.send(Err(format!("cannot create a run directory: {message}")));
            return;
        }
    };
    let run_id = evidence.id.clone();
    let dir = evidence.dir.clone();
    // The execution keeps the original message in memory; every persistent copy is redacted.
    let persisted_message = redact_secrets(&message, &state.secrets);
    if let Err(message) = std::fs::write(
        dir.join("request.json"),
        serde_json::to_string_pretty(&json!({
            "message": persisted_message,
            "idempotency_key": idempotency_key,
            "created_at": iso_now(),
            "model": provider.name(),
            "api_version": API_VERSION,
            "session_id": session_id,
        }))
        .unwrap_or_default(),
    ) {
        let _ = id_tx.send(Err(format!("request.json: {message}")));
        return;
    }

    let (tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
    let cancel = Arc::new(AtomicBool::new(false));
    let control = Arc::new(RunControl {
        cancel: Arc::clone(&cancel),
        tx: tx.clone(),
    });
    if let Ok(mut map) = state.active.lock() {
        map.insert(run_id.clone(), Arc::clone(&control));
    }
    let _ = write_status(
        &dir,
        &StatusFile {
            status: "running".to_string(),
            updated_at: iso_now(),
            ..StatusFile::default()
        },
    );
    let sink = Arc::new(EventSink {
        dir: dir.clone(),
        run_id: run_id.clone(),
        seq: AtomicU64::new(0),
        tx: tx.clone(),
        secrets: state.secrets.clone(),
        journal_error: Mutex::new(None),
        cancel: Arc::clone(&cancel),
    });
    // D4 evidence lives beside the journal: the baseline is captured before the first tool step,
    // and one shared tracker collects writes from the run and from every nested subagent.
    let change_evidence = crate::changes::Evidence::tracked(state.secrets.clone());
    if let Err(err) = crate::changes::begin(&change_evidence, &root, &run_id, &dir) {
        let _ = sink.emit(
            "run.note",
            json!({"text": format!("changes: baseline is unavailable: {err}")}),
        );
    }
    if let Err(err) = sink.emit("run.started", json!({"message": message})) {
        let _ = write_status(
            &dir,
            &StatusFile {
                status: "failed".to_string(),
                updated_at: iso_now(),
                error: Some(err.clone()),
                ..StatusFile::default()
            },
        );
        if let Ok(mut map) = state.active.lock() {
            map.remove(&run_id);
        }
        let _ = id_tx.send(Err(format!("run journal: {err}")));
        return;
    }
    let _ = id_tx.send(Ok(run_id.clone()));

    // D5: the point this turn starts from. It is taken before the first tool step and recorded
    // beside the journal; a failure does not block the turn, it makes the UI say "no snapshot".
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    match crate::undo::take(&root, &harness_root, &persisted_message) {
        Ok(snapshot) => {
            if let Err(err) = evidence.record_undo_snapshot(&snapshot, &iso_now()) {
                let _ = sink.emit(
                    "run.note",
                    json!({"text": format!("undo: snapshot is not linked: {err}")}),
                );
            }
        }
        Err(err) => {
            let _ = sink.emit(
                "run.note",
                json!({"text": format!("undo: snapshot is unavailable: {err}")}),
            );
        }
    }

    if let Err(message) = evidence.begin_turn(&persisted_message) {
        eprintln!("evidence {run_id}: {message}");
    }
    let selection = session.route_local(&message).unwrap_or_default();
    if let Ok(selection_line) = serde_json::to_string(&json!({"skills": selection.names()})) {
        let _ = evidence.routed(&selection_line);
    }
    let loaded = session.load_skills(&selection.names());
    let context = session.context(&loaded);

    // D3: an `Ask` verdict waits for one human decision on this run's journaled request. The
    // timeout, cancellation, a lost browser and a restart all resolve it as a denial.
    let mut approver = WebApprover {
        permissions: Arc::clone(&state.permissions),
        run_id: run_id.clone(),
        sink: Arc::clone(&sink),
        cancel: Arc::clone(&cancel),
        timeout: state.permission_timeout,
        issued: 0,
    };
    let mut agent = Agent {
        model: &provider,
        permissions: &session.permissions,
        grants: Default::default(),
        approver: &mut approver,
        context: ToolContext {
            evidence_dir: Some(dir.clone()),
            cancel: Some(Arc::clone(&cancel)),
            confine: true,
            blocked_env: state.blocked_env.clone(),
            evidence: change_evidence.clone(),
            ..ToolContext::new(root.clone())
        },
        max_steps: state.max_steps,
        cancel: Some(&cancel),
        depth: 0,
        max_depth: 1,
        allowed_tools: None,
        // The persisted history can grow across turns; the same manifest budget the CLI uses
        // decides when the middle is folded. A project without a budget keeps the full talk.
        context_policy: session.manifest.context_policy(),
        editable: None,
        tree: session.tree.clone(),
    };

    let mut outcome = agent.run_in(&mut session.conversation, &context, &message, |event| {
        sink.agent_event(event)
    });
    // An event that could not be journaled is not retractable: the sequence number is already
    // consumed and a later live frame would open a gap. Stop the run instead and report it as
    // failed, so the transport never claims a continuity the journal does not have.
    if let Some(err) = sink.take_journal_error() {
        outcome = Err(format!("the run journal stopped accepting events: {err}"));
    }
    // A request only lives while its run does. Anything still pending is now unanswerable, and the
    // endpoint must answer 409 instead of pretending a finished run can still approve a tool.
    if let Ok(mut map) = state.permissions.lock() {
        map.retain(|_, pending| pending.run_id != run_id);
    }

    // Close the change record before the terminal status: a client that sees the run finish and
    // immediately reads `/changes` must get the final scan, not the last live snapshot.
    crate::changes::finalize(&change_evidence);
    let cancelled = cancel.load(Ordering::SeqCst);
    // The terminal event is announced only after `status.json` is durably replaced. A client that
    // closes the stream on that event and immediately re-reads the detail must see the same
    // terminal status and the same final_text/error, not the `running` it started from.
    let (mut status, mut error, mut final_text, hit_cap, mut terminal) = match outcome {
        Ok(outcome) => {
            let hit_cap = outcome.hit_cap;
            if cancelled || outcome.interrupted {
                if outcome.interrupted {
                    let _ = evidence.interrupted();
                }
                (
                    "cancelled".to_string(),
                    None,
                    Some(outcome.final_text.clone()),
                    hit_cap,
                    Some((
                        "run.cancelled",
                        json!({"final_text": outcome.final_text, "steps": outcome.steps.len()}),
                    )),
                )
            } else {
                let _ = evidence.end_turn(&sink.redact_text(&outcome.final_text));
                for step in &outcome.steps {
                    let _ = evidence.step(&sink.redact_step(step));
                }
                let answers: Vec<String> = outcome
                    .answers
                    .iter()
                    .map(|answer| sink.redact_text(answer))
                    .collect();
                let _ = evidence.answers(&answers);
                (
                    "completed".to_string(),
                    None,
                    Some(outcome.final_text.clone()),
                    hit_cap,
                    Some((
                        "run.completed",
                        json!({
                            "final_text": outcome.final_text,
                            "steps": outcome.steps.len(),
                            "hit_cap": hit_cap,
                        }),
                    )),
                )
            }
        }
        Err(message) => {
            let _ = evidence.failed(&sink.redact_text(&message));
            (
                "failed".to_string(),
                Some(message.clone()),
                None,
                false,
                Some(("run.failed", json!({"error": message}))),
            )
        }
    };
    // D6: a completed turn becomes the history the next turn starts from. It is committed before
    // the terminal status, so a run that reports success is always resumable; a failed commit makes
    // the run fail instead of leaving a completed answer the dialogue silently forgot.
    if status == "completed"
        && let Some(record) = dialogue.as_mut()
    {
        let messages: Vec<crate::provider::Message> = session
            .conversation
            .history()
            .into_iter()
            .map(|message| crate::provider::Message {
                role: message.role,
                content: sink.redact_text(&message.content),
            })
            .collect();
        record.turns += 1;
        record.updated_at = iso_now();
        record.last_run_id = Some(run_id.clone());
        record.messages = messages;
        if let Err(why) = dialogue::write(&state.sessions_root, record) {
            let why = format!(
                "the dialogue state could not be committed ({why}); this turn is not part of the \
                 history"
            );
            status = "failed".to_string();
            error = Some(why.clone());
            final_text = None;
            terminal = Some(("run.failed", json!({"error": why})));
        }
    }
    // `status.json` is read by the detail endpoint, so it follows the same rule as the journal:
    // keep the diagnostic meaning, never the configured credential value.
    let error = error.map(|text| sink.redact_text(&text));
    let final_text = final_text.map(|text| sink.redact_text(&text));
    let status_result = write_status(
        &dir,
        &StatusFile {
            status: status.clone(),
            updated_at: iso_now(),
            error,
            final_text,
            hit_cap,
        },
    );
    match status_result {
        Ok(()) => {
            if let Some((kind, payload)) = terminal
                && let Err(err) = sink.emit(kind, payload)
            {
                // `status.json` is terminal, so a detail read is truthful; without the journal
                // entry there is no event to replay, and inventing one in memory would be a lie
                // after a restart.
                eprintln!("serve {run_id}: terminal event not journaled: {err}");
            }
        }
        Err(err) => {
            eprintln!("serve {run_id}: terminal status not committed: {err}");
        }
    }
    if let Ok(mut map) = state.active.lock() {
        map.remove(&run_id);
    }
    if status == "completed" {
        maybe_auto_promote(Arc::clone(&state), Arc::clone(&sink));
    }
    drop(sink);
    drop(control);
    drop(tx);
}

/// After one successfully completed task, Full Auto may promote one already frozen and verified
/// candidate — the newest one that is not accepted yet. It runs in this process: the owner password
/// was verified when Full Auto was switched on, and every promotion re-reads the frozen bundle and
/// the policy. No live owner session and no running daemon are required; Manual never gets here.
fn maybe_auto_promote(state: Arc<AppState>, sink: Arc<EventSink>) {
    let status = crate::full_auto::status(&state.root);
    if status.mode != crate::policy::Mode::FullAuto
        || !status.configured
        || status.state == "paused"
    {
        return;
    }
    let Some(run_id) = latest_candidate(&state.root) else {
        return;
    };
    let root = state.root.clone();
    let outcome = std::thread::spawn(move || crate::full_auto::promote(&root, &run_id, None))
        .join()
        .ok()
        .and_then(|outcome| outcome.ok());
    if let Some(outcome) = outcome {
        let _ = sink.emit(
            "run.note",
            serde_json::json!({
                "text": format!("Full Auto: {} ({})", outcome.line, outcome.code),
            }),
        );
    }
}

/// The newest review that is promotable and not already accepted. `promotion::list` re-reads each
/// bundle and skips damaged ones, so this never promotes a candidate the manual review could not see.
fn latest_candidate(root: &std::path::Path) -> Option<String> {
    let candidates = crate::promotion::list(root).ok()?;
    candidates
        .into_iter()
        .find(|candidate| candidate.acceptance.status != "accepted" && candidate.acceptable)
        .map(|candidate| candidate.run)
}

#[derive(Debug)]
struct EventSink {
    dir: PathBuf,
    run_id: String,
    seq: AtomicU64,
    tx: broadcast::Sender<RunEvent>,
    /// Known credential values; the journal and the live frame carry the redacted copy.
    secrets: Vec<String>,
    /// First append failure. Once set, the run is failed and the agent is cancelled.
    journal_error: Mutex<Option<String>>,
    cancel: Arc<AtomicBool>,
}

impl EventSink {
    /// The transport journal is the durable record of a run. Append failure is not silence: the
    /// caller must treat the event as unconfirmed instead of showing a success the next reload
    /// cannot reproduce. The return value is checked by the run loop.
    fn emit(&self, kind: &str, payload: Value) -> Result<(), String> {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let event = RunEvent {
            id: seq,
            run_id: self.run_id.clone(),
            kind: kind.to_string(),
            seq,
            ts: iso_now(),
            payload: self.redact_value(&payload),
        };
        let line = match serde_json::to_string(&event) {
            Ok(line) => line,
            Err(err) => {
                return Err(self.record_failure(format!("event {seq} cannot be serialised: {err}")));
            }
        };
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("events.jsonl"))
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(err) = written {
            return Err(self.record_failure(format!("event {seq} cannot be journaled: {err}")));
        }
        // The journal is the source of truth; only a committed event is announced live.
        let _ = self.tx.send(event);
        Ok(())
    }

    /// Keep the first journal failure and stop the agent. The sequence must not advance past an
    /// event the journal did not accept: that is exactly the silent gap this guard prevents.
    fn record_failure(&self, error: String) -> String {
        self.cancel.store(true, Ordering::SeqCst);
        let mut slot = match self.journal_error.lock() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        slot.get_or_insert(error).clone()
    }

    fn take_journal_error(&self) -> Option<String> {
        match self.journal_error.lock() {
            Ok(mut slot) => slot.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }

    fn redact_text(&self, text: &str) -> String {
        redact_secrets(text, &self.secrets)
    }

    fn redact_value(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact_text(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.redact_value(item)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), self.redact_value(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn redact_step(&self, step: &crate::agent::Step) -> crate::agent::Step {
        let mut step = step.clone();
        step.summary = self.redact_text(&step.summary);
        step.output = self.redact_text(&step.output);
        step.full_output = self.redact_text(&step.full_output);
        step.arguments = self.redact_value(&step.arguments);
        step
    }

    fn agent_event(&self, event: &Event) {
        match event {
            Event::Step(step) => {
                let tool = step
                    .summary
                    .split_whitespace()
                    .next()
                    .unwrap_or("tool")
                    .to_string();
                let mut output = step.output.clone();
                if output.chars().count() > MAX_EVENT_OUTPUT_CHARS {
                    output = output.chars().take(MAX_EVENT_OUTPUT_CHARS).collect();
                    output.push_str("\n… [truncated in the SSE payload]");
                }
                let _ = self.emit(
                    "tool.completed",
                    json!({
                        "tool": tool,
                        "summary": step.summary,
                        "verdict": verdict_name(step.verdict),
                        "ran": step.ran,
                        "output": output,
                        "arguments": step.arguments,
                    }),
                );
                // The artifact is authoritative; this event only tells the screen to re-read it.
                // It carries no diff, so a dropped or replayed frame can never invent one.
                let refresh = match tool.as_str() {
                    "write" | "edit" | "bash" => Some("changes.updated"),
                    "task" => Some("subagent.updated"),
                    _ => None,
                };
                if let Some(kind) = refresh {
                    let _ = self.emit(
                        kind,
                        json!({"run_id": self.run_id, "tool": tool, "ran": step.ran}),
                    );
                }
            }
            Event::Delta(text) => {
                if !text.is_empty() {
                    let _ = self.emit("assistant.delta", json!({"text": text}));
                }
            }
            Event::Note(text) => {
                let _ = self.emit("run.note", json!({"text": text}));
            }
            Event::Compacted {
                dropped,
                digest_tokens,
                summarised,
                trimmed,
            } => {
                let _ = self.emit(
                    "run.note",
                    json!({
                        "text": if *dropped == 0 {
                            format!("context trimmed: {trimmed} characters")
                        } else {
                            format!("context compacted: {dropped} messages, {digest_tokens} tokens")
                        },
                        "compacted": {
                            "dropped": dropped,
                            "digest_tokens": digest_tokens,
                            "summarised": summarised,
                            "trimmed": trimmed,
                        }
                    }),
                );
            }
        }
    }
}

fn verdict_name(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Allow => "allow",
        Verdict::Deny => "deny",
        Verdict::Ask => "ask",
    }
}

async fn cancel_run(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<String>,
    body: axum::body::Body,
) -> Response {
    // The flag is set first: a slow body must not delay the cancellation itself.
    let response = cancel_run_now(&state, &id);
    discard_body(body).await;
    response
}

fn cancel_run_now(state: &AppState, id: &str) -> Response {
    let Ok(dir) = run_dir(&state.runs_root, id) else {
        return api_error(
            StatusCode::NOT_FOUND,
            "run_not_found",
            format!("run {id} does not exist"),
        );
    };
    let control = state
        .active
        .lock()
        .ok()
        .and_then(|map| map.get(id).cloned());
    match control {
        Some(control) => {
            control.cancel.store(true, Ordering::SeqCst);
            (
                StatusCode::ACCEPTED,
                Json(json!({"run_id": id, "status": "cancelling"})),
            )
                .into_response()
        }
        None => {
            let status = read_status(&dir)
                .map(|status| status.status)
                .unwrap_or_else(|| inferred_status(&dir).0);
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": {
                        "code": "run_not_active",
                        "message": format!("run {id} is {status}, not running"),
                    },
                    "run_id": id,
                    "status": status,
                })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct ResolvePermissionBody {
    decision: String,
}

/// `POST /api/v1/runs/{run_id}/permissions/{request_id}/resolve` — one decision for one exact
/// pending call. The body names a decision and nothing else: the tool, arguments and run come from
/// the server-side pending record, so a client cannot approve a different action under this id.
///
/// `200 resolved` means the decision is already committed to the journal, not merely queued: the
/// append happens under the decision lock before the run is woken. Cancellation and the deadline
/// outrank an allow, so a late `allow_once` gets `409 permission_stale` (with `reason` `cancelled`
/// or `expired`) and no execution; an opposite decision on an already resolved request is
/// `409 permission_conflict`. A journal failure answers `500 permission_journal_failed`, leaves the
/// decision uncommitted and fails the run closed.
async fn resolve_permission(
    State(state): State<Arc<AppState>>,
    AxumPath((run_id, request_id)): AxumPath<(String, String)>,
    Json(body): Json<ResolvePermissionBody>,
) -> Response {
    let Some(decision) = PermissionDecision::parse(body.decision.trim()) else {
        return api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_decision",
            "decision must be \"allow_once\" or \"deny\"",
        );
    };
    if validate_run_id(&run_id).is_err() || !valid_request_id(&request_id) {
        return api_error(
            StatusCode::CONFLICT,
            "permission_stale",
            "the request is not pending for this run (it may have expired, been cancelled, or never existed)",
        );
    }
    let outcome = match resolve_pending(&state.permissions, &run_id, &request_id, decision) {
        Ok(outcome) => outcome,
        Err(err) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "permission_journal_failed",
                format!(
                    "the decision was not journaled, so it will not run; the run fails closed: {err}"
                ),
            );
        }
    };
    match outcome {
        PermissionOutcome::Resolved => (
            StatusCode::OK,
            Json(json!({
                "run_id": run_id,
                "request_id": request_id,
                "decision": decision.as_str(),
                "status": "resolved",
                // The 200 is truthful only because the journal append happened before the state
                // change; a client never has to wait for SSE to learn the decision is durable.
                "journal_committed": true,
            })),
        )
            .into_response(),
        // A retry of the same answer is idempotent: it reports what happened and does not execute
        // anything a second time, because the run already woke on the first transition.
        PermissionOutcome::AlreadyResolved => (
            StatusCode::OK,
            Json(json!({
                "run_id": run_id,
                "request_id": request_id,
                "decision": decision.as_str(),
                "status": "already_resolved",
                "journal_committed": true,
            })),
        )
            .into_response(),
        PermissionOutcome::Conflict => api_error(
            StatusCode::CONFLICT,
            "permission_conflict",
            "this request was already resolved with the other decision",
        ),
        // Expiry, cancellation and an unknown id all stay `permission_stale`, but the response
        // keeps `reason` distinct so the UI can say which one happened instead of guessing.
        PermissionOutcome::Stale(reason) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": {
                    "code": "permission_stale",
                    "message": reason.message(),
                },
                "run_id": run_id,
                "request_id": request_id,
                "reason": reason.as_str(),
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A root this test created, removed only on drop. `create_dir` is atomic, so a parallel test
    /// with the same label gets a different path instead of deleting a neighbour's data.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Scratch {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let attempt = NEXT.fetch_add(1, Ordering::SeqCst);
                let path = std::env::temp_dir().join(format!(
                    "harness-server-{label}-{}-{attempt}",
                    std::process::id()
                ));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Scratch(path),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("create {}: {err}", path.display()),
                }
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn trusted_restore_paths_are_not_written_by_the_web_ui() {
        for path in [
            ".harness/systemprompt.md",
            ".harness",
            "./.harness/permissions.yaml",
            "AGENTS.md",
            "LongTermMEMORY.md",
            "library/harness/trees/x/systemprompt.md",
        ] {
            assert!(trusted_restore_path(path), "{path}");
        }
        for path in [
            "known.txt",
            "src/main.rs",
            "docs/notes.md",
            "libraryish.txt",
        ] {
            assert!(!trusted_restore_path(path), "{path}");
        }
    }

    fn journal_event(seq: u64) -> RunEvent {
        RunEvent {
            id: seq,
            run_id: "run".to_string(),
            kind: "run.note".to_string(),
            seq,
            ts: "2026-01-01T00:00:00Z".to_string(),
            payload: json!({"text": seq.to_string()}),
        }
    }

    fn append_journal(dir: &Path, events: &[RunEvent]) {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))
            .expect("open journal");
        for event in events {
            writeln!(file, "{}", serde_json::to_string(event).unwrap()).expect("append event");
        }
    }

    /// One pending request over a scratch journal, with the same wiring `run_thread` builds.
    fn permission_fixture(
        label: &str,
        timeout: Duration,
    ) -> (
        Scratch,
        Arc<AtomicBool>,
        Arc<EventSink>,
        Arc<PendingPermission>,
    ) {
        let scratch = Scratch::new(label);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, _rx) = broadcast::channel(64);
        let sink = Arc::new(EventSink {
            dir: scratch.0.clone(),
            run_id: "run".to_string(),
            seq: AtomicU64::new(0),
            tx,
            secrets: Vec::new(),
            journal_error: Mutex::new(None),
            cancel: Arc::clone(&cancel),
        });
        let pending = Arc::new(PendingPermission {
            run_id: "run".to_string(),
            request_id: "perm_0123456789abcdef0123456789abcdef".to_string(),
            tool: "bash".to_string(),
            summary: "bash: printf approved >> permission-proof.txt".to_string(),
            preview: "printf approved >> permission-proof.txt".to_string(),
            preview_truncated: false,
            arguments: json!({"command": "printf approved >> permission-proof.txt"}),
            deadline: Instant::now() + timeout,
            deadline_iso: iso_now(),
            cancel: Arc::clone(&cancel),
            sink: Arc::clone(&sink),
            state: Mutex::new(PermissionResolution::Pending),
            decided: Condvar::new(),
        });
        (scratch, cancel, sink, pending)
    }

    fn permission_registry(
        pending: &Arc<PendingPermission>,
    ) -> Mutex<HashMap<String, Arc<PendingPermission>>> {
        let mut map = HashMap::new();
        map.insert(pending.request_id.clone(), Arc::clone(pending));
        Mutex::new(map)
    }

    fn permission_approver(
        pending: &Arc<PendingPermission>,
        cancel: Arc<AtomicBool>,
        sink: Arc<EventSink>,
    ) -> WebApprover {
        WebApprover {
            permissions: Arc::new(permission_registry(pending)),
            run_id: "run".to_string(),
            sink,
            cancel,
            timeout: Duration::from_secs(120),
            issued: 1,
        }
    }

    fn journal_events(dir: &Path) -> Vec<Value> {
        std::fs::read_to_string(dir.join("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("journal line JSON"))
            .collect()
    }

    fn journals_dir(scratch: &Scratch) -> &Path {
        &scratch.0
    }

    #[test]
    fn preview_is_flagged_when_the_exact_argument_does_not_fit() {
        let long = "x".repeat(MAX_PERMISSION_PREVIEW_CHARS + 1);
        let (preview, truncated) = permission_preview("bash", &json!({"command": long}));
        assert!(truncated, "a cut preview must say so");
        assert!(preview.ends_with("[truncated]"));
        assert_eq!(
            preview
                .chars()
                .take(MAX_PERMISSION_PREVIEW_CHARS)
                .collect::<String>(),
            "x".repeat(MAX_PERMISSION_PREVIEW_CHARS)
        );
        assert_ne!(preview, long);

        let (exact, truncated) = permission_preview("bash", &json!({"command": "echo ok"}));
        assert!(!truncated);
        assert_eq!(exact, "echo ok");
    }

    #[test]
    fn expired_deadline_rejects_allow_and_journals_nothing() {
        let (scratch, _cancel, _sink, pending) = permission_fixture("perm-expired", Duration::ZERO);
        let registry = permission_registry(&pending);
        let outcome = resolve_pending(
            &registry,
            "run",
            &pending.request_id,
            PermissionDecision::AllowOnce,
        )
        .expect("journal");
        assert_eq!(outcome, PermissionOutcome::Stale(StaleReason::Expired));
        assert!(
            matches!(
                *pending.state.lock().unwrap(),
                PermissionResolution::Pending
            ),
            "an expired request stays unresolved until the run thread claims it"
        );
        assert!(
            journal_events(journals_dir(&scratch)).is_empty(),
            "a stale allow must never reach the journal"
        );
    }

    #[test]
    fn cancelled_run_rejects_allow_and_journals_nothing() {
        let (scratch, cancel, _sink, pending) =
            permission_fixture("perm-cancelled", Duration::from_secs(60));
        cancel.store(true, Ordering::SeqCst);
        let registry = permission_registry(&pending);
        let outcome = resolve_pending(
            &registry,
            "run",
            &pending.request_id,
            PermissionDecision::AllowOnce,
        )
        .expect("journal");
        assert_eq!(outcome, PermissionOutcome::Stale(StaleReason::Cancelled));
        assert!(matches!(
            *pending.state.lock().unwrap(),
            PermissionResolution::Pending
        ));
        assert!(journal_events(journals_dir(&scratch)).is_empty());
    }

    #[test]
    fn repeated_decision_is_idempotent_and_opposite_is_a_conflict() {
        let (scratch, _cancel, _sink, pending) =
            permission_fixture("perm-repeat", Duration::from_secs(60));
        let registry = permission_registry(&pending);
        assert_eq!(
            resolve_pending(
                &registry,
                "run",
                &pending.request_id,
                PermissionDecision::Deny
            ),
            Ok(PermissionOutcome::Resolved)
        );
        // A retry of the same answer reports the committed decision and does not re-execute it.
        assert_eq!(
            resolve_pending(
                &registry,
                "run",
                &pending.request_id,
                PermissionDecision::Deny
            ),
            Ok(PermissionOutcome::AlreadyResolved)
        );
        assert_eq!(
            resolve_pending(
                &registry,
                "run",
                &pending.request_id,
                PermissionDecision::AllowOnce
            ),
            Ok(PermissionOutcome::Conflict)
        );
        let events = journal_events(journals_dir(&scratch));
        let resolved: Vec<&Value> = events
            .iter()
            .filter(|event| event["type"] == "permission.resolved")
            .collect();
        assert_eq!(resolved.len(), 1, "one request writes one resolution");
        assert_eq!(resolved[0]["payload"]["decision"], "deny");
        assert!(matches!(
            *pending.state.lock().unwrap(),
            PermissionResolution::Resolved {
                decision: PermissionDecision::Deny
            }
        ));
    }

    #[test]
    fn allow_is_in_the_journal_before_it_is_published() {
        let (scratch, _cancel, _sink, pending) =
            permission_fixture("perm-commit", Duration::from_secs(60));
        let registry = permission_registry(&pending);
        assert_eq!(
            resolve_pending(
                &registry,
                "run",
                &pending.request_id,
                PermissionDecision::AllowOnce
            ),
            Ok(PermissionOutcome::Resolved)
        );
        let events = journal_events(journals_dir(&scratch));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "permission.resolved");
        assert_eq!(events[0]["payload"]["decision"], "allow_once");
        assert_eq!(events[0]["payload"]["reason"], "user_allow_once");
        assert!(matches!(
            *pending.state.lock().unwrap(),
            PermissionResolution::Resolved {
                decision: PermissionDecision::AllowOnce
            }
        ));
    }

    #[test]
    fn cancel_after_commit_before_execution_suppresses_the_allow() {
        let (scratch, cancel, sink, pending) =
            permission_fixture("perm-suppress", Duration::from_secs(60));
        let registry = permission_registry(&pending);
        assert_eq!(
            resolve_pending(
                &registry,
                "run",
                &pending.request_id,
                PermissionDecision::AllowOnce
            ),
            Ok(PermissionOutcome::Resolved)
        );
        // The resolve answered 200 and the journal holds the allow; now the run is cancelled
        // before the woken thread calls the tool.
        cancel.store(true, Ordering::SeqCst);
        let approver = permission_approver(&pending, Arc::clone(&cancel), sink);
        assert_eq!(
            approver.gate(&pending, PermissionDecision::AllowOnce),
            Answer::Skip,
            "a committed allow must not outlive the run"
        );
        let kinds: Vec<String> = journal_events(journals_dir(&scratch))
            .iter()
            .map(|event| event["type"].as_str().expect("kind").to_string())
            .collect();
        assert_eq!(
            kinds,
            vec!["permission.resolved", "permission.suppressed"],
            "the journal records the allow and its suppression, never a silent execution"
        );
    }

    #[test]
    fn timeout_claims_a_denial_and_never_executes() {
        let (scratch, cancel, sink, pending) = permission_fixture("perm-timeout", Duration::ZERO);
        let approver = permission_approver(&pending, Arc::clone(&cancel), sink);
        assert_eq!(approver.claim(&pending, "timeout"), Answer::Skip);
        let events = journal_events(journals_dir(&scratch));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "permission.resolved");
        assert_eq!(events[0]["payload"]["decision"], "deny");
        assert_eq!(events[0]["payload"]["reason"], "timeout");
        assert!(matches!(
            *pending.state.lock().unwrap(),
            PermissionResolution::Resolved {
                decision: PermissionDecision::Deny
            }
        ));
    }

    #[test]
    fn resolve_and_cancel_race_stays_fail_closed() {
        use std::sync::Barrier;

        // Both sides start on one barrier so the interleaving varies without sleeping. Whichever
        // side wins, an allow that commits may not execute and a cancellation may not lose to it.
        for _ in 0..25 {
            let (scratch, cancel, sink, pending) =
                permission_fixture("perm-race", Duration::from_secs(60));
            let registry = Arc::new(permission_registry(&pending));
            let barrier = Arc::new(Barrier::new(2));

            let canceller = {
                let cancel = Arc::clone(&cancel);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    cancel.store(true, Ordering::SeqCst);
                })
            };
            let resolver = {
                let registry = Arc::clone(&registry);
                let barrier = Arc::clone(&barrier);
                let request_id = pending.request_id.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    resolve_pending(&registry, "run", &request_id, PermissionDecision::AllowOnce)
                })
            };
            canceller.join().expect("canceller");
            let outcome = resolver.join().expect("resolver");
            let approver = permission_approver(&pending, Arc::clone(&cancel), sink);

            match outcome {
                Ok(PermissionOutcome::Resolved) => {
                    // The allow won the lock before the cancel. The final gate still refuses it.
                    assert!(cancel.load(Ordering::SeqCst));
                    assert_eq!(
                        approver.gate(&pending, PermissionDecision::AllowOnce),
                        Answer::Skip
                    );
                }
                Ok(PermissionOutcome::Stale(StaleReason::Cancelled)) => {
                    assert!(
                        journal_events(journals_dir(&scratch))
                            .iter()
                            .all(|event| event["type"] != "permission.resolved"),
                        "a stale allow must not be journaled"
                    );
                    assert_eq!(approver.claim(&pending, "cancelled"), Answer::Skip);
                }
                other => panic!("unexpected outcome {other:?}"),
            }
        }
    }

    #[test]
    fn a_journal_failure_leaves_the_request_pending_and_unexecutable() {
        let (scratch, cancel, sink, pending) =
            permission_fixture("perm-journal-fail", Duration::from_secs(60));
        let registry = permission_registry(&pending);
        // A directory where the journal file belongs makes every append fail.
        std::fs::create_dir(scratch.0.join("events.jsonl")).expect("block journal");
        let outcome = resolve_pending(
            &registry,
            "run",
            &pending.request_id,
            PermissionDecision::AllowOnce,
        );
        assert!(outcome.is_err(), "an unjournaled allow is not a resolution");
        assert!(
            cancel.load(Ordering::SeqCst),
            "journal failure cancels the run"
        );
        assert!(
            matches!(
                *pending.state.lock().unwrap(),
                PermissionResolution::Pending
            ),
            "a failed append must not publish the allow"
        );
        let approver = permission_approver(&pending, Arc::clone(&cancel), sink);
        assert_eq!(approver.claim(&pending, "cancelled"), Answer::Skip);
        assert!(
            matches!(
                *pending.state.lock().unwrap(),
                PermissionResolution::Pending
            ),
            "the run fails closed, not into a visible allow"
        );
    }

    #[tokio::test]
    async fn a_lagged_subscriber_recovers_every_event_in_order_once() {
        use futures_util::StreamExt;

        let scratch = Scratch::new("lag");
        let dir = scratch.0.clone();
        let (tx, rx) = broadcast::channel(1_024);
        let first = journal_event(1);
        append_journal(&dir, std::slice::from_ref(&first));
        let _ = tx.send(first);

        let mut stream = Box::pin(run_event_stream(
            dir.clone(),
            "run".to_string(),
            0,
            Some(rx),
        ));
        match stream.next().await {
            Some(StreamItem::Event(event)) => assert_eq!(event.seq, 1),
            other => panic!("expected the first event, got {other:?}"),
        }

        // More than the 1024-slot transport channel: the subscriber is not polled while the
        // journal and sender advance, so its next receive is `Lagged`. Recovery has to come from
        // the journal, in order, exactly once.
        let burst: Vec<RunEvent> = (2..=2_500).map(journal_event).collect();
        append_journal(&dir, &burst);
        for event in &burst {
            let _ = tx.send(event.clone());
        }
        drop(tx);

        let mut seen = vec![1u64];
        while let Some(item) = stream.next().await {
            match item {
                StreamItem::Event(event) => seen.push(event.seq),
                StreamItem::Error { error, last_seq } => {
                    panic!("unexpected stream error after {last_seq}: {error}")
                }
            }
        }
        assert_eq!(seen, (1..=2_500).collect::<Vec<_>>());
        let journal: Vec<u64> = read_events(&dir).iter().map(|event| event.seq).collect();
        assert_eq!(seen, journal, "the recovered stream must match the journal");
    }

    #[tokio::test]
    async fn a_damaged_journal_is_a_recoverable_error_not_silence() {
        use futures_util::StreamExt;

        let scratch = Scratch::new("damaged");
        let dir = scratch.0.clone();
        std::fs::write(dir.join("events.jsonl"), "{\"id\":1,\"seq\":1\n")
            .expect("write damaged journal");
        let mut stream = Box::pin(run_event_stream(dir, "run".to_string(), 0, None));
        match stream.next().await {
            Some(StreamItem::Error { error, last_seq }) => {
                assert!(error.contains("events.jsonl line 1"), "{error}");
                assert_eq!(last_seq, 0);
            }
            other => panic!("expected a recoverable stream error, got {other:?}"),
        }
        assert!(stream.next().await.is_none());
    }

    fn write_journal(dir: &Path, events: &[RunEvent]) {
        let mut text = String::new();
        for event in events {
            text.push_str(&serde_json::to_string(event).unwrap());
            text.push('\n');
        }
        std::fs::write(dir.join("events.jsonl"), text).expect("write journal");
    }

    #[test]
    fn a_journal_with_holes_duplicates_or_a_foreign_run_is_rejected() {
        let scratch = Scratch::new("integrity");
        let dir = scratch.0.clone();

        write_journal(&dir, &[journal_event(1), journal_event(3)]);
        let gap = read_events_after(&dir, "run", 0).expect_err("a gap is not a replay");
        assert!(gap.contains("journal integrity"), "{gap}");

        write_journal(&dir, &[journal_event(1), journal_event(1)]);
        let duplicate = read_events_after(&dir, "run", 0).expect_err("a duplicate is not a replay");
        assert!(duplicate.contains("journal integrity"), "{duplicate}");

        write_journal(&dir, &[journal_event(2), journal_event(1)]);
        let reordered = read_events_after(&dir, "run", 0).expect_err("order matters");
        assert!(reordered.contains("journal integrity"), "{reordered}");

        let mut foreign = journal_event(1);
        foreign.run_id = "other".to_string();
        write_journal(&dir, &[foreign]);
        let wrong_run = read_events_after(&dir, "run", 0).expect_err("run ids must match");
        assert!(wrong_run.contains("belongs to run"), "{wrong_run}");

        // A valid journal still honours the resume position.
        write_journal(&dir, &[journal_event(1), journal_event(2)]);
        let all = read_events_after(&dir, "run", 0).expect("valid journal");
        assert_eq!(
            all.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        let rest = read_events_after(&dir, "run", 1).expect("valid resume");
        assert_eq!(
            rest.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![2]
        );
        let beyond = read_events_after(&dir, "run", 3).expect_err("resume beyond the journal");
        assert!(beyond.contains("beyond the journal"), "{beyond}");
    }

    #[tokio::test]
    async fn a_journal_gap_is_a_stream_error_without_a_partial_replay() {
        use futures_util::StreamExt;

        let scratch = Scratch::new("gap");
        let dir = scratch.0.clone();
        write_journal(&dir, &[journal_event(1), journal_event(3)]);
        let mut stream = Box::pin(run_event_stream(dir, "run".to_string(), 0, None));
        match stream.next().await {
            Some(StreamItem::Error { error, last_seq }) => {
                assert!(error.contains("journal integrity"), "{error}");
                assert_eq!(last_seq, 0);
            }
            other => panic!("expected an integrity error, got {other:?}"),
        }
        assert!(
            stream.next().await.is_none(),
            "a gap must not be papered over with events 1 or 3"
        );
    }

    #[test]
    fn a_missing_runs_root_is_created_once_and_must_be_a_directory() {
        let scratch = Scratch::new("runs-root");
        let root = scratch.0.canonicalize().expect("canonical root");
        let runs = prepare_runs_root(&root).expect("first start creates runs/");
        assert_eq!(runs, root.join(RUNS_DIR));

        // A regular file where the directory belongs is refused, not removed.
        std::fs::remove_dir(&runs).expect("remove scratch runs");
        std::fs::write(root.join(RUNS_DIR), "not a directory").expect("write file");
        let err = prepare_runs_root(&root).expect_err("a file must be refused");
        assert!(err.contains("not a directory"), "{err}");
        assert!(
            root.join(RUNS_DIR).is_file(),
            "the user's file is left alone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_runs_root_is_refused_and_nothing_outside_changes() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("runs-root-link");
        let root = scratch.0.canonicalize().expect("canonical root");
        let outside = scratch.0.join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::write(outside.join("marker"), "keep").expect("marker");
        symlink(&outside, root.join(RUNS_DIR)).expect("link runs root");

        let err = prepare_runs_root(&root).expect_err("a symlinked runs root must be refused");
        assert!(err.contains("symlink") || err.contains("reparse"), "{err}");
        assert_eq!(
            std::fs::read_to_string(outside.join("marker")).expect("marker survives"),
            "keep"
        );
        assert!(!outside.join(SERVE_LOCK_FILE).exists());
        assert_eq!(
            std::fs::read_dir(&outside)
                .expect("outside entries")
                .count(),
            1,
            "nothing may be created outside the project"
        );
        assert!(root.join(RUNS_DIR).is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_run_is_not_listed_read_or_modified() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("links");
        let runs_root = scratch.0.join("runs");
        std::fs::create_dir_all(&runs_root).expect("runs root");
        let outside = scratch.0.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(
            outside.join("request.json"),
            r#"{"message":"outside","idempotency_key":"outside-key","created_at":"2026-01-01T00:00:00Z"}"#,
        )
        .expect("outside request");
        std::fs::write(
            outside.join("status.json"),
            r#"{"status":"running","updated_at":"2026-01-01T00:00:00Z"}"#,
        )
        .expect("outside status");

        // A symlinked directory must not become a run.
        symlink(&outside, runs_root.join("linked")).expect("link dir");
        assert!(safe_run_dir(&runs_root, "linked").is_err());
        assert!(run_dir(&runs_root, "linked").is_err());
        assert!(list_run_summaries(&runs_root).is_empty());
        assert!(load_idempotency_index(&runs_root).is_empty());

        // A regular run whose files are symlinks must not read the target either.
        let valid = runs_root.join("valid");
        std::fs::create_dir_all(&valid).expect("valid run");
        std::fs::write(
            valid.join("request.json"),
            r#"{"message":"valid","idempotency_key":"valid-key","created_at":"2026-01-01T00:00:00Z"}"#,
        )
        .expect("valid request");
        symlink(outside.join("status.json"), valid.join("status.json")).expect("link status");
        assert!(read_status(&valid).is_none());
        assert!(read_events(&valid).is_empty());
        let listed = list_run_summaries(&runs_root);
        assert_eq!(listed.len(), 1, "only the regular directory is a run");
        assert_eq!(listed[0]["run_id"], "valid");
        assert_eq!(listed[0]["status"], "unknown");

        let idempotent = load_idempotency_index(&runs_root);
        assert_eq!(
            idempotent.get("valid-key").map(String::as_str),
            Some("valid")
        );
        assert!(!idempotent.contains_key("outside-key"));

        // Startup recovery must not rewrite a `running` status it cannot own.
        close_orphaned_runs(&runs_root);
        let outside_status: Value =
            serde_json::from_str(&std::fs::read_to_string(outside.join("status.json")).unwrap())
                .expect("outside status JSON");
        assert_eq!(outside_status["status"], "running");
    }
}
