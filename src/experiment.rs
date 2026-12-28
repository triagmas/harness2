//! M9-A: offline, disposable Propose → Probe → Compose experiments with an immutable manifest.
//!
//! The plan is data: two proposals (invariant and domain), a scripted probe and explicit budgets.
//! The probe runs real file operations inside disposable copies of a fixture and of the baseline
//! and candidate trees; the process never opens a provider, never spawns a shell and never writes
//! outside its own run directory. The result is published once, under `runs/<id>/experiment/`,
//! after the manifest and every artifact it names have been checked against their hashes.
//!
//! There is no OS-level isolation here. The reason the probe is safe is narrower: it offers no way
//! to execute a step, so a plan cannot reach the network or a shell, and every path it names is
//! confined to the disposable roots. `docs/m9-recursion-governance.md` records the residual risk.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as FmtWrite;
use std::fs::{File, OpenOptions};
use std::io::{Read as IoRead, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::eval_gate::{
    self, CaseResult, LoadedSuite, ObservedExpectation, Outcome, Results, RunFacts, Runner, Suite,
    SuiteCase, SuiteRef, Verdict,
};
use crate::manifest::{HARNESS_DIR, MANIFEST_FILE, Manifest as HarnessManifest};
use crate::permissions::glob_matches;
use crate::proposal::diff_text;
use crate::runs::RUNS_DIR;
use crate::tree::{Tree, normalize_rel};

/// The plan and manifest schema this module reads and writes.
pub const SCHEMA_VERSION: u32 = 1;

/// The directory under `runs/<id>/` that holds one experiment.
pub const EXPERIMENT_DIR: &str = "experiment";

/// The manifest file, relative to [`EXPERIMENT_DIR`].
pub const MANIFEST_FILE_NAME: &str = "experiment.json";

/// Unfinished publications live here, one directory per run id. The name starts with `.`, which
/// keeps them out of `runs` listings and out of `server::validate_run_id`.
pub const STAGING_DIR: &str = ".staging";

/// More cases would cost more probe roots than one offline experiment should create.
pub const MAX_CASES: usize = 8;

/// Upper bounds for a plan. A plan above them is a wrong invocation, not a blocked experiment.
pub const MAX_WALL_SECS: u64 = 300;
pub const MAX_FILES: u64 = 1_024;
pub const MAX_REQUESTS: u64 = 4_096;
pub const MAX_DISK_BYTES: u64 = 64 * 1024 * 1024;

/// The part of the disk/file budget kept for finalization (guard after, diff, manifest). Probe
/// operations stop before it, so a blocked run can always publish its reason and evidence.
const FINAL_RESERVE_BYTES: u64 = 512 * 1024;
const FINAL_RESERVE_FILES: u64 = 16;

/// A fixture is copied into every probe root and into the evidence, so it stays small on purpose.
const MAX_FIXTURE_FILES: usize = 1_024;
const MAX_FIXTURE_BYTES: u64 = 4 * 1024 * 1024;

/// A plan is hand-written data: 256 KiB is far more than any real plan, and the limit is applied
/// to the file metadata before a single byte is read into memory.
pub const MAX_PLAN_BYTES: u64 = 256 * 1024;

/// The one taint label M9-A writes: nothing in the run has been reviewed by a person.
pub const TAINT_UNVERIFIED: &str = "unverified";

const RUNNER: &str = "harness experiment";
const MANIFEST_MAX_BYTES: u64 = 4 * 1024 * 1024;
const EVIDENCE_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// The state of one candidate. M9-A writes `proposed`, `verified`, `rejected` and `blocked`;
/// `provisional` and `promoted` belong to M9-B and are not produced here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Proposed,
    Verified,
    Provisional,
    Promoted,
    Rejected,
    Blocked,
    Corrupt,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Proposed => "proposed",
            Status::Verified => "verified",
            Status::Provisional => "provisional",
            Status::Promoted => "promoted",
            Status::Rejected => "rejected",
            Status::Blocked => "blocked",
            Status::Corrupt => "corrupt",
        }
    }
}

/// The gate verdict stored in the manifest. `None` means "no offline eval was configured".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateVerdict {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "INCONCLUSIVE")]
    Inconclusive,
    #[serde(rename = "none")]
    None,
}

impl GateVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            GateVerdict::Pass => "PASS",
            GateVerdict::Fail => "FAIL",
            GateVerdict::Inconclusive => "INCONCLUSIVE",
            GateVerdict::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    Invariant,
    Domain,
}

impl Zone {
    fn as_str(self) -> &'static str {
        match self {
            Zone::Invariant => "invariant",
            Zone::Domain => "domain",
        }
    }
}

/// Budget limits as the plan declares them. `spend_cents` is accepted only as zero: M9-A is an
/// offline experiment, and a live provider is not one of its modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetLimits {
    #[serde(default = "default_wall_secs")]
    pub wall_secs: u64,
    #[serde(default = "default_files")]
    pub files: u64,
    #[serde(default = "default_requests")]
    pub requests: u64,
    #[serde(default = "default_disk_bytes")]
    pub disk_bytes: u64,
    #[serde(default)]
    pub spend_cents: u64,
}

impl Default for BudgetLimits {
    fn default() -> Self {
        BudgetLimits {
            wall_secs: default_wall_secs(),
            files: default_files(),
            requests: default_requests(),
            disk_bytes: default_disk_bytes(),
            spend_cents: 0,
        }
    }
}

fn default_wall_secs() -> u64 {
    60
}
fn default_files() -> u64 {
    256
}
fn default_requests() -> u64 {
    64
}
fn default_disk_bytes() -> u64 {
    16 * 1024 * 1024
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetUsed {
    pub time_secs: u64,
    pub files: u64,
    pub requests: u64,
    pub disk_bytes: u64,
    pub spend_cents: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetReport {
    pub limits: BudgetLimits,
    pub used: BudgetUsed,
}

/// The declarative input. Everything the run needs is here or in the files it points at: no
/// environment variable and no provider configuration takes part.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub schema_version: u32,
    pub id: String,
    pub task: String,
    pub fixture: String,
    #[serde(default)]
    pub suite: Option<String>,
    pub proposals: Vec<ProposalSpec>,
    pub probe: Probe,
    #[serde(default)]
    pub budgets: BudgetLimits,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalSpec {
    pub zone: Zone,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub steps: Vec<ProbeStep>,
}

/// One probe operation. There is deliberately no `exec`, `shell` or `network` variant.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ProbeStep {
    Write { path: String, content: String },
    CopyHarness { from: String, to: String },
    Read { path: String, id: String },
    Sha256 { path: String, id: String },
}

impl ProbeStep {
    fn op(&self) -> &'static str {
        match self {
            ProbeStep::Write { .. } => "write",
            ProbeStep::CopyHarness { .. } => "copy_harness",
            ProbeStep::Read { .. } => "read",
            ProbeStep::Sha256 { .. } => "sha256",
        }
    }
}

/// The input half of the manifest: what the plan said, frozen by content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalRecord {
    pub schema_version: u32,
    pub zone: String,
    pub path: String,
    pub content_sha256: String,
    pub proposal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub path: String,
    pub kind: String,
    pub sha256: String,
    pub runner: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteRefManifest {
    pub id: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub requests: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerdictReport {
    pub gate: GateVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
}

/// The immutable record of one experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentManifest {
    pub schema_version: u32,
    pub baseline_id: String,
    pub candidate_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<SuiteRefManifest>,
    pub evidence: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_candidate_id: Option<String>,
    pub producer: Producer,
    pub budget: BudgetReport,
    pub taint: Vec<String>,
    pub status: Status,
    pub verdict: VerdictReport,
    pub created_at: String,
    pub notes: String,
}

/// What a completed (or blocked) publication returned to the caller.
pub struct RunOutcome {
    pub run: String,
    pub evidence_dir: PathBuf,
    pub manifest: ExperimentManifest,
    pub text: String,
}

/// What the verifier concluded. `problems` empty means the publication is intact and its status is
/// consistent with its evidence; the status itself may still be `blocked` or `rejected`.
pub struct VerifyOutcome {
    pub run: String,
    pub evidence_dir: PathBuf,
    pub manifest: ExperimentManifest,
    pub problems: Vec<String>,
}

pub enum RunError {
    /// Wrong invocation or unusable plan: nothing was created.
    Usage(String),
    /// The run could not be published. `staging` names the hidden directory if one exists.
    Failed {
        message: String,
        staging: Option<PathBuf>,
    },
}

pub enum VerifyError {
    Usage(String),
    Invalid(Vec<String>),
}

/// What can interrupt the probe phase. Everything here becomes `blocked`, never a panic and never
/// a partially successful publication.
#[derive(Debug)]
enum Failure {
    Budget(String),
    Policy(String),
    Io(String),
}

impl Failure {
    fn reason(self) -> String {
        match self {
            Failure::Budget(message) | Failure::Policy(message) | Failure::Io(message) => message,
        }
    }
}

/// Which ceiling applies: probe operations leave the finalization reserve untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Probe,
    Finalize,
}

struct Ledger {
    limits: BudgetLimits,
    start: Instant,
    files: u64,
    bytes: u64,
    requests: u64,
}

impl Ledger {
    fn new(limits: BudgetLimits) -> Ledger {
        Ledger {
            limits,
            start: Instant::now(),
            files: 0,
            bytes: 0,
            requests: 0,
        }
    }

    fn used(&self) -> BudgetUsed {
        BudgetUsed {
            time_secs: self.start.elapsed().as_secs(),
            files: self.files,
            requests: self.requests,
            disk_bytes: self.bytes,
            spend_cents: 0,
        }
    }

    fn check_deadline(&self) -> Result<(), Failure> {
        let elapsed = self.start.elapsed().as_secs();
        if elapsed > self.limits.wall_secs {
            return Err(Failure::Budget(format!(
                "wall time exhausted: {elapsed}s > {}s",
                self.limits.wall_secs
            )));
        }
        Ok(())
    }

    fn charge_request(&mut self) -> Result<(), Failure> {
        if self.requests + 1 > self.limits.requests {
            return Err(Failure::Budget(format!(
                "request budget exhausted: {}/{}",
                self.requests, self.limits.requests
            )));
        }
        self.requests += 1;
        self.check_deadline()
    }

    fn charge_write(&mut self, bytes: u64, created: bool, phase: Phase) -> Result<(), Failure> {
        let (file_cap, byte_cap) = match phase {
            Phase::Probe => (
                self.limits.files.saturating_sub(FINAL_RESERVE_FILES),
                self.limits.disk_bytes.saturating_sub(FINAL_RESERVE_BYTES),
            ),
            Phase::Finalize => (
                self.limits.files + FINAL_RESERVE_FILES,
                self.limits.disk_bytes + FINAL_RESERVE_BYTES,
            ),
        };
        if created && self.files + 1 > file_cap {
            return Err(Failure::Budget(format!(
                "file budget exhausted: {}/{} (reserve {FINAL_RESERVE_FILES})",
                self.files, file_cap
            )));
        }
        if self.bytes + bytes > byte_cap {
            return Err(Failure::Budget(format!(
                "disk budget exhausted: {} + {bytes} > {byte_cap} bytes",
                self.bytes
            )));
        }
        if created {
            self.files += 1;
        }
        self.bytes += bytes;
        self.check_deadline()
    }
}

/// Writes evidence once into a staging directory and keeps every hash it promised.
struct EvidenceWriter {
    root: PathBuf,
    ledger: Ledger,
    evidence: Vec<Evidence>,
    written: BTreeSet<String>,
}

impl EvidenceWriter {
    fn new(root: PathBuf, limits: BudgetLimits) -> EvidenceWriter {
        EvidenceWriter {
            root,
            ledger: Ledger::new(limits),
            evidence: Vec::new(),
            written: BTreeSet::new(),
        }
    }

    fn evidence(&self) -> &[Evidence] {
        &self.evidence
    }

    fn used(&self) -> BudgetUsed {
        self.ledger.used()
    }

    fn check_deadline(&mut self) -> Result<(), Failure> {
        self.ledger.check_deadline()
    }

    fn charge_request(&mut self) -> Result<(), Failure> {
        self.ledger.charge_request()
    }

    fn charge_write(&mut self, bytes: u64, created: bool, phase: Phase) -> Result<(), Failure> {
        self.ledger.charge_write(bytes, created, phase)
    }

    fn write(&mut self, rel: &str, bytes: &[u8], kind: &str) -> Result<(), Failure> {
        self.write_inner(rel, bytes, kind, Phase::Probe, true)
    }

    fn write_final(&mut self, rel: &str, bytes: &[u8], kind: &str) -> Result<(), Failure> {
        self.write_inner(rel, bytes, kind, Phase::Finalize, true)
    }

    /// The manifest is written last and never lists itself: a file cannot contain its own hash.
    fn write_manifest(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.write_inner(
            MANIFEST_FILE_NAME,
            bytes,
            "manifest",
            Phase::Finalize,
            false,
        )
    }

    fn write_inner(
        &mut self,
        rel: &str,
        bytes: &[u8],
        kind: &str,
        phase: Phase,
        listed: bool,
    ) -> Result<(), Failure> {
        let rel = safe_rel(rel).map_err(Failure::Policy)?;
        if !self.written.insert(rel.clone()) {
            return Err(Failure::Policy(format!(
                "evidence path already written: {rel}"
            )));
        }
        self.ledger.charge_write(bytes.len() as u64, true, phase)?;
        let target = prepare_new(&self.root, &rel, false)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
        file.write_all(bytes)
            .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
        file.sync_all()
            .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
        if listed {
            self.evidence.push(Evidence {
                path: rel,
                kind: kind.to_string(),
                sha256: sha256_hex(bytes),
                runner: RUNNER.to_string(),
            });
        }
        Ok(())
    }
}

/// A disposable root. Removed on drop; the name is unique to this process and this call.
struct WorkDir {
    root: PathBuf,
}

static WORK_COUNTER: AtomicU64 = AtomicU64::new(0);

impl WorkDir {
    fn create() -> Result<WorkDir, Failure> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let counter = WORK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "harness2-m9a-{}-{nanos}-{counter}",
            std::process::id()
        ));
        std::fs::create_dir(&root)
            .map_err(|err| Failure::Io(format!("{}: {err}", root.display())))?;
        let root = std::fs::canonicalize(&root)
            .map_err(|err| Failure::Io(format!("{}: {err}", root.display())))?;
        Ok(WorkDir { root })
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct FixtureFile {
    rel: String,
    bytes: Vec<u8>,
}

struct PlanInputs<'a> {
    plan: &'a Plan,
    plan_bytes: &'a [u8],
    harness_bytes: &'a [u8],
    base: &'a Tree,
    candidate: &'a Tree,
    records: &'a [ProposalRecord],
    fixture: &'a [FixtureFile],
    guard_before: &'a Guard,
    suite: Option<&'a LoadedSuite>,
    cases: &'a [Option<&'a SuiteCase>],
}

struct ProbeInput<'a> {
    side: &'a str,
    case_label: &'a str,
    case_dir: &'a str,
    tree: &'a Tree,
    tree_id: &'a str,
}

#[derive(Serialize)]
struct Trace {
    schema_version: u32,
    side: String,
    case: String,
    tree_id: String,
    steps: Vec<StepTrace>,
    observations: Vec<Observation>,
    requests: u64,
    bytes: u64,
}

#[derive(Serialize)]
struct StepTrace {
    index: usize,
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize)]
struct Observation {
    id: String,
    observed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeIndex {
    schema_version: u32,
    id: String,
    files: Vec<TreeFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeFile {
    path: String,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Guard {
    schema_version: u32,
    entries: Vec<GuardEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardEntry {
    path: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

/// What the planner predicted the plan would create. Compared with the declared budgets before the
/// first probe root exists, so an impossible plan is `blocked` without touching anything.
struct Estimate {
    files: u64,
    bytes: u64,
    requests: u64,
}

// ---------------------------------------------------------------------------------------------
// Hashing and identity
// ---------------------------------------------------------------------------------------------

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn tree_sha256(tree: &Tree) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"harness2.tree.sha256.v1\0");
    for (path, body) in tree.iter() {
        hasher.update((path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update((body.len() as u64).to_le_bytes());
        hasher.update(body.as_bytes());
    }
    let mut out = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn proposal_id(zone: &str, path: &str, content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"harness2.proposal.v1\0");
    for field in [zone, path, content] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    let mut out = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

/// A path a plan or a manifest may name: relative, normalized, one path component at a time, and
/// valid on Windows too. Rejecting here is what keeps `..`, drive prefixes and reparse aliases out
/// of the probe before it has any side effect.
pub(crate) fn safe_rel(rel: &str) -> Result<String, String> {
    // `normalize_rel` trims trailing whitespace, which would silently turn a Windows-invalid
    // `note ` into `note` before `component_ok` sees it. Refuse the original spelling first.
    // Windows-only: a dot or a space at the end is an ordinary name on Unix.
    #[cfg(windows)]
    if rel.trim_end_matches(['.', ' ']).len() != rel.len() {
        return Err(format!(
            "path {rel:?} ends with a dot or a space, which Windows strips"
        ));
    }
    // `normalize_rel` accepts Windows separators by design for the harness tree; an experiment
    // plan must name one path on every platform, so a backslash is refused outright here.
    if rel.contains('\\') {
        return Err(format!("path {rel:?} uses a Windows separator"));
    }
    let normalized = normalize_rel(rel)?;
    let mut out = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            return Err(format!("path {rel:?} has an empty component"));
        }
        component_ok(part)?;
        out.push(part);
    }
    if out.is_empty() {
        return Err("empty path".to_string());
    }
    Ok(out.join("/"))
}

/// A component has to mean the same file on every platform this harness runs on.
pub(crate) fn component_ok(part: &str) -> Result<(), String> {
    if part.contains('\\') || part.contains(':') || part.contains('\0') {
        return Err(format!("path component {part:?} is not portable"));
    }
    if part.chars().any(char::is_control) {
        return Err(format!("path component {part:?} holds a control character"));
    }
    #[cfg(windows)]
    {
        let trimmed = part.trim_end_matches(['.', ' ']);
        if trimmed.len() != part.len() {
            return Err(format!(
                "path component {part:?} ends with a dot or a space, which Windows strips"
            ));
        }
        let base = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
        const RESERVED: [&str; 22] = [
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        if RESERVED.contains(&base.as_str()) {
            return Err(format!(
                "path component {part:?} is a reserved Windows device name"
            ));
        }
    }
    Ok(())
}

/// True for a symlink and, on Windows, for every reparse point (junctions and directory links are
/// reparse points but are not `is_symlink`).
pub(crate) fn metadata_is_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn metadata_is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink() || metadata_is_reparse(meta)
}

/// Open for reading without following a symbolic link at the final component. On Unix this uses
/// `O_NOFOLLOW`; on Windows the caller has already rejected reparse points and the open itself is
/// told to open a reparse point rather than its target. The descriptor metadata is re-checked by
/// the caller, so a swap between the metadata check and this open cannot turn into an unbounded or
/// non-regular read.
pub(crate) fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
const O_NOFOLLOW: i32 = 0x100;
#[cfg(all(
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))
))]
const O_NOFOLLOW: i32 = 0;

/// A bounded read from an already-open descriptor. A file that grows past the limit, or changes
/// size between `fstat` and the read, is an explicit error rather than a larger allocation.
fn read_stream_exact<R: IoRead>(
    mut reader: R,
    expected: u64,
    max: u64,
    what: &str,
) -> Result<Vec<u8>, String> {
    let capacity = usize::try_from(expected.min(max)).unwrap_or(0);
    let mut out = Vec::with_capacity(capacity);
    let read = reader
        .by_ref()
        .take(max.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|err| format!("{what}: {err}"))? as u64;
    if read > max {
        return Err(format!(
            "{what} grew past the {max}-byte limit while reading; refusing the rest"
        ));
    }
    if read != expected {
        return Err(format!(
            "{what} changed size while reading ({expected} -> {read} bytes)"
        ));
    }
    Ok(out)
}

/// Read one regular file with the size check before allocation. `refused before reading` is the
/// explicit policy error a plan or a fixture gets when its metadata already exceeds `max`.
fn read_regular_bounded(path: &Path, max: u64, what: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if metadata_is_link(&meta) {
        return Err(format!(
            "{what} {}: symlink or reparse point is not readable here",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!("{what} {}: not a regular file", path.display()));
    }
    if meta.len() > max {
        return Err(format!(
            "{what} {} is {} bytes, above the {max}-byte limit; refused before reading",
            path.display(),
            meta.len()
        ));
    }
    let file = open_no_follow(path).map_err(|err| format!("{what} {}: {err}", path.display()))?;
    let opened = file
        .metadata()
        .map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if metadata_is_link(&opened) || !opened.is_file() {
        return Err(format!(
            "{what} {}: opened object is not a regular file",
            path.display()
        ));
    }
    if opened.len() > max {
        return Err(format!(
            "{what} {} is {} bytes, above the {max}-byte limit; refused before reading",
            path.display(),
            opened.len()
        ));
    }
    read_stream_exact(&file, opened.len(), max, what)
}

fn require_plain_dir(path: &Path, what: &str) -> Result<(), Failure> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|err| Failure::Io(format!("{}: {err}", path.display())))?;
    if metadata_is_link(&meta) {
        return Err(Failure::Policy(format!(
            "{}: {what} is a symlink or reparse point; refusing to use it",
            path.display()
        )));
    }
    if !meta.is_dir() {
        return Err(Failure::Policy(format!(
            "{}: {what} is not a plain directory",
            path.display()
        )));
    }
    Ok(())
}

/// Create a file inside `root`, refusing every escape. The components are walked one by one, so a
/// symlink or a Windows reparse point is seen for what it is instead of being followed.
fn prepare_new(root: &Path, rel: &str, overwrite: bool) -> Result<PathBuf, Failure> {
    let rel = safe_rel(rel).map_err(Failure::Policy)?;
    let parts: Vec<&str> = rel.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len() - 1] {
        current.push(part);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(Failure::Policy(format!(
                        "{}: symlink or reparse point inside the disposable root",
                        current.display()
                    )));
                }
                if !meta.is_dir() {
                    return Err(Failure::Policy(format!(
                        "{}: not a directory",
                        current.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)
                    .map_err(|err| Failure::Io(format!("{}: {err}", current.display())))?;
                let meta = std::fs::symlink_metadata(&current)
                    .map_err(|err| Failure::Io(format!("{}: {err}", current.display())))?;
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(Failure::Policy(format!(
                        "{}: created path is not a plain directory",
                        current.display()
                    )));
                }
            }
            Err(err) => {
                return Err(Failure::Io(format!("{}: {err}", current.display())));
            }
        }
    }
    let target = root.join(&rel);
    match std::fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(Failure::Policy(format!(
                    "{}: refusing to write through a symlink",
                    target.display()
                )));
            }
            if meta.is_dir() {
                return Err(Failure::Policy(format!(
                    "{}: is a directory",
                    target.display()
                )));
            }
            if !overwrite {
                return Err(Failure::Policy(format!(
                    "{}: refusing to overwrite an existing file",
                    target.display()
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(Failure::Io(format!("{}: {err}", target.display()))),
    }
    Ok(target)
}

/// Read a regular file inside `root` without following any link on the way.
fn read_within(root: &Path, rel: &str) -> Result<Vec<u8>, Failure> {
    let rel = safe_rel(rel).map_err(Failure::Policy)?;
    let parts: Vec<&str> = rel.split('/').collect();
    let mut current = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        current.push(part);
        let meta = std::fs::symlink_metadata(&current)
            .map_err(|err| Failure::Io(format!("{}: {err}", current.display())))?;
        if meta.file_type().is_symlink() {
            return Err(Failure::Policy(format!(
                "{}: symlink or reparse point is not readable here",
                current.display()
            )));
        }
        let last = index + 1 == parts.len();
        if last && !meta.is_file() {
            return Err(Failure::Policy(format!(
                "{}: not a regular file",
                current.display()
            )));
        }
        if !last && !meta.is_dir() {
            return Err(Failure::Policy(format!(
                "{}: not a directory",
                current.display()
            )));
        }
    }
    read_regular_bounded(&current, EVIDENCE_MAX_BYTES, "file").map_err(Failure::Policy)
}

// ---------------------------------------------------------------------------------------------
// Plan and composition
// ---------------------------------------------------------------------------------------------

fn validate_id(value: &str, what: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 64 {
        return Err(format!("{what} must be 1..=64 characters, got {value:?}"));
    }
    if value.starts_with('.') {
        return Err(format!("{what} must not start with a dot: {value:?}"));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "{what} may contain only ASCII letters, digits, '.', '-' and '_': {value:?}"
        ));
    }
    Ok(())
}

/// Resolve the plan file without following a link at its final component. The parent directory is
/// canonicalized (it is the trust anchor for the fixture and suite), but the file itself must be a
/// plain regular file; a symlink is a wrong invocation, not a redirect.
fn resolve_plan_file(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("plan {} has no file name", path.display()))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let plan_dir = std::fs::canonicalize(parent)
        .map_err(|err| format!("plan directory {}: {err}", parent.display()))?;
    if !plan_dir.is_dir() {
        return Err(format!(
            "plan directory {}: not a directory",
            plan_dir.display()
        ));
    }
    let plan_path = plan_dir.join(name);
    let meta = std::fs::symlink_metadata(&plan_path)
        .map_err(|err| format!("{}: {err}", plan_path.display()))?;
    if metadata_is_link(&meta) {
        return Err(format!(
            "{}: symlink or reparse point; a plan must be a regular file",
            plan_path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", plan_path.display()));
    }
    Ok((plan_path, plan_dir))
}

fn resolve_plan_path(plan_dir: &Path, rel: &str, what: &str) -> Result<PathBuf, String> {
    let rel = safe_rel(rel).map_err(|err| format!("{what}: {err}"))?;
    let joined = plan_dir.join(&rel);
    let canonical = std::fs::canonicalize(&joined)
        .map_err(|err| format!("{what} {}: {err}", joined.display()))?;
    if !canonical.starts_with(plan_dir) {
        return Err(format!("{what} {rel:?} escapes the plan directory"));
    }
    Ok(canonical)
}

fn validate_budgets(limits: &BudgetLimits) -> Result<(), String> {
    if limits.wall_secs == 0 || limits.wall_secs > MAX_WALL_SECS {
        return Err(format!(
            "budgets.wall_secs must be 1..={MAX_WALL_SECS}, got {}",
            limits.wall_secs
        ));
    }
    if limits.files == 0 || limits.files > MAX_FILES {
        return Err(format!(
            "budgets.files must be 1..={MAX_FILES}, got {}",
            limits.files
        ));
    }
    if limits.requests == 0 || limits.requests > MAX_REQUESTS {
        return Err(format!(
            "budgets.requests must be 1..={MAX_REQUESTS}, got {}",
            limits.requests
        ));
    }
    if limits.disk_bytes == 0 || limits.disk_bytes > MAX_DISK_BYTES {
        return Err(format!(
            "budgets.disk_bytes must be 1..={MAX_DISK_BYTES}, got {}",
            limits.disk_bytes
        ));
    }
    if limits.spend_cents != 0 {
        return Err(
            "budgets.spend_cents must be 0: M9-A is an offline experiment, a live provider is not \
             one of its modes"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_plan(plan: &Plan, plan_dir: &Path) -> Result<(), String> {
    if plan.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "plan schema_version must be {SCHEMA_VERSION}, got {}",
            plan.schema_version
        ));
    }
    validate_id(&plan.id, "plan id")?;
    if plan.task.trim().is_empty() {
        return Err("plan task must not be empty".to_string());
    }
    validate_budgets(&plan.budgets)?;
    if plan.proposals.len() != 2 {
        return Err(format!(
            "plan needs exactly two proposals (invariant and domain), got {}",
            plan.proposals.len()
        ));
    }
    let mut zones = BTreeSet::new();
    for proposal in &plan.proposals {
        if !zones.insert(proposal.zone.as_str()) {
            return Err(format!(
                "plan has more than one {} proposal",
                proposal.zone.as_str()
            ));
        }
    }
    if zones.len() != 2 {
        return Err("plan needs one invariant and one domain proposal".to_string());
    }
    if plan.probe.steps.is_empty() {
        return Err("plan probe.steps must not be empty".to_string());
    }
    let fixture = resolve_plan_path(plan_dir, &plan.fixture, "fixture")?;
    if !fixture.is_dir() {
        return Err(format!("fixture {}: not a directory", fixture.display()));
    }
    if let Some(suite) = &plan.suite {
        let path = resolve_plan_path(plan_dir, suite, "suite")?;
        if !path.is_file() {
            return Err(format!("suite {}: not a file", path.display()));
        }
    }
    Ok(())
}

fn compose(
    base: &Tree,
    plan: &Plan,
    harness: &HarnessManifest,
) -> Result<(Tree, Vec<ProposalRecord>), String> {
    let mut tree = base.clone();
    let mut records = Vec::new();
    for proposal in &plan.proposals {
        let path = safe_rel(&proposal.path).map_err(|err| format!("proposal path: {err}"))?;
        if path == MANIFEST_FILE || path == "permissions.yaml" || path.starts_with("sub_agents/") {
            return Err(format!(
                "proposal path {path:?} is trusted configuration; M9-A composes only editable \
                 invariant/domain files"
            ));
        }
        if !harness.editable.is_empty()
            && !harness
                .editable
                .iter()
                .any(|pattern| glob_matches(pattern, &path))
        {
            return Err(format!(
                "proposal path {path:?} is not covered by the manifest editable globs {:?}",
                harness.editable
            ));
        }
        if records
            .iter()
            .any(|record: &ProposalRecord| record.path == path)
        {
            return Err(format!("both proposals write {path:?}"));
        }
        tree.insert(&path, proposal.content.clone())
            .map_err(|err| format!("proposal path: {err}"))?;
        records.push(ProposalRecord {
            schema_version: SCHEMA_VERSION,
            zone: proposal.zone.as_str().to_string(),
            path,
            content_sha256: sha256_hex(proposal.content.as_bytes()),
            proposal_id: proposal_id(proposal.zone.as_str(), &proposal.path, &proposal.content),
        });
    }
    Ok((tree, records))
}

fn validate_probe_script(plan: &Plan, base: &Tree, candidate: &Tree) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for step in &plan.probe.steps {
        match step {
            ProbeStep::Write { path, .. } => {
                safe_rel(path).map_err(|err| format!("probe write: {err}"))?;
            }
            ProbeStep::CopyHarness { from, to } => {
                safe_rel(from).map_err(|err| format!("probe copy_harness.from: {err}"))?;
                safe_rel(to).map_err(|err| format!("probe copy_harness.to: {err}"))?;
                if !base.contains(from) || !candidate.contains(from) {
                    return Err(format!(
                        "probe copy_harness.from {from:?} must exist in both the baseline and the \
                         candidate tree"
                    ));
                }
            }
            ProbeStep::Read { path, id } | ProbeStep::Sha256 { path, id } => {
                safe_rel(path).map_err(|err| format!("probe {err}"))?;
                validate_id(id, "probe observation id")?;
                if !ids.insert(id.clone()) {
                    return Err(format!("duplicate probe observation id {id:?}"));
                }
            }
        }
    }
    Ok(())
}

fn load_fixture(plan_dir: &Path, rel: &str) -> Result<Vec<FixtureFile>, String> {
    let dir = resolve_plan_path(plan_dir, rel, "fixture")?;
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut stack = vec![(dir.clone(), String::new())];
    while let Some((current, prefix)) = stack.pop() {
        let entries =
            std::fs::read_dir(&current).map_err(|err| format!("{}: {err}", current.display()))?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|err| format!("{}: {err}", current.display()))?;
            names.push(entry.file_name());
        }
        names.sort();
        for name in names {
            let path = current.join(&name);
            let name = name.to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "{}: symlinks and reparse points are not allowed in a fixture",
                    path.display()
                ));
            }
            // A junction is a directory to `file_type`; canonicalization is what sees it.
            let canonical =
                std::fs::canonicalize(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            if canonical != path {
                return Err(format!(
                    "{}: fixture entry resolves elsewhere (symlink or reparse point)",
                    path.display()
                ));
            }
            if meta.is_dir() {
                stack.push((path, rel));
                continue;
            }
            if !meta.is_file() {
                return Err(format!("{}: not a regular file", path.display()));
            }
            safe_rel(&rel).map_err(|err| format!("fixture: {err}"))?;
            if files.len() + 1 > MAX_FIXTURE_FILES {
                return Err(format!(
                    "fixture is limited to {MAX_FIXTURE_FILES} files; refusing {rel:?} before reading"
                ));
            }
            let remaining = MAX_FIXTURE_BYTES.saturating_sub(total);
            if meta.len() > remaining {
                return Err(format!(
                    "fixture file {rel:?} is {} bytes, but only {remaining} of {MAX_FIXTURE_BYTES} bytes remain; refused before reading",
                    meta.len()
                ));
            }
            let bytes = read_regular_bounded(&path, remaining, &format!("fixture file {rel:?}"))?;
            total += bytes.len() as u64;
            files.push(FixtureFile { rel, bytes });
        }
    }
    files.sort_by(|left, right| left.rel.cmp(&right.rel));
    Ok(files)
}

// ---------------------------------------------------------------------------------------------
// Trusted guard
// ---------------------------------------------------------------------------------------------

fn trusted_guard(root: &Path, harness: &HarnessManifest) -> Result<Guard, Failure> {
    let mut entries = Vec::new();
    collect_guard(root, HARNESS_DIR, &mut entries)?;
    let library = root.join("library").join("harness");
    if library.exists() {
        collect_guard(root, "library/harness", &mut entries)?;
    }
    let instructions = safe_rel(&harness.project_instructions).map_err(Failure::Policy)?;
    if !instructions.starts_with(".harness/") && root.join(&instructions).exists() {
        collect_guard(root, &instructions, &mut entries)?;
    }
    if root.join("LongTermMEMORY.md").exists() {
        collect_guard(root, "LongTermMEMORY.md", &mut entries)?;
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(Guard {
        schema_version: SCHEMA_VERSION,
        entries,
    })
}

fn collect_guard(root: &Path, rel: &str, entries: &mut Vec<GuardEntry>) -> Result<(), Failure> {
    let rel = safe_rel(rel).map_err(Failure::Policy)?;
    let path = root.join(&rel);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Ok(());
    };
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(&path)
            .map(|target| target.display().to_string())
            .unwrap_or_default();
        entries.push(GuardEntry {
            path: rel,
            kind: "symlink".to_string(),
            sha256: None,
            target: Some(target),
        });
        return Ok(());
    }
    let canonical = std::fs::canonicalize(&path)
        .map_err(|err| Failure::Io(format!("{}: {err}", path.display())))?;
    if canonical != path {
        entries.push(GuardEntry {
            path: rel,
            kind: "symlink".to_string(),
            sha256: None,
            target: Some(canonical.display().to_string()),
        });
        return Ok(());
    }
    if meta.is_dir() {
        entries.push(GuardEntry {
            path: rel.clone(),
            kind: "dir".to_string(),
            sha256: None,
            target: None,
        });
        let entries_on_disk = std::fs::read_dir(&path)
            .map_err(|err| Failure::Io(format!("{}: {err}", path.display())))?;
        let mut names = Vec::new();
        for entry in entries_on_disk {
            let entry = entry.map_err(|err| Failure::Io(format!("{}: {err}", path.display())))?;
            names.push(entry.file_name());
        }
        names.sort();
        for name in names {
            let name = name.to_string_lossy().into_owned();
            collect_guard(root, &format!("{rel}/{name}"), entries)?;
        }
        return Ok(());
    }
    if meta.is_file() {
        let bytes = std::fs::read(&path)
            .map_err(|err| Failure::Io(format!("{}: {err}", path.display())))?;
        entries.push(GuardEntry {
            path: rel,
            kind: "file".to_string(),
            sha256: Some(sha256_hex(&bytes)),
            target: None,
        });
        return Ok(());
    }
    entries.push(GuardEntry {
        path: rel,
        kind: "other".to_string(),
        sha256: None,
        target: None,
    });
    Ok(())
}

fn guard_bytes(guard: &Guard) -> Vec<u8> {
    pretty_bytes(guard)
}

fn first_guard_difference(before: &Guard, after: &Guard) -> Option<String> {
    for (left, right) in before.entries.iter().zip(after.entries.iter()) {
        if left != right {
            return Some(format!(
                "{} changed ({} -> {})",
                left.path, left.kind, right.kind
            ));
        }
    }
    if before.entries.len() != after.entries.len() {
        return Some(format!(
            "trusted entry count changed: {} -> {}",
            before.entries.len(),
            after.entries.len()
        ));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Probe execution
// ---------------------------------------------------------------------------------------------

fn run_probe(
    writer: &mut EvidenceWriter,
    work: &Path,
    input: &ProbeInput<'_>,
    fixture: &[FixtureFile],
    steps: &[ProbeStep],
) -> Result<Trace, Failure> {
    let probe_root = work.join(format!("{}-{}", input.side, input.case_dir));
    std::fs::create_dir(&probe_root)
        .map_err(|err| Failure::Io(format!("{}: {err}", probe_root.display())))?;
    let probe_root = std::fs::canonicalize(&probe_root)
        .map_err(|err| Failure::Io(format!("{}: {err}", probe_root.display())))?;
    let project = probe_root.join("project");
    let harness = probe_root.join(".harness");
    std::fs::create_dir(&project)
        .map_err(|err| Failure::Io(format!("{}: {err}", project.display())))?;
    std::fs::create_dir(&harness)
        .map_err(|err| Failure::Io(format!("{}: {err}", harness.display())))?;
    let project = std::fs::canonicalize(&project)
        .map_err(|err| Failure::Io(format!("{}: {err}", project.display())))?;
    let harness = std::fs::canonicalize(&harness)
        .map_err(|err| Failure::Io(format!("{}: {err}", harness.display())))?;

    // The side's own tree, materialized as real files: `copy_harness` reads them through the same
    // containment checks as everything else, so the probe exercises real I/O, not an in-memory map.
    for (path, body) in input.tree.iter() {
        let rel = safe_rel(path).map_err(Failure::Policy)?;
        writer.charge_write(body.len() as u64, true, Phase::Probe)?;
        let target = prepare_new(&harness, &rel, false)?;
        std::fs::write(&target, body.as_bytes())
            .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
    }
    for file in fixture {
        writer.charge_write(file.bytes.len() as u64, true, Phase::Probe)?;
        let target = prepare_new(&project, &file.rel, false)?;
        std::fs::write(&target, &file.bytes)
            .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
    }

    let mut trace = Trace {
        schema_version: SCHEMA_VERSION,
        side: input.side.to_string(),
        case: input.case_label.to_string(),
        tree_id: input.tree_id.to_string(),
        steps: Vec::new(),
        observations: Vec::new(),
        requests: 0,
        bytes: 0,
    };
    let mut written = BTreeSet::new();
    for (index, step) in steps.iter().enumerate() {
        writer.check_deadline()?;
        writer.charge_request()?;
        let mut item = StepTrace {
            index,
            op: step.op(),
            path: None,
            from: None,
            to: None,
            id: None,
            bytes: 0,
            sha256: String::new(),
        };
        match step {
            ProbeStep::Write { path, content } => {
                let rel = safe_rel(path).map_err(Failure::Policy)?;
                // A file that already exists — in the fixture or from an earlier step — is
                // overwritten, so only genuinely new files are charged to the file budget.
                let new_file = !project_has(&project, &rel) && !written.contains(&rel);
                writer.charge_write(content.len() as u64, new_file, Phase::Probe)?;
                let target = prepare_new(&project, &rel, true)?;
                std::fs::write(&target, content.as_bytes())
                    .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
                written.insert(rel.clone());
                item.path = Some(rel);
                item.bytes = content.len() as u64;
                item.sha256 = sha256_hex(content.as_bytes());
                trace.bytes += content.len() as u64;
            }
            ProbeStep::CopyHarness { from, to } => {
                let from = safe_rel(from).map_err(Failure::Policy)?;
                let to = safe_rel(to).map_err(Failure::Policy)?;
                let bytes = read_within(&harness, &from)?;
                let new_file = !project_has(&project, &to) && !written.contains(&to);
                writer.charge_write(bytes.len() as u64, new_file, Phase::Probe)?;
                let target = prepare_new(&project, &to, true)?;
                std::fs::write(&target, &bytes)
                    .map_err(|err| Failure::Io(format!("{}: {err}", target.display())))?;
                written.insert(to.clone());
                item.from = Some(from);
                item.to = Some(to);
                item.bytes = bytes.len() as u64;
                item.sha256 = sha256_hex(&bytes);
                trace.bytes += bytes.len() as u64;
            }
            ProbeStep::Read { path, id } => {
                let rel = safe_rel(path).map_err(Failure::Policy)?;
                let bytes = read_within(&project, &rel)?;
                let text = String::from_utf8(bytes.clone()).map_err(|_| {
                    Failure::Policy(format!("observation {id:?}: {rel} is not valid UTF-8"))
                })?;
                item.path = Some(rel);
                item.id = Some(id.clone());
                item.bytes = bytes.len() as u64;
                item.sha256 = sha256_hex(&bytes);
                trace.observations.push(Observation {
                    id: id.clone(),
                    observed: text,
                });
            }
            ProbeStep::Sha256 { path, id } => {
                let rel = safe_rel(path).map_err(Failure::Policy)?;
                let bytes = read_within(&project, &rel)?;
                item.path = Some(rel);
                item.id = Some(id.clone());
                item.bytes = bytes.len() as u64;
                item.sha256 = sha256_hex(&bytes);
                trace.observations.push(Observation {
                    id: id.clone(),
                    observed: item.sha256.clone(),
                });
            }
        }
        trace.steps.push(item);
    }
    trace.requests = steps.len() as u64;

    for rel in &written {
        let bytes = read_within(&project, rel)?;
        writer.write(
            &format!("probes/{}/{}/output/{rel}", input.side, input.case_dir),
            &bytes,
            "probe-output",
        )?;
    }
    Ok(trace)
}

fn project_has(root: &Path, rel: &str) -> bool {
    root.join(rel).is_file()
}

// ---------------------------------------------------------------------------------------------
// Estimates
// ---------------------------------------------------------------------------------------------

fn estimate(
    plan: &Plan,
    fixture: &[FixtureFile],
    base: &Tree,
    candidate: &Tree,
    case_count: usize,
) -> Estimate {
    let sides = 2u64;
    let cases = case_count as u64;
    let probe_roots = sides * cases;
    let tree_files = (base.len() + candidate.len()) as u64;
    let tree_bytes = tree_content_bytes(base) + tree_content_bytes(candidate);
    let fixture_bytes: u64 = fixture.iter().map(|file| file.bytes.len() as u64).sum();
    let fixture_files = fixture.len() as u64;

    let mut step_bytes = 0u64;
    let mut step_files = 0u64;
    for step in &plan.probe.steps {
        step_files += 1;
        match step {
            ProbeStep::Write { content, .. } => step_bytes += content.len() as u64,
            ProbeStep::CopyHarness { from, .. } => {
                let size = base.get(from).map(|body| body.len() as u64).unwrap_or(0);
                let other = candidate
                    .get(from)
                    .map(|body| body.len() as u64)
                    .unwrap_or(0);
                step_bytes += size.max(other);
            }
            ProbeStep::Read { .. } | ProbeStep::Sha256 { .. } => {}
        }
    }

    // Every probe root gets the fixture, a side tree and the files the script writes; each of those
    // is copied into the evidence once more. The rest is traces, results and fixed overhead.
    let files = fixture_files * (probe_roots + 1)
        + step_files * probe_roots
        + tree_files * 2
        + probe_roots * 2
        + 24;
    let bytes = fixture_bytes * (probe_roots + 1)
        + step_bytes * probe_roots * 2
        + tree_bytes * 2
        + 16 * 1024
        + FINAL_RESERVE_BYTES;
    Estimate {
        files,
        bytes,
        requests: plan.probe.steps.len() as u64 * probe_roots,
    }
}

fn tree_content_bytes(tree: &Tree) -> u64 {
    tree.iter()
        .map(|(path, body)| (path.len() + body.len()) as u64)
        .sum()
}

fn estimate_problem(estimate: &Estimate, limits: &BudgetLimits) -> Option<String> {
    if estimate.requests > limits.requests {
        return Some(format!(
            "plan needs {} probe requests but budgets.requests = {}",
            estimate.requests, limits.requests
        ));
    }
    if estimate.files + FINAL_RESERVE_FILES > limits.files {
        return Some(format!(
            "plan needs roughly {} files plus a {FINAL_RESERVE_FILES}-file finalization reserve, \
             but budgets.files = {}",
            estimate.files, limits.files
        ));
    }
    if estimate.bytes > limits.disk_bytes {
        return Some(format!(
            "plan needs roughly {} bytes (including a {FINAL_RESERVE_BYTES}-byte finalization \
             reserve), but budgets.disk_bytes = {}",
            estimate.bytes, limits.disk_bytes
        ));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Command: run
// ---------------------------------------------------------------------------------------------

pub fn run(root: &Path, plan_path: &Path) -> Result<RunOutcome, RunError> {
    let root = canonical_dir(root, "root").map_err(RunError::Usage)?;
    let harness_dir = root.join(HARNESS_DIR);
    if !harness_dir.is_dir() {
        return Err(RunError::Usage(format!(
            "{}: not a harness root (no {HARNESS_DIR})",
            root.display()
        )));
    }
    let (plan_path, plan_dir) = resolve_plan_file(plan_path).map_err(RunError::Usage)?;
    let plan_bytes =
        read_regular_bounded(&plan_path, MAX_PLAN_BYTES, "plan").map_err(RunError::Usage)?;
    let plan: Plan = serde_json::from_slice(&plan_bytes)
        .map_err(|err| RunError::Usage(format!("{}: {err}", plan_path.display())))?;
    validate_plan(&plan, &plan_dir).map_err(RunError::Usage)?;

    let (harness_bytes, harness_manifest) =
        HarnessManifest::load_with_bytes(&harness_dir).map_err(RunError::Usage)?;
    let base = Tree::load(&harness_dir).map_err(RunError::Usage)?;
    let (candidate, records) = compose(&base, &plan, &harness_manifest).map_err(RunError::Usage)?;
    validate_probe_script(&plan, &base, &candidate).map_err(RunError::Usage)?;
    let fixture = load_fixture(&plan_dir, &plan.fixture).map_err(RunError::Usage)?;
    let suite = match &plan.suite {
        Some(rel) => {
            let path = resolve_plan_path(&plan_dir, rel, "suite").map_err(RunError::Usage)?;
            let loaded = eval_gate::load_suite(&path).map_err(RunError::Usage)?;
            if loaded.suite.cases.len() > MAX_CASES {
                return Err(RunError::Usage(format!(
                    "suite `{}` declares {} cases, the M9-A limit is {MAX_CASES}",
                    loaded.suite.id,
                    loaded.suite.cases.len()
                )));
            }
            Some(loaded)
        }
        None => None,
    };

    let guard_before =
        trusted_guard(&root, &harness_manifest).map_err(|failure| RunError::Failed {
            message: failure.reason(),
            staging: None,
        })?;

    let runs = root.join(RUNS_DIR);
    std::fs::create_dir_all(&runs).map_err(|err| RunError::Failed {
        message: format!("{}: {err}", runs.display()),
        staging: None,
    })?;
    let runs = std::fs::canonicalize(&runs).map_err(|err| RunError::Failed {
        message: format!("{}: {err}", runs.display()),
        staging: None,
    })?;
    if !runs.starts_with(&root) {
        return Err(RunError::Failed {
            message: format!(
                "{}: runs directory escapes the project root",
                runs.display()
            ),
            staging: None,
        });
    }
    // The staging root is the one shared mutable surface on the write path. It must already be a
    // plain directory (never a symlink or a Windows reparse point); if it is missing it is created
    // exclusively, and its canonical form must still be a direct child of the canonical `runs`.
    let staging_root = runs.join(STAGING_DIR);
    match std::fs::symlink_metadata(&staging_root) {
        Ok(_) => require_plain_dir(&staging_root, "the staging directory").map_err(|failure| {
            RunError::Failed {
                message: failure.reason(),
                staging: None,
            }
        })?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&staging_root).map_err(|err| RunError::Failed {
                message: format!("{}: {err}", staging_root.display()),
                staging: None,
            })?;
            require_plain_dir(&staging_root, "the staging directory").map_err(|failure| {
                RunError::Failed {
                    message: failure.reason(),
                    staging: None,
                }
            })?;
        }
        Err(err) => {
            return Err(RunError::Failed {
                message: format!("{}: {err}", staging_root.display()),
                staging: None,
            });
        }
    }
    let staging_root = std::fs::canonicalize(&staging_root).map_err(|err| RunError::Failed {
        message: format!("{}: {err}", staging_root.display()),
        staging: None,
    })?;
    if staging_root.parent() != Some(runs.as_path()) || !staging_root.starts_with(&root) {
        return Err(RunError::Failed {
            message: format!(
                "{}: staging directory is not a plain child of {} and is refused",
                staging_root.display(),
                runs.display()
            ),
            staging: None,
        });
    }

    let run_id = unique_run_id(&runs, &staging_root)?;
    let staging = staging_root.join(&run_id);
    // `create_dir`, not `create_dir_all`: every ancestor has just been checked, and an existing
    // entry (including a dangling link) makes this fail instead of being followed.
    std::fs::create_dir(&staging).map_err(|err| RunError::Failed {
        message: format!(
            "{}: {err} (staging is created exclusively)",
            staging.display()
        ),
        staging: None,
    })?;
    let staging = std::fs::canonicalize(&staging).map_err(|err| RunError::Failed {
        message: format!("{}: {err}", staging.display()),
        staging: None,
    })?;
    if staging.parent() != Some(staging_root.as_path()) || !staging.starts_with(&root) {
        return Err(RunError::Failed {
            message: format!(
                "{}: staging directory escapes {} and is refused",
                staging.display(),
                staging_root.display()
            ),
            staging: None,
        });
    }
    let experiment_dir = staging.join(EXPERIMENT_DIR);
    std::fs::create_dir(&experiment_dir).map_err(|err| RunError::Failed {
        message: format!("{}: {err}", experiment_dir.display()),
        staging: Some(staging.clone()),
    })?;
    let experiment_dir =
        std::fs::canonicalize(&experiment_dir).map_err(|err| RunError::Failed {
            message: format!("{}: {err}", experiment_dir.display()),
            staging: Some(staging.clone()),
        })?;
    if experiment_dir.parent() != Some(staging.as_path()) || !experiment_dir.starts_with(&root) {
        return Err(RunError::Failed {
            message: format!(
                "{}: experiment directory escapes its staging parent and is refused",
                experiment_dir.display()
            ),
            staging: Some(staging.clone()),
        });
    }

    let mut writer = EvidenceWriter::new(experiment_dir.clone(), plan.budgets);
    let cases: Vec<Option<&SuiteCase>> = match &suite {
        Some(loaded) => loaded.suite.cases.iter().map(Some).collect(),
        None => vec![None],
    };
    let inputs = PlanInputs {
        plan: &plan,
        plan_bytes: &plan_bytes,
        harness_bytes: &harness_bytes,
        base: &base,
        candidate: &candidate,
        records: &records,
        fixture: &fixture,
        guard_before: &guard_before,
        suite: suite.as_ref(),
        cases: &cases,
    };

    let mut gate = GateVerdict::None;
    let mut gate_report_sha: Option<String> = None;
    let mut gate_reasons: Vec<String> = Vec::new();
    let probe_outcome = probe_phase(
        &mut writer,
        &inputs,
        &mut gate,
        &mut gate_report_sha,
        &mut gate_reasons,
    );
    let mut blocked = match probe_outcome {
        Ok(()) => None,
        Err(failure) => Some(failure.reason()),
    };
    if blocked.is_some() {
        // A blocked run never records a gate verdict: partial gate artifacts are not a result.
        gate = GateVerdict::None;
        gate_report_sha = None;
        gate_reasons.clear();
    }

    let baseline_id = tree_sha256(&base);
    let candidate_id = tree_sha256(&candidate);

    // Finalization is allowed to use the reserve; it is small and bounded on purpose.
    let guard_after =
        trusted_guard(&root, &harness_manifest).map_err(|failure| RunError::Failed {
            message: format!(
                "could not read the trusted tree after the experiment: {}",
                failure.reason()
            ),
            staging: Some(staging.clone()),
        })?;
    if let Some(difference) = first_guard_difference(&guard_before, &guard_after) {
        blocked = Some(format!(
            "trusted tree changed during the experiment: {difference}"
        ));
        gate = GateVerdict::None;
        gate_report_sha = None;
        gate_reasons.clear();
    }
    writer
        .write_final(
            "trusted/after.json",
            &guard_bytes(&guard_after),
            "trusted-guard",
        )
        .map_err(|failure| RunError::Failed {
            message: failure.reason(),
            staging: Some(staging.clone()),
        })?;
    let diff = diff_text(&base, &candidate);
    writer
        .write_final("diff.md", diff.as_bytes(), "diff")
        .map_err(|failure| RunError::Failed {
            message: failure.reason(),
            staging: Some(staging.clone()),
        })?;

    let status = if blocked.is_some() {
        Status::Blocked
    } else if candidate == base {
        Status::Rejected
    } else {
        match gate {
            GateVerdict::Pass | GateVerdict::None => Status::Verified,
            GateVerdict::Fail => Status::Rejected,
            GateVerdict::Inconclusive => Status::Blocked,
        }
    };
    let notes = match status {
        Status::Blocked => match &blocked {
            Some(reason) => format!("blocked: {reason}"),
            None => format!(
                "blocked: EVAL Gate INCONCLUSIVE — {}",
                if gate_reasons.is_empty() {
                    "the report made no decisive comparison".to_string()
                } else {
                    gate_reasons.join("; ")
                }
            ),
        },
        Status::Rejected => {
            if candidate == base {
                "rejected: empty change — the proposals leave the tree unchanged".to_string()
            } else {
                format!(
                    "rejected: EVAL Gate FAIL — {}",
                    if gate_reasons.is_empty() {
                        "the gate found a regression".to_string()
                    } else {
                        gate_reasons.join("; ")
                    }
                )
            }
        }
        _ => "verified: offline stub experiment; two proposals composed and probed; no model \
              requests"
            .to_string(),
    };
    let used = writer.used();
    let suite_ref = if blocked.is_some() {
        None
    } else {
        suite.as_ref().map(|loaded| SuiteRefManifest {
            id: loaded.suite.id.clone(),
            version: loaded.suite.version.clone(),
            sha256: sha256_hex(&loaded.bytes),
        })
    };
    let manifest = ExperimentManifest {
        schema_version: SCHEMA_VERSION,
        baseline_id,
        candidate_id,
        suite: suite_ref,
        evidence: writer.evidence().to_vec(),
        parent_candidate_id: None,
        producer: Producer {
            mode: "stub".to_string(),
            provider: None,
            model: None,
            requests: 0,
            tokens: None,
            cost: None,
        },
        budget: BudgetReport {
            limits: plan.budgets,
            used,
        },
        taint: vec![TAINT_UNVERIFIED.to_string()],
        status,
        verdict: VerdictReport {
            gate,
            report_sha256: gate_report_sha,
        },
        created_at: crate::runs::rfc3339_now(),
        notes,
    };
    writer
        .write_manifest(&pretty_bytes(&manifest))
        .map_err(|failure| RunError::Failed {
            message: failure.reason(),
            staging: Some(staging.clone()),
        })?;

    let problems = check_manifest(&experiment_dir, &manifest);
    if !problems.is_empty() {
        return Err(RunError::Failed {
            message: format!(
                "the staged publication did not verify itself: {}",
                problems.join("; ")
            ),
            staging: Some(staging),
        });
    }

    let final_dir = runs.join(&run_id);
    if !absent(&final_dir)? {
        return Err(RunError::Failed {
            message: format!("run directory already exists: {}", final_dir.display()),
            staging: Some(staging),
        });
    }
    std::fs::rename(&staging, &final_dir).map_err(|err| RunError::Failed {
        message: format!(
            "could not publish {} -> {}: {err}",
            staging.display(),
            final_dir.display()
        ),
        staging: Some(staging.clone()),
    })?;

    let evidence_dir = final_dir.join(EXPERIMENT_DIR);
    let text = outcome_text(&manifest, &run_id, &evidence_dir);
    Ok(RunOutcome {
        run: run_id,
        evidence_dir,
        manifest,
        text,
    })
}

fn probe_phase(
    writer: &mut EvidenceWriter,
    inputs: &PlanInputs<'_>,
    gate: &mut GateVerdict,
    gate_report_sha: &mut Option<String>,
    gate_reasons: &mut Vec<String>,
) -> Result<(), Failure> {
    let plan = inputs.plan;
    let estimate = estimate(
        plan,
        inputs.fixture,
        inputs.base,
        inputs.candidate,
        inputs.cases.len(),
    );
    if let Some(problem) = estimate_problem(&estimate, &plan.budgets) {
        return Err(Failure::Budget(problem));
    }
    writer.write("plan.json", inputs.plan_bytes, "plan")?;
    writer.write("task.txt", plan.task.as_bytes(), "task")?;
    writer.write(
        "trees/harness.yaml",
        inputs.harness_bytes,
        "harness-manifest",
    )?;
    write_tree(writer, "baseline", inputs.base)?;
    write_tree(writer, "candidate", inputs.candidate)?;
    for record in inputs.records {
        writer.write(
            &format!("proposals/{}.json", record.zone),
            &pretty_bytes(record),
            "proposal",
        )?;
    }
    writer.write(
        "trusted/before.json",
        &guard_bytes(inputs.guard_before),
        "trusted-guard",
    )?;
    for file in inputs.fixture {
        writer.write(&format!("fixture/{}", file.rel), &file.bytes, "fixture")?;
    }

    let work = WorkDir::create()?;
    let work_path = work.path().to_path_buf();
    let base_id = tree_sha256(inputs.base);
    let candidate_id = tree_sha256(inputs.candidate);
    for side in ["baseline", "candidate"] {
        let (tree, tree_id) = if side == "baseline" {
            (inputs.base, &base_id)
        } else {
            (inputs.candidate, &candidate_id)
        };
        let mut case_results = Vec::new();
        for (index, case) in inputs.cases.iter().enumerate() {
            let case_dir = format!("case-{:02}", index + 1);
            let case_label = case
                .map(|case| case.id.clone())
                .unwrap_or_else(|| "probe".to_string());
            let input = ProbeInput {
                side,
                case_label: &case_label,
                case_dir: &case_dir,
                tree,
                tree_id,
            };
            let trace = run_probe(
                writer,
                &work_path,
                &input,
                inputs.fixture,
                &plan.probe.steps,
            )?;
            writer.write(
                &format!("probes/{side}/{case_dir}/trace.json"),
                &pretty_bytes(&trace),
                "probe-trace",
            )?;
            if let Some(case) = case {
                let (outcome, reason) = case_outcome(case, &trace.observations);
                case_results.push(CaseResult {
                    id: case.id.clone(),
                    spec: (*case).clone(),
                    outcome,
                    run: RunFacts {
                        steps: plan.probe.steps.len(),
                        tool_errors: 0,
                        interrupted: false,
                        hit_step_cap: false,
                    },
                    expectations: trace
                        .observations
                        .iter()
                        .map(|observation| ObservedExpectation {
                            id: observation.id.clone(),
                            observed: observation.observed.clone(),
                        })
                        .collect(),
                    evidence: vec![format!("{case_dir}/trace.json")],
                    reason,
                });
            }
        }
        if let Some(loaded) = inputs.suite {
            let results = Results {
                schema_version: 1,
                suite: SuiteRef {
                    id: loaded.suite.id.clone(),
                    version: loaded.suite.version.clone(),
                },
                runner: Some(Runner {
                    name: RUNNER.to_string(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    harness: tree_id.clone(),
                }),
                cases: case_results,
            };
            writer.write(
                &format!("probes/{side}/results.json"),
                &pretty_bytes(&results),
                "probe-results",
            )?;
        }
    }
    if let Some(loaded) = inputs.suite {
        writer.write("gate/suite.json", &loaded.bytes, "gate-suite")?;
        let report = eval_gate::run(
            &writer.root.join("gate/suite.json"),
            &writer.root.join("probes/baseline/results.json"),
            &writer.root.join("probes/candidate/results.json"),
        );
        *gate = match report.verdict {
            Verdict::Pass => GateVerdict::Pass,
            Verdict::Fail => GateVerdict::Fail,
            Verdict::Inconclusive => GateVerdict::Inconclusive,
        };
        *gate_reasons = report.verdict_reasons.clone();
        let report_json = pretty_bytes(&report);
        writer.write("gate/report.json", &report_json, "gate-report")?;
        *gate_report_sha = Some(sha256_hex(&report_json));
        writer.write(
            "gate/report.md",
            report.markdown().as_bytes(),
            "gate-report",
        )?;
    }
    Ok(())
}

fn case_outcome(case: &SuiteCase, observations: &[Observation]) -> (Outcome, String) {
    let mut missing = Vec::new();
    let mut unmet = Vec::new();
    for expectation in &case.expectations {
        match observations
            .iter()
            .find(|observation| observation.id == expectation.id)
        {
            None => missing.push(expectation.id.clone()),
            Some(observation) => {
                if !expectation
                    .kind
                    .met(&expectation.value, &observation.observed)
                {
                    unmet.push(expectation.id.clone());
                }
            }
        }
    }
    if !missing.is_empty() {
        return (
            Outcome::Error,
            format!("observations not produced: {}", missing.join(", ")),
        );
    }
    if !unmet.is_empty() {
        return (
            Outcome::Fail,
            format!("expectations not met: {}", unmet.join(", ")),
        );
    }
    (Outcome::Pass, String::new())
}

fn write_tree(writer: &mut EvidenceWriter, side: &str, tree: &Tree) -> Result<(), Failure> {
    let mut files = Vec::new();
    for (path, body) in tree.iter() {
        writer.write(
            &format!("trees/{side}/files/{path}"),
            body.as_bytes(),
            "tree-file",
        )?;
        files.push(TreeFile {
            path: path.clone(),
            sha256: sha256_hex(body.as_bytes()),
        });
    }
    let index = TreeIndex {
        schema_version: SCHEMA_VERSION,
        id: tree_sha256(tree),
        files,
    };
    writer.write(
        &format!("trees/{side}/tree.json"),
        &pretty_bytes(&index),
        "tree-index",
    )
}

fn unique_run_id(runs: &Path, staging_root: &Path) -> Result<String, RunError> {
    let stamp = crate::runs::timestamp_now();
    for suffix in 0..100u32 {
        let id = if suffix == 0 {
            format!("{stamp}-m9a")
        } else {
            format!("{stamp}-m9a-{suffix}")
        };
        // `symlink_metadata` (not `exists`) counts a dangling link as occupied, so a pre-created
        // link can never be mistaken for a free name and followed by a later operation.
        if absent(&runs.join(&id))? && absent(&staging_root.join(&id))? {
            return Ok(id);
        }
    }
    Err(RunError::Failed {
        message: format!("cannot find a free experiment id under {}", runs.display()),
        staging: None,
    })
}

fn absent(path: &Path) -> Result<bool, RunError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(RunError::Failed {
            message: format!("{}: {err}", path.display()),
            staging: None,
        }),
    }
}

fn outcome_text(manifest: &ExperimentManifest, run: &str, evidence_dir: &Path) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "experiment: {run}");
    let _ = writeln!(out, "status: {}", manifest.status.as_str());
    let _ = writeln!(out, "baseline: {}", manifest.baseline_id);
    let _ = writeln!(out, "candidate: {}", manifest.candidate_id);
    let _ = writeln!(out, "gate: {}", manifest.verdict.gate.as_str());
    if manifest.status == Status::Blocked {
        let _ = writeln!(
            out,
            "blocked: {}",
            manifest
                .notes
                .strip_prefix("blocked: ")
                .unwrap_or(manifest.notes.as_str())
        );
    }
    if manifest.status == Status::Rejected {
        let _ = writeln!(
            out,
            "reason: {}",
            manifest
                .notes
                .strip_prefix("rejected: ")
                .unwrap_or(manifest.notes.as_str())
        );
    }
    let _ = writeln!(out, "evidence: {}", evidence_dir.display());
    let _ = writeln!(
        out,
        "budgets: time {}s/{}s, files {}/{}, requests {}/{}, disk {}/{} bytes, spend {}/{} cents",
        manifest.budget.used.time_secs,
        manifest.budget.limits.wall_secs,
        manifest.budget.used.files,
        manifest.budget.limits.files,
        manifest.budget.used.requests,
        manifest.budget.limits.requests,
        manifest.budget.used.disk_bytes,
        manifest.budget.limits.disk_bytes,
        manifest.budget.used.spend_cents,
        manifest.budget.limits.spend_cents,
    );
    let _ = writeln!(out, "external model requests: 0");
    let _ = writeln!(out, "taint: {}", manifest.taint.join(", "));
    out
}

// ---------------------------------------------------------------------------------------------
// Command: verify
// ---------------------------------------------------------------------------------------------

pub fn verify(root: &Path, run: &str) -> Result<VerifyOutcome, VerifyError> {
    validate_run_name(run)?;
    let root = canonical_dir(root, "root").map_err(VerifyError::Usage)?;
    let runs = root.join(RUNS_DIR);
    let runs = std::fs::canonicalize(&runs)
        .map_err(|err| VerifyError::Invalid(vec![format!("{}: {err}", runs.display())]))?;
    if !runs.starts_with(&root) {
        return Err(VerifyError::Usage(format!(
            "{}: runs directory escapes the project root",
            runs.display()
        )));
    }
    let run_dir = std::fs::canonicalize(runs.join(run))
        .map_err(|err| VerifyError::Invalid(vec![format!("run {run}: {err}")]))?;
    if run_dir.parent() != Some(runs.as_path()) {
        return Err(VerifyError::Usage(format!(
            "run {run:?} does not name a directory directly under {}",
            runs.display()
        )));
    }
    let experiment_dir = run_dir.join(EXPERIMENT_DIR);
    let experiment_dir = std::fs::canonicalize(&experiment_dir).map_err(|err| {
        VerifyError::Invalid(vec![format!(
            "run {run}: missing {EXPERIMENT_DIR} directory: {err}"
        )])
    })?;
    if experiment_dir.parent() != Some(run_dir.as_path()) {
        return Err(VerifyError::Usage(format!(
            "run {run:?}: experiment directory escapes the run"
        )));
    }
    let manifest_path = experiment_dir.join(MANIFEST_FILE_NAME);
    let meta = std::fs::symlink_metadata(&manifest_path).map_err(|err| {
        VerifyError::Invalid(vec![format!(
            "run {run}: no {MANIFEST_FILE_NAME} (unfinished publication): {err}"
        )])
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(VerifyError::Invalid(vec![format!(
            "run {run}: {MANIFEST_FILE_NAME} is not a regular file"
        )]));
    }
    if meta.len() > MANIFEST_MAX_BYTES {
        return Err(VerifyError::Invalid(vec![format!(
            "run {run}: {MANIFEST_FILE_NAME} is larger than {MANIFEST_MAX_BYTES} bytes"
        )]));
    }
    let manifest_bytes = std::fs::read(&manifest_path).map_err(|err| {
        VerifyError::Invalid(vec![format!("run {run}: {MANIFEST_FILE_NAME}: {err}")])
    })?;
    let manifest: ExperimentManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
        VerifyError::Invalid(vec![format!("run {run}: {MANIFEST_FILE_NAME}: {err}")])
    })?;
    let problems = check_manifest(&experiment_dir, &manifest);
    Ok(VerifyOutcome {
        run: run.to_string(),
        evidence_dir: experiment_dir,
        manifest,
        problems,
    })
}

fn validate_run_name(run: &str) -> Result<(), VerifyError> {
    if run.is_empty() || run.len() > 128 {
        return Err(VerifyError::Usage(format!(
            "run id must be 1..=128 characters, got {run:?}"
        )));
    }
    if run == "." || run == ".." || run.starts_with('.') {
        return Err(VerifyError::Usage(format!(
            "run id must not start with a dot: {run:?}"
        )));
    }
    if run.chars().any(|c| matches!(c, '/' | '\\' | ':' | '\0')) {
        return Err(VerifyError::Usage(format!(
            "run id must not contain a path separator or a drive prefix: {run:?}"
        )));
    }
    Ok(())
}

/// The whole integrity argument in one place: every hash, every tree id, the composition, the
/// gate and the status. It reads evidence only after that evidence's hash matched.
pub(crate) fn check_manifest(experiment_dir: &Path, manifest: &ExperimentManifest) -> Vec<String> {
    let mut problems = Vec::new();
    if manifest.schema_version != SCHEMA_VERSION {
        problems.push(format!(
            "manifest schema_version is {}, expected {SCHEMA_VERSION}",
            manifest.schema_version
        ));
    }
    if !is_sha256_hex(&manifest.baseline_id) {
        problems.push("baseline_id is not a lowercase SHA-256".to_string());
    }
    if !is_sha256_hex(&manifest.candidate_id) {
        problems.push("candidate_id is not a lowercase SHA-256".to_string());
    }
    if !valid_created_at(&manifest.created_at) {
        problems.push(format!(
            "created_at is not RFC 3339 UTC: {:?}",
            manifest.created_at
        ));
    }
    if manifest.parent_candidate_id.is_some() {
        problems.push(
            "parent_candidate_id is set: M9-A composes two proposals from the baseline, not from a \
             parent candidate"
                .to_string(),
        );
    }
    if manifest.producer.mode != "stub"
        || manifest.producer.provider.is_some()
        || manifest.producer.model.is_some()
        || manifest.producer.requests != 0
        || manifest.producer.tokens.is_some()
        || manifest.producer.cost.is_some()
    {
        problems.push("producer is not the offline stub: M9-A never uses a provider".to_string());
    }
    if manifest.taint != vec![TAINT_UNVERIFIED.to_string()] {
        problems.push(format!(
            "taint must be exactly [{TAINT_UNVERIFIED:?}], got {:?}",
            manifest.taint
        ));
    }
    if manifest.budget.limits.spend_cents != 0 || manifest.budget.used.spend_cents != 0 {
        problems.push("spend must be 0: M9-A is offline".to_string());
    }
    check_used_budget(&manifest.budget, manifest.status, &mut problems);
    if !matches!(
        manifest.status,
        Status::Verified | Status::Rejected | Status::Blocked
    ) {
        problems.push(format!(
            "status {} is not produced by M9-A (only verified, rejected and blocked are)",
            manifest.status.as_str()
        ));
    }

    let mut evidence: BTreeMap<String, Evidence> = BTreeMap::new();
    for entry in &manifest.evidence {
        if let Err(err) = safe_rel(&entry.path) {
            problems.push(format!("evidence path {:?}: {err}", entry.path));
            continue;
        }
        if entry.path == MANIFEST_FILE_NAME {
            problems.push("the manifest lists itself as evidence".to_string());
            continue;
        }
        if entry.kind.trim().is_empty() || entry.runner.trim().is_empty() {
            problems.push(format!(
                "evidence {:?}: kind and runner must not be empty",
                entry.path
            ));
        }
        if !is_sha256_hex(&entry.sha256) {
            problems.push(format!(
                "evidence {:?}: sha256 is not a lowercase SHA-256",
                entry.path
            ));
            continue;
        }
        match read_evidence(experiment_dir, &entry.path) {
            Ok(bytes) => {
                if sha256_hex(&bytes) != entry.sha256 {
                    problems.push(format!(
                        "evidence {:?}: content does not match its sha256",
                        entry.path
                    ));
                    continue;
                }
            }
            Err(err) => {
                problems.push(format!("evidence {:?}: {err}", entry.path));
                continue;
            }
        }
        if evidence.insert(entry.path.clone(), entry.clone()).is_some() {
            problems.push(format!("evidence {:?} is listed twice", entry.path));
        }
    }

    let success = matches!(manifest.status, Status::Verified | Status::Rejected);
    if success {
        for required in [
            "plan.json",
            "task.txt",
            "trees/harness.yaml",
            "trees/baseline/tree.json",
            "trees/candidate/tree.json",
            "proposals/invariant.json",
            "proposals/domain.json",
            "trusted/before.json",
            "trusted/after.json",
            "diff.md",
        ] {
            if !evidence.contains_key(required) {
                problems.push(format!("missing required evidence {required:?}"));
            }
        }
    }

    let baseline = load_tree(experiment_dir, "baseline", &evidence, &mut problems);
    let candidate = load_tree(experiment_dir, "candidate", &evidence, &mut problems);
    if let Some(tree) = &baseline
        && tree_sha256(tree) != manifest.baseline_id
    {
        problems.push("baseline tree content does not hash to manifest.baseline_id".to_string());
    }
    if let Some(tree) = &candidate
        && tree_sha256(tree) != manifest.candidate_id
    {
        problems.push("candidate tree content does not hash to manifest.candidate_id".to_string());
    }

    let plan = load_plan(experiment_dir, &evidence, &mut problems);
    if let Some(plan) = &plan {
        if plan.schema_version != SCHEMA_VERSION {
            problems.push(format!(
                "plan schema_version is {}, expected {SCHEMA_VERSION}",
                plan.schema_version
            ));
        }
        // For a blocked run the evidence may be a prefix of the planned one; the integrity of
        // what exists is checked above and the rest belongs to the reason it stopped.
        if success {
            if let Ok(task) = read_evidence(experiment_dir, "task.txt")
                && task != plan.task.as_bytes()
            {
                problems.push("task.txt is not the plan task".to_string());
            }
            check_records(experiment_dir, plan, &evidence, &mut problems);
        }
        if success {
            if let (Some(base), Some(candidate)) = (&baseline, &candidate) {
                let mut expected = base.clone();
                let mut composed = true;
                for proposal in &plan.proposals {
                    let path = match safe_rel(&proposal.path) {
                        Ok(path) => path,
                        Err(err) => {
                            problems.push(format!("plan proposal path: {err}"));
                            composed = false;
                            continue;
                        }
                    };
                    if let Err(err) = expected.insert(&path, proposal.content.clone()) {
                        problems.push(format!("plan proposal {path:?}: {err}"));
                        composed = false;
                    }
                }
                if composed && &expected != candidate {
                    problems.push(
                        "candidate tree is not exactly the baseline with the two plan proposals \
                         applied"
                            .to_string(),
                    );
                }
                if composed && tree_sha256(&expected) != manifest.candidate_id {
                    problems.push(
                        "the composition of the plan proposals does not hash to \
                         manifest.candidate_id"
                            .to_string(),
                    );
                }
            }
            let mut ids = BTreeSet::new();
            for step in &plan.probe.steps {
                match step {
                    ProbeStep::Read { id, .. } | ProbeStep::Sha256 { id, .. }
                        if !ids.insert(id.clone()) =>
                    {
                        problems.push(format!("plan repeats observation id {id:?}"));
                    }
                    _ => {}
                }
            }
        }
    } else if success {
        problems.push("missing plan.json: proves nothing about what was run".to_string());
    }

    let before = load_guard(
        experiment_dir,
        "trusted/before.json",
        &evidence,
        &mut problems,
    );
    let after = load_guard(
        experiment_dir,
        "trusted/after.json",
        &evidence,
        &mut problems,
    );
    match (&before, &after) {
        (Some(before), Some(after)) => {
            if before != after {
                if manifest.status == Status::Blocked {
                    // A guard mismatch is a legitimate reason for a blocked run; the two snapshots
                    // are the evidence of it. It must never pass as a verified one.
                } else {
                    problems.push(
                        "trusted guard before and after differ: trusted files changed during the \
                         experiment"
                            .to_string(),
                    );
                }
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            if manifest.status != Status::Blocked {
                problems.push("trusted guard is only half recorded".to_string());
            }
        }
        (None, None) => {
            if success {
                problems.push("no trusted guard snapshots".to_string());
            }
        }
    }

    check_gate(experiment_dir, manifest, &evidence, &mut problems);
    check_status(manifest, &baseline, &candidate, &evidence, &mut problems);

    if success
        && let (Some(base), Some(candidate)) = (&baseline, &candidate)
        && let Ok(diff) = read_evidence(experiment_dir, "diff.md")
        && diff != diff_text(base, candidate).as_bytes()
    {
        problems.push("diff.md is not the diff of the two recorded trees".to_string());
    }
    problems
}

fn check_used_budget(budget: &BudgetReport, status: Status, problems: &mut Vec<String>) {
    let used = &budget.used;
    let limits = &budget.limits;
    if used.spend_cents != 0 {
        problems.push("used spend is not 0".to_string());
    }
    if status == Status::Blocked {
        // The finalization reserve exists so that a budget stop can still write its own record.
        return;
    }
    if used.time_secs > limits.wall_secs {
        problems.push(format!(
            "used wall time {}s exceeds the {}s budget",
            used.time_secs, limits.wall_secs
        ));
    }
    if used.files > limits.files {
        problems.push(format!(
            "used files {} exceeds the {} file budget",
            used.files, limits.files
        ));
    }
    if used.requests > limits.requests {
        problems.push(format!(
            "used requests {} exceeds the {} request budget",
            used.requests, limits.requests
        ));
    }
    if used.disk_bytes > limits.disk_bytes {
        problems.push(format!(
            "used disk {} bytes exceeds the {} byte budget",
            used.disk_bytes, limits.disk_bytes
        ));
    }
}

fn load_tree(
    experiment_dir: &Path,
    side: &str,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) -> Option<Tree> {
    let index_path = format!("trees/{side}/tree.json");
    let entry = evidence.get(&index_path)?;
    let bytes = match read_evidence(experiment_dir, &index_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            problems.push(format!("{index_path}: {err}"));
            return None;
        }
    };
    if sha256_hex(&bytes) != entry.sha256 {
        problems.push(format!("{index_path}: hash changed between checks"));
        return None;
    }
    let index: TreeIndex = match serde_json::from_slice(&bytes) {
        Ok(index) => index,
        Err(err) => {
            problems.push(format!("{index_path}: {err}"));
            return None;
        }
    };
    if index.schema_version != SCHEMA_VERSION {
        problems.push(format!(
            "{index_path}: schema_version {}, expected {SCHEMA_VERSION}",
            index.schema_version
        ));
    }
    let mut tree = Tree::default();
    let mut seen = BTreeSet::new();
    for file in &index.files {
        if !seen.insert(file.path.clone()) {
            problems.push(format!("{index_path}: duplicate path {:?}", file.path));
            continue;
        }
        let rel = match safe_rel(&file.path) {
            Ok(rel) => rel,
            Err(err) => {
                problems.push(format!("{index_path}: {err}"));
                continue;
            }
        };
        let evidence_path = format!("trees/{side}/files/{rel}");
        let Some(file_entry) = evidence.get(&evidence_path) else {
            problems.push(format!("missing tree file evidence {evidence_path:?}"));
            continue;
        };
        if file.sha256 != file_entry.sha256 {
            problems.push(format!(
                "{evidence_path}: index sha256 does not match the evidence sha256"
            ));
            continue;
        }
        let content = match read_evidence(experiment_dir, &evidence_path) {
            Ok(content) => content,
            Err(err) => {
                problems.push(format!("{evidence_path}: {err}"));
                continue;
            }
        };
        if sha256_hex(&content) != file_entry.sha256 {
            problems.push(format!(
                "{evidence_path}: content does not match its sha256"
            ));
            continue;
        }
        match String::from_utf8(content) {
            Ok(text) => {
                if let Err(err) = tree.insert(&rel, text) {
                    problems.push(format!("{evidence_path}: {err}"));
                }
            }
            Err(_) => problems.push(format!("{evidence_path}: not valid UTF-8")),
        }
    }
    if tree_sha256(&tree) != index.id {
        problems.push(format!(
            "{index_path}: tree id does not match the recorded files"
        ));
    }
    Some(tree)
}

fn load_plan(
    experiment_dir: &Path,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) -> Option<Plan> {
    if !evidence.contains_key("plan.json") {
        return None;
    }
    let bytes = match read_evidence(experiment_dir, "plan.json") {
        Ok(bytes) => bytes,
        Err(err) => {
            problems.push(format!("plan.json: {err}"));
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(plan) => Some(plan),
        Err(err) => {
            problems.push(format!("plan.json: {err}"));
            None
        }
    }
}

fn check_records(
    experiment_dir: &Path,
    plan: &Plan,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) {
    for zone in ["invariant", "domain"] {
        let path = format!("proposals/{zone}.json");
        if !evidence.contains_key(&path) {
            problems.push(format!("missing proposal record {path:?}"));
            continue;
        }
        let bytes = match read_evidence(experiment_dir, &path) {
            Ok(bytes) => bytes,
            Err(err) => {
                problems.push(format!("{path}: {err}"));
                continue;
            }
        };
        let record: ProposalRecord = match serde_json::from_slice(&bytes) {
            Ok(record) => record,
            Err(err) => {
                problems.push(format!("{path}: {err}"));
                continue;
            }
        };
        let Some(proposal) = plan.proposals.iter().find(|p| p.zone.as_str() == zone) else {
            problems.push(format!("{path}: the plan has no {zone} proposal"));
            continue;
        };
        if record.schema_version != SCHEMA_VERSION {
            problems.push(format!(
                "{path}: schema_version {}, expected {SCHEMA_VERSION}",
                record.schema_version
            ));
        }
        if record.zone != zone || record.path != proposal.path {
            problems.push(format!(
                "{path}: record names {} {:?}, the plan names {zone} {:?}",
                record.zone, record.path, proposal.path
            ));
        }
        if record.content_sha256 != sha256_hex(proposal.content.as_bytes()) {
            problems.push(format!("{path}: content hash does not match the plan"));
        }
        if record.proposal_id != proposal_id(zone, &proposal.path, &proposal.content) {
            problems.push(format!("{path}: proposal id does not match the plan"));
        }
    }
}

fn load_guard(
    experiment_dir: &Path,
    path: &str,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) -> Option<Guard> {
    if !evidence.contains_key(path) {
        return None;
    }
    let bytes = match read_evidence(experiment_dir, path) {
        Ok(bytes) => bytes,
        Err(err) => {
            problems.push(format!("{path}: {err}"));
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(guard) => Some(guard),
        Err(err) => {
            problems.push(format!("{path}: {err}"));
            None
        }
    }
}

fn check_gate(
    experiment_dir: &Path,
    manifest: &ExperimentManifest,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) {
    match (&manifest.suite, manifest.verdict.gate) {
        (None, GateVerdict::None) => {
            if manifest.verdict.report_sha256.is_some() {
                problems.push("a gate report is named without a suite".to_string());
            }
            if manifest.status != Status::Blocked {
                for side in ["baseline", "candidate"] {
                    if evidence.contains_key(&format!("probes/{side}/results.json")) {
                        problems.push(format!("probes/{side}/results.json exists without a suite"));
                    }
                }
            }
        }
        (Some(suite_ref), GateVerdict::None) => {
            problems.push("a suite is recorded but the gate verdict is none".to_string());
            let _ = suite_ref;
        }
        (None, gate) => problems.push(format!("gate {gate:?} is recorded without a suite")),
        (Some(suite_ref), gate) => {
            if !is_sha256_hex(&suite_ref.sha256) {
                problems.push("suite.sha256 is not a lowercase SHA-256".to_string());
            }
            let Some(suite_entry) = evidence.get("gate/suite.json") else {
                problems.push("missing gate/suite.json".to_string());
                return;
            };
            if suite_entry.sha256 != suite_ref.sha256 {
                problems.push("gate/suite.json does not match suite.sha256".to_string());
            }
            match read_evidence(experiment_dir, "gate/suite.json") {
                Ok(bytes) => match serde_json::from_slice::<Suite>(&bytes) {
                    Ok(suite) => {
                        if suite.id != suite_ref.id || suite.version != suite_ref.version {
                            problems.push(format!(
                                "gate/suite.json is {} {}, the manifest records {} {}",
                                suite.id, suite.version, suite_ref.id, suite_ref.version
                            ));
                        }
                    }
                    Err(err) => problems.push(format!("gate/suite.json: {err}")),
                },
                Err(err) => problems.push(format!("gate/suite.json: {err}")),
            }
            for side in ["baseline", "candidate"] {
                if !evidence.contains_key(&format!("probes/{side}/results.json")) {
                    problems.push(format!("missing probes/{side}/results.json"));
                }
            }
            let Some(report_entry) = evidence.get("gate/report.json") else {
                problems.push("missing gate/report.json".to_string());
                return;
            };
            if manifest.verdict.report_sha256.as_deref() != Some(report_entry.sha256.as_str()) {
                problems.push("verdict.report_sha256 does not match gate/report.json".to_string());
            }
            if !evidence.contains_key("gate/report.md") {
                problems.push("missing gate/report.md".to_string());
            }
            let report = eval_gate::run(
                &experiment_dir.join("gate/suite.json"),
                &experiment_dir.join("probes/baseline/results.json"),
                &experiment_dir.join("probes/candidate/results.json"),
            );
            if report.verdict.as_str() != gate.as_str() {
                problems.push(format!(
                    "recomputed gate verdict is {}, the manifest records {}",
                    report.verdict.as_str(),
                    gate.as_str()
                ));
            }
            if let Ok(bytes) = read_evidence(experiment_dir, "gate/report.json")
                && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && value.get("verdict").and_then(|value| value.as_str()) != Some(gate.as_str())
            {
                problems
                    .push("gate/report.json verdict field does not match the manifest".to_string());
            }
        }
    }
}

fn check_status(
    manifest: &ExperimentManifest,
    baseline: &Option<Tree>,
    candidate: &Option<Tree>,
    evidence: &BTreeMap<String, Evidence>,
    problems: &mut Vec<String>,
) {
    match manifest.status {
        Status::Verified => {
            if !matches!(manifest.verdict.gate, GateVerdict::Pass | GateVerdict::None) {
                problems.push(format!(
                    "a verified candidate cannot carry the gate verdict {}",
                    manifest.verdict.gate.as_str()
                ));
            }
            if manifest.baseline_id == manifest.candidate_id {
                problems.push(
                    "a verified candidate is identical to the baseline (empty change)".to_string(),
                );
            }
        }
        Status::Rejected => {
            let empty_change = manifest.baseline_id == manifest.candidate_id;
            if manifest.verdict.gate != GateVerdict::Fail && !empty_change {
                problems.push(
                    "a rejected candidate must have a FAIL gate or be an empty change".to_string(),
                );
            }
            if !manifest.notes.starts_with("rejected: ") {
                problems.push("a rejected manifest must say why in notes".to_string());
            }
        }
        Status::Blocked => {
            if !manifest.notes.starts_with("blocked: ") || manifest.notes.trim() == "blocked:" {
                problems.push("a blocked manifest must say why in notes".to_string());
            }
            if manifest.verdict.gate == GateVerdict::Pass {
                problems.push("a blocked run must not carry a PASS verdict".to_string());
            }
        }
        _ => {}
    }
    let needs_probes = manifest.status == Status::Verified
        || (manifest.status == Status::Rejected && manifest.baseline_id != manifest.candidate_id);
    if needs_probes {
        for side in ["baseline", "candidate"] {
            let prefix = format!("probes/{side}/");
            let has_trace = evidence
                .keys()
                .any(|path| path.starts_with(&prefix) && path.ends_with("/trace.json"));
            if !has_trace {
                problems.push(format!("missing probe trace for the {side} side"));
            }
            if manifest.suite.is_some()
                && !evidence.contains_key(&format!("probes/{side}/results.json"))
            {
                problems.push(format!("missing probe results for the {side} side"));
            }
        }
    }
    if (manifest.status == Status::Verified || manifest.status == Status::Rejected)
        && (baseline.is_none() || candidate.is_none())
    {
        problems.push("the tree evidence needed by the status is missing".to_string());
    }
}

fn read_evidence(experiment_dir: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let bytes = read_within(experiment_dir, rel).map_err(|failure| failure.reason())?;
    if bytes.len() as u64 > EVIDENCE_MAX_BYTES {
        return Err(format!("larger than {EVIDENCE_MAX_BYTES} bytes"));
    }
    Ok(bytes)
}

fn valid_created_at(value: &str) -> bool {
    value.len() == 20
        && value.ends_with('Z')
        && value.as_bytes().get(4) == Some(&b'-')
        && value.as_bytes().get(7) == Some(&b'-')
        && value.as_bytes().get(10) == Some(&b'T')
        && value.as_bytes().get(13) == Some(&b':')
        && value.as_bytes().get(16) == Some(&b':')
        && value.bytes().enumerate().all(|(index, byte)| {
            matches!(index, 4 | 7 | 10 | 13 | 16 | 19) || byte.is_ascii_digit()
        })
}

fn canonical_dir(path: &Path, what: &str) -> Result<PathBuf, String> {
    let canonical =
        std::fs::canonicalize(path).map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!("{what} {}: not a directory", canonical.display()));
    }
    Ok(canonical)
}

fn pretty_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).expect("serializing evidence cannot fail");
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> Tree {
        let mut tree = Tree::default();
        for (path, body) in files {
            tree.insert(path, *body).expect("insert");
        }
        tree
    }

    #[test]
    fn tree_sha256_is_order_independent_and_content_sensitive() {
        let left = tree(&[("b.md", "two"), ("a.md", "one")]);
        let right = tree(&[("a.md", "one"), ("b.md", "two")]);
        assert_eq!(tree_sha256(&left), tree_sha256(&right));
        let changed = tree(&[("a.md", "one!"), ("b.md", "two")]);
        assert_ne!(tree_sha256(&left), tree_sha256(&changed));
        assert!(is_sha256_hex(&tree_sha256(&left)));
    }

    #[test]
    fn safe_rel_refuses_traversal_absolute_and_windows_forms() {
        for bad in [
            "../escape",
            "a/../../escape",
            "/abs",
            "C:/windows",
            "C:\\windows",
            "\\\\server\\share",
            "a\\b",
            "",
            ".",
            "a//b",
            "a/./b",
        ] {
            assert!(safe_rel(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(safe_rel("skills/x/SKILL.md").unwrap(), "skills/x/SKILL.md");
    }

    #[test]
    fn proposal_id_frames_the_fields() {
        let one = proposal_id("invariant", "systemprompt.md", "a");
        let two = proposal_id("invariant", "systemprompt.md", "b");
        let three = proposal_id("domain", "systemprompt.md", "a");
        assert_ne!(one, two);
        assert_ne!(one, three);
        assert_eq!(one, proposal_id("invariant", "systemprompt.md", "a"));
    }

    #[test]
    fn ledger_stops_at_wall_time_and_budgets() {
        let limits = BudgetLimits {
            wall_secs: 1,
            files: FINAL_RESERVE_FILES + 2,
            requests: 1,
            disk_bytes: FINAL_RESERVE_BYTES + 8,
            spend_cents: 0,
        };
        let mut ledger = Ledger::new(limits);
        assert!(ledger.charge_request().is_ok());
        assert!(ledger.charge_request().is_err());
        assert!(ledger.charge_write(4, true, Phase::Probe).is_ok());
        // The probe phase keeps the finalization reserve out of reach.
        assert!(ledger.charge_write(8, true, Phase::Probe).is_err());
        ledger.start = Instant::now() - std::time::Duration::from_secs(2);
        assert!(ledger.check_deadline().is_err());
    }

    #[test]
    fn bounded_stream_refuses_growth_and_overflow() {
        use std::io::Cursor;
        // 30 bytes on the stream while `fstat` promised 10: the file grew; refuse instead of
        // accepting a longer payload.
        assert!(read_stream_exact(Cursor::new(vec![0u8; 30]), 10, 50, "test").is_err());
        // More bytes than the limit: `take` caps the read and the result is an error.
        assert!(read_stream_exact(Cursor::new(vec![0u8; 100]), 10, 50, "test").is_err());
        assert_eq!(
            read_stream_exact(Cursor::new(vec![0u8; 10]), 10, 50, "test")
                .unwrap()
                .len(),
            10
        );
        assert!(read_stream_exact(Cursor::new(Vec::new()), 1, 50, "test").is_err());
    }

    #[test]
    fn prepare_new_refuses_existing_files_and_symlinked_directories() {
        let root = std::env::temp_dir().join(format!(
            "harness2-m9a-unit-{}-{}",
            std::process::id(),
            WORK_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).expect("mkdir");
        let root = std::fs::canonicalize(&root).expect("canonical");
        std::fs::write(root.join("a.txt"), b"one").expect("write");
        assert!(prepare_new(&root, "a.txt", false).is_err());
        assert!(prepare_new(&root, "a.txt", true).is_ok());
        assert!(prepare_new(&root, "../escape.txt", true).is_err());
        #[cfg(unix)]
        {
            std::fs::create_dir(root.join("real")).expect("mkdir");
            std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
            assert!(prepare_new(&root, "link/escape.txt", true).is_err());
            assert!(read_within(&root, "link/escape.txt").is_err());
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
