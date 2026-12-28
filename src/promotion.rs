//! One owner-approved promotion boundary for the trusted tree.
//!
//! Everything that writes `.harness/` — the CLI, the HTTP API and the WebUI — goes through
//! [`promote`]. The checked-in proposal bundle is the input; a review binds the exact candidate,
//! baseline, frozen inputs, gate recomputation, evidence and diff under one SHA-256. An approval
//! consent is keyed by that digest and is single-use. There is no second "allow" function.
//!
//! Two owner acts reach this module. Manual per-candidate promotion needs the owner password read
//! from stdin on every write: it is verified in this process against the Argon2id hash in
//! `~/.harness`, and the review is recomputed before and after the check so the approval binds
//! exactly the tree the password was entered for. Full Auto is the other act: the same password
//! is verified once, and [`crate::full_auto`] mints the grant for one promotion cycle. The
//! frozen-bundle checks below are unchanged for both paths.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::experiment::sha256_hex;
use crate::improve::version_id;
use crate::owner;
use crate::proposal::{self, Accepted, Loaded, Proposal};
use crate::runs::{RUNS_DIR, rfc3339_now};
use crate::tree::Tree;

pub const PROMOTION_DIR: &str = "promotion";
const CONSENTS_DIR: &str = "consents";
const SESSIONS_DIR: &str = "sessions";
const AUDIT_FILE: &str = "audit.jsonl";
const SCHEMA_VERSION: u32 = 1;
/// How long a WebUI session stays usable. Short on purpose: an owner decides after reading, not
/// hours later. No session can be minted while owner authority is not configured.
const SESSION_TTL_SECS: i64 = 30 * 60;
/// Consent lifetime for a future external owner authority. It is unused while the gate is closed.
const APPROVAL_TTL_SECS: i64 = 10 * 60;

/// The stable code for "no owner password hash is provisioned". It is the only refusal that means
/// the Manual write gate cannot even be attempted.
pub const OWNER_AUTH_NOT_CONFIGURED: &str = "OWNER_AUTH_NOT_CONFIGURED";
/// The password read from stdin does not match the stored hash, or a read/write of the store failed.
pub const OWNER_AUTH_FAILED: &str = "OWNER_AUTH_FAILED";
/// Stable status for an owner password supplied on the command line: argv is world-readable.
pub const OWNER_AUTH_ARGV_FORBIDDEN: &str = "OWNER_AUTH_ARGV_FORBIDDEN";
/// How a Manual approval reached this process. It is written into the audit line, never a secret.
pub const VIA_STDIN_PASSWORD: &str = "stdin-password";

/// What can go wrong. The kind decides the CLI exit code and the HTTP status; the message is what
/// the owner reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Wrong invocation: exit 2 / HTTP 400.
    Usage,
    /// The bundle is not promotable, or the consent does not match: exit 1 / HTTP 409.
    Refused,
    /// Owner authority is not configured or a session is missing: exit 1 / HTTP 401.
    OwnerRequired,
    /// A read/write failed: exit 1 / HTTP 500.
    Internal,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    /// Stable machine code, so the caller returns a testable refusal instead of a message.
    pub code: &'static str,
    pub message: String,
}

impl Error {
    fn usage(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Usage,
            code: "PROMOTION_USAGE",
            message: message.into(),
        }
    }
    fn refused(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Refused,
            code: "PROMOTION_REFUSED",
            message: message.into(),
        }
    }
    fn refused_code(code: &'static str, message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Refused,
            code,
            message: message.into(),
        }
    }
    fn owner(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::OwnerRequired,
            code: OWNER_AUTH_NOT_CONFIGURED,
            message: message.into(),
        }
    }
    fn internal(message: impl Into<String>) -> Error {
        Error {
            kind: ErrorKind::Internal,
            code: "PROMOTION_INTERNAL",
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Error {
        Error::internal(err.to_string())
    }
}

/// The WebUI acts stay closed in this revision. A cookie and a one-time login link are both minted
/// by the same process and uid, so neither is an owner identity; the CLI reads the owner password
/// from stdin instead. This is a constant refusal, not a setting.
fn web_owner_authority_configured() -> bool {
    false
}

fn owner_auth_not_configured() -> Error {
    Error {
        kind: ErrorKind::OwnerRequired,
        code: OWNER_AUTH_NOT_CONFIGURED,
        message: format!(
            "{OWNER_AUTH_NOT_CONFIGURED}: пароль владельца не задан; запись доверенного дерева \
             запрещена. Один раз выполните `harness mode init` (пароль читается с stdin), затем \
             повторите. Review, diff, evidence, эксперименты и карантин остаются доступны."
        ),
    }
}

fn owner_auth_failed() -> Error {
    Error {
        kind: ErrorKind::OwnerRequired,
        code: OWNER_AUTH_FAILED,
        message: format!(
            "{OWNER_AUTH_FAILED}: пароль владельца не совпадает с хэшем в owner store — ничего не \
             принято. Пароль читается только с stdin."
        ),
    }
}

fn owner_error(err: owner::OwnerError) -> Error {
    Error {
        kind: ErrorKind::OwnerRequired,
        code: err.code,
        message: format!("{}: {}", err.code, err.message),
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// One high-risk edit surface touched by the candidate. It is not automatically approvable: the
/// owner must additionally type the full review digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Risk {
    pub path: String,
    pub rule: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Gate {
    pub verdict: String,
    pub pass: bool,
    pub suite_id: Option<String>,
    pub suite_version: Option<String>,
    pub suite_sha256: Option<String>,
    pub baseline_results_sha256: Option<String>,
    pub candidate_results_sha256: Option<String>,
    pub report_sha256: Option<String>,
    pub unmeasured: Vec<String>,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub kind: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptanceView {
    pub status: String,
    pub at: Option<String>,
    pub via: Option<String>,
    pub problems: Vec<String>,
}

/// The list item. It is a whole review minus the heavy fields, so the WebUI can choose a run
/// without loading every diff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub run: String,
    pub title: String,
    pub task: String,
    pub created_at: String,
    pub candidate_id: String,
    pub baseline_id: String,
    pub review_id: String,
    pub verdict: String,
    pub acceptable: bool,
    pub high_risk: Vec<Risk>,
    pub refusal: Option<String>,
    pub acceptance: AcceptanceView,
}

/// The signed-in owner the server sees. It is never taken from a request body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnerSession {
    pub owner: String,
    pub expires_at: String,
    pub channel: String,
}

/// The full review. `review_id` is the SHA-256 of every field below that affects the write; an
/// approval consent is only valid for the exact same digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub run: String,
    pub title: String,
    pub task: String,
    pub created_at: String,
    pub root: String,
    pub owner: String,
    pub candidate_id: String,
    pub baseline_id: String,
    pub review_id: String,
    pub baseline_sha256: String,
    pub candidate_sha256: String,
    pub manifest_sha256: String,
    pub instructions_sha256: String,
    pub diff_sha256: String,
    pub evidence_digest: String,
    pub verdict: String,
    pub acceptable: bool,
    pub refusal: Option<String>,
    pub high_risk: Vec<Risk>,
    pub changes: Vec<String>,
    pub diff: String,
    pub gate: Gate,
    pub evidence: Vec<Evidence>,
    pub acceptance: AcceptanceView,
}

impl Review {
    fn candidate(&self) -> Candidate {
        Candidate {
            run: self.run.clone(),
            title: self.title.clone(),
            task: self.task.clone(),
            created_at: self.created_at.clone(),
            candidate_id: self.candidate_id.clone(),
            baseline_id: self.baseline_id.clone(),
            review_id: self.review_id.clone(),
            verdict: self.verdict.clone(),
            acceptable: self.acceptable,
            high_risk: self.high_risk.clone(),
            refusal: self.refusal.clone(),
            acceptance: self.acceptance.clone(),
        }
    }

    /// Already written and still current: a review may be read, but there is nothing to approve.
    pub(crate) fn already(&self) -> bool {
        matches!(self.acceptance.status.as_str(), "accepted" | "partial")
    }
}

/// The result of a promotion attempt. `outcome` is the stable machine value; `line` is what the
/// owner reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub outcome: String,
    pub line: String,
    pub tree: String,
    pub review_id: String,
    pub candidate_id: String,
    pub audit_id: String,
}

impl Approval {
    pub fn review_id(&self) -> &str {
        &self.review_id
    }
    pub fn channel(&self) -> &str {
        &self.channel
    }
    /// A repeat of an already accepted candidate: no code is needed, and only an idempotent
    /// finalization can happen.
    pub fn already(&self) -> bool {
        self.already
    }
}

/// Retained for a future external owner authority. R02 never mints this: `web_login` fails closed
/// because a terminal link is as forgeable as the CLI code. The link token itself never leaves the
/// terminal; only its expiry and the owner identity are returned.
pub struct WebLoginInfo {
    pub expires_at: String,
    pub owner: String,
}

/// The result of exchanging a one-time login link for a WebUI cookie: the session the server
/// returns and the new cookie value. The link token itself is consumed and never becomes the
/// cookie.
pub(crate) struct WebSession {
    pub(crate) session: OwnerSession,
    pub(crate) token: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Consent {
    schema_version: u32,
    review_id: String,
    run: String,
    root: String,
    candidate_id: String,
    baseline_id: String,
    actor: String,
    channel: String,
    granted_at: String,
    expires_at: String,
    state: String,
    #[serde(default)]
    problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub at: String,
    pub actor: String,
    pub channel: String,
    pub run: String,
    pub review_id: String,
    pub candidate_id: String,
    pub baseline_id: String,
    pub outcome: String,
    pub line: String,
    pub reason: Option<String>,
    pub high_risk: Vec<String>,
    /// The owner act this line records: `Manual`, `Full Auto`, a WebUI session or a rejection.
    /// Defaulted so an older audit line still deserializes.
    #[serde(default)]
    pub surface: String,
    /// How the owner proved the act, e.g. `stdin-password`. Never a secret or a hash.
    #[serde(default)]
    pub via: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Reading a review
// ---------------------------------------------------------------------------------------------

/// Recompute the review of a saved bundle from disk. This is the single source of what an owner
/// sees and what an approval binds; a byte changed anywhere in the bundle changes `review_id`.
pub fn review(root: &Path, run: &str) -> Result<Review> {
    let loaded = proposal::load(root, run).map_err(Error::refused)?;
    review_loaded(&loaded)
}

pub(crate) fn review_loaded(loaded: &Loaded) -> Result<Review> {
    let record = &loaded.record;
    let base_tree = &loaded.base_tree;
    let candidate_tree = loaded.candidate_tree.as_ref();
    let changed_paths = changed_paths(base_tree, candidate_tree);
    let changes = crate::improve::diff_of(base_tree, candidate_tree.unwrap_or(base_tree));

    let mut evidence = Vec::new();
    let mut missing = Vec::new();
    let manifest_bytes = match proposal::read_copy(&loaded.bundle_root, &record.manifest) {
        Ok(bytes) => bytes,
        Err(err) => {
            missing.push(err);
            Vec::new()
        }
    };
    let (_, instructions_bytes) = match proposal::frozen_instructions(loaded) {
        Ok((_, bytes)) => (String::new(), bytes.unwrap_or_default()),
        Err(err) => {
            missing.push(err);
            (String::new(), Vec::new())
        }
    };
    evidence.push(Evidence {
        kind: "manifest".to_string(),
        path: record.manifest.path.clone(),
        sha256: sha256_hex(&manifest_bytes),
        bytes: manifest_bytes.len() as u64,
    });
    evidence.push(Evidence {
        kind: "instructions".to_string(),
        path: record
            .instructions
            .as_ref()
            .map(|file| file.path.clone())
            .unwrap_or_else(|| "—".to_string()),
        sha256: sha256_hex(&instructions_bytes),
        bytes: instructions_bytes.len() as u64,
    });

    let mut gate = Gate {
        verdict: loaded
            .gate
            .as_ref()
            .map(|gate| gate.verdict.as_str().to_string())
            .unwrap_or_else(|| "INCONCLUSIVE".to_string()),
        pass: loaded.gate.as_ref().is_some_and(|gate| gate.pass),
        suite_id: None,
        suite_version: None,
        suite_sha256: None,
        baseline_results_sha256: None,
        candidate_results_sha256: None,
        report_sha256: None,
        unmeasured: loaded
            .gate
            .as_ref()
            .map(|gate| gate.unmeasured.clone())
            .unwrap_or_default(),
        problems: loaded
            .gate
            .as_ref()
            .map(|gate| gate.problems.clone())
            .unwrap_or_default(),
    };

    if let Some(reference) = &record.gate {
        gate.suite_id = Some(reference.suite_id.clone());
        gate.suite_version = Some(reference.suite_version.clone());
        gate.suite_sha256 = add_evidence(
            &mut evidence,
            &mut missing,
            "suite",
            &loaded.bundle_root,
            Some(&reference.suite),
        );
        gate.baseline_results_sha256 = add_evidence(
            &mut evidence,
            &mut missing,
            "baseline-results",
            &loaded.bundle_root,
            Some(&reference.baseline_results),
        );
        gate.candidate_results_sha256 = add_evidence(
            &mut evidence,
            &mut missing,
            "candidate-results",
            &loaded.bundle_root,
            Some(&reference.candidate_results),
        );
        gate.report_sha256 = add_evidence(
            &mut evidence,
            &mut missing,
            "gate-report",
            &loaded.bundle_root,
            reference.report_json.as_deref(),
        );
        if let Some(report_md) = reference.report_md.as_deref() {
            add_evidence(
                &mut evidence,
                &mut missing,
                "gate-report-md",
                &loaded.bundle_root,
                Some(report_md),
            );
        }
    }
    add_evidence(
        &mut evidence,
        &mut missing,
        "task",
        &loaded.bundle_root,
        Some(&record.task),
    );
    // The verification transcript is the evidence the gate was run against. Hash every file, not
    // just the `.done` marker, so a swapped transcript changes the digest.
    if let Some(path) = record
        .verified
        .evidence
        .as_deref()
        .and_then(|rel| proposal::resolve_inside(&loaded.bundle_root, rel).ok())
    {
        add_tree_evidence(&mut evidence, &mut missing, &loaded.bundle_root, &path);
    } else if record.verified.evidence.is_some() {
        missing.push("evidence проверочного прогона отсутствует".to_string());
    }

    let recomputed_diff = candidate_tree
        .map(|tree| proposal::diff_text(base_tree, tree))
        .unwrap_or_default();
    let frozen_diff = proposal::resolve_inside(&loaded.bundle_root, &record.diff)
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let diff_file_ok = frozen_diff.contains(&recomputed_diff);
    evidence.push(Evidence {
        kind: "diff".to_string(),
        path: record.diff.clone(),
        sha256: sha256_hex(recomputed_diff.as_bytes()),
        bytes: recomputed_diff.len() as u64,
    });
    if !diff_file_ok && candidate_tree.is_some() {
        missing.push("DIFF.md не совпадает с замороженными деревьями".to_string());
    }

    evidence.sort_by(|left, right| left.path.cmp(&right.path).then(left.kind.cmp(&right.kind)));
    let evidence_digest = sha256_hex(
        evidence
            .iter()
            .map(|item| {
                format!(
                    "{}\0{}\0{}\0{}",
                    item.kind, item.path, item.sha256, item.bytes
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
            .as_bytes(),
    );

    let high_risk = classify(&changed_paths);
    let acceptance = acceptance_view(record);
    let mut refusal = proposal::acceptance_refusal(loaded);
    if candidate_tree.is_none() && refusal.is_none() {
        refusal = Some("композиции нет — принимать нечего".to_string());
    }
    if changed_paths.is_empty() && refusal.is_none() {
        refusal = Some("пустой diff: кандидат совпадает с базой".to_string());
    }
    if !missing.is_empty() {
        let text = format!("неполное evidence: {}", missing.join("; "));
        refusal = Some(match refusal {
            Some(why) => format!("{why}; {text}"),
            None => text,
        });
    }
    let acceptable = refusal.is_none() && gate.pass && candidate_tree.is_some();

    let review_id = digest(&[
        ("schema", SCHEMA_VERSION.to_string()),
        ("run", record.run.clone()),
        ("root", record.root.clone()),
        ("task", record.task_text.clone()),
        ("baseline_id", version_id(&loaded.base_tree)),
        ("baseline_sha256", tree_sha256(base_tree)),
        (
            "candidate_id",
            record
                .candidate
                .as_ref()
                .map(|candidate| candidate.id.clone())
                .unwrap_or_default(),
        ),
        (
            "candidate_sha256",
            candidate_tree.map(tree_sha256).unwrap_or_default(),
        ),
        ("manifest_sha256", sha256_hex(&manifest_bytes)),
        ("instructions_sha256", sha256_hex(&instructions_bytes)),
        ("diff_sha256", sha256_hex(recomputed_diff.as_bytes())),
        ("evidence_digest", evidence_digest.clone()),
        (
            "suite_sha256",
            gate.suite_sha256.clone().unwrap_or_default(),
        ),
        (
            "baseline_results_sha256",
            gate.baseline_results_sha256.clone().unwrap_or_default(),
        ),
        (
            "candidate_results_sha256",
            gate.candidate_results_sha256.clone().unwrap_or_default(),
        ),
        (
            "gate_report_sha256",
            gate.report_sha256.clone().unwrap_or_default(),
        ),
        ("verdict", gate.verdict.clone()),
        ("pass", gate.pass.to_string()),
        ("unmeasured", gate.unmeasured.join("\n")),
        ("gate_problems", gate.problems.join("\n")),
        ("refusal", refusal.clone().unwrap_or_default()),
        ("changes", changed_paths.join("\n")),
        (
            "high_risk",
            high_risk
                .iter()
                .map(|risk| format!("{}:{}", risk.path, risk.rule))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    ]);

    Ok(Review {
        run: record.run.clone(),
        title: first_line(&record.task_text),
        task: record.task_text.clone(),
        created_at: record.created_at.clone(),
        root: record.root.clone(),
        owner: owner_identity(),
        candidate_id: record
            .candidate
            .as_ref()
            .map(|candidate| candidate.id.clone())
            .unwrap_or_default(),
        baseline_id: version_id(&loaded.base_tree),
        review_id,
        baseline_sha256: tree_sha256(base_tree),
        candidate_sha256: candidate_tree.map(tree_sha256).unwrap_or_default(),
        manifest_sha256: sha256_hex(&manifest_bytes),
        instructions_sha256: sha256_hex(&instructions_bytes),
        diff_sha256: sha256_hex(recomputed_diff.as_bytes()),
        evidence_digest,
        verdict: gate.verdict.clone(),
        acceptable,
        refusal,
        high_risk,
        changes,
        diff: recomputed_diff,
        gate,
        evidence,
        acceptance,
    })
}

/// One review per run, newest run first. A damaged bundle is skipped here; `review` reports its
/// error when the owner opens it.
pub fn list(root: &Path) -> Result<Vec<Candidate>> {
    let runs = root.join(RUNS_DIR);
    let entries = match std::fs::read_dir(&runs) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(Error::internal(format!("{}: {err}", runs.display()))),
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.path().join("recursion").is_dir() {
            continue;
        }
        if let Ok(review) = review(root, &name) {
            candidates.push(review.candidate());
        }
    }
    candidates.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then(right.run.cmp(&left.run))
    });
    Ok(candidates)
}

/// The audit log, newest first. A corrupt tail line is skipped, never rewritten.
pub fn audit_entries(root: &Path, limit: usize) -> Result<Vec<AuditEntry>> {
    let path = promotion_root(root).join(AUDIT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(Error::internal(format!("{}: {err}", path.display()))),
    };
    let mut entries: Vec<AuditEntry> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    entries.reverse();
    entries.truncate(limit.clamp(1, 1000));
    Ok(entries)
}

// ---------------------------------------------------------------------------------------------
// Owner acts
// ---------------------------------------------------------------------------------------------

/// Show the review and the exact evidence. This command never writes: the owner reads it, then
/// approves with the password on stdin.
pub fn review_for_owner(root: &Path, run: &str, out: &mut dyn FnMut(&str)) -> Result<Review> {
    let review = review(root, run)?;
    out(&review_text(&review));
    if review.already() {
        out("уже принято: одобрять нечего");
        return Ok(review);
    }
    if !review.acceptable {
        out("приёмка невозможна: см. причину выше");
        return Ok(review);
    }
    out(&format!(
        "Запись требует пароля владельца: он читается со stdin (на TTY без эха) и сверяется с \
         хэшем Argon2id в owner store. Пароль в argv не принимается.\n\n  harness promote apply \
         --run {} [--confirm-high-risk <review_id>]\n",
        review.run
    ));
    Ok(review)
}

/// The Manual owner act: print the review, read the owner password through the caller's stdin
/// reader, verify it against the Argon2id hash and promote exactly the bundle recomputed around the
/// check. Nothing is written when the password is missing or wrong.
pub fn promote_interactive(
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
    confirm_high_risk: Option<&str>,
    surface: &str,
    out: &mut dyn FnMut(&str),
    read_password: &mut dyn FnMut() -> Result<String>,
) -> Result<Outcome> {
    // No owner store means no Manual write at all: this refusal comes before the bundle is opened
    // and before any prompt, so a broken bundle cannot mask it and no secret is asked for.
    let store = owner::Store::open(root).map_err(owner_error)?;
    store
        .read_password_hash()
        .map_err(|_| owner_auth_not_configured())?;

    let before = review(root, run)?;
    out(&review_text(&before));
    if let Some(expect) = expect_candidate
        && expect != before.candidate_id
    {
        return Err(Error::refused(format!(
            "ожидаемый кандидат `{expect}` не совпадает с предложенным `{}` — ничего не принято",
            before.candidate_id
        )));
    }
    if before.already() {
        // A repeated acceptance is idempotent: no credential, no write, no refusal. The check that
        // the working tree still holds the accepted candidate is read-only; a drifted tree is
        // reported instead of silently claiming success, and nothing is written either way.
        let current = Tree::load(&root.join(crate::manifest::HARNESS_DIR))
            .map_err(|err| Error::internal(format!("рабочее дерево не прочитано: {err}")))?;
        if version_id(&current) != before.candidate_id {
            return Err(Error::refused(format!(
                "bundle уже помечен принятым для `{}`, но рабочее дерево — `{}`: повторная \
                 приёмка ничего не пишет; сверьте состояние через `harness promote review`",
                before.candidate_id,
                version_id(&current)
            )));
        }
        return Ok(already_outcome(&before));
    }
    if !before.acceptable {
        return Err(Error::refused(format!(
            "{} — ничего не принято",
            before
                .refusal
                .clone()
                .unwrap_or_else(|| "предложение неприемлемо".to_string())
        )));
    }
    check_high_risk(&before, confirm_high_risk)?;

    let password = read_password()?;
    match store.verify(&password) {
        Ok(()) => {}
        Err(err) if err.code == owner::OWNER_AUTH_FAILED => return Err(owner_auth_failed()),
        Err(err) => return Err(owner_error(err)),
    }
    // The approval binds what the password was entered for: recompute the review from the bundle
    // and refuse if any frozen byte moved between the two reads.
    let after = review(root, run)?;
    if after.review_id != before.review_id
        || after.candidate_id != before.candidate_id
        || after.baseline_id != before.baseline_id
        || after.evidence_digest != before.evidence_digest
    {
        return Err(Error::refused_code(
            "TOCTOU",
            "замороженный bundle изменился во время проверки пароля — ничего не принято",
        ));
    }
    let approval = approve_manual(root, &after, surface)?;
    promote(root, run, expect_candidate, &approval)
}

/// A repeated acceptance: the bundle and the working tree already hold this candidate, so there is
/// nothing to write and nothing to refuse. No credential is asked for.
fn already_outcome(review: &Review) -> Outcome {
    Outcome {
        outcome: "already".to_string(),
        line: format!(
            "уже принято: рабочее дерево совпадает с `{}`, ничего не менялось",
            review.candidate_id
        ),
        tree: review.candidate_id.clone(),
        review_id: review.review_id.clone(),
        candidate_id: review.candidate_id.clone(),
        audit_id: "none".to_string(),
    }
}

/// Record the owner act and mint the single-use [`Approval`] bound to this exact review. Only this
/// module builds it, so no request body, environment variable or caller can claim owner consent.
fn approve_manual(root: &Path, review: &Review, surface: &str) -> Result<Approval> {
    let actor = owner_identity();
    let consent_path = consent_path(root, &review.review_id);
    write_consent_new(&consent_path, review, &actor, "cli-tty")?;
    audit(
        root,
        review,
        "approved",
        "владелец подтвердил приёмку паролем со stdin",
        AuditAct {
            actor: &actor,
            channel: "cli-tty",
            reason: None,
            proof: AuditProof::via_stdin_password(surface),
        },
    )?;
    let mut approval = approval_from_review(
        review,
        actor,
        "cli-tty".to_string(),
        !review.high_risk.is_empty(),
        false,
    );
    approval.surface = surface.to_string();
    approval.via = Some(VIA_STDIN_PASSWORD.to_string());
    Ok(approval)
}

/// WebUI login is closed while owner authority is not configured. Printing a bearer link to a
/// terminal would be the same forgeable TTY boundary as the CLI code.
pub fn web_login(root: &Path, base_url: &str) -> Result<WebLoginInfo> {
    let _ = (root, base_url);
    let _ = web_owner_authority_configured();
    Err(owner_auth_not_configured())
}

/// Exchange a one-time login token for a fresh WebUI session. The link token is claimed by an
/// atomic rename before it is read, so two concurrent requests cannot both use it; the cookie then
/// carries a different random token with the normal session TTL.
pub(crate) fn login_web(root: &Path, token: &str) -> Result<WebSession> {
    if !web_owner_authority_configured() {
        return Err(owner_auth_not_configured());
    }
    let token = token.trim();
    if token.is_empty() {
        return Err(Error::owner("пустая ссылка входа"));
    }
    let path = session_path(root, token);
    let claimed = path.with_extension("used");
    std::fs::rename(&path, &claimed)
        .map_err(|_| Error::owner("ссылка входа не найдена или уже использована"))?;
    let login = match read_json::<OwnerSession>(&claimed) {
        Ok(login) => login,
        Err(err) => {
            let _ = std::fs::remove_file(&claimed);
            return Err(Error::owner(format!("ссылка входа повреждена: {err}")));
        }
    };
    if login.channel != "web-login" {
        let _ = std::fs::remove_file(&claimed);
        return Err(Error::owner("это не ссылка входа владельца"));
    }
    if login.expires_at.as_str() < rfc3339_now().as_str() {
        let _ = std::fs::remove_file(&claimed);
        return Err(Error::owner("ссылка входа истекла — получите новую"));
    }
    let session_token = random_token()?;
    let session = OwnerSession {
        owner: login.owner,
        expires_at: plus_seconds(SESSION_TTL_SECS),
        channel: "webui".to_string(),
    };
    if let Err(err) = write_json_new(&session_path(root, &session_token), &session) {
        let _ = std::fs::rename(&claimed, &path);
        return Err(err);
    }
    let _ = std::fs::remove_file(&claimed);
    Ok(WebSession {
        session,
        token: session_token,
    })
}

/// Verify a WebUI cookie. An unknown or expired token is an owner error, never an empty success.
pub fn verify_session(root: &Path, token: &str) -> Result<OwnerSession> {
    let token = token.trim();
    if token.is_empty() {
        return Err(Error::owner("нет сессии владельца"));
    }
    let path = session_path(root, token);
    let session = read_json::<OwnerSession>(&path)
        .map_err(|_| Error::owner("сессия владельца не найдена или истекла"))?;
    if session.channel != "webui" {
        return Err(Error::owner("неизвестный тип сессии"));
    }
    if session.expires_at.as_str() < rfc3339_now().as_str() {
        let _ = std::fs::remove_file(&path);
        return Err(Error::owner("сессия владельца истекла"));
    }
    Ok(session)
}

/// Approve a review from the WebUI. The request is authenticated by the cookie session, and the
/// body must name the exact review and candidate; high-risk reviews additionally need the full
/// review id typed into `confirm_high_risk`.
pub fn approve_web(
    root: &Path,
    token: &str,
    review_id: &str,
    run: &str,
    expect_candidate: &str,
    confirm_high_risk: Option<&str>,
) -> Result<Approval> {
    if !web_owner_authority_configured() {
        return Err(owner_auth_not_configured());
    }
    let session = verify_session(root, token)?;
    let review = review(root, run)?;
    if expect_candidate != review.candidate_id {
        return Err(Error::refused(
            "кандидат изменился с момента открытия review — перечитайте предложение",
        ));
    }
    if review_id != review.review_id {
        return Err(Error::refused(
            "review_id не совпадает с пересчитанным из bundle — согласие устарело",
        ));
    }
    if review.already() {
        return Ok(approval_from_review(
            &review,
            session.owner,
            "webui".to_string(),
            false,
            true,
        ));
    }
    if !review.acceptable {
        return Err(Error::refused(format!(
            "{} — ничего не принято",
            review
                .refusal
                .clone()
                .unwrap_or_else(|| "предложение неприемлемо".to_string())
        )));
    }
    check_high_risk(&review, confirm_high_risk)?;
    let consent_path = consent_path(root, &review.review_id);
    write_consent_new(&consent_path, &review, &session.owner, "webui")?;
    audit(
        root,
        &review,
        "approved",
        "владелец подтвердил приёмку в WebUI",
        AuditAct::plain(&session.owner, "webui", None),
    )?;
    Ok(approval_from_review(
        &review,
        session.owner,
        "webui".to_string(),
        !review.high_risk.is_empty(),
        false,
    ))
}

/// Record an owner rejection. It writes audit only: the working tree, the bundle and any pending
/// code stay as they were, and the rejection is visible to the next review.
pub fn reject(root: &Path, run: &str, reason: &str) -> Result<Outcome> {
    let review = review(root, run)?;
    reject_review(root, &review, reason, &owner_identity(), "cli-tty")
}

/// Reject from the WebUI: the actor comes from the verified cookie session, never from the body.
pub fn reject_web(
    root: &Path,
    token: &str,
    run: &str,
    review_id: &str,
    expect_candidate: &str,
    reason: &str,
) -> Result<Outcome> {
    let session = verify_session(root, token)?;
    let review = review(root, run)?;
    if review_id != review.review_id || expect_candidate != review.candidate_id {
        return Err(Error::refused(
            "review_id или кандидат не совпадают — обновите review",
        ));
    }
    reject_review(root, &review, reason, &session.owner, "webui")
}

fn reject_review(
    root: &Path,
    review: &Review,
    reason: &str,
    actor: &str,
    channel: &str,
) -> Result<Outcome> {
    if review.already() {
        return Err(Error::refused(
            "кандидат уже принят — отклонять нечего, рабочее дерево не менялось",
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(Error::usage("reject needs a short reason"));
    }
    let audit_id = audit(
        root,
        review,
        "rejected",
        "владелец отклонил предложение",
        AuditAct::plain(actor, channel, Some(reason)),
    )?;
    Ok(Outcome {
        outcome: "rejected".to_string(),
        line: format!("отклонено: {reason}"),
        tree: review.candidate_id.clone(),
        review_id: review.review_id.clone(),
        candidate_id: review.candidate_id.clone(),
        audit_id,
    })
}

// ---------------------------------------------------------------------------------------------
// The write
// ---------------------------------------------------------------------------------------------

/// The owner act bound to one exact review. Private fields: only this module can mint it.
pub struct Approval {
    review_id: String,
    candidate_id: String,
    baseline_id: String,
    root: String,
    run: String,
    actor: String,
    channel: String,
    high_risk_confirmed: bool,
    already: bool,
    /// The owner act that minted this consent, for the audit line.
    surface: String,
    /// How the act was proven, e.g. `stdin-password`. Never a credential.
    via: Option<String>,
}

/// The proof that the owner password and the policy admitted this exact review. Constructed only
/// by [`crate::full_auto`] (`pub(crate)`), never by a request body or by the worker.
pub(crate) struct FullAutoGrant {
    pub review_id: String,
    pub binding_digest: String,
    pub allow_high_risk: bool,
}

#[cfg_attr(not(unix), allow(dead_code))]
enum Authority<'a> {
    Owner(&'a Approval),
    FullAuto(&'a FullAutoGrant),
}

impl Authority<'_> {
    fn actor(&self) -> &str {
        match self {
            Authority::Owner(approval) => &approval.actor,
            Authority::FullAuto(_) => "owner",
        }
    }

    fn channel(&self) -> &str {
        match self {
            Authority::Owner(approval) => &approval.channel,
            Authority::FullAuto(_) => "full-auto",
        }
    }

    fn owner(&self) -> Option<&Approval> {
        match self {
            Authority::Owner(approval) => Some(approval),
            Authority::FullAuto(_) => None,
        }
    }

    /// How the owner proved this act, for the audit line.
    fn via(&self) -> Option<&str> {
        match self {
            Authority::Owner(approval) => approval.via.as_deref(),
            Authority::FullAuto(_) => None,
        }
    }

    fn surface(&self) -> &str {
        match self {
            Authority::Owner(approval) => &approval.surface,
            Authority::FullAuto(_) => "Full Auto",
        }
    }
}

/// Write the reviewed candidate to the trusted tree. This is the only public function that calls
/// the guarded swap for the local owner; every public write path funnels here.
pub fn promote(
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
    approval: &Approval,
) -> Result<Outcome> {
    // `Approval` has private fields and is minted only by [`approve_manual`] after the Argon2id
    // check, so holding one is the owner consent. No caller can forge it from a request body, an
    // environment variable or argv.
    promote_inner(root, run, expect_candidate, Authority::Owner(approval))
}

/// The in-process Full Auto entry point. It is `pub(crate)` so a worker binary cannot mint the
/// grant, and it still re-reads the bundle and recomputes the review immediately before the swap.
pub(crate) fn promote_with_grant(
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
    grant: &FullAutoGrant,
) -> Result<Outcome> {
    promote_inner(root, run, expect_candidate, Authority::FullAuto(grant))
}

fn promote_inner(
    root: &Path,
    run: &str,
    expect_candidate: Option<&str>,
    authority: Authority<'_>,
) -> Result<Outcome> {
    if let Some(approval) = authority.owner()
        && (approval.run != run || approval.root != canonical_root(root))
    {
        return Err(Error::refused(
            "согласие выдано для другого root или run — ничего не принято",
        ));
    }
    let loaded = proposal::load(root, run).map_err(Error::refused)?;
    let review = review_loaded(&loaded)?;
    if let Some(expect) = expect_candidate
        && expect != review.candidate_id
    {
        return Err(Error::refused(
            "ожидаемый кандидат не совпадает с предложенным — ничего не принято",
        ));
    }
    match &authority {
        Authority::Owner(approval) => {
            if approval.candidate_id != review.candidate_id
                || approval.baseline_id != review.baseline_id
            {
                return Err(Error::refused_code(
                    "TOCTOU",
                    "кандидат или база изменились после согласия — ничего не принято",
                ));
            }
            if approval.review_id != review.review_id {
                return Err(Error::refused_code(
                    "TOCTOU",
                    "review_id изменился после согласия (bundle, evidence или inputs изменены) —                      ничего не принято",
                ));
            }
        }
        Authority::FullAuto(grant) => {
            if grant.review_id != review.review_id {
                return Err(Error::refused_code(
                    "TOCTOU",
                    "frozen bundle changed between approval and apply — nothing was written",
                ));
            }
            // The digest is a binding check, not a claim of authority: a review whose evidence
            // changed since admission cannot be applied under the old policy decision.
            binding_refusal(&grant.binding_digest, &review.evidence_digest)?;
        }
    }
    if review.already() {
        return finish_already(root, &review, authority.actor(), authority.channel());
    }
    if !review.acceptable {
        return Err(Error::refused(format!(
            "{} — ничего не принято",
            review
                .refusal
                .clone()
                .unwrap_or_else(|| "предложение неприемлемо".to_string())
        )));
    }
    let high_risk_confirmed = match &authority {
        Authority::Owner(approval) => approval.high_risk_confirmed,
        Authority::FullAuto(grant) => grant.allow_high_risk,
    };
    if !review.high_risk.is_empty() && !high_risk_confirmed {
        return Err(Error::refused_code(
            "HIGH_RISK_NOT_ALLOWED",
            "high-risk изменение без явного подтверждения — ничего не принято",
        ));
    }

    let consent_path = consent_path(root, &review.review_id);
    if let Authority::Owner(_) = authority {
        let mut consent = read_json::<Consent>(&consent_path).map_err(|_| {
            Error::refused("согласие не найдено или уже использовано — получите новое у владельца")
        })?;
        if consent.state != "granted" {
            return Err(Error::refused(format!(
                "согласие уже использовано (state={}) — повторная запись запрещена",
                consent.state
            )));
        }
        if consent.expires_at.as_str() < rfc3339_now().as_str() {
            consent.state = "refused".to_string();
            let _ = write_json(&consent_path, &consent);
            return Err(Error::refused(
                "согласие истекло — получите новое у владельца",
            ));
        }
    }

    let via = match authority.channel() {
        "webui" => "webui promotion",
        "full-auto" => "full-auto promotion",
        _ => "harness promote",
    };
    let result = proposal::accept_loaded(root, &loaded, via);
    let (outcome, line, audit_outcome, audit_line) = match &result {
        Ok(Accepted::Applied { tree }) => (
            "applied",
            format!("принято: `{tree}`"),
            "applied",
            "кандидат записан в доверенное дерево",
        ),
        Ok(Accepted::Already { tree }) => (
            "already",
            format!("уже принято: рабочее дерево совпадает с `{tree}`, ничего не менялось"),
            "already",
            "повторная приёмка ничего не изменила",
        ),
        Ok(Accepted::Partial { tree, problems }) => (
            "partial",
            format!(
                "частично принято: дерево `{tree}` записано, но не всё сохранено: {}",
                problems.join("; ")
            ),
            "partial",
            "дерево записано, завершение частичное",
        ),
        Err(err) => (
            "refused",
            format!("{err} — ничего не принято"),
            "refused",
            "запись отклонена проверками ядра",
        ),
    };
    let code = if audit_outcome == "refused" {
        match &result {
            Err(err) if err.contains("baseline changed") || err.contains("input changed") => {
                "STALE_BASELINE"
            }
            Err(err) if err.contains("TOCTOU") => "TOCTOU",
            _ => "PROMOTION_REFUSED",
        }
    } else {
        "PROMOTION_APPLIED"
    };
    if let Authority::Owner(_) = authority
        && let Ok(mut consent) = read_json::<Consent>(&consent_path)
    {
        consent.state = audit_outcome.to_string();
        if let Ok(Accepted::Partial { problems, .. }) = &result {
            consent.problems = problems.clone();
        }
        let _ = write_json(&consent_path, &consent);
    }
    let audit_id = match audit(
        root,
        &review,
        audit_outcome,
        audit_line,
        AuditAct {
            actor: authority.actor(),
            channel: authority.channel(),
            reason: (audit_outcome == "refused").then_some(line.as_str()),
            proof: AuditProof::of(&authority),
        },
    ) {
        Ok(id) => id,
        Err(err) if result.is_err() => {
            // The tree was not touched, so the write refusal is the truthful result.
            return Err(Error::refused_code(
                code,
                format!("{line}; audit не записан: {err}"),
            ));
        }
        Err(err) => {
            // The swap already happened. Returning a plain error here would claim "nothing was
            // accepted" after the trusted tree changed; say partial instead.
            return Ok(Outcome {
                outcome: "partial".to_string(),
                line: format!(
                    "{line}; но итог не записан в audit: {err}. Проверьте `harness promote audit`."
                ),
                tree: review.candidate_id.clone(),
                review_id: review.review_id.clone(),
                candidate_id: review.candidate_id.clone(),
                audit_id: "audit-write-failed".to_string(),
            });
        }
    };
    if result.is_err() {
        return Err(Error::refused_code(code, line));
    }
    Ok(Outcome {
        outcome: outcome.to_string(),
        line,
        tree: review.candidate_id.clone(),
        review_id: review.review_id.clone(),
        candidate_id: review.candidate_id.clone(),
        audit_id,
    })
}

/// A grant binds the evidence digest the admission saw. `""` is a legacy/owner-shaped grant and
/// skips the check; anything else must match exactly.
fn binding_refusal(grant: &str, evidence: &str) -> Result<()> {
    if grant.is_empty() || grant == evidence {
        return Ok(());
    }
    Err(Error::refused_code(
        "TOCTOU",
        "review evidence changed after the policy decision — nothing was written",
    ))
}

fn finish_already(root: &Path, review: &Review, actor: &str, channel: &str) -> Result<Outcome> {
    let loaded = proposal::load(root, &review.run).map_err(Error::refused)?;
    let result = proposal::accept_loaded(root, &loaded, "owner promotion: already");
    let (outcome, line, audit_outcome) = match &result {
        Ok(Accepted::Already { tree }) => (
            "already",
            format!("уже принято: рабочее дерево совпадает с `{tree}`, ничего не менялось"),
            "already",
        ),
        Ok(Accepted::Applied { tree }) => ("applied", format!("принято: `{tree}`"), "applied"),
        Ok(Accepted::Partial { tree, problems }) => (
            "partial",
            format!(
                "частично принято: дерево `{tree}` записано, но не всё сохранено: {}",
                problems.join("; ")
            ),
            "partial",
        ),
        _ => (
            "refused",
            "уже принято, но рабочее дерево не совпадает с кандидатом — ничего не принято"
                .to_string(),
            "refused",
        ),
    };
    let audit_id = audit(
        root,
        review,
        audit_outcome,
        "повторная приёмка уже принятого кандидата",
        AuditAct::plain(
            actor,
            channel,
            (audit_outcome == "refused").then_some(line.as_str()),
        ),
    )?;
    match result {
        Ok(Accepted::Already { .. })
        | Ok(Accepted::Applied { .. })
        | Ok(Accepted::Partial { .. }) => Ok(Outcome {
            outcome: outcome.to_string(),
            line,
            tree: review.candidate_id.clone(),
            review_id: review.review_id.clone(),
            candidate_id: review.candidate_id.clone(),
            audit_id,
        }),
        _ => Err(Error::refused(line)),
    }
}

// ---------------------------------------------------------------------------------------------
// Consent state and audit
// ---------------------------------------------------------------------------------------------

fn check_high_risk(review: &Review, confirmation: Option<&str>) -> Result<()> {
    if review.high_risk.is_empty() {
        return Ok(());
    }
    if confirmation.map(str::trim) != Some(review.review_id.as_str()) {
        let paths = review
            .high_risk
            .iter()
            .map(|risk| format!("{} ({})", risk.path, risk.rule))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::refused(format!(
            "high-risk изменение ({paths}) требует ввести review_id `{}` целиком; без этого \
             приёмка запрещена",
            review.review_id
        )));
    }
    Ok(())
}

fn write_consent_new(path: &Path, review: &Review, actor: &str, channel: &str) -> Result<()> {
    // A granted consent that was never consumed may be replaced by a fresh owner act for the same
    // review: otherwise one crash between approval and swap would block every retry. A consent that
    // already produced a tree write is final; replaying it is refused.
    if let Ok(existing) = read_json::<Consent>(path)
        && !matches!(existing.state.as_str(), "granted" | "refused")
    {
        return Err(Error::refused(
            "согласие для этого review_id уже использовано — получите новое у владельца",
        ));
    }
    let consent = Consent {
        schema_version: SCHEMA_VERSION,
        review_id: review.review_id.clone(),
        run: review.run.clone(),
        root: review.root.clone(),
        candidate_id: review.candidate_id.clone(),
        baseline_id: review.baseline_id.clone(),
        actor: actor.to_string(),
        channel: channel.to_string(),
        granted_at: rfc3339_now(),
        expires_at: plus_seconds(APPROVAL_TTL_SECS),
        state: "granted".to_string(),
        problems: Vec::new(),
    };
    write_json(path, &consent)
}

fn approval_from_review(
    review: &Review,
    actor: String,
    channel: String,
    high_risk_confirmed: bool,
    already: bool,
) -> Approval {
    let surface = surface_of(&channel);
    Approval {
        review_id: review.review_id.clone(),
        candidate_id: review.candidate_id.clone(),
        baseline_id: review.baseline_id.clone(),
        root: review.root.clone(),
        run: review.run.clone(),
        actor,
        channel,
        high_risk_confirmed,
        already,
        surface,
        via: None,
    }
}

/// How one owner act was proven, for the audit line. `channel` stays the identity the act came
/// through; `surface` names the owner act (`Manual`, `Full Auto`, `WebUI`).
struct AuditProof<'a> {
    surface: Option<&'a str>,
    via: Option<&'a str>,
}

impl AuditProof<'_> {
    /// The default proof for a channel: the surface follows from it.
    const NONE: AuditProof<'static> = AuditProof {
        surface: None,
        via: None,
    };

    fn via_stdin_password(surface: &str) -> AuditProof<'_> {
        AuditProof {
            surface: Some(surface),
            via: Some(VIA_STDIN_PASSWORD),
        }
    }

    fn of<'a>(authority: &'a Authority<'a>) -> AuditProof<'a> {
        AuditProof {
            surface: Some(authority.surface()),
            via: authority.via(),
        }
    }
}

/// One audit line. The identity of the act (`actor`, `channel`, `outcome`, `reason`, `proof`) is a
/// pair so the line stays readable at the call site: a refusal is one argument, not five.
struct AuditAct<'a> {
    actor: &'a str,
    channel: &'a str,
    reason: Option<&'a str>,
    proof: AuditProof<'a>,
}

impl<'a> AuditAct<'a> {
    fn plain(actor: &'a str, channel: &'a str, reason: Option<&'a str>) -> AuditAct<'a> {
        AuditAct {
            actor,
            channel,
            reason,
            proof: AuditProof::NONE,
        }
    }
}

fn audit(
    root: &Path,
    review: &Review,
    outcome: &str,
    line: &str,
    act: AuditAct<'_>,
) -> Result<String> {
    let (actor, channel, reason, proof) = (act.actor, act.channel, act.reason, act.proof);
    let at = rfc3339_now();
    let high_risk = review
        .high_risk
        .iter()
        .map(|risk| format!("{}:{}", risk.path, risk.rule))
        .collect::<Vec<_>>();
    let id = sha256_hex(
        format!(
            "{at}\0{}\0{actor}\0{channel}\0{outcome}\0{line}",
            review.review_id
        )
        .as_bytes(),
    );
    let entry = AuditEntry {
        id: id.clone(),
        at,
        actor: actor.to_string(),
        channel: channel.to_string(),
        run: review.run.clone(),
        review_id: review.review_id.clone(),
        candidate_id: review.candidate_id.clone(),
        baseline_id: review.baseline_id.clone(),
        outcome: outcome.to_string(),
        line: line.to_string(),
        reason: reason.map(str::to_string),
        high_risk,
        surface: proof
            .surface
            .map(str::to_string)
            .unwrap_or_else(|| surface_of(channel)),
        via: proof.via.map(str::to_string),
    };
    let path = promotion_root(root).join(AUDIT_FILE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| Error::internal(format!("{}: {err}", parent.display())))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))?;
    let line =
        serde_json::to_string(&entry).map_err(|err| Error::internal(format!("audit: {err}")))?;
    writeln!(file, "{line}")
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))?;
    Ok(id)
}

// ---------------------------------------------------------------------------------------------
// Rendering and small helpers
// ---------------------------------------------------------------------------------------------

pub fn review_text(review: &Review) -> String {
    let mut text = String::new();
    text.push_str(&format!("# Приёмка: {}\n\n", review.title));
    text.push_str(&format!("run: `{}`\n", review.run));
    text.push_str(&format!("review_id: `{}`\n", review.review_id));
    text.push_str(&format!(
        "база: `{}` (sha256 `{}`)\n",
        review.baseline_id, review.baseline_sha256
    ));
    text.push_str(&format!(
        "кандидат: `{}` (sha256 `{}`)\n",
        review.candidate_id, review.candidate_sha256
    ));
    text.push_str(&format!(
        "EVAL Gate (пересчитан): {} — {}\n",
        review.verdict,
        if review.gate.pass {
            "PASS"
        } else {
            "не PASS"
        }
    ));
    if let (Some(id), Some(version)) = (&review.gate.suite_id, &review.gate.suite_version) {
        text.push_str(&format!("suite: {id} v{version}\n"));
    }
    if !review.gate.problems.is_empty() {
        text.push_str(&format!(
            "проблемы gate: {}\n",
            review.gate.problems.join("; ")
        ));
    }
    if !review.gate.unmeasured.is_empty() {
        text.push_str(&format!(
            "неизмеренные кейсы: {}\n",
            review.gate.unmeasured.join(", ")
        ));
    }
    text.push_str(&format!(
        "манифест: `{}`\nинструкции: `{}`\n",
        review.manifest_sha256, review.instructions_sha256
    ));
    text.push_str(&format!("evidence digest: `{}`\n", review.evidence_digest));
    if review.changes.is_empty() {
        text.push_str("\nизменений нет\n");
    } else {
        text.push_str("\nизменения:\n");
        for line in &review.changes {
            text.push_str(&format!("- {line}\n"));
        }
    }
    if !review.high_risk.is_empty() {
        text.push_str("\nHIGH-RISK (не одобряется автоматически):\n");
        for risk in &review.high_risk {
            text.push_str(&format!("- `{}`: {}\n", risk.path, risk.rule));
        }
    }
    text.push_str("\n```diff\n");
    text.push_str(&review.diff);
    if !review.diff.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("```\n");
    text.push_str(&format!(
        "\nприемлемо: {}\n",
        if review.acceptable { "да" } else { "нет" }
    ));
    if let Some(refusal) = &review.refusal {
        text.push_str(&format!("причина: {refusal}\n"));
    }
    if review.acceptance.status == "accepted" {
        text.push_str("уже принято: да\n");
        if let Some(via) = &review.acceptance.via {
            text.push_str(&format!("способ: {via}\n"));
        }
    }
    text
}

pub(crate) fn changed_paths(base: &Tree, candidate: Option<&Tree>) -> Vec<String> {
    let Some(candidate) = candidate else {
        return Vec::new();
    };
    let mut paths = BTreeSet::new();
    for (path, body) in candidate.iter() {
        if base.get(path).is_none_or(|old| old != body) {
            paths.insert(path.clone());
        }
    }
    for path in base.paths() {
        if !candidate.contains(path) {
            paths.insert(path.clone());
        }
    }
    paths.into_iter().collect()
}

fn classify(paths: &[String]) -> Vec<Risk> {
    let mut risks = Vec::new();
    for path in paths {
        for rule in high_risk_rules(path) {
            risks.push(Risk {
                path: path.clone(),
                rule: rule.to_string(),
            });
        }
    }
    risks
}

/// The high-risk surfaces named by M9-C. They are denied by the normal path; a separate explicit
/// review-id confirmation makes the owner see exactly what they are approving.
fn high_risk_rules(path: &str) -> Vec<&'static str> {
    let mut rules = Vec::new();
    let name = path.rsplit('/').next().unwrap_or(path);
    if name == "permissions.yaml" || name.starts_with("permissions.") {
        rules.push("permissions");
    }
    if path == "guardrails.md" {
        rules.push("guardrails");
    }
    if path == "systemprompt.md" {
        rules.push("systemprompt");
    }
    if path.starts_with("sub_agents/") {
        rules.push("sub-agents");
    }
    if path.starts_with("scripts/") {
        rules.push("scripts");
    }
    if path.starts_with("plugins/") || path.starts_with("hooks/") {
        rules.push("plugins");
    }
    if path.starts_with("tool_descriptions/") {
        rules.push("tool-descriptions");
    }
    if path.starts_with("secrets/") || path.ends_with(".pem") || path.ends_with(".key") {
        rules.push("secrets");
    }
    if matches!(
        path.rsplit('.').next(),
        Some(
            "sh" | "bash"
                | "py"
                | "js"
                | "mjs"
                | "ts"
                | "tsx"
                | "rb"
                | "pl"
                | "ps1"
                | "bat"
                | "cmd"
        )
    ) {
        rules.push("executable");
    }
    rules
}

fn acceptance_view(record: &Proposal) -> AcceptanceView {
    let mut problems = record.acceptance.problems.clone();
    let status = if record.acceptance.accepted() {
        "accepted"
    } else {
        "no"
    };
    if status == "accepted" && !problems.is_empty() {
        problems.sort();
    }
    let status = if status == "accepted" && !problems.is_empty() {
        "partial"
    } else {
        status
    };
    AcceptanceView {
        status: status.to_string(),
        at: record.acceptance.accepted_at.clone(),
        via: record.acceptance.via.clone(),
        problems,
    }
}

/// Hash a tree with its paths and lengths, so renames and concatenation cannot collide.
fn tree_sha256(tree: &Tree) -> String {
    let mut bytes = Vec::new();
    for (path, body) in tree.iter() {
        bytes.extend_from_slice(&(path.len() as u64).to_be_bytes());
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(&(body.len() as u64).to_be_bytes());
        bytes.extend_from_slice(body.as_bytes());
    }
    sha256_hex(&bytes)
}

fn digest(fields: &[(&str, String)]) -> String {
    let mut text = String::new();
    for (name, value) in fields {
        text.push_str(name);
        text.push('\0');
        text.push_str(value);
        text.push('\n');
    }
    sha256_hex(text.as_bytes())
}

fn add_evidence(
    entries: &mut Vec<Evidence>,
    missing: &mut Vec<String>,
    kind: &str,
    bundle: &Path,
    rel: Option<&str>,
) -> Option<String> {
    let rel = rel?;
    let path = match proposal::resolve_inside(bundle, rel) {
        Ok(path) => path,
        Err(err) => {
            missing.push(err);
            return None;
        }
    };
    match std::fs::read(&path) {
        Ok(bytes) => {
            let sha = sha256_hex(&bytes);
            entries.push(Evidence {
                kind: kind.to_string(),
                path: rel.to_string(),
                sha256: sha.clone(),
                bytes: bytes.len() as u64,
            });
            Some(sha)
        }
        Err(err) => {
            missing.push(format!("{rel}: {err}"));
            None
        }
    }
}

fn add_tree_evidence(
    entries: &mut Vec<Evidence>,
    missing: &mut Vec<String>,
    bundle: &Path,
    dir: &Path,
) {
    fn visit(entries: &mut Vec<Evidence>, missing: &mut Vec<String>, bundle: &Path, dir: &Path) {
        let Ok(read) = std::fs::read_dir(dir) else {
            missing.push(format!("{}: не читается", dir.display()));
            return;
        };
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for entry in children {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                missing.push(format!("{}: не читается", path.display()));
                continue;
            };
            if meta.file_type().is_symlink() {
                missing.push(format!("{}: symlink в evidence запрещён", path.display()));
                continue;
            }
            if meta.is_dir() {
                visit(entries, missing, bundle, &path);
            } else if meta.is_file() {
                let rel = path.strip_prefix(bundle).unwrap_or(&path);
                let rel = rel
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                match std::fs::read(&path) {
                    Ok(bytes) => entries.push(Evidence {
                        kind: "evidence".to_string(),
                        path: rel,
                        sha256: sha256_hex(&bytes),
                        bytes: bytes.len() as u64,
                    }),
                    Err(err) => missing.push(format!("{}: {err}", path.display())),
                }
            }
        }
    }
    visit(entries, missing, bundle, dir);
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 120 {
        line.chars().take(117).collect::<String>() + "..."
    } else {
        line.to_string()
    }
}

/// The owner act a channel belongs to, for the audit `surface` field.
fn surface_of(channel: &str) -> String {
    match channel {
        "full-auto" => "Full Auto",
        "webui" => "WebUI",
        _ => "Manual",
    }
    .to_string()
}

fn owner_identity() -> String {
    // A display label only. `HARNESS_OWNER` is deliberately ignored: process environment is
    // controlled by the executor and cannot identify the owner.
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "local-user".to_string());
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".to_string());
    format!("{user}@{host}")
}

fn promotion_root(root: &Path) -> PathBuf {
    root.join(PROMOTION_DIR)
}

fn canonical_root(root: &Path) -> String {
    std::fs::canonicalize(root)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| root.to_string_lossy().into_owned())
}

fn consent_path(root: &Path, review_id: &str) -> PathBuf {
    promotion_root(root)
        .join(CONSENTS_DIR)
        .join(format!("{review_id}.json"))
}

fn session_path(root: &Path, token: &str) -> PathBuf {
    promotion_root(root)
        .join(SESSIONS_DIR)
        .join(format!("{}.json", sha256_hex(token.as_bytes())))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| Error::internal(format!("{}: {err}", parent.display())))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))?;
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, format!("{text}\n"))
        .map_err(|err| Error::internal(format!("{}: {err}", temporary.display())))?;
    std::fs::rename(&temporary, path)
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))
}

/// `create_new` is the replay guard: one review digest gets exactly one consent file.
fn write_json_new<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| Error::internal(format!("{}: {err}", parent.display())))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))?;
    if path.exists() {
        return Err(Error::refused(
            "согласие для этого review_id уже использовано — получите новое у владельца",
        ));
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                Error::refused(
                    "согласие для этого review_id уже использовано — получите новое у владельца",
                )
            } else {
                Error::internal(format!("{}: {err}", path.display()))
            }
        })?;
    file.write_all(format!("{text}\n").as_bytes())
        .map_err(|err| Error::internal(format!("{}: {err}", path.display())))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> std::result::Result<T, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(unix)]
fn fill_random(bytes: &mut [u8]) -> Result<()> {
    use std::io::Read;

    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(bytes))
        .map_err(|err| Error::internal(format!("/dev/urandom: {err}")))
}

#[cfg(not(unix))]
fn fill_random(bytes: &mut [u8]) -> Result<()> {
    getrandom::getrandom(bytes).map_err(|err| Error::internal(format!("OS RNG: {err}")))
}

/// RFC 3339 timestamps sort lexicographically while they are in the same zone; these are.
fn plus_seconds(seconds: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    stamp(now + seconds)
}

fn stamp(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil date algorithm: days since 1970-01-01 to a calendar date.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> Tree {
        let mut tree = Tree::default();
        for (path, body) in files {
            tree.insert(path, *body).expect("tree path");
        }
        tree
    }

    #[test]
    fn a_review_digest_binds_the_candidate_and_the_inputs() {
        let base = tree(&[("systemprompt.md", "old")]);
        let candidate = tree(&[("systemprompt.md", "new")]);
        assert_ne!(tree_sha256(&base), tree_sha256(&candidate));
        assert_eq!(base.get("systemprompt.md"), Some("old"));
        assert_eq!(version_id(&base).len(), 16);
    }

    #[test]
    fn high_risk_surfaces_are_named() {
        for (path, rule) in [
            ("systemprompt.md", "systemprompt"),
            ("guardrails.md", "guardrails"),
            ("permissions.yaml", "permissions"),
            ("sub_agents/editor/AGENT.md", "sub-agents"),
            ("scripts/run.sh", "scripts"),
            ("tool_descriptions/tool_guidance.md", "tool-descriptions"),
            ("bin/install.py", "executable"),
        ] {
            let rules = high_risk_rules(path);
            assert!(rules.contains(&rule), "{path}: {rules:?}");
        }
        assert!(high_risk_rules("skills/foo/SKILL.md").is_empty());
        assert!(high_risk_rules("LongTermMEMORY.md").is_empty());
    }

    #[test]
    fn timestamps_are_utc_and_sortable() {
        assert_eq!(stamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(stamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert!(plus_seconds(60) > rfc3339_now());
    }

    #[test]
    fn a_changed_binding_digest_is_a_toctou_refusal() {
        assert!(binding_refusal("", "abc").is_ok());
        assert!(binding_refusal("abc", "abc").is_ok());
        let error = binding_refusal("abc", "def").expect_err("changed");
        assert_eq!(error.code, "TOCTOU");
        assert_eq!(error.kind, ErrorKind::Refused);
    }

    #[test]
    fn a_consent_file_is_single_use() {
        let dir = std::env::temp_dir().join(format!(
            "harness2-promotion-consent-{}-{}",
            std::process::id(),
            random_token().expect("token")
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("consent.json");
        let value = serde_json::json!({"state": "granted"});
        write_json_new(&path, &value).expect("first");
        let error = write_json_new(&path, &value).expect_err("second");
        assert_eq!(error.kind, ErrorKind::Refused);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_token_is_32_hex_characters() {
        let token = random_token().expect("token");
        assert_eq!(token.len(), 32);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(token, random_token().expect("token"));
    }
}
