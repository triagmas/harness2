//! The filesystem side of the quarantine: one immutable directory per candidate, written through
//! staging and published with a single rename.
//!
//! The store never writes outside `quarantine/`, never deletes published evidence and never
//! follows a symlink or reparse point while reading. A failed import leaves the source untouched
//! and removes only its own staging directory.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Read as IoRead, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::experiment::{
    self, EXPERIMENT_DIR, ExperimentManifest, GateVerdict, MANIFEST_FILE_NAME, Status,
};
use crate::manifest::{HARNESS_DIR, MANIFEST_FILE};
use crate::runs::RUNS_DIR;

use super::Error;
use super::manifest::{
    BundleEntry, CandidateFile, CandidateRef, Labels, QuarantineManifest, Rejection,
    SCHEMA_VERSION, SourceRef, TAINT_UNVERIFIED, TRUST_PROVISIONAL,
};

/// Where quarantine entries live, relative to the project root: outside `.harness/` and
/// `library/`, so ordinary assembly and recall do not see them.
pub const QUARANTINE_DIR: &str = "quarantine";

/// Incomplete imports. The name starts with `.` so readers ignore it, and it is never read as an
/// entry.
pub const STAGING_DIR: &str = ".staging";

/// Fourteen days: a lab default, not an acceptance policy.
pub const TTL_SECONDS: u64 = 14 * 24 * 60 * 60;

pub const MAX_ENTRIES: usize = 32;
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_BUNDLE_FILES: usize = 1024;
pub const MAX_DEPTH: usize = 16;

const RECORD_MAX_BYTES: u64 = 4 * 1024 * 1024;
const EVIDENCE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const LESSON_MAX_CHARS: usize = 4096;
const REASON_MAX_CHARS: usize = 4096;
const SNIPPET_MAX_CHARS: usize = 600;

const ENTRY_MANIFEST: &str = "quarantine.json";
const EVIDENCE_MANIFEST: &str = "experiment.json";
const REJECTION_FILE: &str = "rejection.json";

// ---------------------------------------------------------------------------------------------
// Small value types
// ---------------------------------------------------------------------------------------------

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

/// What the import did, for the CLI and for tests.
#[derive(Debug, Clone, Serialize)]
pub struct AddReport {
    pub schema_version: u32,
    pub candidate_id: String,
    pub source_run: String,
    pub state: String,
    pub already_present: bool,
    pub dry_run: bool,
    pub bytes: u64,
    pub files: usize,
    pub expires_at: String,
}

/// One entry as `list` reports it.
#[derive(Debug, Clone, Serialize)]
pub struct ListItem {
    pub candidate_id: String,
    pub state: String,
    pub source_run: String,
    pub imported_at: String,
    pub expires_at: String,
    pub bytes: u64,
    pub files: usize,
    pub trust: String,
    pub taint: Vec<String>,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListReport {
    pub schema_version: u32,
    pub entries: Vec<ListItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyItem {
    pub candidate_id: String,
    pub state: String,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub schema_version: u32,
    pub ok: bool,
    pub entries: Vec<VerifyItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GcReport {
    pub schema_version: u32,
    pub entries: usize,
    pub total_bytes: u64,
    pub expired: Vec<String>,
    pub orphans: Vec<String>,
    pub staging: Vec<String>,
    pub foreign_staging: Vec<String>,
    /// Always empty: R03 disabled deletion. Kept so the JSON shape does not change.
    pub removed: Vec<String>,
}

/// A quoted, non-executable fragment of untrusted data. `text` is the raw file text (never HTML):
/// the API/JSON consumer receives data and escapes at render time, while the CLI transport escapes
/// in [`Snippet::block`]. `line` is the 1-based line the query matched, or 1 for an empty query.
#[derive(Debug, Clone, Serialize)]
pub struct Snippet {
    pub candidate: String,
    pub path: String,
    pub label: String,
    pub source: String,
    pub line: usize,
    pub text: String,
}

impl Snippet {
    /// The transport format: an attribute block a reader can recognise as data, with `<`, `>` and
    /// `&` escaped in the body so the closing tag cannot be forged.
    pub fn block(&self) -> String {
        format!(
            "<quarantine-data candidate=\"{}\" path=\"{}\" label=\"{}\" source=\"{}\">\n{}\n</quarantine-data>",
            escape_attr(&self.candidate),
            escape_attr(&self.path),
            escape_attr(&self.label),
            escape_attr(&self.source),
            escape_data(&self.text)
        )
    }
}

struct EntryCheck {
    manifest: Option<QuarantineManifest>,
    rejection: Option<Rejection>,
    problems: Vec<String>,
}

struct Usage {
    entries: usize,
    bytes: u64,
}

// ---------------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------------

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

fn rfc3339(seconds: u64) -> String {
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

/// RFC 3339 UTC with the exact shape M9-A writes; anything else is corruption, not a date.
fn parse_rfc3339(value: &str) -> Option<u64> {
    let bytes = value.as_bytes();
    if bytes.len() != 20 || bytes[19] != b'Z' {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let mut number = 0i64;
        for byte in &bytes[range] {
            if !byte.is_ascii_digit() {
                return None;
            }
            number = number * 10 + i64::from(byte - b'0');
        }
        Some(number)
    };
    let year = digits(0..4)?;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    let hour = digits(11..13)?;
    let minute = digits(14..16)?;
    let second = digits(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hour as u64 * 3_600 + minute as u64 * 60 + second as u64)
}

/// Howard Hinnant's civil-date conversion, used without a date crate.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

// ---------------------------------------------------------------------------------------------
// Bytes and hashing
// ---------------------------------------------------------------------------------------------

fn sha256_hex(bytes: &[u8]) -> String {
    experiment::sha256_hex(bytes)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Read one regular file through a no-follow descriptor, bounded before allocation. A symlink or
/// reparse point at the final component is refused; intermediate components are checked by the
/// callers that walk a known directory.
fn read_regular(path: &Path, limit: u64, what: &str) -> Result<Vec<u8>, String> {
    let file = experiment::open_no_follow(path)
        .map_err(|err| format!("{what} {}: {err}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if experiment::metadata_is_reparse(&meta) {
        return Err(format!(
            "{what} {}: symlink or reparse point",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!("{what} {}: not a regular file", path.display()));
    }
    if meta.len() > limit {
        return Err(format!(
            "{what} {}: {} bytes, above the {limit}-byte limit",
            path.display(),
            meta.len()
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let mut reader = file.take(limit + 1);
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{what} {}: {err}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "{what} {}: grew above the {limit}-byte limit",
            path.display()
        ));
    }
    Ok(bytes)
}

/// Write a fresh file and refuse to overwrite. Staging is ours, so a collision is a bug, not data.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    file.write_all(bytes)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    file.sync_all()
        .map_err(|err| format!("{}: {err}", path.display()))
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

fn canonical_root(root: &Path) -> Result<PathBuf, Error> {
    let canonical = fs::canonicalize(root)
        .map_err(|err| Error::Usage(format!("root {}: {err}", root.display())))?;
    if !canonical.is_dir() {
        return Err(Error::Usage(format!(
            "root {}: not a directory",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn validate_run_name(run: &str) -> Result<(), Error> {
    if run.is_empty() || run.len() > 128 {
        return Err(Error::Usage(format!(
            "run id must be 1..=128 characters, got {run:?}"
        )));
    }
    if run == "." || run == ".." || run.starts_with('.') {
        return Err(Error::Usage(format!(
            "run id must not start with a dot: {run:?}"
        )));
    }
    if !run
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(Error::Usage(format!(
            "run id must use only ASCII letters, digits, '-', '_' and '.': {run:?}"
        )));
    }
    Ok(())
}

fn validate_candidate_id(value: &str) -> Result<(), Error> {
    if !is_sha256_hex(value) {
        return Err(Error::Usage(format!(
            "candidate id must be 64 lowercase hex characters, got {value:?}"
        )));
    }
    Ok(())
}

/// A safe path from the shared M9-A rules; the duplicate here is only the error wrapper.
fn safe_rel(path: &str) -> Result<String, Error> {
    experiment::safe_rel(path).map_err(|err| Error::Corrupt(vec![err]))
}

fn depth(path: &str) -> usize {
    path.split('/').filter(|part| !part.is_empty()).count()
}

/// Case-insensitive duplicate detection for portable bundles.
fn has_case_duplicate(paths: &[String]) -> Option<String> {
    let mut seen = BTreeSet::new();
    for path in paths {
        let folded = path.to_lowercase();
        if !seen.insert(folded) {
            return Some(path.clone());
        }
    }
    None
}

fn ensure_real_dir(path: &Path, what: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if experiment::metadata_is_reparse(&meta) {
                return Err(format!(
                    "{what} {}: symlink or reparse point",
                    path.display()
                ));
            }
            if !meta.is_dir() {
                return Err(format!("{what} {}: not a directory", path.display()));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|err| format!("{what} {}: {err}", path.display()))
        }
        Err(err) => Err(format!("{what} {}: {err}", path.display())),
    }
}

fn dir_size(dir: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let entries = fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("{}: {err}", dir.display()))?;
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|err| format!("{}: {err}", entry.path().display()))?;
        if experiment::metadata_is_reparse(&meta) {
            return Err(format!(
                "{}: symlink or reparse point inside an entry",
                entry.path().display()
            ));
        }
        if meta.is_dir() {
            total += dir_size(&entry.path())?;
        } else if meta.is_file() {
            total += meta.len();
        }
    }
    Ok(total)
}

// ---------------------------------------------------------------------------------------------
// Reading source evidence
// ---------------------------------------------------------------------------------------------

fn source_dir(root: &Path, run: &str) -> Result<PathBuf, Error> {
    validate_run_name(run)?;
    let runs = root.join(RUNS_DIR);
    let runs = fs::canonicalize(&runs)
        .map_err(|err| Error::Refused(format!("runs directory {}: {err}", runs.display())))?;
    if runs.parent() != Some(root) {
        return Err(Error::Refused(format!(
            "{}: runs directory escapes the project root",
            runs.display()
        )));
    }
    let run_dir = fs::canonicalize(runs.join(run))
        .map_err(|err| Error::Refused(format!("run {run:?}: {err}")))?;
    if run_dir.parent() != Some(runs.as_path()) {
        return Err(Error::Refused(format!(
            "run {run:?} does not name a directory directly under {}",
            runs.display()
        )));
    }
    let source = fs::canonicalize(run_dir.join(EXPERIMENT_DIR)).map_err(|err| {
        Error::Refused(format!(
            "run {run:?} has no {EXPERIMENT_DIR} directory: {err}"
        ))
    })?;
    if source.parent() != Some(run_dir.as_path()) {
        return Err(Error::Refused(format!(
            "run {run:?}: experiment directory escapes the run"
        )));
    }
    Ok(source)
}

/// Only a verified M9-A experiment with an offline producer is importable. The rest of the
/// integrity argument is `experiment::check_manifest`, which re-hashes every piece of evidence.
fn validate_verified(manifest: &ExperimentManifest) -> Result<(), Error> {
    if manifest.status != Status::Verified {
        return Err(Error::Refused(format!(
            "experiment status is {}; only verified evidence can be imported",
            manifest.status.as_str()
        )));
    }
    if !matches!(manifest.verdict.gate, GateVerdict::Pass | GateVerdict::None) {
        return Err(Error::Refused(format!(
            "experiment gate is {}; only PASS or none can be imported",
            manifest.verdict.gate.as_str()
        )));
    }
    if manifest.producer.mode != "stub"
        || manifest.producer.provider.is_some()
        || manifest.producer.model.is_some()
        || manifest.producer.requests != 0
        || manifest.producer.tokens.is_some()
        || manifest.producer.cost.is_some()
    {
        return Err(Error::Refused(
            "experiment producer is not the offline stub".to_string(),
        ));
    }
    if manifest.taint != vec![TAINT_UNVERIFIED.to_string()] {
        return Err(Error::Refused(format!(
            "experiment taint must be [{TAINT_UNVERIFIED:?}], got {:?}",
            manifest.taint
        )));
    }
    if manifest.budget.limits.spend_cents != 0 || manifest.budget.used.spend_cents != 0 {
        return Err(Error::Refused("experiment spend must be 0".to_string()));
    }
    if !is_sha256_hex(&manifest.candidate_id) || !is_sha256_hex(&manifest.baseline_id) {
        return Err(Error::Refused(
            "experiment ids are not lowercase SHA-256 values".to_string(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------------

/// Import one verified run. `dry_run` performs every check and stops before staging.
pub fn add(root: &Path, run: &str, dry_run: bool) -> Result<AddReport, Error> {
    let root = canonical_root(root)?;
    let source = source_dir(&root, run)?;

    let experiment_bytes = read_regular(
        &source.join(MANIFEST_FILE_NAME),
        RECORD_MAX_BYTES,
        "experiment manifest",
    )
    .map_err(|err| Error::Corrupt(vec![err]))?;
    let experiment_manifest: ExperimentManifest = serde_json::from_slice(&experiment_bytes)
        .map_err(|err| Error::Corrupt(vec![format!("{MANIFEST_FILE_NAME}: {err}")]))?;
    validate_verified(&experiment_manifest)?;

    let problems = experiment::check_manifest(&source, &experiment_manifest);
    if !problems.is_empty() {
        return Err(Error::Corrupt(problems));
    }

    let index_bytes = read_regular(
        &source.join("trees/candidate/tree.json"),
        RECORD_MAX_BYTES,
        "candidate tree index",
    )
    .map_err(|err| Error::Corrupt(vec![err]))?;
    let index: TreeIndex = serde_json::from_slice(&index_bytes)
        .map_err(|err| Error::Corrupt(vec![format!("trees/candidate/tree.json: {err}")]))?;
    if index.schema_version != SCHEMA_VERSION {
        return Err(Error::Corrupt(vec![format!(
            "candidate tree index schema_version is {}, expected {SCHEMA_VERSION}",
            index.schema_version
        )]));
    }
    if index.id != experiment_manifest.candidate_id {
        return Err(Error::Corrupt(vec![format!(
            "candidate tree id {} does not match manifest candidate_id {}",
            index.id, experiment_manifest.candidate_id
        )]));
    }
    if index.files.is_empty() {
        return Err(Error::Corrupt(vec![
            "candidate tree index lists no files".to_string(),
        ]));
    }
    let mut candidate_files = Vec::with_capacity(index.files.len());
    for file in &index.files {
        let rel = safe_rel(&file.path)?;
        if rel != file.path {
            return Err(Error::Corrupt(vec![format!(
                "candidate tree path {:?} is not normalized",
                file.path
            )]));
        }
        if !is_sha256_hex(&file.sha256) {
            return Err(Error::Corrupt(vec![format!(
                "candidate tree file {:?}: sha256 is not lowercase",
                file.path
            )]));
        }
        candidate_files.push(CandidateFile {
            path: rel,
            sha256: file.sha256.clone(),
        });
    }

    let mut bundle = vec![BundleEntry {
        path: EVIDENCE_MANIFEST.to_string(),
        kind: "experiment-manifest".to_string(),
        sha256: sha256_hex(&experiment_bytes),
        size: experiment_bytes.len() as u64,
    }];
    let mut copies: Vec<(String, Vec<u8>)> = Vec::with_capacity(experiment_manifest.evidence.len());
    let mut paths = vec![EVIDENCE_MANIFEST.to_string()];
    let mut entry_bytes = experiment_bytes.len() as u64;
    for evidence in &experiment_manifest.evidence {
        let rel = safe_rel(&evidence.path)?;
        if rel != evidence.path {
            return Err(Error::Corrupt(vec![format!(
                "evidence path {:?} is not normalized",
                evidence.path
            )]));
        }
        let bytes = read_regular(&source.join(&rel), EVIDENCE_MAX_BYTES, "evidence")
            .map_err(|err| Error::Corrupt(vec![err]))?;
        if sha256_hex(&bytes) != evidence.sha256 {
            return Err(Error::Corrupt(vec![format!(
                "evidence {:?}: content changed between validation and copy",
                evidence.path
            )]));
        }
        let stored = format!("bundle/{rel}");
        entry_bytes += bytes.len() as u64;
        bundle.push(BundleEntry {
            path: stored.clone(),
            kind: evidence.kind.clone(),
            sha256: evidence.sha256.clone(),
            size: bytes.len() as u64,
        });
        paths.push(stored);
        copies.push((rel, bytes));
    }
    if let Some(duplicate) = has_case_duplicate(&paths) {
        return Err(Error::Corrupt(vec![format!(
            "bundle has a case-folded duplicate path {duplicate:?}"
        )]));
    }

    let imported_at = now_epoch();
    let manifest = QuarantineManifest {
        schema_version: SCHEMA_VERSION,
        candidate_id: experiment_manifest.candidate_id.clone(),
        baseline_id: experiment_manifest.baseline_id.clone(),
        candidate: CandidateRef {
            tree_id: index.id.clone(),
            files: candidate_files,
        },
        source: SourceRef {
            run_id: run.to_string(),
            experiment_manifest_sha256: sha256_hex(&experiment_bytes),
            experiment_status: experiment_manifest.status.as_str().to_string(),
            gate: experiment_manifest.verdict.gate.as_str().to_string(),
            gate_report_sha256: experiment_manifest.verdict.report_sha256.clone(),
            suite: experiment_manifest.suite.clone(),
            producer: experiment_manifest.producer.clone(),
        },
        bundle,
        labels: Labels {
            taint: vec![TAINT_UNVERIFIED.to_string()],
            trust: TRUST_PROVISIONAL.to_string(),
        },
        lesson: experiment_manifest
            .notes
            .chars()
            .take(LESSON_MAX_CHARS)
            .collect(),
        imported_at: rfc3339(imported_at),
        expires_at: rfc3339(imported_at + TTL_SECONDS),
        notes: format!("imported from runs/{run}/experiment; nothing promoted"),
    };

    let quarantine = root.join(QUARANTINE_DIR);
    let target = quarantine.join(&manifest.candidate_id);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if experiment::metadata_is_reparse(&meta) || !meta.is_dir() {
            return Err(Error::Refused(format!(
                "entry {} already exists as a symlink or non-directory; nothing was overwritten",
                manifest.candidate_id
            )));
        }
        let existing = verify_entry(&target);
        if !existing.problems.is_empty() {
            return Err(Error::Refused(format!(
                "entry {} already exists and is corrupt ({} problems); nothing was overwritten",
                manifest.candidate_id,
                existing.problems.len()
            )));
        }
        let Some(existing_manifest) = existing.manifest else {
            return Err(Error::Refused(format!(
                "entry {} already exists without a readable record",
                manifest.candidate_id
            )));
        };
        if same_record(&existing_manifest, &manifest) {
            return Ok(AddReport {
                schema_version: SCHEMA_VERSION,
                candidate_id: manifest.candidate_id.clone(),
                source_run: run.to_string(),
                state: "provisional".to_string(),
                already_present: true,
                dry_run,
                bytes: entry_bytes,
                files: manifest.bundle.len(),
                expires_at: existing_manifest.expires_at,
            });
        }
        return Err(Error::Refused(format!(
            "entry {} already exists with different content; nothing was overwritten",
            manifest.candidate_id
        )));
    }

    check_quota(&quarantine, entry_bytes, manifest.bundle.len())?;

    if dry_run {
        return Ok(AddReport {
            schema_version: SCHEMA_VERSION,
            candidate_id: manifest.candidate_id.clone(),
            source_run: run.to_string(),
            state: "provisional".to_string(),
            already_present: false,
            dry_run: true,
            bytes: entry_bytes,
            files: manifest.bundle.len(),
            expires_at: manifest.expires_at.clone(),
        });
    }

    ensure_real_dir(&quarantine, "quarantine directory").map_err(Error::Refused)?;
    let staging_root = quarantine.join(STAGING_DIR);
    ensure_real_dir(&staging_root, "quarantine staging directory").map_err(Error::Refused)?;
    let staging = unique_staging(&staging_root, &manifest.candidate_id)?;

    let published = publish(&staging, &manifest, &experiment_bytes, &copies);
    if let Err(problem) = published {
        discard_staging(&staging);
        return Err(Error::Refused(problem));
    }
    // Re-read the staged copy exactly as a later reader will; a byte that changed between the
    // copy and this check is a refusal, never a partial publication.
    let staged = verify_entry(&staging);
    if !staged.problems.is_empty() {
        discard_staging(&staging);
        return Err(Error::Corrupt(staged.problems));
    }
    if fs::symlink_metadata(&target).is_ok() {
        discard_staging(&staging);
        return Err(Error::Refused(format!(
            "entry {} appeared while importing; nothing was overwritten",
            manifest.candidate_id
        )));
    }
    if let Err(err) = fs::rename(&staging, &target) {
        discard_staging(&staging);
        return Err(Error::Refused(format!(
            "{} -> {}: {err}; nothing was published",
            staging.display(),
            target.display()
        )));
    }

    Ok(AddReport {
        schema_version: SCHEMA_VERSION,
        candidate_id: manifest.candidate_id,
        source_run: run.to_string(),
        state: "provisional".to_string(),
        already_present: false,
        dry_run: false,
        bytes: entry_bytes,
        files: manifest.bundle.len(),
        expires_at: manifest.expires_at,
    })
}

/// The identity of an imported candidate, deliberately excluding the observation window: a second
/// `add` of the same published run a minute later must not look like a different record and must
/// not rewrite the first one.
fn same_record(left: &QuarantineManifest, right: &QuarantineManifest) -> bool {
    left.candidate_id == right.candidate_id
        && left.baseline_id == right.baseline_id
        && left.candidate == right.candidate
        && left.source.experiment_manifest_sha256 == right.source.experiment_manifest_sha256
        && left.bundle == right.bundle
        && left.labels == right.labels
        && left.lesson == right.lesson
}

fn discard_staging(staging: &Path) {
    match fs::symlink_metadata(staging) {
        Ok(meta) if meta.is_dir() && !is_link_like(&meta) => {
            let _ = fs::remove_dir_all(staging);
        }
        _ => {}
    }
}

fn unique_staging(root: &Path, candidate: &str) -> Result<PathBuf, Error> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    unique_staging_at(root, candidate, nanos)
}

fn unique_staging_at(root: &Path, candidate: &str, nanos: u128) -> Result<PathBuf, Error> {
    for attempt in 0..32u32 {
        let name = format!(
            "{candidate}.staging-{}-{nanos}-{attempt}",
            std::process::id()
        );
        let path = root.join(name);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(Error::Refused(format!(
                    "cannot create staging directory {}: {err}; nothing was written",
                    path.display()
                )));
            }
        }
    }
    Err(Error::Refused(format!(
        "cannot create a fresh staging directory for {candidate} after 32 attempts; \
         nothing was written"
    )))
}

fn publish(
    staging: &Path,
    manifest: &QuarantineManifest,
    experiment_bytes: &[u8],
    copies: &[(String, Vec<u8>)],
) -> Result<(), String> {
    let meta = fs::symlink_metadata(staging)
        .map_err(|err| format!("staging {}: {err}", staging.display()))?;
    if is_link_like(&meta) || !meta.is_dir() {
        return Err(format!(
            "staging {} is not a real directory; nothing was written",
            staging.display()
        ));
    }
    for (rel, bytes) in copies {
        write_new(&staging.join("bundle").join(rel), bytes)?;
    }
    write_new(&staging.join(EVIDENCE_MANIFEST), experiment_bytes)?;
    let mut record = serde_json::to_vec_pretty(manifest)
        .map_err(|err| format!("serializing quarantine.json: {err}"))?;
    record.push(b'\n');
    write_new(&staging.join(ENTRY_MANIFEST), &record)?;
    Ok(())
}

fn check_quota(quarantine: &Path, entry_bytes: u64, files: usize) -> Result<(), Error> {
    if files > MAX_BUNDLE_FILES {
        return Err(Error::Refused(format!(
            "entry has {files} files, above the {MAX_BUNDLE_FILES}-file limit; nothing was written"
        )));
    }
    if entry_bytes > MAX_ENTRY_BYTES {
        return Err(Error::Refused(format!(
            "entry is {entry_bytes} bytes, above the {MAX_ENTRY_BYTES}-byte per-entry limit; nothing was written"
        )));
    }
    let usage = usage(quarantine)?;
    if usage.entries >= MAX_ENTRIES {
        return Err(Error::Refused(format!(
            "quarantine holds {} entries, at the {MAX_ENTRIES}-entry limit; nothing was removed",
            usage.entries
        )));
    }
    let projected = usage.bytes.saturating_add(entry_bytes);
    if projected > MAX_TOTAL_BYTES {
        return Err(Error::Refused(format!(
            "quarantine would hold {projected} bytes, above the {MAX_TOTAL_BYTES}-byte limit; nothing was removed"
        )));
    }
    Ok(())
}

fn usage(quarantine: &Path) -> Result<Usage, Error> {
    let mut entries = 0usize;
    let mut bytes = 0u64;

    // A missing quarantine is legitimately empty; every other failure must refuse the import
    // rather than under-count what is already there.
    match fs::symlink_metadata(quarantine) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Usage { entries, bytes });
        }
        Err(err) => {
            return Err(Error::Refused(format!(
                "cannot inspect {}: {err}; refusing to compute the quarantine quota",
                quarantine.display()
            )));
        }
        Ok(meta) if is_link_like(&meta) => {
            return Err(Error::Refused(format!(
                "{} is a symlink or reparse point; refusing to compute the quarantine quota",
                quarantine.display()
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(Error::Refused(format!(
                "{} is not a directory; refusing to compute the quarantine quota",
                quarantine.display()
            )));
        }
        Ok(_) => {}
    }

    let read = fs::read_dir(quarantine).map_err(|err| {
        Error::Refused(format!(
            "cannot read {}: {err}; refusing to compute the quarantine quota",
            quarantine.display()
        ))
    })?;
    for entry in read {
        let entry = entry.map_err(|err| {
            Error::Refused(format!(
                "cannot enumerate {}: {err}; refusing to compute the quarantine quota",
                quarantine.display()
            ))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == STAGING_DIR || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            Error::Refused(format!(
                "cannot inspect {}: {err}; refusing to compute the quarantine quota",
                path.display()
            ))
        })?;
        if is_link_like(&meta) || !meta.is_dir() {
            return Err(Error::Refused(format!(
                "{} is not a real directory; refusing to compute the quarantine quota",
                path.display()
            )));
        }
        entries += 1;
        let size = dir_size(&path).map_err(|err| {
            Error::Refused(format!(
                "cannot measure {}: {err}; refusing to compute the quarantine quota",
                path.display()
            ))
        })?;
        bytes = bytes.checked_add(size).ok_or_else(|| {
            Error::Refused(format!(
                "quarantine size overflows while measuring {}; refusing",
                path.display()
            ))
        })?;
    }
    Ok(Usage { entries, bytes })
}

// ---------------------------------------------------------------------------------------------
// Reading an entry
// ---------------------------------------------------------------------------------------------

fn read_record(dir: &Path, problems: &mut Vec<String>) -> Option<QuarantineManifest> {
    let path = dir.join(ENTRY_MANIFEST);
    let bytes = match read_regular(&path, RECORD_MAX_BYTES, ENTRY_MANIFEST) {
        Ok(bytes) => bytes,
        Err(err) => {
            problems.push(err);
            return None;
        }
    };
    let manifest: QuarantineManifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(err) => {
            problems.push(format!("{ENTRY_MANIFEST}: {err}"));
            return None;
        }
    };
    validate_record(&manifest, problems);
    Some(manifest)
}

fn validate_record(manifest: &QuarantineManifest, problems: &mut Vec<String>) {
    if manifest.schema_version != SCHEMA_VERSION {
        problems.push(format!(
            "schema_version is {}, expected {SCHEMA_VERSION}",
            manifest.schema_version
        ));
    }
    if !is_sha256_hex(&manifest.candidate_id) {
        problems.push("candidate_id is not a lowercase SHA-256".to_string());
    }
    if !is_sha256_hex(&manifest.baseline_id) {
        problems.push("baseline_id is not a lowercase SHA-256".to_string());
    }
    if manifest.candidate.tree_id != manifest.candidate_id {
        problems.push("candidate.tree_id does not match candidate_id".to_string());
    }
    if manifest.candidate.files.is_empty() {
        problems.push("candidate.files is empty".to_string());
    }
    let mut candidate_paths = Vec::new();
    for file in &manifest.candidate.files {
        match safe_rel(&file.path) {
            Ok(rel) if rel == file.path => candidate_paths.push(file.path.clone()),
            Ok(_) => problems.push(format!("candidate path {:?} is not normalized", file.path)),
            Err(err) => problems.push(format!("candidate path: {err}")),
        }
        if !is_sha256_hex(&file.sha256) {
            problems.push(format!(
                "candidate file {:?}: sha256 is not lowercase",
                file.path
            ));
        }
    }
    if let Some(duplicate) = has_case_duplicate(&candidate_paths) {
        problems.push(format!("candidate files repeat {duplicate:?} by case"));
    }

    if manifest.source.experiment_status != "verified" {
        problems.push(format!(
            "source.experiment_status is {:?}, expected \"verified\"",
            manifest.source.experiment_status
        ));
    }
    if manifest.source.gate != "PASS" && manifest.source.gate != "none" {
        problems.push(format!(
            "source.gate is {:?}, expected PASS or none",
            manifest.source.gate
        ));
    }
    if !is_sha256_hex(&manifest.source.experiment_manifest_sha256) {
        problems.push("source.experiment_manifest_sha256 is not lowercase SHA-256".to_string());
    }
    if let Err(err) = validate_run_name(&manifest.source.run_id) {
        problems.push(format!("source.run_id: {}", err.message()));
    }
    if let Some(report) = &manifest.source.gate_report_sha256
        && !is_sha256_hex(report)
    {
        problems.push("source.gate_report_sha256 is not lowercase SHA-256".to_string());
    }
    if let Some(suite) = &manifest.source.suite
        && (!is_sha256_hex(&suite.sha256)
            || suite.id.trim().is_empty()
            || suite.version.trim().is_empty())
    {
        problems.push("source.suite is not a valid suite reference".to_string());
    }
    if manifest.source.producer.mode != "stub"
        || manifest.source.producer.provider.is_some()
        || manifest.source.producer.model.is_some()
        || manifest.source.producer.requests != 0
        || manifest.source.producer.tokens.is_some()
        || manifest.source.producer.cost.is_some()
    {
        problems.push("source.producer is not the offline stub".to_string());
    }

    if manifest.labels.trust != TRUST_PROVISIONAL {
        problems.push(format!(
            "labels.trust is {:?}, expected {TRUST_PROVISIONAL:?}",
            manifest.labels.trust
        ));
    }
    if manifest.labels.taint != vec![TAINT_UNVERIFIED.to_string()] {
        problems.push(format!(
            "labels.taint must be [{TAINT_UNVERIFIED:?}], got {:?}",
            manifest.labels.taint
        ));
    }
    if manifest.lesson.chars().count() > LESSON_MAX_CHARS {
        problems.push(format!(
            "lesson is {} characters, above {LESSON_MAX_CHARS}",
            manifest.lesson.chars().count()
        ));
    }

    if manifest.bundle.is_empty() {
        problems.push("bundle is empty".to_string());
    }
    let mut bundle_paths = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in &manifest.bundle {
        match safe_rel(&entry.path) {
            Ok(rel) if rel == entry.path => {}
            Ok(_) => problems.push(format!("bundle path {:?} is not normalized", entry.path)),
            Err(err) => problems.push(format!("bundle path: {err}")),
        }
        if !seen.insert(entry.path.clone()) {
            problems.push(format!("bundle path {:?} is listed twice", entry.path));
        }
        bundle_paths.push(entry.path.clone());
        if !is_sha256_hex(&entry.sha256) {
            problems.push(format!("bundle {:?}: sha256 is not lowercase", entry.path));
        }
        if entry.kind.trim().is_empty() {
            problems.push(format!("bundle {:?}: kind is empty", entry.path));
        }
        if depth(&entry.path) > MAX_DEPTH {
            problems.push(format!(
                "bundle {:?}: path is deeper than {MAX_DEPTH}",
                entry.path
            ));
        }
    }
    if let Some(duplicate) = has_case_duplicate(&bundle_paths) {
        problems.push(format!("bundle repeats {duplicate:?} by case"));
    }
    match manifest.bundle.first() {
        Some(first)
            if first.path == EVIDENCE_MANIFEST
                && first.kind == "experiment-manifest"
                && first.sha256 == manifest.source.experiment_manifest_sha256 => {}
        Some(first) => problems.push(format!(
            "first bundle entry {:?} is not the copied experiment manifest",
            first.path
        )),
        None => {}
    }
    if manifest.bundle.len() > MAX_BUNDLE_FILES {
        problems.push(format!(
            "bundle lists {} files, above {MAX_BUNDLE_FILES}",
            manifest.bundle.len()
        ));
    }

    let imported = parse_rfc3339(&manifest.imported_at);
    let expires = parse_rfc3339(&manifest.expires_at);
    if imported.is_none() {
        problems.push(format!(
            "imported_at is not RFC 3339 UTC: {:?}",
            manifest.imported_at
        ));
    }
    if expires.is_none() {
        problems.push(format!(
            "expires_at is not RFC 3339 UTC: {:?}",
            manifest.expires_at
        ));
    }
    if let (Some(imported), Some(expires)) = (imported, expires)
        && expires < imported
    {
        problems.push("expires_at is before imported_at".to_string());
    }
}

fn read_rejection(dir: &Path, problems: &mut Vec<String>) -> Option<Rejection> {
    let path = dir.join(REJECTION_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return None;
    }
    let bytes = match read_regular(&path, RECORD_MAX_BYTES, REJECTION_FILE) {
        Ok(bytes) => bytes,
        Err(err) => {
            problems.push(err);
            return None;
        }
    };
    let rejection: Rejection = match serde_json::from_slice(&bytes) {
        Ok(rejection) => rejection,
        Err(err) => {
            problems.push(format!("{REJECTION_FILE}: {err}"));
            return None;
        }
    };
    if rejection.schema_version != SCHEMA_VERSION {
        problems.push(format!(
            "{REJECTION_FILE}: schema_version is {}, expected {SCHEMA_VERSION}",
            rejection.schema_version
        ));
    }
    if rejection.reason.trim().is_empty() || rejection.reason.chars().count() > REASON_MAX_CHARS {
        problems.push(format!(
            "{REJECTION_FILE}: reason must be 1..={REASON_MAX_CHARS} characters"
        ));
    }
    if rejection.by.trim().is_empty() {
        problems.push(format!("{REJECTION_FILE}: by is empty"));
    }
    if parse_rfc3339(&rejection.at).is_none() {
        problems.push(format!("{REJECTION_FILE}: at is not RFC 3339 UTC"));
    }
    Some(rejection)
}

/// Full read-only integrity check: the record, the copied experiment manifest, every bundle hash
/// and size, the composition, and the absence of files nobody listed.
fn verify_entry(dir: &Path) -> EntryCheck {
    let mut problems = Vec::new();
    match fs::symlink_metadata(dir) {
        Ok(meta) if experiment::metadata_is_reparse(&meta) => {
            problems.push(format!("{}: symlink or reparse point", dir.display()));
            return EntryCheck {
                manifest: None,
                rejection: None,
                problems,
            };
        }
        Ok(meta) if !meta.is_dir() => {
            problems.push(format!("{}: not a directory", dir.display()));
            return EntryCheck {
                manifest: None,
                rejection: None,
                problems,
            };
        }
        Err(err) => {
            problems.push(format!("{}: {err}", dir.display()));
            return EntryCheck {
                manifest: None,
                rejection: None,
                problems,
            };
        }
        Ok(_) => {}
    }
    let manifest = read_record(dir, &mut problems);
    let rejection = read_rejection(dir, &mut problems);

    let expected_manifest = dir.join(EVIDENCE_MANIFEST);
    let experiment_manifest = match manifest.as_ref() {
        None => None,
        Some(manifest) => {
            match read_regular(&expected_manifest, RECORD_MAX_BYTES, EVIDENCE_MANIFEST) {
                Ok(bytes) => {
                    if sha256_hex(&bytes) != manifest.source.experiment_manifest_sha256 {
                        problems.push(format!(
                            "{EVIDENCE_MANIFEST}: content does not match source.experiment_manifest_sha256"
                        ));
                    }
                    match serde_json::from_slice::<ExperimentManifest>(&bytes) {
                        Ok(experiment) => {
                            if experiment.candidate_id != manifest.candidate_id {
                                problems.push(format!(
                                    "{EVIDENCE_MANIFEST}: candidate_id does not match the record"
                                ));
                            }
                            if experiment.baseline_id != manifest.baseline_id {
                                problems.push(format!(
                                    "{EVIDENCE_MANIFEST}: baseline_id does not match the record"
                                ));
                            }
                            Some(experiment)
                        }
                        Err(err) => {
                            problems.push(format!("{EVIDENCE_MANIFEST}: {err}"));
                            None
                        }
                    }
                }
                Err(err) => {
                    problems.push(err);
                    None
                }
            }
        }
    };

    if let Some(manifest) = &manifest {
        let bundle_dir = dir.join("bundle");
        let mut expected: BTreeSet<String> = BTreeSet::new();
        expected.insert(ENTRY_MANIFEST.to_string());
        expected.insert(EVIDENCE_MANIFEST.to_string());
        if rejection.is_some() {
            expected.insert(REJECTION_FILE.to_string());
        }
        for entry in &manifest.bundle {
            expected.insert(entry.path.clone());
            // `validate_record` already reported a bad path. Never join it: a record is data, and
            // an unchecked `..` would send the read outside the entry.
            let path = match safe_rel(&entry.path) {
                Ok(rel) if rel == entry.path => dir.join(rel),
                _ => continue,
            };
            match read_regular(&path, MAX_ENTRY_BYTES, "bundle file") {
                Ok(bytes) => {
                    if bytes.len() as u64 != entry.size {
                        problems.push(format!(
                            "bundle {:?}: size {} does not match the recorded {}",
                            entry.path,
                            bytes.len(),
                            entry.size
                        ));
                    }
                    if sha256_hex(&bytes) != entry.sha256 {
                        problems.push(format!(
                            "bundle {:?}: content does not match its sha256",
                            entry.path
                        ));
                    }
                }
                Err(err) => problems.push(err),
            }
        }
        let mut actual = BTreeSet::new();
        walk_files(dir, "", &mut actual, &mut problems);
        for extra in actual.difference(&expected) {
            problems.push(format!("unlisted file {extra:?}"));
        }
        for missing in expected.difference(&actual) {
            problems.push(format!("missing file {missing:?}"));
        }

        if let Some(experiment) = &experiment_manifest {
            let composition = experiment::check_manifest(&bundle_dir, experiment);
            problems.extend(composition);
            let mut recorded: BTreeMap<String, (String, String)> = BTreeMap::new();
            for entry in &manifest.bundle {
                if entry.path == EVIDENCE_MANIFEST {
                    continue;
                }
                let rel = entry.path.strip_prefix("bundle/").unwrap_or(&entry.path);
                recorded.insert(rel.to_string(), (entry.sha256.clone(), entry.kind.clone()));
            }
            let mut evidence = BTreeMap::new();
            for entry in &experiment.evidence {
                evidence.insert(
                    entry.path.clone(),
                    (entry.sha256.clone(), entry.kind.clone()),
                );
            }
            if recorded != evidence {
                problems
                    .push("bundle list does not match the experiment evidence list".to_string());
            }
            match read_tree_index(dir, &experiment.candidate_id) {
                Some(files) => {
                    if files != manifest.candidate.files {
                        problems.push(
                            "candidate.files does not match trees/candidate/tree.json".to_string(),
                        );
                    }
                }
                None => problems
                    .push("trees/candidate/tree.json is unreadable or inconsistent".to_string()),
            }
        }
    }

    EntryCheck {
        manifest,
        rejection,
        problems,
    }
}

fn read_tree_index(dir: &Path, candidate_id: &str) -> Option<Vec<CandidateFile>> {
    let path = dir.join("bundle/trees/candidate/tree.json");
    let bytes = read_regular(&path, RECORD_MAX_BYTES, "candidate tree index").ok()?;
    let index: TreeIndex = serde_json::from_slice(&bytes).ok()?;
    if index.schema_version != SCHEMA_VERSION || index.id != candidate_id {
        return None;
    }
    let mut files = Vec::with_capacity(index.files.len());
    for file in index.files {
        if experiment::safe_rel(&file.path).ok()? != file.path {
            return None;
        }
        files.push(CandidateFile {
            path: file.path,
            sha256: file.sha256,
        });
    }
    Some(files)
}

fn walk_files(dir: &Path, prefix: &str, files: &mut BTreeSet<String>, problems: &mut Vec<String>) {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(err) => {
            problems.push(format!("{}: {err}", dir.display()));
            return;
        }
    };
    for entry in read {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                problems.push(format!("{}: {err}", dir.display()));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            problems.push(format!("{}: unreadable", path.display()));
            continue;
        };
        if experiment::metadata_is_reparse(&meta) {
            problems.push(format!("{rel}: symlink or reparse point"));
            continue;
        }
        if meta.is_dir() {
            walk_files(&path, &rel, files, problems);
        } else if meta.is_file() {
            files.insert(rel);
        } else {
            problems.push(format!("{rel}: not a regular file"));
        }
    }
}

fn entry_state(check: &EntryCheck, now: u64) -> &'static str {
    if !check.problems.is_empty() {
        return "corrupt";
    }
    if check.rejection.is_some() {
        return "rejected";
    }
    if let Some(manifest) = &check.manifest
        && parse_rfc3339(&manifest.expires_at).is_some_and(|expires| now > expires)
    {
        return "expired";
    }
    "provisional"
}

fn is_expired_at(manifest: &QuarantineManifest, now: u64) -> bool {
    parse_rfc3339(&manifest.expires_at).is_some_and(|expires| now > expires)
}

fn entry_dirs(quarantine: &Path) -> Result<Vec<(String, PathBuf)>, Error> {
    let meta = match fs::symlink_metadata(quarantine) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::Refused(format!(
                "cannot inspect {}: {err}; refusing to report an empty quarantine",
                quarantine.display()
            )));
        }
    };
    if is_link_like(&meta) {
        return Err(Error::Refused(format!(
            "{} is a symlink or reparse point; refusing to enumerate the quarantine",
            quarantine.display()
        )));
    }
    if !meta.is_dir() {
        return Err(Error::Refused(format!(
            "{} is not a directory; refusing to enumerate the quarantine",
            quarantine.display()
        )));
    }
    let read = fs::read_dir(quarantine).map_err(|err| {
        Error::Refused(format!(
            "cannot read {}: {err}; refusing to report an empty quarantine",
            quarantine.display()
        ))
    })?;
    let mut entries = Vec::new();
    for entry in read {
        let entry = entry.map_err(|err| {
            Error::Refused(format!(
                "cannot enumerate {}: {err}; refusing to drop entries",
                quarantine.display()
            ))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        entries.push((name, entry.path()));
    }
    entries.sort();
    Ok(entries)
}

fn load_published(root: &Path, candidate: &str) -> Result<(PathBuf, EntryCheck), Error> {
    validate_candidate_id(candidate)?;
    let root = canonical_root(root)?;
    let dir = root.join(QUARANTINE_DIR).join(candidate);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if !experiment::metadata_is_reparse(&meta) && meta.is_dir() => {}
        Ok(_) => {
            return Err(Error::Refused(format!(
                "quarantine entry {candidate:?} is not a real directory"
            )));
        }
        Err(_) => {
            return Err(Error::Refused(format!("no quarantine entry {candidate:?}")));
        }
    }
    let check = verify_entry(&dir);
    Ok((dir, check))
}

// ---------------------------------------------------------------------------------------------
// Read-only commands
// ---------------------------------------------------------------------------------------------

pub fn list(root: &Path) -> Result<ListReport, Error> {
    let root = canonical_root(root)?;
    let quarantine = root.join(QUARANTINE_DIR);
    let now = now_epoch();
    let mut entries = Vec::new();
    for (name, path) in entry_dirs(&quarantine)? {
        let mut check = verify_entry(&path);
        if let Some(manifest) = &check.manifest
            && manifest.candidate_id != name
        {
            check.problems.push(format!(
                "{name}: directory name does not match candidate_id {}",
                manifest.candidate_id
            ));
        }
        let state = entry_state(&check, now);
        let manifest = check.manifest;
        let bytes = dir_size(&path).unwrap_or(0);
        entries.push(ListItem {
            candidate_id: name,
            state: state.to_string(),
            source_run: manifest
                .as_ref()
                .map(|m| m.source.run_id.clone())
                .unwrap_or_default(),
            imported_at: manifest
                .as_ref()
                .map(|m| m.imported_at.clone())
                .unwrap_or_default(),
            expires_at: manifest
                .as_ref()
                .map(|m| m.expires_at.clone())
                .unwrap_or_default(),
            bytes,
            files: manifest.as_ref().map(|m| m.bundle.len()).unwrap_or(0),
            trust: manifest
                .as_ref()
                .map(|m| m.labels.trust.clone())
                .unwrap_or_default(),
            taint: manifest
                .as_ref()
                .map(|m| m.labels.taint.clone())
                .unwrap_or_default(),
            problems: check.problems,
        });
    }
    Ok(ListReport {
        schema_version: SCHEMA_VERSION,
        entries,
    })
}

pub fn show(root: &Path, candidate: &str) -> Result<(QuarantineManifest, String), Error> {
    let (_dir, check) = load_published(root, candidate)?;
    if !check.problems.is_empty() {
        return Err(Error::Corrupt(check.problems));
    }
    let now = now_epoch();
    let state = entry_state(&check, now).to_string();
    let manifest = check
        .manifest
        .ok_or_else(|| Error::Corrupt(vec!["entry has no readable record".to_string()]))?;
    Ok((manifest, state))
}

pub fn verify(root: &Path, candidate: Option<&str>) -> Result<VerifyReport, Error> {
    let root = canonical_root(root)?;
    let quarantine = root.join(QUARANTINE_DIR);
    let now = now_epoch();
    let mut items = Vec::new();
    if let Some(candidate) = candidate {
        validate_candidate_id(candidate)?;
        let (_, check) = load_published(&root, candidate)?;
        items.push(VerifyItem {
            candidate_id: candidate.to_string(),
            state: entry_state(&check, now).to_string(),
            problems: check.problems,
        });
    } else {
        for (name, path) in entry_dirs(&quarantine)? {
            let check = verify_entry(&path);
            let mut problems = check.problems;
            match &check.manifest {
                None => problems.push(format!("{name}: no readable {ENTRY_MANIFEST} (orphan)")),
                Some(manifest) if manifest.candidate_id != name => problems.push(format!(
                    "{name}: directory name does not match candidate_id {}",
                    manifest.candidate_id
                )),
                Some(_) => {}
            }
            let state = entry_state(
                &EntryCheck {
                    manifest: check.manifest.clone(),
                    rejection: check.rejection.clone(),
                    problems: problems.clone(),
                },
                now,
            )
            .to_string();
            items.push(VerifyItem {
                candidate_id: name,
                state,
                problems,
            });
        }
    }
    let ok = items.iter().all(|item| item.problems.is_empty());
    Ok(VerifyReport {
        schema_version: SCHEMA_VERSION,
        ok,
        entries: items,
    })
}

pub fn reject(root: &Path, candidate: &str, reason: &str, by: &str) -> Result<Rejection, Error> {
    if reason.trim().is_empty() || reason.chars().count() > REASON_MAX_CHARS {
        return Err(Error::Usage(format!(
            "reason must be 1..={REASON_MAX_CHARS} characters"
        )));
    }
    let (dir, check) = load_published(root, candidate)?;
    if !check.problems.is_empty() {
        return Err(Error::Corrupt(check.problems));
    }
    if check.rejection.is_some() {
        return Err(Error::Refused(format!(
            "entry {candidate:?} is already rejected"
        )));
    }
    let rejection = Rejection {
        schema_version: SCHEMA_VERSION,
        at: rfc3339(now_epoch()),
        reason: reason.to_string(),
        by: by.to_string(),
    };
    let mut bytes = serde_json::to_vec_pretty(&rejection)
        .map_err(|err| Error::Refused(format!("serializing rejection: {err}")))?;
    bytes.push(b'\n');
    let temp = dir.join(format!(".rejection-{}-{}", std::process::id(), now_epoch()));
    write_new(&temp, &bytes).map_err(Error::Refused)?;
    fs::rename(&temp, dir.join(REJECTION_FILE)).map_err(|err| {
        let _ = fs::remove_file(&temp);
        Error::Refused(format!("writing {REJECTION_FILE}: {err}"))
    })?;
    Ok(rejection)
}

pub fn gc(
    root: &Path,
    staging_clean: bool,
    older_than_hours: Option<u64>,
    dry_run: bool,
) -> Result<GcReport, Error> {
    gc_at(root, staging_clean, older_than_hours, dry_run, now_epoch())
}

fn gc_at(
    root: &Path,
    staging_clean: bool,
    older_than_hours: Option<u64>,
    dry_run: bool,
    now: u64,
) -> Result<GcReport, Error> {
    if staging_clean && older_than_hours.is_none() {
        return Err(Error::Usage(
            "--staging-clean needs --older-than <hours>".to_string(),
        ));
    }
    if let Some(hours) = older_than_hours
        && hours == 0
    {
        return Err(Error::Usage(
            "--older-than must be at least 1 hour".to_string(),
        ));
    }
    let _ = dry_run;
    let root = canonical_root(root)?;
    let quarantine = root.join(QUARANTINE_DIR);
    let has_quarantine = existing_real_dir(&quarantine, "quarantine root")?;
    let staging_root = quarantine.join(STAGING_DIR);
    let has_staging = has_quarantine && existing_real_dir(&staging_root, "staging directory")?;
    if staging_clean {
        // Deletion through an attacker-controlled `.staging` name was the R03 P1 defect. R03
        // disables the only deletion path instead of trusting a path to prove ownership.
        return Err(Error::Refused(
            "--staging-clean is disabled: this revision only inventories and never deletes; use gc --dry-run, which removes nothing"
                .to_string(),
        ));
    }
    if !has_quarantine {
        // Nothing exists yet: an empty inventory is honest and nothing is deleted.
        return Ok(GcReport {
            schema_version: SCHEMA_VERSION,
            entries: 0,
            total_bytes: 0,
            expired: Vec::new(),
            orphans: Vec::new(),
            staging: Vec::new(),
            foreign_staging: Vec::new(),
            removed: Vec::new(),
        });
    }
    let mut report = GcReport {
        schema_version: SCHEMA_VERSION,
        entries: 0,
        total_bytes: 0,
        expired: Vec::new(),
        orphans: Vec::new(),
        staging: Vec::new(),
        foreign_staging: Vec::new(),
        removed: Vec::new(),
    };
    for (name, path) in entry_dirs(&quarantine)? {
        report.entries += 1;
        report.total_bytes += dir_size(&path).unwrap_or(0);
        let check = verify_entry(&path);
        if check.manifest.is_none() {
            report.orphans.push(name.clone());
            continue;
        }
        if check.problems.is_empty()
            && check
                .manifest
                .as_ref()
                .is_some_and(|manifest| is_expired_at(manifest, now))
        {
            report.expired.push(name);
        }
    }

    if has_staging {
        let read = fs::read_dir(&staging_root).map_err(|err| {
            Error::Refused(format!(
                "cannot read {}: {err}; refusing to inventory staging",
                staging_root.display()
            ))
        })?;
        for entry in read {
            let entry = entry.map_err(|err| {
                Error::Refused(format!(
                    "cannot enumerate {}: {err}; refusing to inventory staging",
                    staging_root.display()
                ))
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_own_staging_name(&name) {
                report.foreign_staging.push(name);
                continue;
            }
            report.staging.push(name);
        }
    }
    Ok(report)
}

/// Symlinks are not reparse points on Unix, so both spellings of "do not follow this" matter.
fn is_link_like(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || experiment::metadata_is_reparse(meta)
}

/// Whether `path` exists as a real directory. A missing path is not an error; a symlink,
/// reparse point, or any other object where a directory is required is refused, not followed.
fn existing_real_dir(path: &Path, what: &str) -> Result<bool, Error> {
    match fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(Error::Refused(format!(
            "cannot inspect {what} {}: {err}; refusing",
            path.display()
        ))),
        Ok(meta) if is_link_like(&meta) => Err(Error::Refused(format!(
            "{what} {} is a symlink or reparse point; refusing to use it",
            path.display()
        ))),
        Ok(meta) if !meta.is_dir() => Err(Error::Refused(format!(
            "{what} {} is not a directory; refusing to use it",
            path.display()
        ))),
        Ok(_) => Ok(true),
    }
}

/// Staging names shaped exactly like this module writes. Used for inventory only; R03 disabled
/// deletion, so a matching name is never proof of ownership.
fn is_own_staging_name(name: &str) -> bool {
    let Some((candidate, rest)) = name.split_once(".staging-") else {
        return false;
    };
    if !is_sha256_hex(candidate) {
        return false;
    }
    let parts: Vec<&str> = rest.split('-').collect();
    if parts.len() != 3 {
        return false;
    }
    parts
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

// ---------------------------------------------------------------------------------------------
// Opt-in retrieval and preview
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct RetrievalDocument {
    #[serde(default)]
    retrieval: RetrievalSection,
}

#[derive(Debug, Default, Deserialize)]
struct RetrievalSection {
    #[serde(default)]
    quarantine: QuarantineToggle,
}

#[derive(Debug, Default, Deserialize)]
struct QuarantineToggle {
    #[serde(default)]
    enabled: bool,
}

/// The opt-in lives in the trusted manifest and defaults to off. A missing file is off; a file
/// that does not parse is refused rather than silently enabled or silently ignored.
pub fn retrieve_enabled(root: &Path) -> Result<bool, Error> {
    let path = root.join(HARNESS_DIR).join(MANIFEST_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return Ok(false);
    }
    let text = fs::read_to_string(&path)
        .map_err(|err| Error::Refused(format!("{}: {err}", path.display())))?;
    let document: RetrievalDocument = serde_norway::from_str(&text)
        .map_err(|err| Error::Refused(format!("{}: {err}", path.display())))?;
    Ok(document.retrieval.quarantine.enabled)
}

/// Attribute values come from the record, which may hold characters that would end the
/// attribute. Escape them so a path or a run id cannot add markup to the block.
fn escape_attr(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => {
                for byte in c.to_string().bytes() {
                    out.push_str(&format!("\\x{byte:02X}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Escape untrusted text as data: control characters become `\xNN`, `<`, `>` and `&` are entities,
/// so a forged closing tag or an HTML fragment cannot survive, and the result is truncated.
fn escape_data(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if out.chars().count() >= SNIPPET_MAX_CHARS {
            out.push('…');
            break;
        }
        match character {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            c if c.is_control() => {
                let mut encoded = String::new();
                for byte in c.to_string().bytes() {
                    encoded.push_str(&format!("\\x{byte:02X}"));
                }
                out.push_str(&encoded);
            }
            c => out.push(c),
        }
    }
    out
}

fn matches_query(text: &str, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    text.to_lowercase().contains(&query.to_lowercase())
}

/// The 1-based line of the first match, so the UI can name the exact place instead of inventing
/// one. An empty query is the start of the file.
fn matching_line(text: &str, query: &str) -> usize {
    if query.trim().is_empty() {
        return 1;
    }
    let needle = query.to_lowercase();
    text.split('\n')
        .position(|line| line.to_lowercase().contains(&needle))
        .map_or(1, |index| index + 1)
}

/// Raw text is capped by the same character budget the escaped transport used, so one preview
/// cannot become an unbounded API payload.
fn snippet_text(text: &str) -> String {
    if text.chars().count() <= SNIPPET_MAX_CHARS {
        return text.to_string();
    }
    let mut capped: String = text.chars().take(SNIPPET_MAX_CHARS).collect();
    capped.push('…');
    capped
}

fn snippets_for(
    dir: &Path,
    manifest: &QuarantineManifest,
    query: &str,
    limit: usize,
) -> Result<Vec<Snippet>, Error> {
    let mut snippets = Vec::new();
    for file in &manifest.candidate.files {
        if snippets.len() >= limit {
            break;
        }
        let path = dir.join("bundle/trees/candidate/files").join(&file.path);
        let bytes = read_regular(&path, MAX_ENTRY_BYTES, "candidate file")
            .map_err(|err| Error::Corrupt(vec![err]))?;
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if !matches_query(&text, query) {
            continue;
        }
        snippets.push(Snippet {
            candidate: manifest.candidate_id.clone(),
            path: file.path.clone(),
            label: TAINT_UNVERIFIED.to_string(),
            source: format!("runs/{}/experiment", manifest.source.run_id),
            line: matching_line(&text, query),
            text: snippet_text(&text),
        });
    }
    Ok(snippets)
}

/// Read the whole quarantine through the opt-in gate. Ordinary `recall` and `relevant` never call
/// this function; their output stays byte-identical.
pub fn retrieve(root: &Path, query: &str, limit: usize) -> Result<Vec<Snippet>, Error> {
    if limit == 0 || limit > 8 {
        return Err(Error::Usage("limit must be 1..=8".to_string()));
    }
    if !retrieve_enabled(root)? {
        return Err(Error::Refused(
            "quarantine retrieval is off (retrieval.quarantine.enabled=false)".to_string(),
        ));
    }
    let root = canonical_root(root)?;
    let quarantine = root.join(QUARANTINE_DIR);
    let now = now_epoch();
    let mut snippets = Vec::new();
    for (_, path) in entry_dirs(&quarantine)? {
        let check = verify_entry(&path);
        if !check.problems.is_empty() || check.rejection.is_some() {
            continue;
        }
        let Some(manifest) = &check.manifest else {
            continue;
        };
        if is_expired_at(manifest, now) {
            continue;
        }
        if snippets.len() >= limit {
            break;
        }
        let mut found = snippets_for(&path, manifest, query, limit - snippets.len())?;
        snippets.append(&mut found);
    }
    Ok(snippets)
}

/// Candidate-specific preview: same gate, one entry, explicit refusal for corrupt/rejected/expired.
pub fn preview(
    root: &Path,
    candidate: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<Snippet>, Error> {
    if limit == 0 || limit > 8 {
        return Err(Error::Usage("limit must be 1..=8".to_string()));
    }
    if !retrieve_enabled(root)? {
        return Err(Error::Refused(
            "quarantine retrieval is off (retrieval.quarantine.enabled=false)".to_string(),
        ));
    }
    let (dir, check) = load_published(root, candidate)?;
    if !check.problems.is_empty() {
        return Err(Error::Corrupt(check.problems));
    }
    if check.rejection.is_some() {
        return Err(Error::Refused(format!("entry {candidate:?} is rejected")));
    }
    let now = now_epoch();
    let manifest = check
        .manifest
        .ok_or_else(|| Error::Corrupt(vec!["entry has no readable record".to_string()]))?;
    if is_expired_at(&manifest, now) {
        return Err(Error::Refused(format!("entry {candidate:?} is expired")));
    }
    snippets_for(&dir, &manifest, query, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest() -> QuarantineManifest {
        QuarantineManifest {
            schema_version: SCHEMA_VERSION,
            candidate_id: "a".repeat(64),
            baseline_id: "b".repeat(64),
            candidate: CandidateRef {
                tree_id: "a".repeat(64),
                files: vec![CandidateFile {
                    path: "x.md".to_string(),
                    sha256: "c".repeat(64),
                }],
            },
            source: SourceRef {
                run_id: "run".to_string(),
                experiment_manifest_sha256: "d".repeat(64),
                experiment_status: "verified".to_string(),
                gate: "PASS".to_string(),
                gate_report_sha256: None,
                suite: None,
                producer: crate::experiment::Producer {
                    mode: "stub".to_string(),
                    provider: None,
                    model: None,
                    requests: 0,
                    tokens: None,
                    cost: None,
                },
            },
            bundle: vec![BundleEntry {
                path: EVIDENCE_MANIFEST.to_string(),
                kind: "experiment-manifest".to_string(),
                sha256: "d".repeat(64),
                size: 2,
            }],
            labels: Labels {
                taint: vec![TAINT_UNVERIFIED.to_string()],
                trust: TRUST_PROVISIONAL.to_string(),
            },
            lesson: String::new(),
            imported_at: rfc3339(1_000),
            expires_at: rfc3339(2_000),
            notes: String::new(),
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness-q-unit-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn rfc3339_round_trips_known_instants() {
        for seconds in [0u64, 1_700_000_000, 1_781_000_000, 1_797_000_000] {
            let text = rfc3339(seconds);
            assert_eq!(parse_rfc3339(&text), Some(seconds));
        }
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(parse_rfc3339("2026-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2026-01-01 00:00:00Z"), None);
    }

    #[test]
    fn expiry_is_strictly_after_the_stamp() {
        let manifest = sample_manifest();
        assert!(!is_expired_at(&manifest, 1_999));
        assert!(!is_expired_at(&manifest, 2_000));
        assert!(is_expired_at(&manifest, 2_001));
    }

    #[test]
    fn only_own_staging_names_are_cleanable() {
        assert!(is_own_staging_name(&format!(
            "{}.staging-123-456789-0",
            "a".repeat(64)
        )));
        assert!(!is_own_staging_name("foreign"));
        assert!(!is_own_staging_name(&format!(
            "{}.staging-x-y-0",
            "a".repeat(64)
        )));
        assert!(!is_own_staging_name(&format!(
            "{}.staging-1-2",
            "g".repeat(64)
        )));
        assert!(!is_own_staging_name(&format!(
            "{}.staging-1-2-3-4",
            "a".repeat(64)
        )));
        assert!(!is_own_staging_name(&format!(
            "{}.staging-1-2-3",
            "A".repeat(64)
        )));
    }

    #[test]
    fn escaping_keeps_text_as_data() {
        assert_eq!(escape_data("<script>"), "&lt;script&gt;");
        assert_eq!(escape_data("a\nb"), "a\\x0Ab");
        assert_eq!(escape_data("$(rm -rf /)"), "$(rm -rf /)");
    }

    #[test]
    fn snippet_keeps_raw_text_and_line_but_blocks_escape_markup() {
        let text = "alpha\n<script>alert('&')</script>\nomega";
        assert_eq!(matching_line(text, "SCRIPT"), 2);
        assert_eq!(matching_line(text, ""), 1);
        assert_eq!(matching_line("no match here", "absent"), 1);
        let snippet = Snippet {
            candidate: "a".repeat(64),
            path: "b.md".to_string(),
            label: TAINT_UNVERIFIED.to_string(),
            source: "runs/run/experiment".to_string(),
            line: matching_line(text, "script"),
            text: snippet_text(text),
        };
        assert_eq!(snippet.line, 2);
        assert_eq!(
            snippet.text, text,
            "the API receives raw data, not pre-escaped HTML"
        );
        let block = snippet.block();
        assert!(block.contains("&lt;script&gt;"), "{block}");
        assert!(block.contains("alert('&amp;')"), "{block}");
        assert!(!block.contains("<script>"), "{block}");
        assert!(block.ends_with("</quarantine-data>"), "{block}");
    }

    #[test]
    fn record_validation_refuses_unknown_and_oversized_shapes() {
        let mut manifest = sample_manifest();
        let mut problems = Vec::new();
        validate_record(&manifest, &mut problems);
        assert!(problems.is_empty(), "{problems:?}");

        let json = serde_json::to_string(&manifest).unwrap();
        let with_extra = json.replacen('{', "{\"extra\":1,", 1);
        assert!(serde_json::from_str::<QuarantineManifest>(&with_extra).is_err());

        manifest.bundle[0].path = "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q.json".to_string();
        let mut problems = Vec::new();
        validate_record(&manifest, &mut problems);
        assert!(
            problems.iter().any(|problem| problem.contains("deeper")),
            "{problems:?}"
        );

        let mut manifest = sample_manifest();
        manifest.candidate.files.push(CandidateFile {
            path: "X.md".to_string(),
            sha256: "e".repeat(64),
        });
        let mut problems = Vec::new();
        validate_record(&manifest, &mut problems);
        assert!(
            problems.iter().any(|problem| problem.contains("by case")),
            "{problems:?}"
        );
    }

    #[test]
    fn quota_refuses_before_anything_is_written() {
        let root = temp_root("quota");
        let quarantine = root.join(QUARANTINE_DIR);
        fs::create_dir_all(&quarantine).unwrap();
        assert!(check_quota(&quarantine, MAX_ENTRY_BYTES + 1, 1).is_err());
        assert!(check_quota(&quarantine, 1, MAX_BUNDLE_FILES + 1).is_err());
        for index in 0..MAX_ENTRIES {
            fs::create_dir(quarantine.join(format!("{index:064x}"))).unwrap();
        }
        assert!(check_quota(&quarantine, 1, 1).is_err());

        let root = temp_root("quota-total");
        let quarantine = root.join(QUARANTINE_DIR);
        fs::create_dir_all(quarantine.join("b".repeat(64))).unwrap();
        let big = quarantine.join("b".repeat(64)).join("big.bin");
        let file = fs::File::create(&big).unwrap();
        file.set_len(MAX_TOTAL_BYTES).unwrap();
        assert!(check_quota(&quarantine, 1, 1).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_never_deletes_through_a_symlinked_staging_directory() {
        let root = temp_root("gc-symlink-root");
        let outside = temp_root("gc-symlink-outside");
        let victim = outside.join(format!("{}.staging-1-2-3", "a".repeat(64)));
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("sentinel"), b"keep-me").unwrap();
        let quarantine = root.join(QUARANTINE_DIR);
        fs::create_dir_all(&quarantine).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, quarantine.join(STAGING_DIR)).unwrap();

        let result = gc_at(&root, true, Some(1), false, now_epoch() + 10_000_000);
        assert!(
            result.is_err(),
            "gc must refuse a symlinked staging directory instead of reading through it"
        );
        let message = result.unwrap_err().message();
        assert!(
            message.contains("staging") || message.contains("symlink"),
            "{message}"
        );
        assert!(victim.join("sentinel").exists(), "outside file was removed");
        assert_eq!(fs::read(victim.join("sentinel")).unwrap(), b"keep-me");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn gc_refuses_a_symlinked_quarantine_directory() {
        let root = temp_root("gc-q-symlink-root");
        let outside = temp_root("gc-q-symlink-outside");
        fs::create_dir_all(outside.join("b".repeat(64))).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join(QUARANTINE_DIR)).unwrap();

        let result = gc_at(&root, false, None, false, now_epoch());
        assert!(
            result.is_err(),
            "gc must refuse a symlinked quarantine root"
        );
        assert!(outside.join("b".repeat(64)).exists());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn quota_fails_closed_when_an_entry_cannot_be_measured() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("quota-unreadable-nested");
        let quarantine = root.join(QUARANTINE_DIR);
        let hidden = quarantine.join("a".repeat(64)).join("secret");
        fs::create_dir_all(&hidden).unwrap();
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&hidden).is_ok() {
            // A privileged test runner bypasses mode bits; the failure path cannot be exercised.
            fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let result = usage(&quarantine);
        assert!(
            result.is_err(),
            "quota accounting must fail closed when an entry cannot be measured"
        );
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn quota_fails_closed_when_the_quarantine_root_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("quota-unreadable-root");
        let quarantine = root.join(QUARANTINE_DIR);
        fs::create_dir_all(&quarantine).unwrap();
        fs::set_permissions(&quarantine, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&quarantine).is_ok() {
            fs::set_permissions(&quarantine, fs::Permissions::from_mode(0o700)).unwrap();
            let _ = fs::remove_dir_all(&root);
            return;
        }

        let result = usage(&quarantine);
        assert!(
            result.is_err(),
            "an unreadable quarantine must not look empty"
        );
        fs::set_permissions(&quarantine, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn quota_refuses_a_symlinked_quarantine_root_and_foreign_objects() {
        let root = temp_root("quota-q-symlink");
        let outside = temp_root("quota-q-symlink-outside");
        fs::create_dir_all(outside.join("c".repeat(64))).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join(QUARANTINE_DIR)).unwrap();
        assert!(
            usage(&root.join(QUARANTINE_DIR)).is_err(),
            "a symlinked quarantine must not be counted through"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);

        let root = temp_root("quota-foreign-object");
        let quarantine = root.join(QUARANTINE_DIR);
        fs::create_dir_all(&quarantine).unwrap();
        fs::write(quarantine.join("stray-file"), b"x").unwrap();
        assert!(
            usage(&quarantine).is_err(),
            "an unexpected object must make quota accounting fail closed"
        );
        let _ = fs::remove_dir_all(&root);

        #[cfg(unix)]
        {
            let root = temp_root("quota-symlink-entry");
            let outside = temp_root("quota-symlink-entry-outside");
            fs::create_dir_all(outside.join("payload")).unwrap();
            let quarantine = root.join(QUARANTINE_DIR);
            fs::create_dir_all(&quarantine).unwrap();
            std::os::unix::fs::symlink(&outside, quarantine.join("e".repeat(64))).unwrap();
            assert!(
                usage(&quarantine).is_err(),
                "a symlinked entry must make quota accounting fail closed"
            );
            assert!(outside.join("payload").exists());
            let _ = fs::remove_dir_all(&root);
            let _ = fs::remove_dir_all(&outside);
        }
    }

    #[test]
    fn quota_counts_a_missing_quarantine_as_empty() {
        let root = temp_root("quota-missing");
        let usage = usage(&root.join(QUARANTINE_DIR)).expect("a missing quarantine is empty");
        assert_eq!(usage.entries, 0);
        assert_eq!(usage.bytes, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unique_staging_never_falls_back_to_a_foreign_directory() {
        let root = temp_root("r04-staging");
        let candidate = "a".repeat(64);
        let nanos = 12_345u128;
        for attempt in 0..32u32 {
            let name = format!(
                "{candidate}.staging-{}-{nanos}-{attempt}",
                std::process::id()
            );
            fs::create_dir(root.join(name)).unwrap();
        }
        let fallback = root.join(format!("{candidate}.staging-failed"));
        fs::create_dir(&fallback).unwrap();
        fs::write(fallback.join("sentinel"), b"keep-me").unwrap();
        let before = fs::metadata(fallback.join("sentinel"))
            .unwrap()
            .modified()
            .unwrap();

        let result = unique_staging_at(&root, &candidate, nanos);
        assert!(
            result.is_err(),
            "exhausted staging attempts must fail closed, not reuse a foreign path"
        );
        assert_eq!(fs::read(fallback.join("sentinel")).unwrap(), b"keep-me");
        assert_eq!(
            fs::metadata(fallback.join("sentinel"))
                .unwrap()
                .modified()
                .unwrap(),
            before
        );
        let err = result.unwrap_err();
        assert!(err.message().contains("staging"), "{}", err.message());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_inventories_staging_and_refuses_to_delete_anything() {
        let root = temp_root("gc");
        let staging = root.join(QUARANTINE_DIR).join(STAGING_DIR);
        fs::create_dir_all(&staging).unwrap();
        let own = format!("{}.staging-1-2-3", "a".repeat(64));
        fs::create_dir(staging.join(&own)).unwrap();
        fs::write(staging.join(&own).join("leftover"), b"x").unwrap();
        fs::create_dir(staging.join("foreign")).unwrap();

        let report = gc_at(&root, false, Some(1), true, now_epoch() + 7_200).unwrap();
        assert!(report.staging.contains(&own));
        assert!(report.removed.is_empty(), "gc must not remove anything");
        assert!(report.foreign_staging.contains(&"foreign".to_string()));
        assert!(staging.join(&own).exists());

        let refused = gc_at(&root, true, Some(1), false, now_epoch() + 7_200).unwrap_err();
        assert!(
            refused.message().contains("disabled"),
            "{}",
            refused.message()
        );
        assert!(staging.join(&own).exists(), "nothing may be deleted");
        assert!(staging.join("foreign").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
