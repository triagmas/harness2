//! Subagents: a role is a file, a run is a separate context, and only the report comes back.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use crate::agent::Step;
use crate::assemble::{parse_frontmatter, strip_frontmatter};
use crate::permissions::{Verdict, describe};
use crate::tools::ToolContext;
use crate::tree::Tree;

/// Schema of one structured subagent record. The markdown transcript and the deliverable stay:
/// this file is what the API reads.
pub const SUBAGENT_SCHEMA: &str = "harness.subagent.v1";
/// Schema of the list answer.
pub const SUBAGENTS_SCHEMA: &str = "harness.subagents.v1";
/// How many invocations the list answer carries.
pub const MAX_RECORDS: usize = 200;
/// How much of one step output is stored.
const MAX_STEP_OUTPUT_CHARS: usize = 4_000;
/// How many steps one record keeps.
const MAX_STEPS: usize = 100;
/// How much of the report is stored.
const MAX_REPORT_CHARS: usize = 32_000;
/// A record file larger than this is not read.
const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;

static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// A role as written in the harness: frontmatter says what it may use, the body says who it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    pub description: String,
    /// Tool names this role may use; empty means "no tools at all".
    pub tools: Vec<String>,
    pub body: String,
}

impl Role {
    pub fn allows(&self, tool: &str) -> bool {
        self.tools.iter().any(|allowed| allowed == tool)
    }
}

/// Read `sub_agents/<name>/AGENT.md` from the tree.
pub fn load(tree: &Tree, sub_agents_dir: &str, name: &str) -> Result<Role, String> {
    let path = format!("{sub_agents_dir}/{name}/AGENT.md");
    let text = tree
        .get(&path)
        .ok_or_else(|| format!("no such subagent role: {path}"))?;
    let front = parse_frontmatter(text)
        .ok_or_else(|| format!("{path}: frontmatter is missing or unreadable"))?;
    let tools = front
        .get("tools")
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|tool| !tool.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(Role {
        name: name.to_string(),
        description: front.get("description").cloned().unwrap_or_default(),
        tools,
        body: strip_frontmatter(text),
    })
}

/// Append the subagent's own trajectory to `runs/<id>/subagents/<name>.md`. The main session only
/// ever sees the report; this is where the rest of it lives.
pub fn record(
    context: &ToolContext,
    role: &Role,
    task: &str,
    steps: &[Step],
    answer: &str,
) -> Result<Option<String>, String> {
    let Some(evidence) = &context.evidence_dir else {
        return Ok(None);
    };
    let secrets = &context.evidence.secrets;
    let task = crate::changes::redact(task, secrets);
    let answer = crate::changes::redact(answer, secrets);
    let Some(dir) = safe_run_subdir(evidence, "subagents", true)? else {
        return Ok(None);
    };
    let path = dir.join(format!("{}.md", role.name));
    let label = format!("subagents/{}.md", role.name);
    check_record_path(&path, &label)?;

    let mut text = match std::fs::read_to_string(&path) {
        Ok(existing) => existing,
        Err(_) => format!("# Субагент {}\n\n{}\n", role.name, role.description),
    };
    text.push_str(&format!("\n## Задача\n\n{task}\n"));
    if steps.is_empty() {
        text.push_str("\n## Шаги\n\n(без инструментов)\n");
    } else {
        text.push_str("\n## Шаги\n");
        for step in steps {
            let mark = if step.ran {
                "выполнено"
            } else {
                "не выполнено"
            };
            text.push_str(&format!(
                "\n### {}\n\nРешение прав: {}; {mark}\n",
                step.summary,
                describe(step.verdict)
            ));
            let output = crate::changes::redact(&step.output, secrets);
            if !output.is_empty() {
                text.push_str(&format!("\n```\n{output}\n```\n"));
            }
        }
    }
    text.push_str(&format!("\n## Отчёт\n\n{answer}\n"));
    crate::changes::write_atomic(&path, text.as_bytes())
        .map_err(|err| format!("{label}: {err}"))?;
    deliver(context, role, &task, &answer)
}

/// The report on its own, in `deliverables/`: the transcript says how the work went, this is the
/// thing a human takes away. A second run of the same role does not overwrite the first.
fn deliver(
    context: &ToolContext,
    role: &Role,
    task: &str,
    answer: &str,
) -> Result<Option<String>, String> {
    let Some(evidence) = &context.evidence_dir else {
        return Ok(None);
    };
    let Some(dir) = safe_run_subdir(evidence, "deliverables", true)? else {
        return Ok(None);
    };
    let mut path = dir.join(format!("{}.md", role.name));
    let mut attempt = 2;
    loop {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if crate::runs::is_link_or_reparse(&meta) => {
                return Err(format!(
                    "deliverables/{}: это ссылка (symlink или junction), запись запрещена",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
            Ok(_) => {
                if attempt > 10_000 {
                    return Err(format!(
                        "deliverables/: не удалось подобрать свободное имя для {}",
                        role.name
                    ));
                }
                path = dir.join(format!("{}-{attempt}.md", role.name));
                attempt += 1;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => return Err(format!("deliverables/: {err}")),
        }
    }
    let text = format!(
        "# {}\n\n{}\n\n## Задача\n\n{}\n\n## Отчёт\n\n{}\n",
        role.name, role.description, task, answer
    );
    crate::changes::write_atomic(&path, text.as_bytes()).map_err(|err| {
        format!(
            "deliverables/{}: {err}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })?;
    Ok(Some(format!(
        "deliverables/{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    )))
}

/// One live subagent invocation. The running file exists while the nested run works, so a crash
/// leaves an honest `running` record rather than a silence.
#[derive(Debug)]
pub struct Invocation {
    /// The run this invocation belongs to. Every write derives the record path again from it and
    /// revalidates `subagents/`, because a nested run can outlive a directory swap.
    run_dir: Option<PathBuf>,
    run_id: String,
    id: String,
    role: String,
    transcript: String,
    description: String,
    task: String,
    started_at: String,
    started: Instant,
    depth: usize,
    tools: Vec<String>,
    model: String,
}

/// Start a structured record for one `task` call. `Ok` with no path means this run has no evidence
/// directory; the markdown record is a no-op in exactly the same case.
pub fn begin(
    context: &ToolContext,
    role: &Role,
    task: &str,
    depth: usize,
    model: &str,
) -> Result<Invocation, String> {
    start(
        context,
        &role.name,
        &role.description,
        task,
        depth,
        model,
        role.tools.clone(),
    )
}

/// A `task` call that failed before a nested run existed (unknown role, too deep, missing task).
/// It is still a real invocation the UI must be able to show, with the error that stopped it.
pub fn record_failure(
    context: &ToolContext,
    role_name: &str,
    task: &str,
    depth: usize,
    model: &str,
    error: &str,
) -> Result<(), String> {
    let invocation = start(context, role_name, "", task, depth, model, Vec::new())?;
    invocation.finish(
        "failed",
        &[],
        None,
        Some(error.to_string()),
        None,
        &context.evidence.secrets,
    )
}

fn start(
    context: &ToolContext,
    role: &str,
    description: &str,
    task: &str,
    depth: usize,
    model: &str,
    tools: Vec<String>,
) -> Result<Invocation, String> {
    let Some(run_dir) = &context.evidence_dir else {
        return Ok(Invocation {
            run_dir: None,
            run_id: String::new(),
            id: String::new(),
            role: role.to_string(),
            transcript: String::new(),
            description: description.to_string(),
            task: task.to_string(),
            started_at: crate::server::iso_now(),
            started: Instant::now(),
            depth,
            tools,
            model: model.to_string(),
        });
    };
    let Some(_dir) = safe_run_subdir(run_dir, "subagents", true)? else {
        return Ok(Invocation {
            run_dir: None,
            run_id: String::new(),
            id: String::new(),
            role: role.to_string(),
            transcript: String::new(),
            description: description.to_string(),
            task: task.to_string(),
            started_at: crate::server::iso_now(),
            started: Instant::now(),
            depth,
            tools,
            model: model.to_string(),
        });
    };
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis())
        .unwrap_or(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let safe_role = safe_name(role);
    let id = format!("{millis:013}-{sequence:03}-{safe_role}");
    let started_at = crate::server::iso_now();
    let run_id = run_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let invocation = Invocation {
        run_dir: Some(run_dir.clone()),
        run_id,
        id,
        role: safe_role.clone(),
        transcript: format!("subagents/{safe_role}.md"),
        description: description.to_string(),
        task: task.to_string(),
        started_at,
        started: Instant::now(),
        depth,
        tools,
        model: model.to_string(),
    };
    let record = json!({
        "schema": SUBAGENT_SCHEMA,
        "id": invocation.id,
        "run_id": invocation.run_id,
        "role": invocation.role,
        "description": invocation.description,
        "task": crate::changes::redact(&invocation.task, &context.evidence.secrets),
        "status": "running",
        "started_at": invocation.started_at,
        "finished_at": null,
        "duration_ms": null,
        "depth": invocation.depth,
        "tools": invocation.tools,
        "model": invocation.model,
        "steps": [],
        "step_count": 0,
        "report": null,
        "report_truncated": false,
        "error": null,
        "deliverable": null,
        "transcript": invocation.transcript,
    });
    write_record_in(run_dir, &invocation.id, &record)?;
    Ok(invocation)
}

impl Invocation {
    /// Finalise the record. `status` is `completed`, `failed`, `cancelled` or `incomplete`.
    pub fn finish(
        self,
        status: &str,
        steps: &[Step],
        report: Option<&str>,
        error: Option<String>,
        deliverable: Option<String>,
        secrets: &[String],
    ) -> Result<(), String> {
        // `finish` runs long after `begin` — a nested run can take minutes — so the stored path is
        // never trusted on its own. Revalidate the directory and the exact record path before this
        // write, and fail closed when either was substituted in the meantime.
        let Some(run_dir) = &self.run_dir else {
            return Ok(());
        };
        let (report, report_truncated) = match report {
            Some(text) => {
                let text = crate::changes::redact(text, secrets);
                if text.chars().count() > MAX_REPORT_CHARS {
                    (
                        Some(text.chars().take(MAX_REPORT_CHARS).collect::<String>()),
                        true,
                    )
                } else {
                    (Some(text), false)
                }
            }
            None => (None, false),
        };
        let step_count = steps.len();
        let steps: Vec<Value> = steps
            .iter()
            .take(MAX_STEPS)
            .map(|step| step_value(step, secrets))
            .collect();
        let record = json!({
            "schema": SUBAGENT_SCHEMA,
            "id": self.id,
            "run_id": self.run_id,
            "role": self.role,
            "description": self.description,
            "task": crate::changes::redact(&self.task, secrets),
            "status": status,
            "started_at": self.started_at,
            "finished_at": crate::server::iso_now(),
            "duration_ms": self.started.elapsed().as_millis() as u64,
            "depth": self.depth,
            "tools": self.tools,
            "model": self.model,
            "steps": steps,
            "step_count": step_count,
            "steps_truncated": step_count > MAX_STEPS,
            "report": report,
            "report_truncated": report_truncated,
            "error": error.map(|error| crate::changes::redact(&error, secrets)),
            "deliverable": deliverable,
            "transcript": self.transcript,
        });
        write_record_in(run_dir, &self.id, &record)
    }
}

fn step_value(step: &Step, secrets: &[String]) -> Value {
    let tool = step
        .summary
        .split_whitespace()
        .next()
        .unwrap_or("tool")
        .to_string();
    let output = crate::changes::redact(&step.output, secrets);
    let (output, truncated) = if output.chars().count() > MAX_STEP_OUTPUT_CHARS {
        (
            output
                .chars()
                .take(MAX_STEP_OUTPUT_CHARS)
                .collect::<String>(),
            true,
        )
    } else {
        (output, false)
    };
    json!({
        "summary": crate::changes::redact(&step.summary, secrets),
        "tool": tool,
        "verdict": verdict_label(step.verdict),
        "ran": step.ran,
        "output": output,
        "output_truncated": truncated,
        "arguments": crate::changes::redact_value(&step.arguments, secrets),
    })
}

fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Allow => "allow",
        Verdict::Deny => "deny",
        Verdict::Ask => "ask",
    }
}

fn write_record(path: &Path, record: &Value) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(record).map_err(|err| format!("{}: {err}", path.display()))?;
    crate::changes::write_atomic(path, text.as_bytes())
        .map_err(|err| format!("{}: {err}", path.display()))
}

/// Re-resolve the run's `subagents/` directory and the exact record path, then publish atomically.
/// Used by both `start` and `finish`: the second runs after an arbitrarily long nested run, so a
/// path stored at `begin` must never be written to again without this guard. A substituted
/// directory or file is an explicit refusal, never a write into the substituted target.
///
/// Residual risk: std has no `openat`, so an attacker who swaps the directory or plants a link
/// between this guard and the I/O below can still race it. The guarantee is about a directory or
/// file already substituted at write time, not an active local racer; see `docs/webui-d4/threat-model.md`.
fn write_record_in(run_dir: &Path, id: &str, record: &Value) -> Result<(), String> {
    let label = format!("subagents/{id}.json");
    let Some(dir) = safe_run_subdir(run_dir, "subagents", true)? else {
        return Err(format!("{label}: каталог субагентов недоступен"));
    };
    let path = dir.join(format!("{id}.json"));
    check_record_path(&path, &label)?;
    write_record(&path, record)
}

fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "role".to_string()
    } else {
        cleaned
    }
}

/// Resolve `run_dir/<name>` without allowing a substituted directory to redirect this run's
/// evidence. The entry must be a real directory — never a symlink, Windows junction or other reparse
/// point — and its canonical path must be a direct child of the canonical run directory. A missing
/// entry is `Ok(None)` unless `create`; then it is created and checked again. Fails closed with a
/// diagnosis, because a wrong answer here lets a subagent read or write outside its run.
///
/// Residual risk: std has no `openat`, so a local attacker who can swap the directory between this
/// check and the later file operation could still win the race. The containment is checked once
/// more before each write, and the guarantee is about a substituted directory, not an active local
/// attacker.
fn safe_run_subdir(run_dir: &Path, name: &str, create: bool) -> Result<Option<PathBuf>, String> {
    let run_meta = std::fs::symlink_metadata(run_dir)
        .map_err(|err| format!("{}: {err}", run_dir.display()))?;
    if crate::runs::is_link_or_reparse(&run_meta) || !run_meta.is_dir() {
        return Err(format!(
            "{}: каталог прогона является ссылкой или не каталогом — свидетельства недоступны",
            run_dir.display()
        ));
    }
    let real_run =
        std::fs::canonicalize(run_dir).map_err(|err| format!("{}: {err}", run_dir.display()))?;
    let dir = run_dir.join(name);
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(format!("{name}/: {err}")),
            }
        }
        Err(err) => return Err(format!("{name}/: {err}")),
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(|err| format!("{name}/: {err}"))?;
    if crate::runs::is_link_or_reparse(&meta) {
        return Err(format!(
            "{name}/: это ссылка (symlink или junction), а не настоящий каталог — доступ за пределы прогона запрещён"
        ));
    }
    if !meta.is_dir() {
        return Err(format!("{name}/: это не каталог"));
    }
    let real = std::fs::canonicalize(&dir).map_err(|err| format!("{name}/: {err}"))?;
    if real.parent() != Some(real_run.as_path()) {
        return Err(format!(
            "{name}/: реальный путь {} ведёт за пределы прогона {}",
            real.display(),
            real_run.display()
        ));
    }
    Ok(Some(dir))
}

/// Refuse to read or overwrite a record path that is a link or not a regular file. Absent is fine:
/// the writer creates it with a temp file and a rename, which does not follow the final component.
fn check_record_path(path: &Path, label: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if crate::runs::is_link_or_reparse(&meta) => Err(format!(
            "{label}: это ссылка (symlink или junction), а не файл записи"
        )),
        Ok(meta) if !meta.is_file() => Err(format!("{label}: это не обычный файл")),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{label}: {err}")),
    }
}

/// Read every structured record a run wrote. Missing directory means "no subagents", not an error;
/// unreadable or malformed files are reported instead of being silently skipped.
pub fn read_records(run_dir: &Path) -> Result<(Vec<Value>, Vec<String>), String> {
    // A substituted `subagents/` must fail closed rather than list another directory's JSON as this
    // run's history. Missing means "no subagents".
    let Some(dir) = safe_run_subdir(run_dir, "subagents", false)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let entries = std::fs::read_dir(&dir).map_err(|err| format!("subagents/: {err}"))?;
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    let mut errors = Vec::new();
    let mut records = Vec::new();
    if paths.len() > MAX_RECORDS {
        errors.push(format!(
            "more than {MAX_RECORDS} subagent records; the list is truncated"
        ));
    }
    for path in paths.iter().take(MAX_RECORDS) {
        // Do not follow a link planted in `runs/<id>/subagents/`: the record must be a real file
        // inside this run, not a pointer to somewhere else.
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() && metadata.len() > MAX_RECORD_BYTES => {
                errors.push(format!(
                    "{}: record is too large",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
                continue;
            }
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => {
                errors.push(format!(
                    "{}: not a regular record file",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
                continue;
            }
            Err(err) => {
                errors.push(format!(
                    "{}: {err}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
                continue;
            }
        }
        match std::fs::read_to_string(path)
            .map_err(|err| err.to_string())
            .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|err| err.to_string()))
        {
            Ok(value) if value.get("schema").and_then(Value::as_str) == Some(SUBAGENT_SCHEMA) => {
                records.push(value);
            }
            Ok(_) => errors.push(format!(
                "{}: not a {} record",
                path.file_name().unwrap_or_default().to_string_lossy(),
                SUBAGENT_SCHEMA
            )),
            Err(err) => errors.push(format!(
                "{}: {err}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    Ok((records, errors))
}

/// True when the run has the old markdown transcript but no structured record: the screen says so
/// instead of pretending the history is complete.
pub fn has_legacy_transcripts(run_dir: &Path) -> Result<bool, String> {
    let Some(dir) = safe_run_subdir(run_dir, "subagents", false)? else {
        return Ok(false);
    };
    let entries = std::fs::read_dir(dir).map_err(|err| format!("subagents/: {err}"))?;
    Ok(entries
        .flatten()
        .any(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("md")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::Verdict;
    use std::path::PathBuf;

    fn tree() -> Tree {
        let mut tree = Tree::default();
        tree.insert(
            "sub_agents/reviewer/AGENT.md",
            "---\nmode: subagent\ndescription: Ревью диффа\ntools: read, bash\n---\n\n# reviewer\n\nТы ревьюер.\n",
        )
        .expect("insert");
        tree
    }

    fn context(root: PathBuf) -> ToolContext {
        ToolContext {
            harness_root: root.join(".harness"),
            root,
            sub_agents_dir: "sub_agents".to_string(),
            evidence_dir: None,
            bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
            cancel: None,
            confine: false,
            blocked_env: Vec::new(),
            evidence: Default::default(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_record_is_not_read() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "harness-subagents-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or(0)
        ));
        let run = root.join("runs/run-1");
        std::fs::create_dir_all(run.join("subagents")).expect("subagents dir");
        let outside = root.join("outside.json");
        std::fs::write(
            &outside,
            r#"{"schema":"harness.subagent.v1","run_id":"run-1","role":"x"}"#,
        )
        .expect("outside");
        symlink(&outside, run.join("subagents/link.json")).expect("symlink");
        let (records, errors) = read_records(&run).expect("read_records");
        assert!(records.is_empty(), "{records:?}");
        assert!(
            errors.iter().any(|error| error.contains("regular")),
            "{errors:?}"
        );
    }

    #[test]
    fn a_role_is_read_from_the_tree() {
        let role = load(&tree(), "sub_agents", "reviewer").expect("role");
        assert_eq!(role.name, "reviewer");
        assert_eq!(role.description, "Ревью диффа");
        assert_eq!(role.tools, vec!["read", "bash"]);
        assert_eq!(role.body, "# reviewer\n\nТы ревьюер.");
        assert!(role.allows("read"));
        assert!(!role.allows("write"));
    }

    #[test]
    fn a_missing_role_names_the_path_it_looked_for() {
        let error = load(&tree(), "sub_agents", "ghost").expect_err("must fail");
        assert!(error.contains("sub_agents/ghost/AGENT.md"), "{error}");
    }

    #[test]
    fn a_role_without_frontmatter_is_refused() {
        let mut tree = Tree::default();
        tree.insert("sub_agents/x/AGENT.md", "просто текст")
            .expect("insert");
        let error = load(&tree, "sub_agents", "x").expect_err("must fail");
        assert!(error.contains("frontmatter"), "{error}");
    }

    #[test]
    fn the_transcript_lands_in_the_run_directory_and_appends_on_reuse() {
        let root = std::env::temp_dir().join("harness-subagents-record");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("runs/1")).expect("run dir");

        let mut context = context(root.clone());
        context.evidence_dir = Some(root.join("runs/1"));
        let role = load(&tree(), "sub_agents", "reviewer").expect("role");

        let steps = vec![Step {
            summary: "read src/lib.rs".to_string(),
            verdict: Verdict::Allow,
            ran: true,
            output: "pub mod agent;".to_string(),
            full_output: "pub mod agent;".to_string(),
            arguments: serde_json::json!({"path": "src/lib.rs"}),
        }];
        record(
            &context,
            &role,
            "проверь дифф",
            &steps,
            "Нашёл одну проблему.",
        )
        .expect("record");
        record(&context, &role, "проверь ещё", &[], "Второй отчёт.").expect("record again");

        let text =
            std::fs::read_to_string(root.join("runs/1/subagents/reviewer.md")).expect("file");
        assert!(text.contains("# Субагент reviewer"), "{text}");
        assert!(text.contains("## Задача\n\nпроверь дифф"), "{text}");
        assert!(text.contains("pub mod agent;"), "{text}");
        assert!(text.contains("## Отчёт\n\nНашёл одну проблему."), "{text}");
        assert!(text.contains("проверь ещё"), "{text}");
        assert!(text.contains("(без инструментов)"), "{text}");
    }

    #[test]
    fn the_report_lands_in_deliverables_apart_from_the_transcript() {
        let root = std::env::temp_dir().join("harness-subagents-deliver");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("runs/1")).expect("run dir");

        let mut context = context(root.clone());
        context.evidence_dir = Some(root.join("runs/1"));
        let role = load(&tree(), "sub_agents", "reviewer").expect("role");

        record(&context, &role, "проверь дифф", &[], "Первая находка.").expect("record");
        record(&context, &role, "проверь ещё", &[], "Вторая находка.").expect("record again");

        let first = std::fs::read_to_string(root.join("runs/1/deliverables/reviewer.md"))
            .expect("первый отчёт");
        assert!(first.contains("# reviewer"), "{first}");
        assert!(first.contains("## Задача\n\nпроверь дифф"), "{first}");
        assert!(first.contains("Первая находка."), "{first}");
        assert!(
            !first.contains("## Шаги"),
            "в артефакте нет траектории, она в subagents/: {first}"
        );

        let second = std::fs::read_to_string(root.join("runs/1/deliverables/reviewer-2.md"))
            .expect("второй отчёт не затёр первый");
        assert!(second.contains("Вторая находка."), "{second}");
        assert!(first.contains("Первая находка."), "первый файл цел");
    }

    fn temp_run(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "harness-subagents-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        let run = root.join("runs/run-1");
        std::fs::create_dir_all(&run).expect("run dir");
        (root, run)
    }

    fn reviewer() -> Role {
        Role {
            name: "reviewer".to_string(),
            description: "Ревью диффа".to_string(),
            tools: Vec::new(),
            body: String::new(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_subagents_directory_fails_closed() {
        use std::os::unix::fs::symlink;
        let (root, run) = temp_run("dir-link");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(
            outside.join("planted.json"),
            format!(r#"{{"schema":"{SUBAGENT_SCHEMA}","run_id":"run-1"}}"#),
        )
        .expect("planted record");
        symlink(&outside, run.join("subagents")).expect("symlink");

        let error = read_records(&run).expect_err("a substituted directory must not be read");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
        assert!(has_legacy_transcripts(&run).is_err());

        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let error = record(&context, &reviewer(), "задача", &[], "отчёт")
            .expect_err("a substituted directory must not be written");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
        assert!(
            !outside.join("reviewer.md").exists(),
            "nothing may be written outside the run"
        );
        assert!(
            std::fs::read_dir(&outside)
                .expect("outside")
                .all(|entry| entry
                    .map(|entry| entry.file_name() == "planted.json")
                    .unwrap_or(false)),
            "the outside directory stays untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_deliverables_directory_fails_closed() {
        use std::os::unix::fs::symlink;
        let (root, run) = temp_run("deliverable-link");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        symlink(&outside, run.join("deliverables")).expect("symlink");

        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let error = record(&context, &reviewer(), "задача", &[], "отчёт")
            .expect_err("a substituted deliverables directory must not be written");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
        assert!(
            std::fs::read_dir(&outside)
                .expect("outside")
                .next()
                .is_none(),
            "no deliverable may land outside the run"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_junction_subagents_directory_fails_closed() {
        let (root, run) = temp_run("junction");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let junction = run.join("subagents");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .status();
        match status {
            Ok(status) if status.success() => {}
            _ => {
                eprintln!("skipping: mklink /J is unavailable in this environment");
                return;
            }
        }
        let error = read_records(&run).expect_err("a junction must not be read");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");

        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let error = record(&context, &reviewer(), "задача", &[], "отчёт")
            .expect_err("a junction must not be written");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
    }

    #[test]
    fn begin_then_finish_publishes_one_completed_record() {
        let (root, run) = temp_run("begin-finish");
        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let invocation = begin(&context, &reviewer(), "задача", 1, "offline-stub").expect("begin");
        let id = invocation.id.clone();
        invocation
            .finish("completed", &[], Some("отчёт"), None, None, &[])
            .expect("finish");

        let (records, errors) = read_records(&run).expect("records");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0]["id"], id.as_str());
        assert_eq!(records[0]["status"], "completed");
        assert_eq!(records[0]["report"], "отчёт");
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_swap_between_begin_and_finish_is_refused() {
        use std::os::unix::fs::symlink;
        let (root, run) = temp_run("swap-finish");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let invocation = begin(&context, &reviewer(), "задача", 1, "stub").expect("begin");

        // The long nested run happens here: after `begin` the directory is replaced by a symlink
        // to an existing outside directory. `finish` must revalidate, not reuse the stored path.
        let real = run.join("subagents");
        let moved = run.join("subagents-moved");
        std::fs::rename(&real, &moved).expect("move the real subagents dir");
        symlink(&outside, &real).expect("substituted subagents dir");

        let error = invocation
            .finish("completed", &[], Some("отчёт"), None, None, &[])
            .expect_err("a substituted directory must not be written by finish");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
        assert!(
            std::fs::read_dir(&outside)
                .expect("outside")
                .next()
                .is_none(),
            "nothing may be written outside the run"
        );
        // The record written by `begin` stays in the real directory: the running entry is honest.
        let moved_records: Vec<_> = std::fs::read_dir(&moved)
            .expect("moved dir")
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        assert_eq!(moved_records.len(), 1, "{moved_records:?}");
        let text = std::fs::read_to_string(moved_records[0].path()).expect("running record");
        assert!(text.contains("\"running\""), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_temporary_link_is_not_written_through() {
        use std::os::unix::fs::symlink;
        let (root, run) = temp_run("temp-link");
        let outside = root.join("outside-target.txt");
        std::fs::write(&outside, "sentinel").expect("outside target");
        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let invocation = begin(&context, &reviewer(), "задача", 1, "stub").expect("begin");
        let id = invocation.id.clone();
        let temporary = run.join("subagents").join(format!(".{id}.json.tmp"));
        symlink(&outside, &temporary).expect("planted temp link");

        let error = invocation
            .finish("completed", &[], Some("отчёт"), None, None, &[])
            .expect_err("a planted temp link must not be written through");
        assert!(error.contains("link"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside target"),
            "sentinel",
            "the link target must not receive the record"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_junction_swapped_between_begin_and_finish_fails_closed() {
        let (root, run) = temp_run("junction-swap");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let mut context = context(root.clone());
        context.evidence_dir = Some(run.clone());
        let invocation = begin(&context, &reviewer(), "задача", 1, "stub").expect("begin");

        let real = run.join("subagents");
        let moved = run.join("subagents-moved");
        std::fs::rename(&real, &moved).expect("move the real subagents dir");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&real)
            .arg(&outside)
            .status();
        match status {
            Ok(status) if status.success() => {}
            _ => {
                eprintln!("skipping: mklink /J is unavailable in this environment");
                return;
            }
        }

        let error = invocation
            .finish("completed", &[], Some("отчёт"), None, None, &[])
            .expect_err("a junction must not be written by finish");
        assert!(error.contains("ссылк") || error.contains("link"), "{error}");
        assert!(
            std::fs::read_dir(&outside)
                .expect("outside")
                .next()
                .is_none(),
            "nothing may be written outside the run"
        );
    }

    #[test]
    fn a_reader_never_sees_a_partial_record_during_rewrite() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let (_root, run) = temp_run("atomic");
        std::fs::create_dir_all(run.join("subagents")).expect("subagents dir");
        let path = run.join("subagents/one.json");
        let payload = "x".repeat(200_000);
        write_record(
            &path,
            &json!({
                "schema": SUBAGENT_SCHEMA,
                "run_id": "run-1",
                "role": "reviewer",
                "payload": payload,
                "generation": 0,
            }),
        )
        .expect("initial record");

        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let stop = Arc::clone(&stop);
            let run = run.clone();
            std::thread::spawn(move || {
                let mut problems = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    match read_records(&run) {
                        Ok((records, errors)) => {
                            if !errors.is_empty() {
                                problems.extend(errors);
                            }
                            if records.len() > 1 {
                                problems.push(format!("saw {} records", records.len()));
                            }
                        }
                        Err(error) => problems.push(error),
                    }
                }
                problems
            })
        };

        for generation in 1..=100 {
            write_record(
                &path,
                &json!({
                    "schema": SUBAGENT_SCHEMA,
                    "run_id": "run-1",
                    "role": "reviewer",
                    "payload": payload,
                    "generation": generation,
                }),
            )
            .expect("rewrite");
        }
        stop.store(true, Ordering::Relaxed);
        let problems = reader.join().expect("reader thread");
        assert!(
            problems.is_empty(),
            "a reader saw a partial record: {problems:?}"
        );
    }

    #[test]
    fn without_evidence_the_record_is_a_no_op() {
        let root = std::env::temp_dir().join("harness-subagents-noop");
        let role = load(&tree(), "sub_agents", "reviewer").expect("role");
        record(&context(root), &role, "задача", &[], "отчёт").expect("no error");
    }
}
