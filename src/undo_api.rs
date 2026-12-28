//! The read/restore view of undo for the Web transport.
//!
//! The engine in [`crate::undo`] stays the only place that takes, checks and restores snapshots.
//! This module only turns its facts into the JSON the browser shows, and links a snapshot to the
//! run that took it by reading the run's own record. Nothing here invents a preview or a success:
//! a snapshot that cannot be verified is reported as unavailable, with the reason the engine gave.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::undo::{self, Entry, MAX_PREVIEW_FILES, Preview};

pub const SCHEMA: &str = "harness.undo.v1";

/// Why a restore is refused right now, in terms the UI can translate. `None` means no global
/// blocker: a specific snapshot may still be invalid or already undone.
#[derive(Debug, Clone, Default)]
pub struct Busy {
    pub active_run_id: Option<String>,
    pub permission_pending: bool,
    pub undo_in_progress: bool,
}

impl Busy {
    pub fn reason(&self) -> Option<&'static str> {
        if self.undo_in_progress {
            Some("undo_in_progress")
        } else if self.active_run_id.is_some() {
            Some("run_active")
        } else if self.permission_pending {
            Some("permission_pending")
        } else {
            None
        }
    }
}

/// The run that owns one snapshot, and the undo it already had.
#[derive(Debug, Clone)]
pub struct RunLink {
    pub run_id: String,
    pub undone: Option<Value>,
}

/// Link snapshots to runs by reading `runs/<id>/snapshot.json`, never by comparing timestamps: a
/// timestamp is a hint, the recorded id is the fact.
pub fn run_links(runs_root: &Path) -> HashMap<String, RunLink> {
    let mut links = HashMap::new();
    let Ok(entries) = std::fs::read_dir(runs_root) else {
        return links;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(dir) = crate::server::safe_run_dir(runs_root, &name) else {
            continue;
        };
        let Some(snapshot) = read_json(&dir.join("snapshot.json")) else {
            continue;
        };
        let Some(snapshot_id) = snapshot["snapshot_id"].as_str() else {
            continue;
        };
        let undone = read_json(&dir.join("undo.json"));
        links.insert(
            snapshot_id.to_string(),
            RunLink {
                run_id: name,
                undone,
            },
        );
    }
    links
}

fn read_json(path: &Path) -> Option<Value> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn entry_value(
    entry: &Entry,
    number: usize,
    root: &Path,
    link: Option<&RunLink>,
    full_check: bool,
) -> Value {
    let checked = if full_check {
        undo::check(entry, root)
    } else {
        undo::quick_check(entry, root)
    };
    let (valid, reason) = match checked {
        Ok(()) => (true, Value::Null),
        Err(reason) => (false, Value::String(reason)),
    };
    let undone = link.and_then(|link| link.undone.as_ref());
    json!({
        "number": number,
        "snapshot_id": entry.label,
        "storage_id": entry.id,
        "mechanism": entry.mechanism.name(),
        "when": entry.when,
        "request": entry.request,
        "valid": valid,
        "invalid_reason": reason,
        "run_id": link.map(|link| link.run_id.clone()),
        "already_undone": undone.is_some(),
        "undone_at": undone.and_then(|undo| undo["undone_at"].as_str().map(str::to_string)),
    })
}

pub fn preview_value(preview: &Preview) -> Value {
    let shown: Vec<Value> = preview
        .files
        .iter()
        .take(MAX_PREVIEW_FILES)
        .map(|file| {
            json!({
                "path": file.path,
                "action": file.action.as_str(),
            })
        })
        .collect();
    json!({
        "restored": preview.restored,
        "removed": preview.removed,
        "preview_token": preview.token,
        "files": shown,
        "files_shown": shown.len(),
        "truncated": preview.truncated || preview.files.len() > MAX_PREVIEW_FILES,
        "skipped_links": preview.skipped_links,
        "notes": preview.notes,
    })
}

pub fn list_value(root: &Path, runs_root: &Path, busy: &Busy, index_revision: &str) -> Value {
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let links = run_links(runs_root);
    let entries = undo::entries(&harness_root);
    let total = entries.len();
    // Newest first is what a person expects from history: the last turn is the first row.
    let snapshots: Vec<Value> = entries
        .iter()
        .enumerate()
        .rev()
        .map(|(index, entry)| {
            let link = links.get(&entry.label);
            let mut value = entry_value(entry, index + 1, root, link, false);
            value["discards"] = json!(total - index);
            value
        })
        .collect();
    json!({
        "schema": SCHEMA,
        "index_revision": index_revision,
        "blocked_reason": busy.reason(),
        "active_run_id": busy.active_run_id,
        "snapshots": snapshots,
    })
}

pub fn detail_value(
    root: &Path,
    runs_root: &Path,
    busy: &Busy,
    entry: &Entry,
    index_revision: &str,
) -> Value {
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let links = run_links(runs_root);
    let all = undo::entries(&harness_root);
    let number = all
        .iter()
        .position(|candidate| candidate.label == entry.label)
        .map(|index| index + 1)
        .unwrap_or(0);
    let link = links.get(&entry.label);
    let mut snapshot = entry_value(entry, number, root, link, true);
    snapshot["discards"] = json!(all.len().saturating_sub(number.saturating_sub(1)));

    let (preview, reason) = match undo::check(entry, root) {
        Ok(()) => match undo::preview(entry, root) {
            Ok(preview) => (preview_value(&preview), Value::Null),
            Err(reason) => (Value::Null, Value::String(reason)),
        },
        Err(reason) => (Value::Null, Value::String(reason)),
    };
    let already_undone = snapshot["already_undone"] == Value::Bool(true);
    let can_restore = preview.is_object() && !already_undone && busy.reason().is_none();
    json!({
        "schema": SCHEMA,
        "index_revision": index_revision,
        "blocked_reason": busy.reason(),
        "can_restore": can_restore,
        "reason": reason,
        "snapshot": snapshot,
        "preview": preview,
        "discards": discards_value(&all, number),
    })
}

fn discards_value(all: &[Entry], number: usize) -> Value {
    // The chosen point disappears too: a restore removes it and everything newer from the list.
    let disappearing: Vec<Value> = all
        .iter()
        .skip(number.saturating_sub(1))
        .map(|entry| {
            json!({
                "snapshot_id": entry.label,
                "when": entry.when,
                "request": entry.request,
            })
        })
        .collect();
    json!({
        "count": disappearing.len(),
        "snapshots": disappearing,
    })
}

pub fn run_value(
    root: &Path,
    run_id: &str,
    run_dir: &Path,
    busy: &Busy,
    run_running: bool,
) -> Value {
    let harness_root = root.join(crate::manifest::HARNESS_DIR);
    let Some(record) = read_json(&run_dir.join("snapshot.json")) else {
        return json!({
            "schema": SCHEMA,
            "run_id": run_id,
            "state": "none",
            "reason": "у этого хода нет снимка отката",
            "can_restore": false,
            "blocked_reason": busy.reason(),
            "snapshot": Value::Null,
            "preview": Value::Null,
            "undo": Value::Null,
        });
    };
    let Some(snapshot_id) = record["snapshot_id"].as_str() else {
        return json!({
            "schema": SCHEMA,
            "run_id": run_id,
            "state": "none",
            "reason": "запись о снимке повреждена",
            "can_restore": false,
            "blocked_reason": busy.reason(),
            "snapshot": Value::Null,
            "preview": Value::Null,
            "undo": Value::Null,
        });
    };
    let undone = read_json(&run_dir.join("undo.json"));
    let entry = undo::find(&harness_root, snapshot_id);
    let all = undo::entries(&harness_root);
    let number = all
        .iter()
        .position(|candidate| candidate.label == snapshot_id)
        .map(|index| index + 1)
        .unwrap_or(0);
    let link = RunLink {
        run_id: run_id.to_string(),
        undone: undone.clone(),
    };
    let mut snapshot = entry
        .as_ref()
        .map(|entry| entry_value(entry, number, root, Some(&link), true));
    if snapshot.is_none() {
        snapshot = Some(json!({
            "number": 0,
            "snapshot_id": snapshot_id,
            "storage_id": record["storage_id"],
            "mechanism": record["mechanism"],
            "when": record["taken_at"],
            "request": Value::Null,
            "valid": false,
            "invalid_reason": "снимка больше нет в списке",
            "run_id": run_id,
            "already_undone": undone.is_some(),
            "undone_at": undone.as_ref().and_then(|undo| undo["undone_at"].as_str()),
            "discards": 0,
        }));
    }
    if number > 0
        && let Some(snapshot) = snapshot.as_mut()
    {
        snapshot["discards"] = json!(all.len().saturating_sub(number.saturating_sub(1)));
    }
    if let Some(undo) = &undone {
        return json!({
            "schema": SCHEMA,
            "run_id": run_id,
            "state": "already_undone",
            "reason": Value::Null,
            "can_restore": false,
            "blocked_reason": busy.reason(),
            "snapshot": snapshot,
            "preview": Value::Null,
            "undo": undo,
        });
    }
    let Some(entry) = entry else {
        return json!({
            "schema": SCHEMA,
            "run_id": run_id,
            "state": "unavailable",
            "reason": "снимка больше нет в списке",
            "can_restore": false,
            "blocked_reason": busy.reason(),
            "snapshot": snapshot,
            "preview": Value::Null,
            "undo": Value::Null,
        });
    };
    let checked = undo::check(&entry, root);
    if let Err(reason) = checked {
        return json!({
            "schema": SCHEMA,
            "run_id": run_id,
            "state": "unavailable",
            "reason": reason,
            "can_restore": false,
            "blocked_reason": busy.reason(),
            "snapshot": snapshot,
            "preview": Value::Null,
            "undo": Value::Null,
        });
    }
    let preview = undo::preview(&entry, root);
    let (preview, reason) = match preview {
        Ok(preview) => (preview_value(&preview), Value::Null),
        Err(reason) => (Value::Null, Value::String(reason)),
    };
    let blocked = populate_run_blocker(busy, run_running);
    json!({
        "schema": SCHEMA,
        "run_id": run_id,
        "state": if preview.is_object() { "available" } else { "unavailable" },
        "reason": reason,
        "can_restore": preview.is_object() && blocked.is_none(),
        "blocked_reason": blocked,
        "snapshot": snapshot,
        "preview": preview,
        "undo": Value::Null,
    })
}

fn populate_run_blocker(busy: &Busy, run_running: bool) -> Option<&'static str> {
    if run_running {
        Some("run_active")
    } else {
        busy.reason()
    }
}

/// The success record written beside the run. Kept here so the restore handler and the tests agree
/// on one shape.
pub fn undo_record(
    entry: &Entry,
    run_id: Option<&str>,
    report: &undo::Report,
    index_revision: &str,
    index_updated: bool,
) -> Value {
    json!({
        "schema": "harness.undo.restore.v1",
        "snapshot_id": entry.label,
        "storage_id": entry.id,
        "mechanism": entry.mechanism.name(),
        "run_id": run_id,
        "restored": report.restored,
        "removed": report.removed,
        "undone_at": crate::runs::timestamp_now(),
        "index_revision": index_revision,
        "index_updated": index_updated,
    })
}
