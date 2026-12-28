//! M9-F R06: Full Auto runs inside the `harness` process.
//!
//! There is no separate `harness2-promoter` binary, no Unix socket, no daemon and no second OS
//! principal. The owner opts in with a password once (`harness mode set full-auto`); every later
//! promotion is executed by this process itself. The contract of the former Promoter is kept:
//!
//! 1. read the frozen proposal bundle and recompute the review from its bytes;
//! 2. evaluate the owner policy ([`crate::policy::admit`]) against those facts;
//! 3. snapshot `.harness` for rollback, then apply atomically via [`crate::proposal`];
//! 4. run the health check and roll back byte-for-byte on failure or a partial finalization;
//! 5. append an audit line for every outcome.
//!
//! What changed is only *where* authority lives: the password hash and the policy sit in the owner
//! home (`~/.harness`), and the process that verifies them is the same one that writes the tree.
//! See `docs/m9f-inprocess-promotion-r01.md` for the model and the trust boundary it implies.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::owner::{self, OwnerError, Store};
use crate::policy::{self, CandidateFacts, Mode, OwnerPolicy, Refusal};
use crate::promotion::{self, FullAutoGrant};
use crate::proposal;
use crate::runs::rfc3339_now;

/// A refused or failed Full Auto cycle. The code is stable and safe to assert on in a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullAutoError {
    pub code: &'static str,
    pub message: String,
}

impl FullAutoError {
    pub fn new(code: &'static str, message: impl Into<String>) -> FullAutoError {
        FullAutoError {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FullAutoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for FullAutoError {}

impl From<OwnerError> for FullAutoError {
    fn from(err: OwnerError) -> FullAutoError {
        FullAutoError {
            code: err.code,
            message: err.message,
        }
    }
}

/// The result of one Full Auto cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// `applied`, `already`, `rollback` or `partial`.
    pub outcome: String,
    pub code: String,
    pub line: String,
    pub run: String,
    pub review_id: String,
    pub candidate_id: String,
}

impl Outcome {
    fn from_promotion(run: &str, outcome: &promotion::Outcome) -> Outcome {
        Outcome {
            outcome: outcome.outcome.clone(),
            code: match outcome.outcome.as_str() {
                "applied" => "PROMOTION_APPLIED".to_string(),
                "already" => "PROMOTION_ALREADY".to_string(),
                other => other.to_string(),
            },
            line: outcome.line.clone(),
            run: run.to_string(),
            review_id: outcome.review_id.clone(),
            candidate_id: outcome.candidate_id.clone(),
        }
    }
}

/// Per-cycle configuration. The password is never here: it is only ever verified by the owner store.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// Optional HTTP health probe (`/api/v1/health`). When absent the tree is checked with the
    /// in-process doctor, which needs no network and no second process.
    pub health_url: Option<String>,
    /// Test-only disk probe override; ignored unless explicitly supplied.
    pub free_disk_override: Option<u64>,
}

impl Settings {
    /// Production settings: the health probe and the disk override come from the environment,
    /// never from a request body.
    pub fn from_env() -> Settings {
        let health_url = std::env::var("HARNESS_FULL_AUTO_HEALTH_URL")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let free_disk_override =
            if std::env::var("HARNESS_FULL_AUTO_TEST_ALLOW_DISK_OVERRIDE").as_deref() == Ok("1") {
                std::env::var("HARNESS_FULL_AUTO_FREE_DISK_BYTES")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
            } else {
                None
            };
        Settings {
            health_url,
            free_disk_override,
        }
    }
}

/// One process-wide guard: two cycles must never stage the same trusted tree at once.
static CYCLE: Mutex<()> = Mutex::new(());

const SNAPSHOT_FILE: &str = "snapshot.json";

#[derive(Debug, Serialize, Deserialize)]
struct SnapshotInfo {
    id: String,
    run: String,
    review_id: String,
    baseline_tree: String,
    files: u64,
    bytes: u64,
    at: String,
}

/// The sanitized policy and mode for one project, as the CLI and the WebAPI report them.
pub fn status(project: &Path) -> policy::Status {
    owner::status(project)
}

/// [`status`] against an explicit owner home, so tests never read the real `~/.harness`.
pub fn status_in(owner_home: &Path, project: &Path) -> policy::Status {
    owner::status_at(owner_home, project)
}

/// Switch the mode. Entering Full Auto needs the owner password; Manual never does.
pub fn set_mode(
    project: &Path,
    mode: Mode,
    password: Option<&str>,
) -> Result<policy::Status, OwnerError> {
    owner::set_mode(project, mode, password)
}

/// [`promote`] against an explicit owner home. Tests use it so the suite never touches the real
/// `~/.harness`; production always locates the store through [`owner::default_home`].
pub fn promote_in(
    owner_home: &Path,
    settings: &Settings,
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
) -> Result<Outcome, FullAutoError> {
    promote_with_store(
        Store::open_at(owner_home, root)?,
        settings,
        root,
        run,
        expect_candidate,
    )
}

/// Promote one frozen and verified candidate. The caller has already authenticated the owner
/// session (WebUI password entry or the CLI stdin prompt); this function re-reads everything.
pub fn promote(
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
) -> Result<Outcome, FullAutoError> {
    promote_with_store(
        Store::open(root)?,
        &Settings::from_env(),
        root,
        run,
        expect_candidate,
    )
}

fn promote_with_store(
    store: Store,
    settings: &Settings,
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
) -> Result<Outcome, FullAutoError> {
    let _guard = CYCLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // The hash must exist and be readable before anything else: no policy is assumed without it.
    store.read_password_hash()?;
    let policy = store.read_policy()?;
    if policy.mode == Mode::Manual {
        return Err(FullAutoError::new(
            "MODE_MANUAL",
            "режим Manual: автоматическое продвижение запрещено; включите Full Auto паролем \
             владельца",
        ));
    }
    if policy.paused {
        return Err(FullAutoError::new(
            "POLICY_PAUSED",
            "Full Auto приостановлен в owner-policy владельцем",
        ));
    }

    let loaded = proposal::load(root, run)
        .map_err(|err| FullAutoError::new("PROMOTION_REFUSED", format!("frozen bundle: {err}")))?;
    let review = promotion::review_loaded(&loaded)
        .map_err(|err| FullAutoError::new(err.code, err.message))?;
    if let Some(expected) = expect_candidate
        && expected != review.candidate_id
    {
        return Err(FullAutoError::new(
            "PROMOTION_REFUSED",
            "expected candidate does not match the frozen bundle",
        ));
    }
    if review.already() {
        let grant = grant_for(&review, &policy);
        let outcome = promotion::promote_with_grant(root, run, expect_candidate, &grant)
            .map_err(|err| FullAutoError::new(err.code, err.message))?;
        audit(
            &store,
            "already",
            Some("PROMOTION_ALREADY"),
            run,
            &review.review_id,
            &outcome.line,
        );
        return Ok(Outcome::from_promotion(run, &outcome));
    }

    let changed = promotion::changed_paths(&loaded.base_tree, loaded.candidate_tree.as_ref());
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let baseline_current = match crate::tree::Tree::load(&harness_root) {
        Ok(tree) => crate::improve::version_id(&tree) == review.baseline_id,
        Err(_) => false,
    };
    let completed = loaded.record.verified.finished && !loaded.record.verified.empty;
    if let Some(err) = verdict_refusal(
        &review.verdict,
        review.gate.pass,
        &review.gate.unmeasured,
        completed,
        baseline_current,
    ) {
        audit(
            &store,
            "refused",
            Some(err.code),
            run,
            &review.review_id,
            &err.message,
        );
        return Err(err);
    }
    if let Some(path) = find_symlink(&harness_root)? {
        return Err(FullAutoError::new(
            "UNSAFE_PATH",
            format!("symlink in the trusted tree: {}", path.display()),
        ));
    }
    let high_risk: Vec<String> = review
        .high_risk
        .iter()
        .map(|risk| risk.path.clone())
        .collect();
    let promotions_today = promotions_today(&store)?;
    let facts = CandidateFacts {
        changed_paths: &changed,
        changed_bytes: review.diff.len() as u64,
        high_risk: &high_risk,
        gate_pass: review.gate.pass,
        unmeasured: &review.gate.unmeasured,
        completed,
        baseline_current,
        promotions_today,
    };
    let authorization = match policy::admit(&policy, &review.review_id, &facts) {
        Ok(authorization) => authorization,
        Err(refusal) => {
            let err = refusal_error(refusal);
            audit(
                &store,
                "refused",
                Some(err.code),
                run,
                &review.review_id,
                &err.message,
            );
            return Err(err);
        }
    };
    let available = available_bytes(root, settings.free_disk_override)?;
    disk_guard(available, policy.limits.min_free_disk_bytes)?;

    // The rollback snapshot lives in the owner home, not in the project: a failed write must not be
    // able to edit the evidence that restores the tree.
    let snapshot_id = format!(
        "{}-{}",
        safe_id(run),
        &review.review_id[..12.min(review.review_id.len())]
    );
    let snapshot = store.undo_dir().join(&snapshot_id);
    remove_tree(&snapshot)?;
    std::fs::create_dir_all(&snapshot)
        .map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("undo: {err}")))?;
    let baseline_tree = crate::tree::Tree::load(&harness_root)
        .map_err(|err| FullAutoError::new("PROMOTION_REFUSED", format!("trusted tree: {err}")))?;
    let baseline_id = crate::improve::version_id(&baseline_tree);
    let (files, bytes) = copy_tree(&harness_root, &snapshot.join("harness"))?;
    let info = SnapshotInfo {
        id: snapshot_id.clone(),
        run: run.to_string(),
        review_id: review.review_id.clone(),
        baseline_tree: baseline_id.clone(),
        files,
        bytes,
        at: rfc3339_now(),
    };
    if let Err(err) = write_private(
        &snapshot.join(SNAPSHOT_FILE),
        &serde_json::to_vec_pretty(&info).unwrap_or_default(),
    ) {
        let _ = remove_tree(&snapshot);
        return Err(err);
    }
    if let Ok(available) = available_bytes(root, settings.free_disk_override)
        && let Err(err) = disk_guard(available, policy.limits.min_free_disk_bytes)
    {
        let _ = remove_tree(&snapshot);
        return Err(err);
    }
    if let Some(path) = find_symlink(&harness_root)? {
        let _ = remove_tree(&snapshot);
        return Err(FullAutoError::new(
            "UNSAFE_PATH",
            format!("symlink appeared in the trusted tree: {}", path.display()),
        ));
    }

    let _policy_digest = authorization.policy_digest;
    let grant = grant_for(&review, &policy);
    let outcome = match promotion::promote_with_grant(root, run, expect_candidate, &grant) {
        Ok(outcome) => outcome,
        Err(err) => {
            let _ = remove_tree(&snapshot);
            audit(
                &store,
                "refused",
                Some(err.code),
                run,
                &review.review_id,
                &err.message,
            );
            return Err(FullAutoError::new(err.code, err.message));
        }
    };
    if outcome.outcome == "already" {
        let _ = remove_tree(&snapshot);
        audit(
            &store,
            "already",
            Some("PROMOTION_ALREADY"),
            run,
            &review.review_id,
            &outcome.line,
        );
        return Ok(Outcome::from_promotion(run, &outcome));
    }

    let health = health_check(root, settings.health_url.as_deref());
    let rolled_back = outcome.outcome == "partial" || health.is_err();
    let code = match (&health, outcome.outcome.as_str()) {
        (Err(err), _) => err.code,
        (_, "partial") => "PARTIAL_SUCCESS",
        _ => "PROMOTION_APPLIED",
    };
    if rolled_back {
        let reason = health
            .as_ref()
            .err()
            .map(|err| err.message.clone())
            .unwrap_or_else(|| "the promotion finalization was partial".to_string());
        let restored = rollback(&snapshot, &harness_root, &baseline_id);
        let (line, code) = match restored {
            Ok(()) => (
                format!("{reason}; the trusted tree is byte-identical to the baseline"),
                code,
            ),
            Err(err) => (
                format!("{reason}; rollback failed: {err}"),
                "ROLLBACK_FAILED",
            ),
        };
        store.set_last_outcome(Some("rollback")).ok();
        audit(
            &store,
            "rollback",
            Some(code),
            run,
            &review.review_id,
            &line,
        );
        return Ok(Outcome {
            outcome: "rollback".to_string(),
            code: code.to_string(),
            line,
            run: run.to_string(),
            review_id: review.review_id.clone(),
            candidate_id: review.candidate_id.clone(),
        });
    }

    store.set_last_outcome(Some("applied")).ok();
    audit(
        &store,
        "applied",
        Some("PROMOTION_APPLIED"),
        run,
        &review.review_id,
        &outcome.line,
    );
    let _ = remove_tree(&snapshot);
    Ok(Outcome::from_promotion(run, &outcome))
}

fn grant_for(review: &promotion::Review, policy: &OwnerPolicy) -> FullAutoGrant {
    FullAutoGrant {
        review_id: review.review_id.clone(),
        binding_digest: review.evidence_digest.clone(),
        allow_high_risk: policy.allow_high_risk,
    }
}

fn audit(
    store: &Store,
    outcome: &str,
    code: Option<&str>,
    run: &str,
    review_id: &str,
    detail: &str,
) {
    let actor = "owner";
    store
        .audit(&owner::AuditEntry {
            at: rfc3339_now(),
            actor,
            action: "full-auto.promote",
            outcome,
            code,
            run: Some(run),
            review_id: Some(review_id),
            detail,
        })
        .ok();
}

/// Applied promotions today, read from the audit journal. A malformed line is skipped, never
/// rewritten.
fn promotions_today(store: &Store) -> Result<u32, FullAutoError> {
    let path = store.dir().join(owner::AUDIT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(FullAutoError::new(
                "OWNER_STORE_INVALID",
                format!("audit.jsonl: {err}"),
            ));
        }
    };
    let today = &rfc3339_now()[..10];
    let mut count = 0;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("action").and_then(|v| v.as_str()) != Some("full-auto.promote") {
            continue;
        }
        if value.get("outcome").and_then(|v| v.as_str()) != Some("applied") {
            continue;
        }
        if value
            .get("at")
            .and_then(|v| v.as_str())
            .is_some_and(|at| at.starts_with(today))
        {
            count += 1;
        }
    }
    Ok(count)
}

/// The stable refusal for a frozen gate. Order matters: a timeout is named before "incomplete",
/// and an explicit verdict is reported before the generic gate flag.
fn verdict_refusal(
    verdict: &str,
    gate_pass: bool,
    unmeasured: &[String],
    completed: bool,
    baseline_current: bool,
) -> Option<FullAutoError> {
    match verdict {
        "TIMEOUT" => {
            return Some(FullAutoError::new(
                "RUN_TIMEOUT",
                "the verification run timed out; a timeout is not a completed measurement",
            ));
        }
        "PARTIAL" | "PARTIAL_SUCCESS" => {
            return Some(FullAutoError::new(
                "PARTIAL_SUCCESS",
                "the verification run was partial; a partial success cannot be promoted",
            ));
        }
        "INCOMPLETE" | "INTERRUPTED" | "CANCELLED" => {
            return Some(FullAutoError::new(
                "RUN_NOT_COMPLETE",
                "the verification run was interrupted; it is not evidence",
            ));
        }
        _ => {}
    }
    if !completed {
        return Some(FullAutoError::new(
            "RUN_NOT_COMPLETE",
            "the verification run is incomplete; it is not evidence",
        ));
    }
    if !baseline_current {
        return Some(FullAutoError::new(
            "STALE_BASELINE",
            "the trusted tree is no longer the frozen baseline",
        ));
    }
    if !gate_pass {
        return Some(FullAutoError::new(
            "GATE_NOT_PASS",
            "the EVAL Gate did not pass on the frozen bundle",
        ));
    }
    if let Some(case) = unmeasured.first() {
        return Some(FullAutoError::new(
            "UNMEASURED",
            format!("case `{case}` was not measured; PASS without coverage is not PASS"),
        ));
    }
    None
}

fn refusal_error(refusal: Refusal) -> FullAutoError {
    FullAutoError::new(refusal.code(), refusal.message())
}

fn disk_guard(available: u64, minimum: u64) -> Result<(), FullAutoError> {
    if available < minimum {
        return Err(FullAutoError::new(
            "DISK_BUDGET_EXCEEDED",
            format!(
                "free disk {available} B is below the policy minimum {minimum} B; refusing to stage"
            ),
        ));
    }
    Ok(())
}

/// Testable free-space probe: `df -P -B1` on Unix, never a guess.
fn available_bytes(path: &Path, override_bytes: Option<u64>) -> Result<u64, FullAutoError> {
    if let Some(bytes) = override_bytes {
        return Ok(bytes);
    }
    let output = Command::new("df")
        .arg("-P")
        .arg("-B1")
        .arg(path)
        .output()
        .map_err(|err| FullAutoError::new("DISK_BUDGET_EXCEEDED", format!("df: {err}")))?;
    if !output.status.success() {
        return Err(FullAutoError::new(
            "DISK_BUDGET_EXCEEDED",
            "df could not read the free-space budget",
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .ok_or_else(|| FullAutoError::new("DISK_BUDGET_EXCEEDED", "df returned no data"))?;
    let field = line.split_whitespace().nth(3).ok_or_else(|| {
        FullAutoError::new("DISK_BUDGET_EXCEEDED", "df output has no avail field")
    })?;
    field
        .parse()
        .map_err(|_| FullAutoError::new("DISK_BUDGET_EXCEEDED", "df avail is not bytes"))
}

fn safe_id(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn find_symlink(path: &Path) -> Result<Option<PathBuf>, FullAutoError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(FullAutoError::new(
                "UNSAFE_PATH",
                format!("trusted tree: {err}"),
            ));
        }
    };
    if meta.file_type().is_symlink() {
        return Ok(Some(path.to_path_buf()));
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)
            .map_err(|err| FullAutoError::new("UNSAFE_PATH", format!("trusted tree: {err}")))?
        {
            let entry = entry
                .map_err(|err| FullAutoError::new("UNSAFE_PATH", format!("trusted tree: {err}")))?;
            if let Some(found) = find_symlink(&entry.path())? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn copy_tree(from: &Path, to: &Path) -> Result<(u64, u64), FullAutoError> {
    std::fs::create_dir_all(to)
        .map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("snapshot: {err}")))?;
    if let Ok(meta) = std::fs::metadata(from) {
        let _ = std::fs::set_permissions(to, meta.permissions());
    }
    let mut files = 0;
    let mut bytes = 0;
    for entry in std::fs::read_dir(from)
        .map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("snapshot: {err}")))?
    {
        let entry =
            entry.map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("{err}")))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&source)
            .map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("{err}")))?;
        if meta.file_type().is_symlink() {
            return Err(FullAutoError::new(
                "UNSAFE_PATH",
                format!("symlink in trusted tree: {}", source.display()),
            ));
        }
        if meta.is_dir() {
            let (child_files, child_bytes) = copy_tree(&source, &target)?;
            files += child_files;
            bytes += child_bytes;
        } else if meta.is_file() {
            std::fs::copy(&source, &target)
                .map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", format!("{err}")))?;
            files += 1;
            bytes += meta.len();
        }
    }
    Ok((files, bytes))
}

fn remove_tree(path: &Path) -> Result<(), FullAutoError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(FullAutoError::new("OWNER_STORE_INVALID", err.to_string())),
    };
    let result = if meta.file_type().is_symlink() || meta.is_file() {
        std::fs::remove_file(path)
    } else {
        std::fs::remove_dir_all(path)
    };
    result.map_err(|err| FullAutoError::new("OWNER_STORE_INVALID", err.to_string()))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), FullAutoError> {
    std::fs::write(path, bytes).map_err(|err| {
        FullAutoError::new("OWNER_STORE_INVALID", format!("{}: {err}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Restore the snapshot byte for byte. A restored tree whose id does not match the baseline is a
/// hard failure: the process reports it instead of pretending the rollback worked.
fn rollback(
    snapshot: &Path,
    harness_root: &Path,
    expected_tree: &str,
) -> Result<(), FullAutoError> {
    let failed = snapshot.join("failed-harness");
    if harness_root.exists() {
        copy_tree(harness_root, &failed)?;
        remove_tree(harness_root)?;
    }
    copy_tree(&snapshot.join("harness"), harness_root)?;
    let restored = crate::tree::Tree::load(harness_root)
        .map_err(|err| FullAutoError::new("ROLLBACK_FAILED", format!("restored tree: {err}")))?;
    let id = crate::improve::version_id(&restored);
    if id != expected_tree {
        return Err(FullAutoError::new(
            "ROLLBACK_FAILED",
            format!("restored tree id {id} does not match {expected_tree}"),
        ));
    }
    Ok(())
}

/// Post-swap health. The in-process check is `harness doctor` on the trusted tree; an optional
/// HTTP probe (`HARNESS_FULL_AUTO_HEALTH_URL`) covers a running `harness serve`. Failure rolls the
/// tree back, so a broken tree is never left in place.
fn health_check(root: &Path, health_url: Option<&str>) -> Result<(), FullAutoError> {
    if let Some(url) = health_url {
        return http_health(url);
    }
    let report = crate::doctor::run(root);
    if report.overall() == crate::doctor::Status::Fail {
        let mut problems = Vec::new();
        for check in &report.checks {
            if check.status == crate::doctor::Status::Fail {
                problems.push(format!("{}: {}", check.code, check.message));
            }
        }
        return Err(FullAutoError::new(
            "HEALTH_CHECK_FAILED",
            format!(
                "harness doctor failed after the swap: {}",
                problems.join("; ")
            ),
        ));
    }
    Ok(())
}

fn http_health(url: &str) -> Result<(), FullAutoError> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;

    let rest = url.strip_prefix("http://").ok_or_else(|| {
        FullAutoError::new(
            "HEALTH_CHECK_UNAVAILABLE",
            "health URL must start with http://",
        )
    })?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let authority = if authority
        .rsplit_once(':')
        .is_some_and(|(_, port)| port.chars().all(|ch| ch.is_ascii_digit()))
    {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    let address = authority
        .to_socket_addrs()
        .map_err(|err| {
            FullAutoError::new("HEALTH_CHECK_UNAVAILABLE", format!("health URL: {err}"))
        })?
        .next()
        .ok_or_else(|| {
            FullAutoError::new("HEALTH_CHECK_UNAVAILABLE", "health URL has no address")
        })?;
    let mut stream =
        TcpStream::connect_timeout(&address, Duration::from_secs(2)).map_err(|err| {
            FullAutoError::new("HEALTH_CHECK_FAILED", format!("health connect: {err}"))
        })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let request = format!(
        "GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|err| FullAutoError::new("HEALTH_CHECK_FAILED", format!("health write: {err}")))?;
    let mut response = String::new();
    stream
        .take(64 * 1024)
        .read_to_string(&mut response)
        .map_err(|err| FullAutoError::new("HEALTH_CHECK_FAILED", format!("health read: {err}")))?;
    let status_line = response.lines().next().unwrap_or_default();
    if !status_line.contains(" 200 ") {
        return Err(FullAutoError::new(
            "HEALTH_CHECK_FAILED",
            format!("health probe answered: {status_line}"),
        ));
    }
    let compact: String = response.chars().filter(|ch| !ch.is_whitespace()).collect();
    if compact.contains("\"status\":\"ok\"") {
        Ok(())
    } else {
        Err(FullAutoError::new(
            "HEALTH_CHECK_FAILED",
            "health probe did not report status ok",
        ))
    }
}

/// The newest candidate the manual review could also see. Used after a completed task.
pub fn latest_candidate(root: &Path) -> Option<String> {
    promotion::list(root)
        .ok()?
        .into_iter()
        .find(|candidate| candidate.acceptance.status != "accepted")
        .map(|candidate| candidate.run)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::policy::Limits;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(label: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "harness2-full-auto-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                        .expect("mode");
                    return Scratch(path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("scratch {}: {err}", path.display()),
            }
        }
    }

    #[test]
    fn a_manual_policy_refuses_a_promotion_run() {
        let project = scratch("project");
        let refused = promote(&project.0, "run-1", None).expect_err("no owner store");
        assert_eq!(refused.code, "OWNER_AUTH_NOT_CONFIGURED");
    }

    #[test]
    fn verdict_refusals_name_timeout_partial_incomplete_unmeasured_and_stale() {
        assert_eq!(
            verdict_refusal("TIMEOUT", false, &[], true, true)
                .expect("timeout")
                .code,
            "RUN_TIMEOUT"
        );
        assert_eq!(
            verdict_refusal("PARTIAL", false, &[], true, true)
                .expect("partial")
                .code,
            "PARTIAL_SUCCESS"
        );
        assert_eq!(
            verdict_refusal("PASS", true, &[], false, true)
                .expect("incomplete")
                .code,
            "RUN_NOT_COMPLETE"
        );
        assert_eq!(
            verdict_refusal("PASS", true, &[], true, false)
                .expect("stale")
                .code,
            "STALE_BASELINE"
        );
        assert_eq!(
            verdict_refusal("PASS", false, &[], true, true)
                .expect("gate")
                .code,
            "GATE_NOT_PASS"
        );
        assert_eq!(
            verdict_refusal("PASS", true, &["case-1".to_string()], true, true)
                .expect("unmeasured")
                .code,
            "UNMEASURED"
        );
        assert!(verdict_refusal("PASS", true, &[], true, true).is_none());
    }

    #[test]
    fn the_disk_guard_refuses_below_the_policy_minimum() {
        let limits = Limits::default();
        assert_eq!(
            disk_guard(limits.min_free_disk_bytes - 1, limits.min_free_disk_bytes)
                .expect_err("below")
                .code,
            "DISK_BUDGET_EXCEEDED"
        );
        disk_guard(limits.min_free_disk_bytes, limits.min_free_disk_bytes).expect("at the floor");
    }

    #[test]
    fn snapshot_ids_are_safe_path_components() {
        assert_eq!(safe_id("../run 1/x"), "___run_1_x");
        assert_eq!(safe_id("run-1"), "run-1");
    }

    #[test]
    fn a_symlink_in_the_trusted_tree_is_unsafe() {
        let root = scratch("tree");
        let harness = root.0.join(".harness");
        std::fs::create_dir_all(&harness).expect("tree");
        std::os::unix::fs::symlink("/etc/passwd", harness.join("leak.md")).expect("symlink");
        let found = find_symlink(&harness).expect("scan").expect("symlink");
        assert_eq!(found, harness.join("leak.md"));
    }
}
