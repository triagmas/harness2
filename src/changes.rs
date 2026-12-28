//! D4: what a run actually changed on disk.
//!
//! The source is the tool calls the core executed, not the answer text. A `write` or `edit`
//! records the exact before and after of its own file; a `bash` command is reported as untracked,
//! because a shell line has no honest per-file evidence. The run also keeps a bounded baseline
//! manifest, so a final scan can tell "nothing changed" apart from "something changed that no
//! tracked tool explains".
//!
//! A change is a **net** result against the run's start, not the last call that touched a path:
//! several `write`/`edit` calls on one file are folded into one card. The run keeps the bounded
//! run-start content of the files it mutates, so the diff is built from the state before the first
//! tracked call to the state after the last one. When that provenance cannot be proven (the file
//! changed outside the tracked tools, the baseline has no hash, the snapshot budget is exhausted)
//! the card says `uncertain` rather than inventing an exact answer.
//!
//! The final scan does not skip an already attributed path: every attributed file is compared with
//! the end state the last tracked call produced. A later shell command, another run or an external
//! editor that rewrites or removes the file shows up as `post_tool_modified`/`post_tool_deleted`
//! in `files[].verification`, flips the attribution to `uncertain`, and marks coverage partial.
//!
//! The artifact is `runs/<id>/changes.json`. The API reads only that file: no request ever names a
//! local path outside `runs/`, and no path stored inside the artifact is absolute or contains
//! `..`. Contents are bounded, provider credentials are redacted, and files that look like secrets
//! are listed without their contents.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::ToolCall;

/// The artifact file inside the run directory.
pub const CHANGES_FILE: &str = "changes.json";
/// The schema name carried by the artifact and by every API answer.
pub const SCHEMA: &str = "harness.changes.v1";

/// Most attributed files kept in one artifact. Beyond this the artifact says `truncated`.
pub const MAX_FILES: usize = 200;
/// Most unattributed entries kept.
pub const MAX_UNATTRIBUTED: usize = 200;
/// Per-file diff cap inside the artifact (the API truncates further for the browser).
pub const MAX_DIFF_CHARS: usize = 64 * 1024;
/// Total diff cap inside the artifact.
pub const MAX_TOTAL_DIFF_CHARS: usize = 512 * 1024;
/// A file larger than this is listed with metadata but without a textual diff.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Files larger than this are compared by size and mtime only.
pub const MAX_HASH_BYTES: u64 = 8 * 1024 * 1024;
/// Total bytes hashed by one scan; after this, entries fall back to size and mtime.
pub const MAX_HASH_TOTAL: u64 = 64 * 1024 * 1024;
/// Run-start contents retained for net diffs, summed over all files. Bounded independently of
/// [`MAX_FILES`] so a run that touches many large files cannot grow the process without a limit;
/// past it a file's card falls back to the last tracked call and is marked `uncertain`.
pub const MAX_SNAPSHOT_TOTAL: u64 = 64 * 1024 * 1024;
/// Bounded directory walk.
pub const MAX_SCAN_FILES: usize = 20_000;
/// A bounded line-diff: above this many cells the diff degrades to a common-prefix/suffix pair.
const MAX_LCS_CELLS: usize = 1_000_000;
/// Context lines around a hunk in the unified diff.
const CONTEXT_LINES: usize = 3;
/// Directories that are never part of the project's own changes.
const SKIP_DIRS: [&str; 12] = [
    ".git",
    "runs",
    "target",
    "node_modules",
    "dist",
    "coverage",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".turbo",
    ".cache",
];

/// Where the tracker lives, shared by the run thread and every nested subagent it spawns.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    tracked: bool,
    /// Known credential values, redacted from every text this module stores.
    pub secrets: Vec<String>,
    /// The live tracker. A clone of [`Evidence`] shares it, so a subagent's `write` is attributed
    /// to the same run.
    tracker: Arc<Mutex<Option<ChangeTracker>>>,
}

impl Evidence {
    /// Tracking enabled for a `harness serve` run.
    pub fn tracked(secrets: Vec<String>) -> Evidence {
        Evidence {
            tracked: true,
            secrets,
            tracker: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_tracked(&self) -> bool {
        self.tracked
    }
}

/// One file's metadata in the baseline or the final scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub size: u64,
    pub mtime_ns: u128,
    /// Hash of the contents, or `None` when the file was too large, unreadable or looked secret.
    pub hash: Option<String>,
}

/// The manifest captured before the first tool step. Counts are persisted; the entries stay in
/// memory and never reach the artifact.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    pub captured_at: String,
    pub complete: bool,
    pub truncated: bool,
    pub entries: BTreeMap<String, FileMeta>,
}

/// What a tool operation saw before or after it ran.
#[derive(Debug, Clone)]
pub enum Captured {
    Missing,
    Text(String),
    Binary { size: u64 },
    TooLarge { size: u64 },
    Sensitive { size: u64 },
    Unreadable { error: String },
}

impl Captured {
    fn size(&self) -> Option<u64> {
        match self {
            Captured::Missing => None,
            Captured::Text(text) => Some(text.len() as u64),
            Captured::Binary { size }
            | Captured::TooLarge { size }
            | Captured::Sensitive { size } => Some(*size),
            Captured::Unreadable { .. } => None,
        }
    }
}

/// The end state the last tracked call produced, kept without the content itself. The final scan
/// is compared with this: a hash/size that still matches means the file was not touched after the
/// call; anything else is a `post_tool_*` discrepancy the card must not hide.
#[derive(Debug, Clone)]
enum ExpectedState {
    Missing,
    Text { size: u64, hash: String },
    Binary { size: u64 },
    TooLarge { size: u64 },
    Sensitive { size: u64 },
    Unreadable,
}

impl ExpectedState {
    fn from_captured(captured: &Captured) -> ExpectedState {
        match captured {
            Captured::Missing => ExpectedState::Missing,
            Captured::Text(text) => ExpectedState::Text {
                size: text.len() as u64,
                hash: hash_bytes(text.as_bytes()),
            },
            Captured::Binary { size } => ExpectedState::Binary { size: *size },
            Captured::TooLarge { size } => ExpectedState::TooLarge { size: *size },
            Captured::Sensitive { size } => ExpectedState::Sensitive { size: *size },
            Captured::Unreadable { .. } => ExpectedState::Unreadable,
        }
    }

    /// Whether `actual` still looks like the state this expected value describes. Used to notice a
    /// file that something outside `write`/`edit` changed between two tracked calls.
    fn matches(&self, actual: &Captured) -> bool {
        match (self, actual) {
            (ExpectedState::Missing, Captured::Missing) => true,
            (ExpectedState::Text { size, hash }, Captured::Text(text)) => {
                text.len() as u64 == *size && hash_bytes(text.as_bytes()) == *hash
            }
            (ExpectedState::Binary { size }, Captured::Binary { size: actual })
            | (ExpectedState::TooLarge { size }, Captured::TooLarge { size: actual })
            | (ExpectedState::Sensitive { size }, Captured::Sensitive { size: actual }) => {
                size == actual
            }
            _ => false,
        }
    }

    /// Compare the expected end state with one final-scan entry. `scan_complete` is false when the
    /// walk itself was truncated; an absent path is then unknown rather than proof of deletion.
    fn verify(&self, current: Option<&FileMeta>, scan_complete: bool) -> &'static str {
        match self {
            ExpectedState::Missing => match current {
                None if scan_complete => "matched",
                None => "unverified",
                Some(_) => "post_tool_created",
            },
            ExpectedState::Text { size, hash } => match current {
                None if scan_complete => "post_tool_deleted",
                None => "unverified",
                Some(meta) => match &meta.hash {
                    Some(actual) if actual == hash => "matched",
                    Some(_) => "post_tool_modified",
                    None if meta.size == *size => "unverified",
                    None => "post_tool_modified",
                },
            },
            ExpectedState::Binary { size }
            | ExpectedState::TooLarge { size }
            | ExpectedState::Sensitive { size } => match current {
                None if scan_complete => "post_tool_deleted",
                None => "unverified",
                Some(meta) if meta.size != *size => "post_tool_modified",
                Some(_) => "unverified",
            },
            ExpectedState::Unreadable => match current {
                None if scan_complete => "post_tool_deleted",
                _ => "unverified",
            },
        }
    }
}

/// What one path looked like before its first tracked call and after its last one. The first
/// content is retained only when the bounded snapshot budget allowed it.
#[derive(Debug, Clone)]
struct TrackedHistory {
    first: Option<Captured>,
    last_after: ExpectedState,
    calls: u64,
    /// Set once any transition between two tracked calls saw a state the previous call did not
    /// produce. A later net diff must not erase that evidence: an outsider edited the path in
    /// between, so the final net cannot be exact even when the last transition itself matched.
    interleaved_ever: bool,
}

fn one_call() -> u64 {
    1
}

/// A change attributed to one tracked `write` or `edit` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted` or `renamed`.
    pub change: String,
    /// `write` or `edit`.
    pub source: String,
    /// `exact`, `uncertain` or `unattributed`.
    pub attribution: String,
    pub binary: bool,
    pub redacted: bool,
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_after: Option<u64>,
    pub lines_added: u64,
    pub lines_removed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    pub diff_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_match: Option<bool>,
    /// How many tracked calls produced this net state. One for a single `write`/`edit`.
    #[serde(default = "one_call")]
    pub calls: u64,
    /// End-of-run check against the last tracked call: `matched`, `unverified`,
    /// `post_tool_modified`, `post_tool_deleted` or `post_tool_created`. Absent while the run is
    /// live, because the final scan has not happened yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A change the run saw but cannot attribute to a tracked tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unattributed {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `created`, `modified`, `deleted` or `renamed`.
    pub change: String,
    /// `bash_untracked` or `external`.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_after: Option<u64>,
    pub binary: bool,
    pub sensitive: bool,
}

/// The live state of one run's changes.
#[derive(Debug)]
pub struct ChangeTracker {
    run_id: String,
    root: PathBuf,
    dir: PathBuf,
    baseline: Baseline,
    files: BTreeMap<String, FileChange>,
    /// Per-path run-start provenance: first observed content and the expected end of the last
    /// tracked call. Kept separately from `files`, because a path that nets out to "no change" can
    /// be edited again later in the same run.
    history: BTreeMap<String, TrackedHistory>,
    snapshot_bytes: u64,
    snapshot_limited: bool,
    unattributed: Vec<Unattributed>,
    bash_used: bool,
    truncated: bool,
    scan: String,
    /// Outcome of the final attribution check: `pending`, `matched`, `partial` or `mismatch`.
    final_scan: String,
    state: String,
    revision: u64,
    updated_at: String,
    errors: Vec<String>,
    notes: Vec<String>,
    secrets: Vec<String>,
}

/// Start a tracker: capture the baseline manifest, write the first artifact and attach the tracker
/// to `evidence`.
pub fn begin(evidence: &Evidence, root: &Path, run_id: &str, dir: &Path) -> Result<(), String> {
    if !evidence.is_tracked() {
        return Ok(());
    }
    let scan = scan_workspace(root);
    let baseline = Baseline {
        captured_at: crate::server::iso_now(),
        complete: scan.complete,
        truncated: scan.truncated,
        entries: scan.entries,
    };
    let mut notes = Vec::new();
    if !baseline.complete {
        notes.push(
            "baseline scan was truncated: unattributed changes may be incomplete".to_string(),
        );
    }
    let tracker = ChangeTracker {
        run_id: run_id.to_string(),
        root: root.to_path_buf(),
        dir: dir.to_path_buf(),
        baseline,
        files: BTreeMap::new(),
        history: BTreeMap::new(),
        snapshot_bytes: 0,
        snapshot_limited: false,
        unattributed: Vec::new(),
        bash_used: false,
        truncated: false,
        scan: if scan.complete { "complete" } else { "partial" }.to_string(),
        final_scan: "pending".to_string(),
        state: "running".to_string(),
        revision: 0,
        updated_at: crate::server::iso_now(),
        errors: Vec::new(),
        notes,
        secrets: evidence.secrets.clone(),
    };
    tracker.persist()?;
    let mut slot = evidence
        .tracker
        .lock()
        .map_err(|_| "changes: tracker lock poisoned".to_string())?;
    *slot = Some(tracker);
    Ok(())
}

/// Read a relative project path the way the mutation tool will see it. Never follows a path out
/// of the project: [`crate::tools::resolve`] is the same guard the tool itself uses.
pub fn capture(root: &Path, secrets: &[String], path: &str) -> Captured {
    let full = match crate::tools::resolve(root, path) {
        Ok(full) => full,
        Err(error) => return Captured::Unreadable { error },
    };
    let metadata = match std::fs::metadata(&full) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Captured::Missing,
        Err(err) => {
            return Captured::Unreadable {
                error: err.to_string(),
            };
        }
    };
    if !metadata.is_file() {
        return Captured::Unreadable {
            error: "not a regular file".to_string(),
        };
    }
    let size = metadata.len();
    if sensitive_path(path) {
        return Captured::Sensitive { size };
    }
    if size > MAX_FILE_BYTES {
        return Captured::TooLarge { size };
    }
    match std::fs::read(&full) {
        Ok(bytes) => classify_bytes(bytes, secrets),
        Err(err) => Captured::Unreadable {
            error: err.to_string(),
        },
    }
}

fn classify_bytes(bytes: Vec<u8>, _secrets: &[String]) -> Captured {
    let size = bytes.len() as u64;
    if looks_binary(&bytes) {
        return Captured::Binary { size };
    }
    match String::from_utf8(bytes) {
        Ok(text) => Captured::Text(text),
        Err(_) => Captured::Binary { size },
    }
}

/// Record one `write`/`edit` result. Called after the tool actually ran, so a denied or failed
/// call never appears as a change.
pub fn record_mutation(evidence: &Evidence, call: &ToolCall, before: Captured, after: Captured) {
    let Some(mut slot) = tracker_mut(evidence) else {
        return;
    };
    if let Some(tracker) = slot.as_mut() {
        tracker.record(call, before, after);
    }
}

/// Remember that a shell command ran. Its file effects are not tracked, so coverage must not claim
/// to be complete.
pub fn note_bash(evidence: &Evidence) {
    let Some(mut slot) = tracker_mut(evidence) else {
        return;
    };
    let Some(tracker) = slot.as_mut() else {
        return;
    };
    if tracker.bash_used {
        return;
    }
    tracker.bash_used = true;
    tracker.bump();
    tracker.persist_quietly();
}

/// Close the tracker: scan the project again, compare with the baseline and write the final
/// artifact. Safe to call more than once.
pub fn finalize(evidence: &Evidence) {
    let Some(mut slot) = tracker_mut(evidence) else {
        return;
    };
    if let Some(tracker) = slot.as_mut() {
        tracker.finalize();
    }
}

fn tracker_mut(evidence: &Evidence) -> Option<std::sync::MutexGuard<'_, Option<ChangeTracker>>> {
    evidence.tracker.lock().ok()
}

impl ChangeTracker {
    fn bump(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.updated_at = crate::server::iso_now();
    }

    fn persist_quietly(&mut self) {
        if let Err(err) = self.persist()
            && !self.errors.iter().any(|known| known == &err)
        {
            self.errors.push(err);
        }
    }

    fn persist(&self) -> Result<(), String> {
        let value = self.artifact();
        let text =
            serde_json::to_string_pretty(&value).map_err(|err| format!("changes.json: {err}"))?;
        write_atomic(&self.dir.join(CHANGES_FILE), text.as_bytes())
    }

    fn record(&mut self, call: &ToolCall, before: Captured, after: Captured) {
        let Some(raw) = call.arg("path") else {
            self.errors.push(format!("{} call had no path", call.name));
            return;
        };
        let Some(path) = stored_path(raw) else {
            self.errors
                .push(format!("{} path is not relative: {raw}", call.name));
            return;
        };
        if self.files.len() >= MAX_FILES && !self.files.contains_key(&path) {
            if !self.truncated {
                self.truncated = true;
                self.notes.push(format!(
                    "more than {MAX_FILES} files changed; the attributed list is truncated"
                ));
            }
            return;
        }

        let previous = self.history.get(&path).cloned();
        let mut interleaved_ever = false;
        let mut snapshot_limited = false;
        let (first, calls) = match previous {
            Some(history) => {
                // The only thing that can change the state between two tracked calls is a tool
                // this tracker does not see: a shell command, another run, an external editor.
                let interleaved = !history.last_after.matches(&before);
                // Keep the earlier evidence: the next tracked call can only see its own transition,
                // and a clean one must not launder an outsider edit observed a call earlier.
                interleaved_ever = history.interleaved_ever || interleaved;
                let first = match history.first {
                    Some(first) => Some(first),
                    None => {
                        snapshot_limited = true;
                        None
                    }
                };
                (first, history.calls.saturating_add(1))
            }
            None => {
                let retain = match &before {
                    Captured::Text(text)
                        if self.snapshot_bytes.saturating_add(text.len() as u64)
                            > MAX_SNAPSHOT_TOTAL =>
                    {
                        snapshot_limited = true;
                        self.snapshot_limited = true;
                        self.notes.push(format!(
                            "{path}: the run-start content was not retained because the bounded snapshot budget was exhausted; its diff falls back to the last tracked call and is not exact"
                        ));
                        None
                    }
                    _ => Some(before.clone()),
                };
                if let Some(Captured::Text(text)) = &retain {
                    self.snapshot_bytes = self.snapshot_bytes.saturating_add(text.len() as u64);
                }
                (retain, 1)
            }
        };

        // A budget-limited path keeps the state its last call saw; the card is then explicitly
        // per-call rather than a net result.
        let effective_first = first.clone().unwrap_or_else(|| before.clone());
        self.history.insert(
            path.clone(),
            TrackedHistory {
                first,
                last_after: ExpectedState::from_captured(&after),
                calls,
                interleaved_ever,
            },
        );

        if proven_net_zero(&effective_first, &after) {
            if snapshot_limited {
                // This single call says nothing about the run's net result; keep the existing card
                // instead of erasing evidence with a per-call comparison.
                self.bump();
                self.persist_quietly();
                return;
            }
            self.notes.push(format!(
                "{path}: the tracked calls ended at the run-start content, so there is no net change"
            ));
            self.files.remove(&path);
            self.bump();
            self.persist_quietly();
            return;
        }

        let source = call.name.clone();
        if let Some(file) = self.build_file(
            &path,
            &source,
            &effective_first,
            &after,
            calls,
            interleaved_ever,
            snapshot_limited,
        ) {
            self.files.insert(path, file);
        }
        self.bump();
        self.persist_quietly();
    }

    /// Fold one path's run-start state and its current end state into one net card. Callers pass a
    /// non-zero net (see [`proven_net_zero`]); `source` is the last tool that wrote the path.
    /// `interleaved_ever` is sticky for the life of the path: one observed outsider transition
    /// keeps the card `uncertain` even after later tracked calls look clean.
    #[allow(clippy::too_many_arguments)]
    fn build_file(
        &self,
        path: &str,
        source: &str,
        first: &Captured,
        after: &Captured,
        calls: u64,
        interleaved_ever: bool,
        snapshot_limited: bool,
    ) -> Option<FileChange> {
        let sensitive = sensitive_path(path);
        let binary =
            matches!(first, Captured::Binary { .. }) || matches!(after, Captured::Binary { .. });
        let omitted = if sensitive {
            Some("sensitive".to_string())
        } else if binary {
            Some("binary".to_string())
        } else if matches!(first, Captured::TooLarge { .. })
            || matches!(after, Captured::TooLarge { .. })
        {
            Some("too_large".to_string())
        } else if matches!(first, Captured::Unreadable { .. })
            || matches!(after, Captured::Unreadable { .. })
        {
            Some("unreadable".to_string())
        } else {
            None
        };

        let change = match (first, after) {
            (Captured::Missing, _) => "added",
            (_, Captured::Missing) => "deleted",
            _ => "modified",
        };

        let before_text = match first {
            Captured::Text(text) => Some(text.as_str()),
            Captured::Missing => Some(""),
            _ => None,
        };
        let after_text = match after {
            Captured::Text(text) => Some(text.as_str()),
            Captured::Missing => Some(""),
            _ => None,
        };
        let mut diff = None;
        let mut diff_truncated = false;
        let mut lines_added = 0;
        let mut lines_removed = 0;
        if omitted.is_none()
            && let (Some(old), Some(new)) = (before_text, after_text)
        {
            let old = redact(old, &self.secrets);
            let new = redact(new, &self.secrets);
            if old != new {
                let (text, added, removed, cut) = unified_diff(path, &old, &new);
                lines_added = added;
                lines_removed = removed;
                diff_truncated = cut;
                let text = trim_total(&text);
                diff_truncated = diff_truncated || text.1;
                diff = Some(text.0);
            }
        }

        let mut notes = Vec::new();
        let baseline_match = match (first, self.baseline.entries.get(path)) {
            (Captured::Missing, None) => Some(true),
            (Captured::Missing, Some(_)) => {
                notes.push(
                    "the file existed in the baseline but was gone before the first tracked call"
                        .to_string(),
                );
                Some(false)
            }
            (Captured::Text(text), Some(meta)) => match &meta.hash {
                Some(hash) if *hash == hash_bytes(text.as_bytes()) => Some(true),
                Some(_) => {
                    notes.push(
                        "the run-start content differs from the baseline: something outside write/edit changed the file before its first tracked call"
                            .to_string(),
                    );
                    Some(false)
                }
                None => {
                    notes.push(
                        "the baseline has no content hash for this file, so its run-start state is not proven"
                            .to_string(),
                    );
                    None
                }
            },
            (Captured::Text(_), None) => {
                notes.push(
                    "the file was not in the baseline when the first tracked call started"
                        .to_string(),
                );
                Some(false)
            }
            _ => {
                notes.push(
                    "the run-start content of this file was not compared (binary, sensitive or over the size limit)"
                        .to_string(),
                );
                None
            }
        };

        let mut attribution = "exact";
        if baseline_match != Some(true) || interleaved_ever || snapshot_limited {
            attribution = "uncertain";
        }
        if interleaved_ever {
            notes.push(
                "the file differed from the expected end of a previous tracked call: something outside write/edit changed it in between"
                    .to_string(),
            );
        }
        if snapshot_limited {
            notes.push(
                "the run-start content was not retained for this file, so the diff covers the last tracked call only"
                    .to_string(),
            );
        }
        if calls > 1 && omitted.is_some() {
            notes.push(format!(
                "{calls} tracked calls touched a file whose content is not snapshotted; the net result is not verified"
            ));
        }

        Some(FileChange {
            path: path.to_string(),
            old_path: None,
            change: change.to_string(),
            source: source.to_string(),
            attribution: attribution.to_string(),
            binary,
            redacted: sensitive || omitted.as_deref() == Some("too_large"),
            sensitive,
            size_before: first.size(),
            size_after: after.size(),
            lines_added,
            lines_removed,
            diff,
            diff_truncated,
            omitted,
            baseline_match,
            calls,
            verification: None,
            notes,
        })
    }

    fn finalize(&mut self) {
        if self.state == "final" {
            return;
        }
        let scan = scan_workspace(&self.root);
        self.scan = if scan.complete { "complete" } else { "partial" }.to_string();
        if !scan.complete {
            self.notes
                .push("final scan was truncated: unattributed changes may be incomplete".into());
        }

        // The final scan does not skip an attributed path. Compare the end state the last tracked
        // call produced with what the final scan sees; when they disagree, rebuild the card from
        // the real end state and keep it `uncertain`: a shell command, an external editor or a
        // parallel run may be the source of the difference.
        let mut final_scan = if scan.complete { "matched" } else { "partial" };
        let mut post_tool = 0usize;
        let mut updates: Vec<(String, String, Option<FileChange>, bool)> = Vec::new();
        let paths: Vec<String> = self.files.keys().cloned().collect();
        for path in paths {
            let Some(history) = self.history.get(&path).cloned() else {
                continue;
            };
            let verification = if in_skipped_area(&path) {
                "unverified".to_string()
            } else {
                history
                    .last_after
                    .verify(scan.entries.get(&path), scan.complete)
                    .to_string()
            };
            let mismatch = verification.starts_with("post_tool_");
            if mismatch {
                post_tool += 1;
                final_scan = "mismatch";
            } else if verification == "unverified" && final_scan == "matched" {
                final_scan = "partial";
            }

            let mut replacement = None;
            let mut remove = false;
            if mismatch && let Some(first) = &history.first {
                let end = capture(&self.root, &self.secrets, &path);
                if proven_net_zero(first, &end) {
                    remove = true;
                } else {
                    let source = self
                        .files
                        .get(&path)
                        .map(|file| file.source.clone())
                        .unwrap_or_else(|| "unknown".to_string());
                    replacement =
                        self.build_file(&path, &source, first, &end, history.calls, true, false);
                }
            }
            updates.push((path, verification, replacement, remove));
        }

        for (path, verification, replacement, remove) in updates {
            if remove {
                self.files.remove(&path);
                continue;
            }
            let Some(entry) = self.files.get_mut(&path) else {
                continue;
            };
            match replacement {
                Some(mut file) => {
                    file.attribution = "uncertain".to_string();
                    file.verification = Some(verification.clone());
                    file.notes.push(format!(
                        "{verification}: the file did not match the last tracked write when the run ended; the diff is the net result observed by the final scan, not an exact attribution"
                    ));
                    *entry = file;
                }
                None => {
                    entry.verification = Some(verification.clone());
                    if verification.starts_with("post_tool_") {
                        entry.attribution = "uncertain".to_string();
                        entry.notes.push(format!(
                            "{verification}: the file did not match the last tracked write when the run ended; its diff is the last tracked call and is not exact"
                        ));
                    }
                }
            }
        }
        if post_tool > 0 {
            self.notes.push(format!(
                "{post_tool} attributed file(s) did not match the last tracked write at the end of the run; files[].verification names the discrepancy and their attribution is uncertain"
            ));
        }
        self.final_scan = final_scan.to_string();

        let attributed: std::collections::BTreeSet<String> = self.files.keys().cloned().collect();
        let mut created = Vec::new();
        let mut deleted = Vec::new();
        let mut modified = Vec::new();

        for (path, current) in &scan.entries {
            if attributed.contains(path) {
                continue;
            }
            match self.baseline.entries.get(path) {
                None => created.push((path.clone(), current.clone())),
                Some(previous) if meta_changed(previous, current) => {
                    modified.push((path.clone(), previous.clone(), current.clone()));
                }
                Some(_) => {}
            }
        }
        for (path, previous) in &self.baseline.entries {
            if attributed.contains(path) || scan.entries.contains_key(path) {
                continue;
            }
            deleted.push((path.clone(), previous.clone()));
        }

        // A same-content disappear/appear pair is the only rename evidence available without
        // tracking the shell, and it is still only an inference.
        let mut renames = Vec::new();
        let mut used_created = std::collections::BTreeSet::new();
        let mut used_deleted = std::collections::BTreeSet::new();
        for (old_index, (old_path, previous)) in deleted.iter().enumerate() {
            let Some(hash) = &previous.hash else {
                continue;
            };
            let mut candidates = created
                .iter()
                .enumerate()
                .filter(|(index, (_, meta))| {
                    !used_created.contains(index) && meta.hash.as_ref() == Some(hash)
                })
                .map(|(index, (path, _))| (index, path.clone()));
            let Some((index, new_path)) = candidates.next() else {
                continue;
            };
            if candidates.next().is_some() {
                continue;
            }
            used_created.insert(index);
            used_deleted.insert(old_index);
            let new_is_sensitive = sensitive_path(&new_path);
            renames.push(Unattributed {
                path: new_path,
                old_path: Some(old_path.clone()),
                change: "renamed".to_string(),
                reason: if self.bash_used {
                    "bash_untracked".to_string()
                } else {
                    "external".to_string()
                },
                size_before: Some(previous.size),
                size_after: created[index].1.size.into(),
                binary: previous.hash.is_none(),
                sensitive: sensitive_path(old_path) || new_is_sensitive,
            });
        }

        let mut unattributed = Vec::new();
        for entry in renames {
            if unattributed.len() < MAX_UNATTRIBUTED {
                unattributed.push(entry);
            } else {
                self.truncated = true;
            }
        }
        for (index, (path, meta)) in created.into_iter().enumerate() {
            if used_created.contains(&index) {
                continue;
            }
            if unattributed.len() >= MAX_UNATTRIBUTED {
                self.truncated = true;
                break;
            }
            unattributed.push(Unattributed {
                path: path.clone(),
                old_path: None,
                change: "created".to_string(),
                reason: if self.bash_used {
                    "bash_untracked".to_string()
                } else {
                    "external".to_string()
                },
                size_before: None,
                size_after: Some(meta.size),
                binary: meta.hash.is_none(),
                sensitive: sensitive_path(&path),
            });
        }
        for (index, (path, previous)) in deleted.into_iter().enumerate() {
            if used_deleted.contains(&index) {
                continue;
            }
            if unattributed.len() >= MAX_UNATTRIBUTED {
                self.truncated = true;
                break;
            }
            unattributed.push(Unattributed {
                path: path.clone(),
                old_path: None,
                change: "deleted".to_string(),
                reason: if self.bash_used {
                    "bash_untracked".to_string()
                } else {
                    "external".to_string()
                },
                size_before: Some(previous.size),
                size_after: None,
                binary: previous.hash.is_none(),
                sensitive: sensitive_path(&path),
            });
        }
        for (path, previous, current) in modified {
            if unattributed.len() >= MAX_UNATTRIBUTED {
                self.truncated = true;
                break;
            }
            unattributed.push(Unattributed {
                path: path.clone(),
                old_path: None,
                change: "modified".to_string(),
                reason: if self.bash_used {
                    "bash_untracked".to_string()
                } else {
                    "external".to_string()
                },
                size_before: Some(previous.size),
                size_after: Some(current.size),
                binary: previous.hash.is_none() || current.hash.is_none(),
                sensitive: sensitive_path(&path),
            });
        }
        self.unattributed = unattributed;
        if self.bash_used {
            self.notes.push(
                "bash commands are not tracked per file: their effects can only appear as \
                 unattributed changes"
                    .to_string(),
            );
        }
        if !self.unattributed.is_empty() && !self.bash_used {
            self.notes.push(
                "changes were detected that no write/edit call explains; they are listed as \
                 external and excluded from the attributed diff"
                    .to_string(),
            );
        }
        self.state = "final".to_string();
        self.bump();
        self.persist_quietly();
    }

    fn coverage(&self) -> Value {
        let write_edit = if self.files.values().any(|file| {
            file.attribution == "uncertain"
                || file
                    .verification
                    .as_deref()
                    .is_some_and(|verification| verification != "matched")
        }) || self.snapshot_limited
            || self
                .errors
                .iter()
                .any(|error| !error.starts_with("changes.json"))
        {
            "partial"
        } else {
            "complete"
        };
        let bash = if self.bash_used {
            "untracked"
        } else {
            "not_used"
        };
        // A tracked file that the final scan no longer matches is external change too, even when
        // the generic `unattributed` list has no entry for it (it is still attributed to a call).
        let post_tool = self.files.values().any(|file| {
            file.verification
                .as_deref()
                .is_some_and(|verification| verification.starts_with("post_tool_"))
        });
        let external = if !self.unattributed.is_empty() || post_tool {
            if self.bash_used {
                "unattributed_bash_or_external"
            } else {
                "unattributed_external_excluded"
            }
        } else if self.state == "final" && self.scan == "complete" {
            "none_detected"
        } else {
            "unknown"
        };
        json!({
            "write_edit": write_edit,
            "bash": bash,
            "scan": self.scan,
            "external": external,
            "final_scan": self.final_scan,
        })
    }

    fn summary(&self) -> Value {
        let mut added = 0usize;
        let mut modified = 0usize;
        let mut deleted = 0usize;
        let mut renamed = 0usize;
        let mut binary = 0usize;
        let mut redacted = 0usize;
        let mut lines_added = 0u64;
        let mut lines_removed = 0u64;
        for file in self.files.values() {
            match file.change.as_str() {
                "added" => added += 1,
                "deleted" => deleted += 1,
                "renamed" => renamed += 1,
                _ => modified += 1,
            }
            if file.binary {
                binary += 1;
            }
            if file.redacted {
                redacted += 1;
            }
            lines_added += file.lines_added;
            lines_removed += file.lines_removed;
        }
        for entry in &self.unattributed {
            match entry.change.as_str() {
                "created" => added += 1,
                "deleted" => deleted += 1,
                "renamed" => renamed += 1,
                _ => modified += 1,
            }
            if entry.binary {
                binary += 1;
            }
        }
        json!({
            "attributed": self.files.len(),
            "unattributed": self.unattributed.len(),
            "files": self.files.len() + self.unattributed.len(),
            "added": added,
            "modified": modified,
            "deleted": deleted,
            "renamed": renamed,
            "binary": binary,
            "redacted": redacted,
            "lines_added": lines_added,
            "lines_removed": lines_removed,
            "truncated": self.truncated,
        })
    }

    fn artifact(&self) -> Value {
        json!({
            "schema": SCHEMA,
            "run_id": self.run_id,
            "state": self.state,
            "revision": self.revision,
            "updated_at": self.updated_at,
            "baseline": {
                "captured_at": self.baseline.captured_at,
                "files": self.baseline.entries.len(),
                "complete": self.baseline.complete,
                "truncated": self.baseline.truncated,
            },
            "coverage": self.coverage(),
            "limits": {
                "max_files": MAX_FILES,
                "max_file_bytes": MAX_FILE_BYTES,
                "max_diff_chars": MAX_DIFF_CHARS,
                "max_total_diff_chars": MAX_TOTAL_DIFF_CHARS,
                "max_snapshot_bytes": MAX_SNAPSHOT_TOTAL,
            },
            "summary": self.summary(),
            "files": self.files.values().collect::<Vec<_>>(),
            "unattributed": self.unattributed,
            "notes": self.notes,
            "errors": self.errors,
        })
    }
}

fn meta_changed(previous: &FileMeta, current: &FileMeta) -> bool {
    match (&previous.hash, &current.hash) {
        (Some(old), Some(new)) => old != new,
        _ => previous.size != current.size || previous.mtime_ns != current.mtime_ns,
    }
}

/// Whether the tracked calls cancelled out exactly. Text equality and "still missing" are proof;
/// equal sizes of binary/sensitive/oversized captures are not, so they never claim a zero net.
fn proven_net_zero(first: &Captured, after: &Captured) -> bool {
    match (first, after) {
        (Captured::Missing, Captured::Missing) => true,
        (Captured::Text(old), Captured::Text(new)) => old == new,
        _ => false,
    }
}

/// Normalise a path the tools accept into the only shape the artifact stores: relative, `/`
/// separated, no `.` or `..` component.
pub fn stored_path(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let trimmed = path.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') || path.starts_with('/') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return None;
    }
    if path.len() > 1_024 || path.chars().any(char::is_control) {
        return None;
    }
    let mut parts = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Files whose contents are never copied into the artifact.
pub fn sensitive_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name.starts_with(".env") {
        return !(name.ends_with(".example")
            || name.ends_with(".sample")
            || name == ".env.example");
    }
    matches!(name.as_str(), ".npmrc" | ".netrc")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.starts_with("credentials")
}

fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8_192).any(|byte| *byte == 0)
}

/// Replace known credential values anywhere in stored text.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut text = text.to_string();
    for secret in secrets {
        if secret.chars().count() >= 4 {
            text = text.replace(secret, "[redacted]");
        }
    }
    text
}

/// Redact a JSON value the same way [`redact`] treats text, so structured arguments cannot carry
/// a credential into an artifact.
pub fn redact_value(value: &Value, secrets: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(redact(text, secrets)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_value(item, secrets))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), redact_value(value, secrets)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// One bounded workspace scan: relative paths, size, modification time and (when affordable) a
/// content hash. Symlinks, junctions and skip-listed directories are never followed.
fn scan_workspace(root: &Path) -> Scan {
    let mut scan = Scan {
        complete: true,
        ..Scan::default()
    };
    let mut hashed_total = 0u64;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 64 {
            scan.complete = false;
            scan.truncated = true;
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                scan.complete = false;
                if scan.errors.len() < 16 {
                    scan.errors
                        .push(format!("{}: {err}", display_relative(root, &dir)));
                }
                continue;
            }
        };
        for entry in entries {
            let Ok(entry) = entry else {
                scan.complete = false;
                continue;
            };
            if scan.entries.len() >= MAX_SCAN_FILES {
                scan.complete = false;
                scan.truncated = true;
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                scan.complete = false;
                continue;
            };
            let relative = match relative_path(root, &path) {
                Some(relative) => relative,
                None => {
                    scan.complete = false;
                    continue;
                }
            };
            if skipped_directory(&relative, name) {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => {
                    scan.complete = false;
                    continue;
                }
            };
            if crate::runs::is_link_or_reparse(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                stack.push((path, depth + 1));
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            let size = metadata.len();
            let mtime_ns = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_nanos())
                .unwrap_or(0);
            let mut hash = None;
            if size <= MAX_HASH_BYTES
                && hashed_total <= MAX_HASH_TOTAL
                && !sensitive_path(&relative)
                && let Ok(bytes) = std::fs::read(&path)
            {
                hashed_total = hashed_total.saturating_add(size);
                hash = Some(hash_bytes(&bytes));
            }
            scan.entries.insert(
                relative,
                FileMeta {
                    size,
                    mtime_ns,
                    hash,
                },
            );
        }
        if scan.entries.len() >= MAX_SCAN_FILES {
            scan.complete = false;
            scan.truncated = true;
            break;
        }
    }
    scan
}

#[derive(Debug, Default)]
struct Scan {
    entries: BTreeMap<String, FileMeta>,
    complete: bool,
    truncated: bool,
    errors: Vec<String>,
}

fn skipped_directory(relative: &str, name: &str) -> bool {
    if SKIP_DIRS.contains(&name) {
        return true;
    }
    relative == ".harness/undo"
        || relative.starts_with(".harness/undo/")
        || relative == "web/dist"
        || relative.starts_with("web/dist/")
}

/// Whether the final scan never looks at this path. A tracked file in an excluded area cannot be
/// verified there, so it stays `unverified` instead of being reported as deleted.
fn in_skipped_area(relative: &str) -> bool {
    relative == ".harness/undo"
        || relative.starts_with(".harness/undo/")
        || relative == "web/dist"
        || relative.starts_with("web/dist/")
        || relative.split('/').any(|part| SKIP_DIRS.contains(&part))
}

fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let part = component.as_os_str().to_str()?;
        if part.is_empty() {
            continue;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn display_relative(root: &Path, path: &Path) -> String {
    relative_path(root, path).unwrap_or_else(|| "<root>".to_string())
}

/// Write a file atomically enough for a reader that may open it at any moment: a complete
/// temporary file is renamed over the old one. Used by the change artifact and by the subagent
/// records, so a reader never sees a truncated JSON document.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{}: no file name", path.display()))?;
    let temporary = path.with_file_name(format!(".{name}.tmp"));
    // The temp name is predictable, so a planted link there would redirect the bytes themselves
    // (`fs::write` follows the final component). The later `rename` publishes the entry, not its
    // target: only the temp path decides where the content lands.
    match std::fs::symlink_metadata(&temporary) {
        Ok(meta) if crate::runs::is_link_or_reparse(&meta) => {
            return Err(format!(
                "{}: temporary path is a link (symlink or junction), refusing to write through it",
                temporary.display()
            ));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(format!(
                "{}: temporary path is not a regular file",
                temporary.display()
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("{}: {err}", temporary.display())),
    }
    std::fs::write(&temporary, bytes).map_err(|err| format!("{}: {err}", temporary.display()))?;
    // A single rename is the atomic publish on Unix and on Windows (`MoveFileEx` with
    // `MOVEFILE_REPLACE_EXISTING`): a concurrent reader sees either the old file or the whole new
    // one, never a half-written JSON.
    let published = std::fs::rename(&temporary, path);
    if published.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    published.map_err(|err| format!("{}: {err}", path.display()))
}

fn trim_total(text: &str) -> (String, bool) {
    if text.chars().count() <= MAX_DIFF_CHARS {
        return (text.to_string(), false);
    }
    let kept: String = text.chars().take(MAX_DIFF_CHARS).collect();
    (format!("{kept}\n… [diff truncated]\n"), true)
}

/// A real unified diff over lines. Bounded: a huge pair of files falls back to the changed middle
/// instead of allocating a large table.
fn unified_diff(path: &str, old: &str, new: &str) -> (String, u64, u64, bool) {
    let old_lines = lines_of(old);
    let new_lines = lines_of(new);
    let ops = diff_ops(&old_lines, &new_lines);
    let mut added = 0u64;
    let mut removed = 0u64;
    for op in &ops {
        match op.kind {
            '+' => added += 1,
            '-' => removed += 1,
            _ => {}
        }
    }
    if added == 0 && removed == 0 {
        return (String::new(), 0, 0, false);
    }
    let mut out = String::new();
    let old_label = if old.is_empty() {
        "/dev/null".to_string()
    } else {
        format!("a/{path}")
    };
    let new_label = if new.is_empty() {
        "/dev/null".to_string()
    } else {
        format!("b/{path}")
    };
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));

    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.kind != ' ')
        .map(|(index, _)| index)
        .collect();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for index in changed {
        let start = index.saturating_sub(CONTEXT_LINES);
        let end = (index + 1 + CONTEXT_LINES).min(ops.len());
        match groups.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = (*last_end).max(end),
            _ => groups.push((start, end)),
        }
    }

    let mut truncated = false;
    for (start, end) in groups {
        let slice = &ops[start..end];
        let old_count = slice.iter().filter(|op| op.kind != '+').count();
        let new_count = slice.iter().filter(|op| op.kind != '-').count();
        let old_start = if old_count == 0 {
            slice
                .first()
                .map(|op| op.old_no.saturating_sub(1))
                .unwrap_or(0)
        } else {
            slice
                .iter()
                .find(|op| op.kind != '+')
                .map(|op| op.old_no)
                .unwrap_or(0)
        };
        let new_start = if new_count == 0 {
            slice
                .first()
                .map(|op| op.new_no.saturating_sub(1))
                .unwrap_or(0)
        } else {
            slice
                .iter()
                .find(|op| op.kind != '-')
                .map(|op| op.new_no)
                .unwrap_or(0)
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in slice {
            out.push(op.kind);
            out.push_str(&op.text);
            out.push('\n');
        }
        if out.chars().count() > MAX_DIFF_CHARS {
            let kept: String = out.chars().take(MAX_DIFF_CHARS).collect();
            out = format!("{kept}\n… [diff truncated]\n");
            truncated = true;
            break;
        }
    }
    (out, added, removed, truncated)
}

fn lines_of(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

#[derive(Debug, Clone)]
struct LineOp {
    kind: char,
    text: String,
    old_no: usize,
    new_no: usize,
}

fn diff_ops(old: &[String], new: &[String]) -> Vec<LineOp> {
    if old.len().saturating_mul(new.len()) <= MAX_LCS_CELLS {
        lcs_ops(old, new)
    } else {
        prefix_suffix_ops(old, new)
    }
}

fn lcs_ops(old: &[String], new: &[String]) -> Vec<LineOp> {
    let n = old.len();
    let m = new.len();
    let width = m + 1;
    let mut table = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if old[i] == new[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push(LineOp {
                kind: ' ',
                text: old[i].clone(),
                old_no: i + 1,
                new_no: j + 1,
            });
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            ops.push(LineOp {
                kind: '-',
                text: old[i].clone(),
                old_no: i + 1,
                new_no: j + 1,
            });
            i += 1;
        } else {
            ops.push(LineOp {
                kind: '+',
                text: new[j].clone(),
                old_no: i + 1,
                new_no: j + 1,
            });
            j += 1;
        }
    }
    while i < n {
        ops.push(LineOp {
            kind: '-',
            text: old[i].clone(),
            old_no: i + 1,
            new_no: j + 1,
        });
        i += 1;
    }
    while j < m {
        ops.push(LineOp {
            kind: '+',
            text: new[j].clone(),
            old_no: i + 1,
            new_no: j + 1,
        });
        j += 1;
    }
    ops
}

fn prefix_suffix_ops(old: &[String], new: &[String]) -> Vec<LineOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut ops = Vec::new();
    for (index, line) in old.iter().take(prefix).enumerate() {
        ops.push(LineOp {
            kind: ' ',
            text: line.clone(),
            old_no: index + 1,
            new_no: index + 1,
        });
    }
    for (offset, line) in old[prefix..old.len() - suffix].iter().enumerate() {
        ops.push(LineOp {
            kind: '-',
            text: line.clone(),
            old_no: prefix + offset + 1,
            new_no: prefix + 1,
        });
    }
    for (offset, line) in new[prefix..new.len() - suffix].iter().enumerate() {
        ops.push(LineOp {
            kind: '+',
            text: line.clone(),
            old_no: prefix + 1,
            new_no: prefix + offset + 1,
        });
    }
    for offset in 0..suffix {
        ops.push(LineOp {
            kind: ' ',
            text: old[old.len() - suffix + offset].clone(),
            old_no: old.len() - suffix + offset + 1,
            new_no: new.len() - suffix + offset + 1,
        });
    }
    ops
}

/// Read the artifact a run wrote, without touching any path outside its directory.
pub fn read_artifact(run_dir: &Path) -> Result<Option<Value>, String> {
    let path = run_dir.join(CHANGES_FILE);
    // `symlink_metadata`, not `metadata`: a link planted in a run directory must not make the
    // reader follow it outside `runs/`.
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    if !metadata.file_type().is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if metadata.len() > 16 * 1024 * 1024 {
        return Err(format!("{}: artifact is too large", path.display()));
    }
    let text =
        std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "harness-changes-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("root");
        path
    }

    fn write_file(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(full, text).expect("write");
    }

    #[test]
    fn unified_diff_marks_the_changed_line_with_context() {
        let (diff, added, removed, cut) =
            unified_diff("known.txt", "alpha\nbeta\ngamma\n", "alpha\nBETA\ngamma\n");
        assert!(!cut);
        assert_eq!((added, removed), (1, 1));
        assert!(
            diff.starts_with("--- a/known.txt\n+++ b/known.txt\n"),
            "{diff}"
        );
        assert!(diff.contains("@@ -1,3 +1,3 @@"), "{diff}");
        assert!(diff.contains("\n-beta\n"), "{diff}");
        assert!(diff.contains("\n+BETA\n"), "{diff}");
        assert!(diff.contains("\n alpha\n"), "{diff}");
    }

    #[test]
    fn an_added_file_has_an_empty_old_side() {
        let (diff, added, removed, _) = unified_diff("new.txt", "", "one\ntwo\n");
        assert_eq!((added, removed), (2, 0));
        assert!(diff.contains("--- /dev/null"), "{diff}");
        assert!(diff.contains("+++ b/new.txt"), "{diff}");
        assert!(diff.contains("@@ -0,0 +1,2 @@"), "{diff}");
        assert!(diff.contains("+one"), "{diff}");
    }

    #[test]
    fn unchanged_text_produces_no_diff() {
        let (diff, added, removed, _) = unified_diff("same.txt", "same\n", "same\n");
        assert!(diff.is_empty());
        assert_eq!((added, removed), (0, 0));
    }

    #[test]
    fn stored_paths_are_relative_and_never_escape() {
        assert_eq!(stored_path("./demo/a.txt").as_deref(), Some("demo/a.txt"));
        assert_eq!(stored_path("demo\\a.txt").as_deref(), Some("demo/a.txt"));
        assert_eq!(stored_path("../secret"), None);
        assert_eq!(stored_path("/etc/passwd"), None);
        assert_eq!(stored_path("demo/../../secret"), None);
        assert_eq!(stored_path("C:/Windows/win.ini"), None);
        assert_eq!(stored_path("demo/a\nb.txt"), None);
    }

    #[test]
    fn secret_looking_files_are_recognised() {
        for path in [".env", ".env.local", "certs/server.pem", "id_rsa", ".npmrc"] {
            assert!(sensitive_path(path), "{path}");
        }
        for path in [".env.example", "src/main.rs", "notes/secrets.md"] {
            assert!(!sensitive_path(path), "{path}");
        }
    }

    #[test]
    fn the_tracker_attributes_a_write_and_reports_an_exact_diff() {
        let root = root("write");
        let evidence = Evidence::tracked(vec!["offline-secret-value".to_string()]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "alpha\nbeta\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");

        let before = capture(&root, &["offline-secret-value".to_string()], "known.txt");
        write_file(&root, "known.txt", "alpha\nBETA\n");
        let after = capture(&root, &[], "known.txt");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "known.txt"}),
        };
        record_mutation(&evidence, &call, before, after);

        let value: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(value["state"], "running");
        assert_eq!(value["summary"]["files"], 1);
        assert_eq!(value["files"][0]["path"], "known.txt");
        assert_eq!(value["files"][0]["source"], "edit");
        assert_eq!(value["files"][0]["attribution"], "exact");
        assert_eq!(value["files"][0]["baseline_match"], true);
        assert!(
            value["files"][0]["diff"]
                .as_str()
                .unwrap_or_default()
                .contains("\n+BETA\n")
        );
        assert_eq!(value["coverage"]["bash"], "not_used");
    }

    #[test]
    fn a_secret_value_never_reaches_the_artifact() {
        let root = root("secret");
        let secret = "offline-secret-value";
        let evidence = Evidence::tracked(vec![secret.to_string()]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        write_file(&root, "bad.txt", "before\n");
        let before = capture(&root, &[secret.to_string()], "bad.txt");
        write_file(&root, "bad.txt", &format!("before\n{secret}\n"));
        let after = capture(&root, &[secret.to_string()], "bad.txt");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "bad.txt"}),
        };
        record_mutation(&evidence, &call, before, after);

        let text = std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact");
        assert!(!text.contains(secret), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }

    #[test]
    fn a_binary_file_is_listed_without_a_pseudo_text_diff() {
        let root = root("binary");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        write_file(&root, "blob.bin", "\u{0}\u{1}\u{2}");
        let before = capture(&root, &[], "blob.bin");
        assert!(matches!(before, Captured::Binary { .. }));
        write_file(&root, "blob.bin", "\u{0}\u{1}\u{3}");
        let after = capture(&root, &[], "blob.bin");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "blob.bin"}),
        };
        record_mutation(&evidence, &call, before, after);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(artifact["files"][0]["binary"], true);
        assert_eq!(artifact["files"][0]["omitted"], "binary");
        assert!(artifact["files"][0]["diff"].is_null());
    }

    #[test]
    fn a_file_over_the_size_limit_is_listed_without_being_read() {
        let root = root("too-large");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let big = "a".repeat(MAX_FILE_BYTES as usize + 8);
        std::fs::write(root.join("big.txt"), &big).expect("big file");
        let before = capture(&root, &[], "big.txt");
        assert!(matches!(before, Captured::TooLarge { .. }));
        std::fs::write(root.join("big.txt"), big.replace('a', "b")).expect("big edit");
        let after = capture(&root, &[], "big.txt");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "big.txt"}),
        };
        record_mutation(&evidence, &call, before, after);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(artifact["files"][0]["omitted"], "too_large");
        assert_eq!(artifact["files"][0]["binary"], false);
        assert!(artifact["files"][0]["diff"].is_null());
    }

    #[test]
    fn a_diff_over_the_limit_is_truncated_and_says_so() {
        let root = root("huge-diff");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let old: String = (0..300)
            .map(|index| format!("old-line-{index:04}-{}\n", "x".repeat(300)))
            .collect();
        write_file(&root, "big.txt", &old);
        let before = capture(&root, &[], "big.txt");
        let new: String = (0..300)
            .map(|index| format!("new-line-{index:04}-{}\n", "y".repeat(300)))
            .collect();
        write_file(&root, "big.txt", &new);
        let after = capture(&root, &[], "big.txt");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "big.txt"}),
        };
        record_mutation(&evidence, &call, before, after);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(artifact["files"][0]["diff_truncated"], true);
        assert!(
            artifact["files"][0]["diff"]
                .as_str()
                .unwrap_or_default()
                .contains("truncated"),
            "{}",
            artifact["files"][0]["diff"]
        );
    }

    #[test]
    fn the_final_scan_separates_attributed_from_external_changes() {
        let root = root("final");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        write_file(&root, "attributed.txt", "one\n");
        let before = capture(&root, &[], "attributed.txt");
        write_file(&root, "attributed.txt", "two\n");
        let after = capture(&root, &[], "attributed.txt");
        let call = ToolCall {
            name: "edit".to_string(),
            arguments: json!({"path": "attributed.txt"}),
        };
        record_mutation(&evidence, &call, before, after);
        // A change nobody tracked: it must not be presented as this run's edit.
        write_file(&root, "outside.txt", "someone else\n");

        finalize(&evidence);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(artifact["state"], "final");
        assert_eq!(artifact["summary"]["attributed"], 1);
        assert_eq!(artifact["summary"]["unattributed"], 1);
        assert_eq!(
            artifact["coverage"]["external"],
            "unattributed_external_excluded"
        );
        assert_eq!(artifact["unattributed"][0]["path"], "outside.txt");
        assert!(
            artifact["notes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .any(|note| note.as_str().unwrap_or_default().contains("external"))
        );
    }

    #[test]
    fn bash_marks_coverage_partial_and_never_claims_no_changes() {
        let root = root("bash");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        note_bash(&evidence);
        finalize(&evidence);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(artifact["coverage"]["bash"], "untracked");
        assert_eq!(artifact["coverage"]["write_edit"], "complete");
        assert!(
            artifact["notes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .any(|note| note.as_str().unwrap_or_default().contains("bash"))
        );
    }

    #[test]
    fn an_untracked_rename_is_reported_once_not_as_create_and_delete() {
        let root = root("rename");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "old-name.txt", "same contents\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        note_bash(&evidence);
        std::fs::rename(root.join("old-name.txt"), root.join("new-name.txt")).expect("rename");
        finalize(&evidence);
        let artifact: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json");
        assert_eq!(
            artifact["summary"]["renamed"], 1,
            "the rename must be counted once: {artifact}"
        );
        assert_eq!(artifact["summary"]["unattributed"], 1, "{artifact}");
        let entries = artifact["unattributed"].as_array().expect("entries");
        assert_eq!(entries.len(), 1, "{artifact}");
        assert_eq!(entries[0]["change"], "renamed", "{artifact}");
        assert_eq!(entries[0]["path"], "new-name.txt", "{artifact}");
        assert_eq!(entries[0]["old_path"], "old-name.txt", "{artifact}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_changes_artifact_is_not_read() {
        use std::os::unix::fs::symlink;
        let root = root("artifact-link");
        let run = root.join("runs/run-1");
        std::fs::create_dir_all(&run).expect("run dir");
        let outside = root.join("outside.json");
        std::fs::write(&outside, r#"{"schema":"harness.changes.v1"}"#).expect("outside");
        symlink(&outside, run.join(CHANGES_FILE)).expect("symlink");
        assert!(
            read_artifact(&run).is_err(),
            "a symlinked artifact must not be followed"
        );
    }

    fn edit_call(path: &str) -> ToolCall {
        ToolCall {
            name: "edit".to_string(),
            arguments: json!({ "path": path }),
        }
    }

    fn read_changes(root: &Path) -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(root.join("runs/run-1/changes.json")).expect("artifact"),
        )
        .expect("json")
    }

    #[test]
    fn two_writes_are_one_net_diff_from_the_run_start() {
        let root = root("cumulative");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");

        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "three\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        let artifact = read_changes(&root);
        assert_eq!(artifact["summary"]["files"], 1, "{artifact}");
        assert_eq!(artifact["files"][0]["calls"], 2, "{artifact}");
        assert_eq!(artifact["files"][0]["attribution"], "exact", "{artifact}");
        assert_eq!(artifact["files"][0]["size_before"], 4, "{artifact}");
        let diff = artifact["files"][0]["diff"].as_str().unwrap_or_default();
        assert!(
            diff.contains("-one"),
            "net diff starts at the run start: {diff}"
        );
        assert!(
            diff.contains("+three"),
            "net diff ends at the run end: {diff}"
        );
        assert!(
            !diff.contains("two"),
            "intermediate text is not the net result: {diff}"
        );
        assert_eq!(artifact["coverage"]["write_edit"], "complete", "{artifact}");
    }

    #[test]
    fn a_write_then_edit_is_folded_into_one_net_card() {
        let root = root("write-edit");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "alpha\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");

        let write_call = ToolCall {
            name: "write".to_string(),
            arguments: json!({ "path": "known.txt" }),
        };
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "beta\n");
        record_mutation(
            &evidence,
            &write_call,
            before,
            capture(&root, &[], "known.txt"),
        );
        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "gamma\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        let artifact = read_changes(&root);
        assert_eq!(artifact["summary"]["files"], 1, "{artifact}");
        assert_eq!(artifact["files"][0]["source"], "edit", "{artifact}");
        assert_eq!(artifact["files"][0]["calls"], 2, "{artifact}");
        let diff = artifact["files"][0]["diff"].as_str().unwrap_or_default();
        assert!(diff.contains("-alpha"), "{diff}");
        assert!(diff.contains("+gamma"), "{diff}");
    }

    #[test]
    fn an_undo_to_the_run_start_content_is_no_net_change() {
        let root = root("undo");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "one\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        let artifact = read_changes(&root);
        assert_eq!(artifact["summary"]["files"], 0, "{artifact}");
        assert_eq!(artifact["summary"]["lines_added"], 0, "{artifact}");
        assert_eq!(artifact["summary"]["lines_removed"], 0, "{artifact}");
        assert!(
            artifact["notes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .any(|note| note.as_str().unwrap_or_default().contains("no net change")),
            "{artifact}"
        );
    }

    #[test]
    fn a_created_then_deleted_file_is_no_net_change() {
        let root = root("create-delete");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = ToolCall {
            name: "write".to_string(),
            arguments: json!({ "path": "temp.txt" }),
        };
        let before = capture(&root, &[], "temp.txt");
        write_file(&root, "temp.txt", "temporary\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "temp.txt"));
        let before = capture(&root, &[], "temp.txt");
        std::fs::remove_file(root.join("temp.txt")).expect("delete");
        record_mutation(&evidence, &call, before, capture(&root, &[], "temp.txt"));

        let artifact = read_changes(&root);
        assert_eq!(artifact["summary"]["files"], 0, "{artifact}");
        assert_eq!(artifact["summary"]["added"], 0, "{artifact}");
        assert_eq!(artifact["summary"]["deleted"], 0, "{artifact}");
    }

    #[test]
    fn a_file_changed_between_two_tracked_calls_is_uncertain() {
        let root = root("interleaved");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));
        // Something outside write/edit changes the file between the calls.
        write_file(&root, "known.txt", "outside\n");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "three\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        let artifact = read_changes(&root);
        assert_eq!(
            artifact["files"][0]["attribution"], "uncertain",
            "{artifact}"
        );
        let diff = artifact["files"][0]["diff"].as_str().unwrap_or_default();
        assert!(diff.contains("-one"), "{diff}");
        assert!(diff.contains("+three"), "{diff}");
        assert!(
            artifact["files"][0]["notes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .any(|note| note
                    .as_str()
                    .unwrap_or_default()
                    .contains("previous tracked call")),
            "{artifact}"
        );
    }

    #[test]
    fn an_earlier_interleaved_change_keeps_a_later_tracked_call_uncertain() {
        let root = root("sticky-interleaved");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("known.txt");

        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        // Something outside write/edit (a shell command, another run, an editor) changes the file
        // between two tracked calls.
        write_file(&root, "known.txt", "outside\n");

        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "three\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        // A third tracked call sees exactly the state the second call left, so this transition is
        // clean. That must not turn the card back to `exact`: the net diff hides the outside text.
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "four\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));

        let artifact = read_changes(&root);
        assert_eq!(
            artifact["files"][0]["attribution"], "uncertain",
            "{artifact}"
        );
        assert_eq!(artifact["files"][0]["calls"], 3, "{artifact}");
        let diff = artifact["files"][0]["diff"].as_str().unwrap_or_default();
        assert!(
            diff.contains("-one"),
            "net diff starts at the run start: {diff}"
        );
        assert!(
            diff.contains("+four"),
            "net diff ends at the run end: {diff}"
        );
        assert!(
            !diff.contains("outside"),
            "the outsider text is not the net result: {diff}"
        );
        assert!(
            artifact["files"][0]["notes"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .any(|note| note
                    .as_str()
                    .unwrap_or_default()
                    .contains("previous tracked call")),
            "{artifact}"
        );
        assert_eq!(artifact["coverage"]["write_edit"], "partial", "{artifact}");

        // Finalize and a reload must not restore a lost `exact`: the evidence predates the scan.
        finalize(&evidence);
        let artifact = read_changes(&root);
        assert_eq!(artifact["state"], "final", "{artifact}");
        assert_eq!(
            artifact["files"][0]["verification"], "matched",
            "{artifact}"
        );
        assert_eq!(
            artifact["files"][0]["attribution"], "uncertain",
            "{artifact}"
        );
        assert_eq!(artifact["coverage"]["final_scan"], "matched", "{artifact}");
        assert_eq!(artifact["coverage"]["write_edit"], "partial", "{artifact}");
    }

    #[test]
    fn the_final_scan_detects_a_post_tool_external_rewrite() {
        let root = root("post-tool-modified");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));
        // A shell command or another process rewrites it after the tracked call.
        write_file(&root, "known.txt", "outside\n");

        finalize(&evidence);
        let artifact = read_changes(&root);
        assert_eq!(artifact["state"], "final", "{artifact}");
        assert_eq!(
            artifact["files"][0]["verification"], "post_tool_modified",
            "{artifact}"
        );
        assert_eq!(
            artifact["files"][0]["attribution"], "uncertain",
            "{artifact}"
        );
        assert_eq!(artifact["coverage"]["final_scan"], "mismatch", "{artifact}");
        assert_eq!(artifact["coverage"]["write_edit"], "partial", "{artifact}");
        assert_eq!(
            artifact["coverage"]["external"], "unattributed_external_excluded",
            "{artifact}"
        );
        let diff = artifact["files"][0]["diff"].as_str().unwrap_or_default();
        assert!(
            diff.contains("-one"),
            "net diff still starts at the run start: {diff}"
        );
        assert!(
            diff.contains("+outside"),
            "net diff ends at the observed end: {diff}"
        );
    }

    #[test]
    fn the_final_scan_detects_a_post_tool_delete() {
        let root = root("post-tool-deleted");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "known.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("known.txt");
        let before = capture(&root, &[], "known.txt");
        write_file(&root, "known.txt", "two\n");
        record_mutation(&evidence, &call, before, capture(&root, &[], "known.txt"));
        std::fs::remove_file(root.join("known.txt")).expect("external delete");

        finalize(&evidence);
        let artifact = read_changes(&root);
        assert_eq!(
            artifact["files"][0]["verification"], "post_tool_deleted",
            "{artifact}"
        );
        assert_eq!(artifact["files"][0]["change"], "deleted", "{artifact}");
        assert_eq!(
            artifact["files"][0]["attribution"], "uncertain",
            "{artifact}"
        );
        assert_eq!(artifact["coverage"]["final_scan"], "mismatch", "{artifact}");
    }

    #[test]
    fn a_file_in_an_excluded_area_is_unverified_not_deleted() {
        let root = root("excluded");
        let evidence = Evidence::tracked(vec![]);
        std::fs::create_dir_all(root.join("runs/run-1")).expect("run dir");
        write_file(&root, "target/generated.txt", "one\n");
        begin(&evidence, &root, "run-1", &root.join("runs/run-1")).expect("begin");
        let call = edit_call("target/generated.txt");
        let before = capture(&root, &[], "target/generated.txt");
        write_file(&root, "target/generated.txt", "two\n");
        record_mutation(
            &evidence,
            &call,
            before,
            capture(&root, &[], "target/generated.txt"),
        );

        finalize(&evidence);
        let artifact = read_changes(&root);
        assert_eq!(
            artifact["files"][0]["verification"], "unverified",
            "{artifact}"
        );
        assert_ne!(artifact["files"][0]["change"], "deleted", "{artifact}");
        assert_eq!(artifact["coverage"]["final_scan"], "partial", "{artifact}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_file_is_never_read_or_counted_as_a_project_change() {
        use std::os::unix::fs::symlink;
        let root = root("symlink");
        let outside = root.with_extension("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        write_file(&root, "inside.txt", "inside\n");
        std::fs::write(outside.join("secret.txt"), "outside\n").expect("outside file");
        symlink(outside.join("secret.txt"), root.join("link.txt")).expect("symlink");
        let scan = scan_workspace(&root);
        assert!(scan.entries.contains_key("inside.txt"));
        assert!(!scan.entries.contains_key("link.txt"));
    }
}
