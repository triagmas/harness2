//! A dialogue is the talk, not one turn of it.
//!
//! A run is the evidence of one request; a dialogue is the thing a human sees in the sidebar and
//! returns to. Its id is generated once, its messages are appended after every completed turn,
//! and the record survives both a page reload and a restart of `harness serve`.
//!
//! The store is a directory per dialogue under `runs/sessions/`, one atomically replaced
//! `session.json` inside. It deliberately reuses the run machinery for the safety invariants: the
//! id is a single path component, a link is never followed, and a record that cannot be read whole
//! fails closed instead of being replaced with an empty talk.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::provider::Message;
use crate::runs::{RUNS_DIR, is_link_or_reparse, write_json};

/// The reserved directory under `runs/` that holds dialogue records.
pub const SESSIONS_DIR: &str = "sessions";
pub const SESSION_FILE: &str = "session.json";
/// Bump only with a migration: a record from another schema is corrupt for this build.
pub const SCHEMA: &str = "harness.dialogue.v1";

/// A corrupted record must not be turned into an unbounded allocation. These bounds are far above
/// a normal conversation; crossing one is evidence of damage, not a talk to trim.
const MAX_MESSAGES: usize = 20_000;
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// One persisted dialogue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Dialogue {
    pub schema: String,
    pub session_id: String,
    pub created_at: String,
    pub updated_at: String,
    /// Completed turns. Kept for the sidebar; the truth of what happened stays in the run dirs.
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    /// The exact history the next turn starts from: no system prompt, no current request.
    #[serde(default)]
    pub messages: Vec<Message>,
}

/// A bad or vanished record is never silently treated as an empty dialogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    NotFound,
    Unreadable(String),
}

impl ReadError {
    pub fn message(&self, id: &str) -> String {
        match self {
            ReadError::NotFound => format!("dialogue {id} does not exist"),
            ReadError::Unreadable(why) => format!("dialogue {id} is unreadable: {why}"),
        }
    }
}

/// One entry of the sessions directory, including a damaged record the sidebar must still show.
#[derive(Debug, Clone)]
pub enum Entry {
    Readable(Dialogue),
    Unreadable { session_id: String, error: String },
}

/// Create the reserved directory under an already canonical `runs/` root.
///
/// The same rule as `prepare_runs_root`: the entry must be a real directory that resolves to a
/// direct child. A planted `runs/sessions -> /outside` fails server startup instead of becoming
/// the trusted store.
pub fn prepare_sessions_root(runs_root: &Path) -> Result<PathBuf, String> {
    // Callers normally pass the canonical runs root. Canonicalize here as well so a Windows
    // short-name temp path cannot make the final parent check disagree with the store path.
    let runs_root = runs_root
        .canonicalize()
        .map_err(|err| format!("{}: {err}", runs_root.display()))?;
    let root = runs_root.join(SESSIONS_DIR);
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) {
                return Err(format!(
                    "{RUNS_DIR}/{SESSIONS_DIR}/ is a symlink or reparse point; refusing to follow \
                     it as the dialogue store — remove or relocate the link yourself"
                ));
            }
            if !metadata.is_dir() {
                return Err(format!(
                    "{RUNS_DIR}/{SESSIONS_DIR}/ exists but is not a directory"
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&root).map_err(|err| format!("{}: {err}", root.display()))?;
        }
        Err(err) => return Err(format!("{}: {err}", root.display())),
    }
    let canonical = root
        .canonicalize()
        .map_err(|err| format!("{}: {err}", root.display()))?;
    if canonical.parent() != Some(runs_root.as_path())
        || canonical.file_name() != Some(std::ffi::OsStr::new(SESSIONS_DIR))
    {
        return Err(format!(
            "{RUNS_DIR}/{SESSIONS_DIR}/ does not resolve to a directory directly inside {RUNS_DIR}/; \
             refusing to use it"
        ));
    }
    Ok(canonical)
}

/// Validate a dialogue id before it becomes a path component.
///
/// The rules are the run-id rules on purpose: one safe component, no separators, no `.`/`..`, no
/// leading dot. New dialogues additionally use the `s-` prefix so a run id can never be mistaken
/// for one.
pub fn validate_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 64 {
        return Err("dialogue id must be 1..=64 bytes".to_string());
    }
    if id == "s-" {
        return Err("a dialogue id needs a timestamp after the 's-' prefix".to_string());
    }
    if id.starts_with('.') {
        return Err("dialogue id must not start with a dot".to_string());
    }
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err(
            "dialogue id may contain only ASCII letters, digits, '.', '_' and '-'".to_string(),
        );
    }
    Ok(())
}

/// A fresh id that is not a run id and does not collide with an existing dialogue.
pub fn new_id(sessions_root: &Path, timestamp: &str) -> Result<String, String> {
    for suffix in 0..100 {
        let id = if suffix == 0 {
            format!("s-{timestamp}")
        } else {
            format!("s-{timestamp}-{suffix}")
        };
        if !sessions_root.join(&id).exists() {
            return Ok(id);
        }
    }
    Err(format!(
        "cannot find a free dialogue id under {}",
        sessions_root.display()
    ))
}

fn dialogue_dir(sessions_root: &Path, id: &str) -> Result<PathBuf, ReadError> {
    validate_id(id).map_err(ReadError::Unreadable)?;
    if !id.starts_with("s-") {
        return Err(ReadError::NotFound);
    }
    let dir = sessions_root.join(id);
    let metadata = match std::fs::symlink_metadata(&dir) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Err(ReadError::NotFound),
        Err(err) => return Err(ReadError::Unreadable(err.to_string())),
    };
    if is_link_or_reparse(&metadata) {
        return Err(ReadError::Unreadable(
            "the dialogue directory is a link or reparse point".to_string(),
        ));
    }
    if !metadata.is_dir() {
        return Err(ReadError::Unreadable(
            "the dialogue path is not a directory".to_string(),
        ));
    }
    let canonical = dir
        .canonicalize()
        .map_err(|err| ReadError::Unreadable(err.to_string()))?;
    if canonical.parent() != Some(sessions_root) {
        return Err(ReadError::Unreadable(
            "the dialogue directory is outside the dialogue store".to_string(),
        ));
    }
    Ok(canonical)
}

/// Read one dialogue, validating the whole record before it is used.
pub fn read(sessions_root: &Path, id: &str) -> Result<Dialogue, ReadError> {
    let dir = dialogue_dir(sessions_root, id)?;
    let path = dir.join(SESSION_FILE);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ReadError::Unreadable(format!(
                "{} is missing",
                path.display()
            )));
        }
        Err(err) => return Err(ReadError::Unreadable(err.to_string())),
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(ReadError::Unreadable(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if metadata.len() > MAX_MESSAGE_BYTES as u64 {
        return Err(ReadError::Unreadable(
            "the record is larger than the supported history size".to_string(),
        ));
    }
    let text =
        std::fs::read_to_string(&path).map_err(|err| ReadError::Unreadable(err.to_string()))?;
    let dialogue: Dialogue = serde_json::from_str(&text)
        .map_err(|err| ReadError::Unreadable(format!("invalid JSON: {err}")))?;
    validate_record(&dialogue, id)?;
    Ok(dialogue)
}

fn validate_record(dialogue: &Dialogue, id: &str) -> Result<(), ReadError> {
    let bad = |why: &str| Err(ReadError::Unreadable(why.to_string()));
    if dialogue.schema != SCHEMA {
        return bad("unknown dialogue schema");
    }
    if dialogue.session_id != id {
        return bad("the record names a different dialogue");
    }
    validate_id(&dialogue.session_id).map_err(ReadError::Unreadable)?;
    if dialogue.messages.len() > MAX_MESSAGES {
        return bad("the record carries more messages than this build supports");
    }
    let mut total = 0usize;
    for message in &dialogue.messages {
        if message.role != "user" && message.role != "assistant" {
            return bad("the history contains a role the agent cannot resume");
        }
        total = total.saturating_add(message.content.len());
        if total > MAX_MESSAGE_BYTES {
            return bad("the history is larger than the supported size");
        }
    }
    Ok(())
}

/// Create an empty dialogue. `create_new` semantics: two requests cannot silently share an id.
pub fn create(sessions_root: &Path, id: &str, now: &str) -> Result<Dialogue, String> {
    validate_id(id)?;
    if !id.starts_with("s-") {
        return Err("new dialogue ids must start with `s-`".to_string());
    }
    let dir = sessions_root.join(id);
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => return Err(format!("dialogue {id} already exists")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("{}: {err}", dir.display())),
    }
    std::fs::create_dir(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let dialogue = Dialogue {
        schema: SCHEMA.to_string(),
        session_id: id.to_string(),
        created_at: now.to_string(),
        updated_at: now.to_string(),
        turns: 0,
        last_run_id: None,
        messages: Vec::new(),
    };
    if let Err(err) = write(sessions_root, &dialogue) {
        // The directory was just created by this call; a failed record must not leave a session
        // that can only fail to load.
        let _ = std::fs::remove_dir(&dir);
        return Err(err);
    }
    Ok(dialogue)
}

/// Atomically replace one dialogue record. Only messages and turn counters change; identity and
/// creation time stay those of the record that was read.
pub fn write(sessions_root: &Path, dialogue: &Dialogue) -> Result<(), String> {
    validate_record(dialogue, &dialogue.session_id)
        .map_err(|err| err.message(&dialogue.session_id))?;
    let dir = sessions_root.join(&dialogue.session_id);
    let metadata = std::fs::symlink_metadata(&dir)
        .map_err(|_| format!("dialogue {} does not exist", dialogue.session_id))?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(format!(
            "dialogue {} is not a real directory",
            dialogue.session_id
        ));
    }
    let canonical = dir
        .canonicalize()
        .map_err(|err| format!("{}: {err}", dir.display()))?;
    if canonical.parent() != Some(sessions_root) {
        return Err(format!(
            "dialogue {} is outside the dialogue store",
            dialogue.session_id
        ));
    }
    let value = serde_json::to_value(dialogue).map_err(|err| err.to_string())?;
    write_json(&canonical.join(SESSION_FILE), &value)
}

/// Every readable dialogue plus every damaged entry, newest first.
pub fn scan(sessions_root: &Path) -> Vec<Entry> {
    let Ok(entries) = std::fs::read_dir(sessions_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if validate_id(&id).is_err() || !id.starts_with("s-") {
            continue;
        }
        match read(sessions_root, &id) {
            Ok(dialogue) => found.push(Entry::Readable(dialogue)),
            Err(ReadError::NotFound) => continue,
            Err(ReadError::Unreadable(error)) => {
                found.push(Entry::Unreadable {
                    session_id: id,
                    error,
                });
            }
        }
    }
    found.sort_by(|a, b| {
        let key = |entry: &Entry| match entry {
            Entry::Readable(dialogue) => dialogue.updated_at.clone(),
            Entry::Unreadable { session_id, .. } => session_id.clone(),
        };
        key(b).cmp(&key(a))
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("harness2-dialogue-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        prepare_sessions_root(&root).unwrap()
    }

    #[test]
    fn a_record_round_trips_with_its_history() {
        let store = store();
        let mut dialogue = create(&store, "s-2026-11-08T10-00-00", "now").unwrap();
        dialogue.messages = vec![Message::user("first"), Message::assistant("answer")];
        dialogue.turns = 1;
        dialogue.updated_at = "later".to_string();
        write(&store, &dialogue).unwrap();
        let read_back = read(&store, &dialogue.session_id).unwrap();
        assert_eq!(read_back.messages, dialogue.messages);
        assert_eq!(read_back.turns, 1);
    }

    #[test]
    fn a_damaged_record_is_an_error_not_an_empty_talk() {
        let store = store();
        create(&store, "s-2026-11-08T10-00-00", "now").unwrap();
        std::fs::write(
            store.join("s-2026-11-08T10-00-00").join(SESSION_FILE),
            "{not json",
        )
        .unwrap();
        let error = read(&store, "s-2026-11-08T10-00-00").unwrap_err();
        assert!(matches!(error, ReadError::Unreadable(_)));
    }

    #[test]
    fn an_unknown_schema_is_not_migrated_silently() {
        let store = store();
        create(&store, "s-2026-11-08T10-00-00", "now").unwrap();
        let path = store.join("s-2026-11-08T10-00-00").join(SESSION_FILE);
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        value["schema"] = serde_json::json!("harness.dialogue.v99");
        std::fs::write(&path, serde_json::to_string(&value).unwrap()).unwrap();
        assert!(matches!(
            read(&store, "s-2026-11-08T10-00-00"),
            Err(ReadError::Unreadable(_))
        ));
    }

    #[test]
    fn a_system_message_cannot_be_persisted_as_history() {
        let store = store();
        let mut dialogue = create(&store, "s-2026-11-08T10-00-00", "now").unwrap();
        dialogue.messages = vec![Message::system("stale prompt")];
        assert!(write(&store, &dialogue).is_err());
    }

    #[test]
    fn ids_cannot_traverse() {
        for id in ["../outside", "s-a/b", ".hidden", "", "s-"] {
            assert!(validate_id(id).is_err(), "{id:?} must be rejected");
        }
        assert!(validate_id("s-2026-11-08T10-00-00").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_store_is_never_followed() {
        let store = store();
        let outside = std::env::temp_dir().join(format!(
            "harness2-dialogue-outside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join(SESSION_FILE), "{}").unwrap();
        std::os::unix::fs::symlink(&outside, store.join("s-link")).unwrap();
        assert!(matches!(
            read(&store, "s-link"),
            Err(ReadError::Unreadable(_))
        ));
        let _ = std::fs::remove_dir_all(&outside);
    }
}
