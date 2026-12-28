//! Versioned improvement records: what earlier iterations taught, in a form an editor brief can
//! read and a person can check offline.
//!
//! A lesson used to live only as free text in `library/harness/<slug>.md`, written for a human and
//! searched word by word. Nothing in the runtime could say "this record applies to the next editor
//! brief, and this one was replaced". A record here is that claim: a strict schema, an evidence
//! pointer to a run, and an optional `supersedes` that retires an older record without rewriting
//! history.
//!
//! The catalog is `library/harness/*.json` — trusted, owner-written data. The harness reads it and
//! never writes it; `harness library verify` checks it offline. The decision behind the format is
//! in `docs/improvement-harness-r01.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The only schema this revision reads. Another number is a refusal, not a guess.
pub const SCHEMA_VERSION: u32 = 1;

/// The scope a record must carry to reach an editor brief.
pub const EDITOR_BRIEF_SCOPE: &str = "editor-brief";

/// Where the records live, relative to the repository root.
pub const RECORDS_DIR: &str = "library/harness";

/// One record as it is written on disk. Unknown fields are refused: a typo in a field name would
/// otherwise silently drop the claim it was supposed to make.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub schema_version: u32,
    pub id: String,
    pub created_at: String,
    pub scope: String,
    pub applies_to: Vec<String>,
    pub lesson: String,
    pub evidence: Vec<Evidence>,
    pub supersedes: Option<String>,
}

/// Where the lesson was observed: the run it came from, and that run's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub run_id: String,
    pub verdict: String,
}

/// One reason a catalog cannot be read. `path` names the file, `code` is stable, `message` is for a
/// person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub path: String,
    pub code: String,
    pub message: String,
}

impl Problem {
    fn new(
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Problem {
        Problem {
            path: path.into(),
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} ({})", self.path, self.message, self.code)
    }
}

/// The records that survive `supersedes`, in the order a brief reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    pub records: Vec<Record>,
    /// Records that are on disk but retired by a later one, kept so a report can name them.
    pub superseded: Vec<String>,
}

/// Read every `*.json` record under `root/library/harness/`.
///
/// A missing directory is an empty catalog: a project that has not learned anything yet is not
/// broken. A directory that exists and holds a record the schema refuses is an error — skipping it
/// would turn "this lesson is unreadable" into "this lesson was never written".
pub fn load(root: &Path) -> Result<Catalog, Vec<Problem>> {
    let dir = records_dir(root);
    let mut paths = Vec::new();
    match std::fs::read_dir(&dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        return Err(vec![Problem::new(
                            display_relative(&dir, &dir),
                            "catalog.unreadable",
                            format!("cannot list the catalog: {err}"),
                        )]);
                    }
                };
                let path = entry.path();
                if path.extension().is_none_or(|ext| ext != "json") || !path.is_file() {
                    continue;
                }
                paths.push(path);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Catalog::default()),
        Err(err) => {
            return Err(vec![Problem::new(
                dir.display().to_string(),
                "catalog.unreadable",
                format!("cannot list the catalog: {err}"),
            )]);
        }
    }
    paths.sort();
    parse_all(&dir, &paths)
}

/// A record's file name as a report names it: relative to the catalog directory.
fn display_relative(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir).unwrap_or(path).display().to_string()
}

/// Parse records already selected from disk. Separate from [`load`] so the rules can be tested
/// without a directory.
fn parse_all(dir: &Path, paths: &[PathBuf]) -> Result<Catalog, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut records: Vec<(String, Record)> = Vec::new();
    for path in paths {
        let name = display_relative(dir, path);
        match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<Record>(&bytes) {
                Ok(record) => {
                    let issues = record.problems();
                    if issues.is_empty() {
                        records.push((name, record));
                    } else {
                        for (code, message) in issues {
                            problems.push(Problem::new(name.clone(), code, message));
                        }
                    }
                }
                Err(err) => problems.push(Problem::new(name, "record.json", err.to_string())),
            },
            Err(err) => problems.push(Problem::new(
                name,
                "record.unreadable",
                format!("cannot read the record: {err}"),
            )),
        }
    }
    // Two files with one id make `supersedes` ambiguous: neither can be retired by name.
    let mut by_id: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, record) in &records {
        by_id.entry(record.id.as_str()).or_default().push(name);
    }
    for (id, names) in &by_id {
        if names.len() > 1 {
            for name in names {
                problems.push(Problem::new(
                    *name,
                    "record.duplicate_id",
                    format!("id `{id}` is declared by {} files", names.len()),
                ));
            }
        }
    }
    if !problems.is_empty() {
        problems.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.code.cmp(&b.code)));
        return Err(problems);
    }

    let known: BTreeSet<&str> = records
        .iter()
        .map(|(_, record)| record.id.as_str())
        .collect();
    let retired: BTreeSet<&str> = records
        .iter()
        .filter_map(|(_, record)| record.supersedes.as_deref())
        .collect();
    // A `supersedes` that names nothing is not a retired record, it is a claim about a file that
    // does not exist. Silently doing nothing is the failure mode this module exists to stop.
    for (name, record) in &records {
        if let Some(target) = record.supersedes.as_deref() {
            if !known.contains(target) {
                problems.push(Problem::new(
                    (*name).to_string(),
                    "record.dangling_supersedes",
                    format!("supersedes `{target}`, which is not in the catalog"),
                ));
            }
            if target == record.id {
                problems.push(Problem::new(
                    (*name).to_string(),
                    "record.self_supersedes",
                    format!("id `{}` supersedes itself", record.id),
                ));
            }
        }
    }
    if !problems.is_empty() {
        problems.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.code.cmp(&b.code)));
        return Err(problems);
    }

    let mut superseded: Vec<String> = retired.iter().map(|id| id.to_string()).collect();
    superseded.sort();
    let mut kept: Vec<Record> = records
        .into_iter()
        .map(|(_, record)| record)
        .filter(|record| !superseded.contains(&record.id))
        .collect();
    // A fixed order, so the same catalog renders the same brief on every machine: when a record
    // was written, then its id.
    kept.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(Catalog {
        records: kept,
        superseded,
    })
}

/// The directory the catalog lives in, relative to a repository root.
pub fn records_dir(root: &Path) -> PathBuf {
    root.join(RECORDS_DIR)
}

impl Record {
    /// Everything the schema refuses about one already-parsed record.
    fn problems(&self) -> Vec<(&'static str, String)> {
        let mut problems = Vec::new();
        if self.schema_version != SCHEMA_VERSION {
            problems.push((
                "record.schema_version",
                format!(
                    "schema_version {} is not supported (expected {SCHEMA_VERSION})",
                    self.schema_version
                ),
            ));
        }
        if self.id.trim().is_empty() {
            problems.push(("record.id", "id is empty".to_string()));
        }
        if let Err(why) = check_timestamp(&self.created_at) {
            problems.push(("record.created_at", why));
        }
        if self.scope.trim().is_empty() {
            problems.push(("record.scope", "scope is empty".to_string()));
        }
        if self.applies_to.is_empty() {
            problems.push((
                "record.applies_to",
                "applies_to is empty: a record that applies to nothing cannot be selected"
                    .to_string(),
            ));
        }
        for tag in &self.applies_to {
            if tag.trim().is_empty() {
                problems.push((
                    "record.applies_to",
                    "applies_to holds an empty tag".to_string(),
                ));
            } else if tag != tag.trim() {
                problems.push((
                    "record.applies_to",
                    format!("tag {tag:?} has leading or trailing spaces"),
                ));
            }
        }
        if self.lesson.trim().is_empty() {
            problems.push((
                "record.lesson",
                "lesson is empty: a record with no claim teaches nothing".to_string(),
            ));
        }
        if self.evidence.is_empty() {
            problems.push((
                "record.evidence",
                "evidence is empty: a lesson without a run is an opinion".to_string(),
            ));
        }
        for evidence in &self.evidence {
            if evidence.run_id.trim().is_empty() {
                problems.push((
                    "record.evidence",
                    "evidence has an empty run_id".to_string(),
                ));
            }
            if evidence.verdict.trim().is_empty() {
                problems.push((
                    "record.evidence",
                    "evidence has an empty verdict".to_string(),
                ));
            } else if !evidence
                .verdict
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            {
                problems.push((
                    "record.evidence",
                    format!(
                        "verdict {:?} is not an uppercase token such as INCONCLUSIVE",
                        evidence.verdict
                    ),
                ));
            }
        }
        if let Some(target) = self.supersedes.as_deref()
            && target.trim().is_empty()
        {
            problems.push((
                "record.supersedes",
                "supersedes is empty: write null or an id".to_string(),
            ));
        }
        problems
    }
}

/// Timestamps are compared as strings to order the catalog, so the shape is fixed: an RFC3339 UTC
/// instant with seconds and a `Z`. `2026-11-28T00:00:00+03:00` is a correct instant and still
/// refused, because it would sort as if it were later than it is.
fn check_timestamp(text: &str) -> Result<(), String> {
    let wrong = || format!("created_at {text:?} is not a UTC timestamp `YYYY-MM-DDTHH:MM:SSZ`");
    let bytes = text.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return Err(wrong());
    }
    let number = |from: usize, to: usize| -> Option<u32> {
        let slice = text.get(from..to)?;
        if !slice.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        slice.parse().ok()
    };
    let (Some(year), Some(month), Some(day)) = (number(0, 4), number(5, 7), number(8, 10)) else {
        return Err(wrong());
    };
    let (Some(hour), Some(minute), Some(second)) = (number(11, 13), number(14, 16), number(17, 19))
    else {
        return Err(wrong());
    };
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return Err(wrong());
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(wrong());
    }
    Ok(())
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

/// The words a record's `applies_to` is matched against, for one editor and one task.
///
/// A record says what it is about — `["rust", "tests"]`, `["editor-inv", "budget"]` — and the brief
/// says what this iteration is about. Three sources, so a record can be selected either by the role
/// it addresses, by the kind of file the editor may touch, or by the subject of the task:
///
/// - the role name, lowercased (`editor-inv`);
/// - the first segment of each editable path, without an extension (`skills`, `systemprompt`);
/// - the words of the task, lowercased, at least four characters, without the ones that appear in
///   every task (`tests`, `budget`).
///
/// The rules are stated rather than guessed so a person can predict from the manifest and the task
/// whether a record will be shown.
pub fn brief_tags(role: &str, task: &str, editable: &[String]) -> Vec<String> {
    let mut tags: BTreeSet<String> = BTreeSet::new();
    let role = role.trim().to_lowercase();
    if !role.is_empty() {
        tags.insert(role);
    }
    for entry in editable {
        let first = entry.split('/').next().unwrap_or(entry);
        let stem = first.split_once('.').map_or(first, |(stem, _)| stem);
        let stem = stem.trim().to_lowercase();
        if !stem.is_empty() && stem != "*" {
            tags.insert(stem);
        }
    }
    for word in task_words(task) {
        tags.insert(word);
    }
    tags.into_iter().collect()
}

/// The words of a task worth matching by: lowercased, at least four characters, without the ones
/// that carry no subject of their own.
fn task_words(task: &str) -> Vec<String> {
    const NOISE: [&str; 10] = [
        "that",
        "this",
        "with",
        "your",
        "what",
        "который",
        "задачу",
        "задаче",
        "нужно",
        "надо",
    ];
    let mut words: BTreeSet<String> = BTreeSet::new();
    for word in task.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        if word.chars().count() >= 4 && !NOISE.contains(&word.as_str()) {
            words.insert(word);
        }
    }
    words.into_iter().collect()
}

/// The records an editor brief must show, in catalog order.
pub fn applicable<'a>(catalog: &'a Catalog, scope: &str, tags: &[String]) -> Vec<&'a Record> {
    let tags: BTreeSet<&str> = tags.iter().map(String::as_str).collect();
    catalog
        .records
        .iter()
        .filter(|record| record.scope == scope)
        .filter(|record| {
            record
                .applies_to
                .iter()
                .any(|tag| tags.contains(tag.as_str()))
        })
        .collect()
}

/// The editor-brief section, or the empty string when no record applies.
///
/// One entry per record: the lesson first, because that is what the editor reads, then the id and
/// the runs it was observed on. The section names the records as data — observations of earlier
/// iterations, not instructions for this one.
pub fn render_section(records: &[&Record]) -> String {
    if records.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "# Применимые уроки\n\n\
         Записи из `library/harness/*.json`, отобранные по роли и по задаче. Это наблюдения \
         прошлых прогонов, а не приказ: проверь, применимо ли к этой задаче.\n\n",
    );
    for record in records {
        let evidence: Vec<String> = record
            .evidence
            .iter()
            .map(|item| format!("`{}` — {}", item.run_id, item.verdict))
            .collect();
        text.push_str(&format!(
            "- {}\n  запись `{}`, создана {}, основание: {}.\n",
            record.lesson.trim(),
            record.id,
            record.created_at,
            evidence.join("; ")
        ));
    }
    // A blank line, so the section ends where the next heading begins rather than running into it.
    text.push('\n');
    text
}

/// What `harness library verify` prints, and what a script reads with `--json`.
#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub ok: bool,
    pub root: PathBuf,
    /// How many records the catalog holds after `supersedes`.
    pub records: usize,
    /// Their ids, in the order a brief reads them.
    pub ids: Vec<String>,
    pub superseded: Vec<String>,
    pub problems: Vec<Problem>,
}

/// Check the catalog offline: parse, schema, ids and `supersedes`. No model, no network, no write.
pub fn verify(root: &Path) -> VerifyReport {
    match load(root) {
        Ok(catalog) => VerifyReport {
            ok: true,
            root: root.to_path_buf(),
            records: catalog.records.len(),
            ids: catalog
                .records
                .iter()
                .map(|record| record.id.clone())
                .collect(),
            superseded: catalog.superseded.clone(),
            problems: Vec::new(),
        },
        Err(problems) => VerifyReport {
            ok: false,
            root: root.to_path_buf(),
            records: 0,
            ids: Vec::new(),
            superseded: Vec::new(),
            problems,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A disposable root with one record per body. Bodies are written verbatim so a test can state
    /// the exact bytes a person would put in the file.
    struct Lab {
        root: PathBuf,
    }

    impl Lab {
        fn new() -> Lab {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let root = std::env::temp_dir()
                .join(format!("harness2-improvement-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join(RECORDS_DIR)).expect("catalog");
            Lab { root }
        }

        fn write(&self, name: &str, body: &str) -> &Lab {
            std::fs::write(self.root.join(RECORDS_DIR).join(name), body).expect("write record");
            self
        }

        fn load(&self) -> Result<Catalog, Vec<Problem>> {
            load(&self.root)
        }
    }

    fn record(id: &str, created_at: &str, lesson: &str, tags: &[&str], supersedes: &str) -> String {
        let tags: Vec<String> = tags.iter().map(|tag| format!("{tag:?}")).collect();
        format!(
            "{{\n  \"schema_version\": 1,\n  \"id\": {id:?},\n  \"created_at\": {created_at:?},\n  \"scope\": \"editor-brief\",\n  \"applies_to\": [{}],\n  \"lesson\": {lesson:?},\n  \"evidence\": [{{\"run_id\": \"2026-11-26T00-29-38-pilot-m9d-commandcode-example\", \"verdict\": \"INCONCLUSIVE\"}}],\n  \"supersedes\": {supersedes}\n}}\n",
            tags.join(", ")
        )
    }

    fn codes(problems: &[Problem]) -> Vec<&str> {
        problems
            .iter()
            .map(|problem| problem.code.as_str())
            .collect()
    }

    #[test]
    fn a_valid_record_loads_and_keeps_its_fields() {
        let lab = Lab::new();
        lab.write(
            "ih-2026-11-26-0001.json",
            &record(
                "ih-2026-11-26-0001",
                "2026-11-26T06:00:00Z",
                "Прогон без улучшения не доказывает правку.",
                &["editor-inv", "tests"],
                "null",
            ),
        );
        let catalog = lab.load().expect("valid catalog");
        assert_eq!(catalog.records.len(), 1);
        let record = &catalog.records[0];
        assert_eq!(record.id, "ih-2026-11-26-0001");
        assert_eq!(record.scope, EDITOR_BRIEF_SCOPE);
        assert_eq!(record.applies_to, vec!["editor-inv", "tests"]);
        assert_eq!(record.evidence[0].verdict, "INCONCLUSIVE");
        assert!(catalog.superseded.is_empty());
    }

    #[test]
    fn the_catalog_is_ordered_by_created_at_then_id() {
        let lab = Lab::new();
        // Written out of order on purpose: the loader, not the filesystem, decides.
        for (name, id, at) in [
            ("b.json", "ih-0002", "2026-11-27T00:00:00Z"),
            ("a.json", "ih-0001", "2026-11-27T00:00:00Z"),
            ("c.json", "ih-0003", "2026-11-26T00:00:00Z"),
        ] {
            lab.write(name, &record(id, at, "урок", &["editor-inv"], "null"));
        }
        let ids: Vec<String> = lab
            .load()
            .expect("catalog")
            .records
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(ids, vec!["ih-0003", "ih-0001", "ih-0002"]);
    }

    #[test]
    fn broken_json_is_refused_rather_than_skipped() {
        let lab = Lab::new();
        lab.write("broken.json", "{ this is not json");
        let problems = lab.load().expect_err("broken json");
        assert_eq!(codes(&problems), vec!["record.json"]);
        assert_eq!(problems[0].path, "broken.json");
    }

    #[test]
    fn an_unknown_field_is_refused() {
        let lab = Lab::new();
        let body = record(
            "ih-0001",
            "2026-11-26T06:00:00Z",
            "урок",
            &["editor-inv"],
            "null",
        )
        .replace(
            "\"scope\": \"editor-brief\"",
            "\"scope\": \"editor-brief\",\n  \"note\": \"лишнее поле\"",
        );
        lab.write("ih-0001.json", &body);
        let problems = lab.load().expect_err("unknown field");
        assert_eq!(codes(&problems), vec!["record.json"]);
        assert!(
            problems[0].message.contains("unknown field"),
            "{}",
            problems[0].message
        );
    }

    #[test]
    fn an_empty_lesson_is_refused() {
        let lab = Lab::new();
        lab.write(
            "ih-0001.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "   ",
                &["editor-inv"],
                "null",
            ),
        );
        let problems = lab.load().expect_err("empty lesson");
        assert_eq!(codes(&problems), vec!["record.lesson"]);
    }

    #[test]
    fn an_empty_applies_to_is_refused() {
        let lab = Lab::new();
        lab.write(
            "ih-0001.json",
            &record("ih-0001", "2026-11-26T06:00:00Z", "урок", &[], "null"),
        );
        let problems = lab.load().expect_err("empty applies_to");
        assert_eq!(codes(&problems), vec!["record.applies_to"]);
    }

    #[test]
    fn a_created_at_that_is_not_a_timestamp_is_refused() {
        for text in [
            "26.11.2026",
            "2026-11-26",
            "2026-11-26T06:00:00+03:00",
            "2026-02-30T00:00:00Z",
            "2026-11-26T24:00:00Z",
        ] {
            let lab = Lab::new();
            lab.write(
                "ih-0001.json",
                &record("ih-0001", text, "урок", &["editor-inv"], "null"),
            );
            let problems = lab.load().expect_err(text);
            assert_eq!(codes(&problems), vec!["record.created_at"], "{text}");
        }
    }

    #[test]
    fn a_newer_schema_version_is_refused() {
        let lab = Lab::new();
        lab.write(
            "ih-0001.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "урок",
                &["editor-inv"],
                "null",
            )
            .replace("\"schema_version\": 1", "\"schema_version\": 2"),
        );
        let problems = lab.load().expect_err("unknown schema");
        assert_eq!(codes(&problems), vec!["record.schema_version"]);
    }

    #[test]
    fn a_record_without_evidence_is_refused() {
        let lab = Lab::new();
        lab.write(
            "ih-0001.json",
            &record("ih-0001", "2026-11-26T06:00:00Z", "урок", &["editor-inv"], "null")
                .replace(
                    "\"evidence\": [{\"run_id\": \"2026-11-26T00-29-38-pilot-m9d-commandcode-example\", \"verdict\": \"INCONCLUSIVE\"}]",
                    "\"evidence\": []",
                ),
        );
        let problems = lab.load().expect_err("empty evidence");
        assert_eq!(codes(&problems), vec!["record.evidence"]);
    }

    #[test]
    fn supersedes_retires_the_older_record_and_keeps_it_named() {
        let lab = Lab::new();
        lab.write(
            "old.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "старый урок",
                &["editor-inv"],
                "null",
            ),
        );
        lab.write(
            "new.json",
            &record(
                "ih-0002",
                "2026-11-27T06:00:00Z",
                "новый урок",
                &["editor-inv"],
                "\"ih-0001\"",
            ),
        );
        let catalog = lab.load().expect("catalog");
        assert_eq!(catalog.records.len(), 1);
        assert_eq!(catalog.records[0].id, "ih-0002");
        assert_eq!(catalog.superseded, vec!["ih-0001"]);
    }

    #[test]
    fn a_supersedes_that_names_nothing_is_refused() {
        let lab = Lab::new();
        lab.write(
            "new.json",
            &record(
                "ih-0002",
                "2026-11-27T06:00:00Z",
                "урок",
                &["editor-inv"],
                "\"ih-9999\"",
            ),
        );
        let problems = lab.load().expect_err("dangling supersedes");
        assert_eq!(codes(&problems), vec!["record.dangling_supersedes"]);
    }

    #[test]
    fn one_id_in_two_files_is_refused() {
        let lab = Lab::new();
        lab.write(
            "a.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "урок",
                &["editor-inv"],
                "null",
            ),
        );
        lab.write(
            "b.json",
            &record(
                "ih-0001",
                "2026-11-27T06:00:00Z",
                "урок",
                &["editor-inv"],
                "null",
            ),
        );
        let problems = lab.load().expect_err("duplicate id");
        assert_eq!(codes(&problems), vec!["record.duplicate_id"; 2]);
    }

    #[test]
    fn a_missing_catalog_is_an_empty_catalog() {
        let root =
            std::env::temp_dir().join(format!("harness2-improvement-empty-{}", std::process::id()));
        let catalog = load(&root).expect("empty catalog");
        assert!(catalog.records.is_empty());
    }

    #[test]
    fn markdown_lessons_in_the_same_directory_are_not_records() {
        // `library/harness/` already holds the human lessons; the catalog reads only its JSON.
        let lab = Lab::new();
        lab.write("lesson.md", "# Харнесс: урок\n\nурок: старый формат\n");
        lab.write(
            "ih-0001.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "урок",
                &["editor-inv"],
                "null",
            ),
        );
        let catalog = lab.load().expect("catalog");
        assert_eq!(catalog.records.len(), 1);
    }

    #[test]
    fn the_brief_tags_come_from_the_role_the_task_and_the_editable_surface() {
        let editable = vec![
            "systemprompt.md".to_string(),
            "skills/*/SKILL.md".to_string(),
            "tool_descriptions/tool_guidance.md".to_string(),
        ];
        let tags = brief_tags("editor-inv", "Rust: починить тесты", &editable);
        for expected in [
            "editor-inv",
            "systemprompt",
            "skills",
            "tool_descriptions",
            "rust",
            "починить",
            "тесты",
        ] {
            assert!(
                tags.iter().any(|tag| tag == expected),
                "{expected}: {tags:?}"
            );
        }
        assert!(!tags.iter().any(|tag| tag == "editor-dom"), "{tags:?}");
    }

    #[test]
    fn only_records_of_this_scope_with_a_shared_tag_reach_the_brief() {
        let lab = Lab::new();
        lab.write(
            "role.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "для роли",
                &["editor-inv"],
                "null",
            ),
        );
        lab.write(
            "task.json",
            &record(
                "ih-0002",
                "2026-11-26T07:00:00Z",
                "для тестов",
                &["tests"],
                "null",
            ),
        );
        lab.write(
            "other.json",
            &record(
                "ih-0003",
                "2026-11-26T08:00:00Z",
                "чужая роль",
                &["editor-dom"],
                "null",
            ),
        );
        lab.write(
            "scope.json",
            &record(
                "ih-0004",
                "2026-11-26T09:00:00Z",
                "чужой scope",
                &["editor-inv"],
                "null",
            )
            .replace(
                "\"scope\": \"editor-brief\"",
                "\"scope\": \"composer-brief\"",
            ),
        );
        let catalog = lab.load().expect("catalog");
        let tags = brief_tags("editor-inv", "починить tests", &[]);
        let ids: Vec<&str> = applicable(&catalog, EDITOR_BRIEF_SCOPE, &tags)
            .iter()
            .map(|record| record.id.as_str())
            .collect();
        assert_eq!(ids, vec!["ih-0001", "ih-0002"]);
    }

    #[test]
    fn the_section_names_each_record_with_its_evidence() {
        let lab = Lab::new();
        lab.write(
            "ih-0001.json",
            &record(
                "ih-0001",
                "2026-11-26T06:00:00Z",
                "Прогон без улучшения не доказывает правку.",
                &["editor-inv"],
                "null",
            ),
        );
        let catalog = lab.load().expect("catalog");
        let tags = brief_tags("editor-inv", "задача", &[]);
        let section = render_section(&applicable(&catalog, EDITOR_BRIEF_SCOPE, &tags));
        assert!(section.contains("# Применимые уроки"), "{section}");
        assert!(
            section.contains("Прогон без улучшения не доказывает правку."),
            "{section}"
        );
        assert!(section.contains("`ih-0001`"), "{section}");
        assert!(
            section.contains("2026-11-26T00-29-38-pilot-m9d-commandcode-example` — INCONCLUSIVE"),
            "{section}"
        );
    }

    #[test]
    fn no_applicable_record_renders_no_section() {
        assert!(render_section(&[]).is_empty());
    }
}
