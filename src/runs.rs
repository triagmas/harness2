//! Evidence: every run writes a directory, so what happened is on disk and not only in the process
//! that forgot it.
//!
//! The layout is the one in `architecture` (`runs/<id>/`): the task as received, a snapshot of the
//! harness that produced the answer, full unclipped trajectories, and room for deliverables and
//! subagent transcripts.

use std::path::{Path, PathBuf};

use crate::agent::Step;
use crate::permissions::describe;
use crate::tree::Tree;

/// Where runs live, relative to the repository root.
pub const RUNS_DIR: &str = "runs";

/// True when this metadata names a link or a Windows reparse point (a junction included). Evidence
/// code checks the entry itself instead of following it, so a planted link cannot redirect a read
/// or a write outside `runs/<id>`.
pub(crate) fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// A sidecar written by `end_turn` next to the rollout, once the turn's answer is on disk. The
/// rollout text alone is not proof of completion: the request is copied into `## Запрос` verbatim,
/// and a goal may contain any heading. The marker is written by the harness, not parsed from text.
pub const COMPLETION_EXT: &str = "done";

pub struct Run {
    pub id: String,
    pub dir: PathBuf,
    turns: usize,
    current: Option<PathBuf>,
    /// Steps written in this run, so every artifact gets a stable name.
    steps: usize,
}

impl Run {
    /// Open a new run directory, write the pointer file and snapshot the harness tree.
    pub fn start(root: &Path, model: &str, tree: &Tree) -> Result<Run, String> {
        let id = unique_id(&root.join(RUNS_DIR))?;
        let dir = root.join(RUNS_DIR).join(&id);
        for sub in ["harness", "rollouts", "deliverables", "subagents"] {
            std::fs::create_dir_all(dir.join(sub)).map_err(|err| format!("{id}/{sub}: {err}"))?;
        }

        // The harness that produced the answer is part of the evidence: without it the transcript
        // cannot be re-read later.
        for (rel, text) in tree.iter() {
            let target = dir.join("harness").join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|err| format!("{rel}: {err}"))?;
            }
            std::fs::write(&target, text).map_err(|err| format!("{rel}: {err}"))?;
        }

        // The manifest is not part of the tree it describes, but it says how the tree is read, so
        // the snapshot is not re-readable without it.
        let manifest = root.join(".harness").join("harness.yaml");
        if let Ok(text) = std::fs::read_to_string(&manifest) {
            std::fs::write(dir.join("harness").join("harness.yaml"), text)
                .map_err(|err| format!("{id}/harness/harness.yaml: {err}"))?;
        }
        // The project's own instructions are assembled into every request and are not in the tree
        // either: without them the record does not say what the model was actually told.
        let instructions = crate::manifest::Manifest::load(&root.join(".harness"))
            .map(|manifest| manifest.project_instructions)
            .unwrap_or_else(|_| "AGENTS.md".to_string());
        if let Ok(text) = std::fs::read_to_string(root.join(&instructions)) {
            let name = instructions.replace('/', "-");
            std::fs::write(dir.join("harness").join(&name), text)
                .map_err(|err| format!("{id}/harness/{name}: {err}"))?;
        }

        let mission = format!(
            "# Прогон {id}\n\n\
             Модель: {model}\n\n\
             | Что | Где |\n|---|---|\n\
             | Задача, как её получил агент | `task.md` |\n\
             | Дерево харнесса, с которым работали | `harness/` |\n\
             | Полные траектории ходов, без обрезки | `rollouts/` |\n\
             | Артефакты | `deliverables/` |\n\
             | Транскрипты субагентов | `subagents/<name>.md` |\n"
        );
        std::fs::write(dir.join("MISSION.md"), mission)
            .map_err(|err| format!("{id}/MISSION.md: {err}"))?;

        Ok(Run {
            id,
            dir,
            turns: 0,
            current: None,
            steps: 0,
        })
    }

    /// Start a turn: one request, one rollout file.
    pub fn begin_turn(&mut self, request: &str) -> Result<(), String> {
        self.turns += 1;
        let name = format!("{:03}.md", self.turns);
        let path = self.dir.join("rollouts").join(&name);
        let header = format!(
            "# Ход {} — {}\n\n## Запрос\n\n{}\n",
            self.turns, self.id, request
        );
        std::fs::write(&path, header).map_err(|err| format!("rollouts/{name}: {err}"))?;

        let task = format!("## Ход {}\n\n{}\n\n", self.turns, request);
        append(&self.dir.join("task.md"), &task)?;
        self.current = Some(path);
        Ok(())
    }

    /// The router's decision, as the person reading the run would see it.
    pub fn routed(&mut self, line: &str) -> Result<(), String> {
        self.append(&format!("\n## Роутер\n\n{line}\n"))
    }

    /// A remark the harness made in the middle of the turn: a stream that fell back, a guard that
    /// pushed back on an unbacked claim, context folded. Recorded because these explain why the
    /// answer reads the way it does, and without them the rollout looks like the model's own idea.
    pub fn note(&mut self, note: &str) -> Result<(), String> {
        self.append(&format!("\n- {note}\n"))
    }

    /// One tool step, with its full output — evidence is not clipped to fit a prompt.
    pub fn step(&mut self, step: &Step) -> Result<(), String> {
        self.steps += 1;
        let mark = if step.ran {
            "выполнено"
        } else {
            "не выполнено"
        };
        let mut text = format!(
            "\n## Шаг {}: {}\n\nРешение прав: {}; {mark}\n",
            self.steps,
            step.summary,
            describe(step.verdict)
        );
        // The arguments are the call itself. A summary says the model asked to edit a file; the
        // arguments say which lines it replaced.
        if !step.arguments.is_null() {
            let pretty = serde_json::to_string_pretty(&step.arguments)
                .unwrap_or_else(|_| step.arguments.to_string());
            text.push_str("\nАргументы:\n\n```json\n");
            text.push_str(&pretty);
            text.push_str("\n```\n");
        }
        if !step.full_output.is_empty() {
            text.push_str("\nЧто вернул инструмент целиком: ");
            if step.full_output == step.output {
                text.push_str("то же, что видел модель (ниже).\n");
            } else {
                // Evidence does not fit in a message, so the long part lives beside it. The
                // pointer is what makes the record readable and the artifact findable.
                let name = format!("{:03}-{}.txt", self.steps, tool_of(&step.summary));
                let path = self.dir.join("outputs").join(&name);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| format!("outputs/{name}: {err}"))?;
                }
                std::fs::write(&path, &step.full_output)
                    .map_err(|err| format!("outputs/{name}: {err}"))?;
                text.push_str(&format!(
                    "`outputs/{name}` ({} символов).\n",
                    step.full_output.chars().count()
                ));
            }
        }
        if !step.output.is_empty() {
            text.push_str("\nЧто видел модель:\n\n```\n");
            text.push_str(&step.output);
            text.push_str("\n```\n");
        }
        self.append(&text)
    }

    /// Every answer the model gave this turn, including the ones that carried tool blocks.
    pub fn answers(&mut self, answers: &[String]) -> Result<(), String> {
        if answers.is_empty() {
            return Ok(());
        }
        let mut text = String::from("\n## Ответы модели\n");
        for (index, answer) in answers.iter().enumerate() {
            text.push_str(&format!("\n### Ответ {}\n\n{answer}\n", index + 1));
        }
        self.append(&text)
    }

    /// The snapshot taken before the turn. Recorded so an undo can be traced to the turn it undid.
    pub fn snapshot(&mut self, snapshot: &crate::undo::Snapshot) -> Result<(), String> {
        self.append(&format!("\n## Снимок\n\n{}\n", snapshot.line()))
    }

    /// The undo point this run started from, recorded beside the journal so the WebUI can offer
    /// exactly this snapshot instead of guessing from timestamps.
    pub fn record_undo_snapshot(
        &self,
        snapshot: &crate::undo::Snapshot,
        taken_at: &str,
    ) -> Result<(), String> {
        write_json(
            &self.dir.join("snapshot.json"),
            &serde_json::json!({
                "schema": "harness.undo.snapshot.v1",
                "snapshot_id": snapshot.label,
                "storage_id": snapshot.id,
                "mechanism": snapshot.mechanism.name(),
                "taken_at": taken_at,
            }),
        )
    }

    /// The turn was stopped by Esc. A run that says nothing about it reads as a finished one.
    pub fn interrupted(&mut self) -> Result<(), String> {
        self.append("\n## Прервано\n\nХод остановлен человеком: ответ не дописан.\n")
    }

    /// The turn ended in a failure — a dead channel, an exhausted retry budget. Recorded, because
    /// an empty rollout reads like a turn that never happened, and the whole point of the evidence
    /// is that the morning after it still says what went wrong.
    pub fn failed(&mut self, why: &str) -> Result<(), String> {
        self.append(&format!("\n## Ошибка\n\n{why}\n"))
    }

    /// The history was folded mid-turn. Recorded, because a folded conversation that says nothing
    /// about being folded reads like a model that forgot the work for no reason.
    pub fn compacted(
        &mut self,
        dropped: usize,
        digest_tokens: u64,
        summarised: bool,
        trimmed: usize,
    ) -> Result<(), String> {
        if dropped == 0 {
            return self.append(&format!(
                "\n## Сокращение вывода\n\nИз вывода убрано {trimmed} символов: он не влезал в бюджет.\n"
            ));
        }
        let how = if summarised {
            "сводка моделью"
        } else {
            "механическая сводка"
        };
        self.append(&format!(
            "\n## Сжатие контекста\n\n{} свёрнуты ({how}), {digest_tokens} токенов.\n",
            crate::context::counted(dropped)
        ))
    }

    /// Close the turn with whatever the model finally said.
    ///
    /// The answer is appended first; only then is the completion marker written. A failed append or
    /// marker leaves the turn incomplete, which is exactly what evidence consumers must see.
    pub fn end_turn(&mut self, answer: &str) -> Result<(), String> {
        let completed = self
            .current
            .as_ref()
            .map(|path| path.with_extension(COMPLETION_EXT));
        self.append(&format!("\n## Ответ\n\n{answer}\n"))?;
        if let Some(path) = completed {
            std::fs::write(&path, format!("turn {} completed\n", self.turns))
                .map_err(|err| format!("{}: {err}", path.display()))?;
        }
        self.current = None;
        Ok(())
    }

    fn append(&self, text: &str) -> Result<(), String> {
        let Some(path) = &self.current else {
            return Ok(());
        };
        append(path, text)
    }
}

/// The tool a step ran, for the artifact name: `read src/lib.rs` becomes `read`.
fn tool_of(summary: &str) -> String {
    let name: String = summary
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        "tool".to_string()
    } else {
        name
    }
}

fn append(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|err| format!("{}: {err}", path.display()))
}

/// Write a small JSON record atomically: a reader either sees the whole old file or the whole new
/// one, never a half-written record that would read as corruption.
pub(crate) fn write_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;

    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    let tmp = path.with_extension("json.tmp");
    // A planted link at the temporary name must not redirect this write outside the run. Removing
    // a regular leftover and creating the name anew closes the race a plain `write` would open.
    match std::fs::symlink_metadata(&tmp) {
        Ok(metadata) if is_link_or_reparse(&metadata) => {
            return Err(format!(
                "{}: refusing to write through a link or reparse point",
                tmp.display()
            ));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!(
                "{}: temporary path is not a regular file",
                tmp.display()
            ));
        }
        Ok(_) => std::fs::remove_file(&tmp).map_err(|err| format!("{}: {err}", tmp.display()))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("{}: {err}", tmp.display())),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|err| format!("{}: {err}", tmp.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|err| format!("{}: {err}", tmp.display()))?;
    file.sync_all()
        .map_err(|err| format!("{}: {err}", tmp.display()))?;
    drop(file);
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(rename_error) => {
            // Windows cannot replace an existing file with rename; Unix can, so there the error
            // is real (permissions, a directory in the way) and the old record must survive.
            #[cfg(windows)]
            {
                let _ = rename_error;
                std::fs::remove_file(path).map_err(|err| format!("{}: {err}", path.display()))?;
                std::fs::rename(&tmp, path).map_err(|err| format!("{}: {err}", path.display()))
            }
            #[cfg(not(windows))]
            {
                Err(format!("{}: {rename_error}", path.display()))
            }
        }
    }
}

/// A fresh id: UTC timestamp, plus a suffix if two runs land in the same second.
fn unique_id(runs: &Path) -> Result<String, String> {
    let base = timestamp_now();
    for suffix in 0..100 {
        let id = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !runs.join(&id).exists() {
            return Ok(id);
        }
    }
    Err(format!(
        "cannot find a free run id under {}",
        runs.display()
    ))
}

/// `2026-11-01T14-53-02`, UTC. Files sort by name, which is what makes a directory of runs usable.
/// The current UTC stamp, in the same shape run directories use.
pub(crate) fn timestamp_now() -> String {
    timestamp(std::time::SystemTime::now())
}

/// RFC 3339 in UTC, the stamp a manifest records as `created_at`: `2026-11-01T14:53:02Z`.
///
/// Directory names keep the compact form above; this one is for records a person or another
/// program parses.
pub fn rfc3339_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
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

fn timestamp(now: std::time::SystemTime) -> String {
    let seconds = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}",
        rest / 3_600,
        (rest % 3_600) / 60,
        rest % 60
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::Verdict;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-runs-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("root");
        dir
    }

    fn tree() -> Tree {
        let mut tree = Tree::default();
        tree.insert("systemprompt.md", "Ты работаешь в одном репозитории.\n")
            .expect("insert");
        tree
    }

    #[test]
    fn a_run_writes_its_layout_and_snapshots_the_harness() {
        let root = temp_root("layout");
        std::fs::create_dir_all(root.join(".harness")).expect("harness dir");
        std::fs::write(
            root.join(".harness/harness.yaml"),
            "name: test
",
        )
        .expect("manifest");
        std::fs::write(
            root.join("AGENTS.md"),
            "Project rules.
",
        )
        .expect("instructions");
        let run = Run::start(&root, "stub-model", &tree()).expect("start");
        let dir = root.join(RUNS_DIR).join(&run.id);

        assert!(dir.join("MISSION.md").is_file());
        assert!(dir.join("rollouts").is_dir());
        assert!(dir.join("deliverables").is_dir());
        assert!(dir.join("subagents").is_dir());
        assert_eq!(
            std::fs::read_to_string(dir.join("harness/systemprompt.md")).expect("snapshot"),
            "Ты работаешь в одном репозитории.\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("harness/harness.yaml")).expect("manifest snapshot"),
            "name: test
"
        );
        // The project's own instructions ride in every request; the record has to say which ones.
        assert!(
            dir.join("harness/AGENTS.md").is_file(),
            "проектные инструкции тоже в снимке"
        );
        let mission = std::fs::read_to_string(dir.join("MISSION.md")).expect("mission");
        assert!(mission.contains("stub-model"), "{mission}");
    }

    #[test]
    fn a_turn_records_the_request_the_router_the_steps_and_the_answer() {
        let root = temp_root("turn");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("проверь сборку").expect("begin");
        run.routed("router → cargo-checks: просят проверить сборку")
            .expect("routed");
        run.step(&Step {
            summary: "read .harness/harness.yaml".into(),
            verdict: Verdict::Allow,
            ran: true,
            output: "name: harness_2".into(),
            full_output: "name: harness_2".into(),
            arguments: serde_json::json!({"path": ".harness/harness.yaml"}),
        })
        .expect("step");
        run.step(&Step {
            summary: "bash rm -rf .git".into(),
            verdict: Verdict::Deny,
            ran: false,
            output: String::new(),
            full_output: String::new(),
            arguments: serde_json::json!({"command": "rm -rf .git"}),
        })
        .expect("step");
        run.end_turn("Готово.").expect("end");

        let rollout =
            std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("rollouts/001.md"))
                .expect("rollout");
        assert!(rollout.contains("## Запрос\n\nпроверь сборку"), "{rollout}");
        assert!(rollout.contains("router → cargo-checks"), "{rollout}");
        assert!(
            rollout.contains("Решение прав: allow; выполнено"),
            "{rollout}"
        );
        assert!(rollout.contains("name: harness_2"), "{rollout}");
        assert!(
            rollout.contains("Решение прав: deny; не выполнено"),
            "{rollout}"
        );
        assert!(rollout.contains("## Ответ\n\nГотово."), "{rollout}");

        let task = std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("task.md"))
            .expect("task");
        assert!(task.contains("## Ход 1\n\nпроверь сборку"), "{task}");
    }

    #[test]
    fn a_remark_the_harness_made_is_in_the_evidence_too() {
        let root = temp_root("notes");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("сколько строк в big.txt").expect("begin");
        run.note("проверка на выдумку: big.txt в этом ходе не открывали — прошу прочитать")
            .expect("note");
        run.end_turn("617 строк.").expect("end");

        let rollout =
            std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("rollouts/001.md"))
                .expect("rollout");
        assert!(
            rollout.contains("проверка на выдумку"),
            "видно, что харнесс возразил: {rollout}"
        );
    }

    #[test]
    fn a_long_output_is_kept_whole_beside_the_rollout() {
        // The model reads a bounded version; the record keeps everything. Before this, the full
        // output was thrown away and only the cut one survived.
        let root = temp_root("full-output");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("прочитай большой файл").expect("begin");

        let shown: String = "начало\n".to_string();
        let mut full = "строка\n".repeat(5_000);
        full.push_str("конец\n");
        run.step(&Step {
            summary: "bash cat big.txt".into(),
            verdict: Verdict::Allow,
            ran: true,
            output: shown.clone(),
            full_output: full.clone(),
            arguments: serde_json::json!({"command": "cat big.txt"}),
        })
        .expect("step");
        run.end_turn("готово").expect("end");

        let dir = root.join(RUNS_DIR).join(&run.id);
        let artifact = dir.join("outputs/001-bash.txt");
        assert_eq!(
            std::fs::read_to_string(&artifact).expect("артефакт полного вывода"),
            full,
            "полный вывод лежит целиком"
        );
        let rollout = std::fs::read_to_string(dir.join("rollouts/001.md")).expect("rollout");
        assert!(
            rollout.contains("outputs/001-bash.txt"),
            "роллаут указывает на артефакт: {rollout}"
        );
        assert!(
            rollout.contains("Что видел модель"),
            "и отделяет показанное модели: {rollout}"
        );
        assert!(
            !rollout.contains("строка\nстрока\nстрока"),
            "полный вывод не дублируется в роллауте"
        );
    }

    #[test]
    fn the_exact_edit_and_the_model_answers_are_in_the_record() {
        let root = temp_root("arguments");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("поправь приветствие").expect("begin");
        run.step(&Step {
            summary: "edit src/main.rs".into(),
            verdict: Verdict::Allow,
            ran: true,
            output: "edited src/main.rs: 1 replacement(s)".into(),
            full_output: "edited src/main.rs: 1 replacement(s)".into(),
            arguments: serde_json::json!({
                "path": "src/main.rs",
                "edits": [{"oldText": "привет", "newText": "здравствуй"}]
            }),
        })
        .expect("step");
        run.answers(&["Сейчас поправлю.".to_string(), "Готово.".to_string()])
            .expect("answers");
        run.end_turn("Готово.").expect("end");

        let rollout =
            std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("rollouts/001.md"))
                .expect("rollout");
        assert!(
            rollout.contains("\"oldText\": \"привет\"")
                && rollout.contains("\"newText\": \"здравствуй\""),
            "точная замена видна в свидетельстве: {rollout}"
        );
        assert!(
            rollout.contains("### Ответ 1") && rollout.contains("Сейчас поправлю."),
            "промежуточный ответ модели сохранён: {rollout}"
        );
        assert!(rollout.contains("### Ответ 2"), "{rollout}");
    }

    #[test]
    fn a_write_keeps_the_content_that_was_written() {
        let root = temp_root("write-content");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("создай файл").expect("begin");
        run.step(&Step {
            summary: "write notes.md".into(),
            verdict: Verdict::Allow,
            ran: true,
            output: "wrote 11 bytes to notes.md".into(),
            full_output: "wrote 11 bytes to notes.md".into(),
            arguments: serde_json::json!({"path": "notes.md", "content": "привет, мир"}),
        })
        .expect("step");
        run.end_turn("готово").expect("end");

        let rollout =
            std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("rollouts/001.md"))
                .expect("rollout");
        assert!(
            rollout.contains("привет, мир"),
            "содержимое write сохраняется: {rollout}"
        );
    }

    #[test]
    fn a_turn_that_failed_says_why_instead_of_looking_empty() {
        let root = temp_root("failed");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("перескажи undo.rs").expect("begin");
        run.failed("http://127.0.0.1:1/v1: connection refused")
            .expect("failed");

        let rollout =
            std::fs::read_to_string(root.join(RUNS_DIR).join(&run.id).join("rollouts/001.md"))
                .expect("rollout");
        assert!(rollout.contains("## Ошибка"), "{rollout}");
        assert!(rollout.contains("connection refused"), "{rollout}");
        assert!(
            !rollout.contains("## Ответ"),
            "ответа не было — и он не выдуман: {rollout}"
        );
    }

    #[test]
    fn a_second_turn_gets_its_own_rollout_file() {
        let root = temp_root("turns");
        let mut run = Run::start(&root, "m", &tree()).expect("start");
        run.begin_turn("первый").expect("begin");
        run.end_turn("один").expect("end");
        run.begin_turn("второй").expect("begin");
        run.end_turn("два").expect("end");

        let dir = root.join(RUNS_DIR).join(&run.id).join("rollouts");
        assert!(dir.join("001.md").is_file());
        assert!(dir.join("002.md").is_file());
        let second = std::fs::read_to_string(dir.join("002.md")).expect("second");
        assert!(second.contains("второй"), "{second}");
        assert!(!second.contains("первый"), "{second}");
    }

    #[test]
    fn two_runs_in_the_same_second_do_not_collide() {
        let root = temp_root("collide");
        let first = Run::start(&root, "m", &tree()).expect("first");
        let second = Run::start(&root, "m", &tree()).expect("second");
        assert_ne!(first.id, second.id);
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_temporary_link_is_not_written_through() {
        let root = temp_root("json-temp-link");
        let outside = root.join("outside.txt");
        std::fs::write(&outside, "original").expect("outside");
        std::os::unix::fs::symlink(&outside, root.join("undo.json.tmp")).expect("link");
        let err = write_json(&root.join("undo.json"), &serde_json::json!({"x": 1}))
            .expect_err("link must be refused");
        assert!(err.contains("link"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "original"
        );
        assert!(!root.join("undo.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_record_name_is_replaced_not_followed() {
        let root = temp_root("json-target-link");
        let outside = root.join("outside.txt");
        std::fs::write(&outside, "original").expect("outside");
        std::os::unix::fs::symlink(&outside, root.join("undo.json")).expect("link");
        write_json(&root.join("undo.json"), &serde_json::json!({"x": 1})).expect("write");
        assert_eq!(
            std::fs::read_to_string(&outside).expect("outside"),
            "original"
        );
        let target = std::fs::symlink_metadata(root.join("undo.json")).expect("target");
        assert!(!target.file_type().is_symlink());
    }

    #[test]
    fn the_timestamp_is_a_sortable_utc_date() {
        assert_eq!(timestamp(std::time::UNIX_EPOCH), "1970-01-01T00-00-00");
        // 2026-11-01T00:00:00Z
        let stamp =
            timestamp(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_793_491_200));
        assert_eq!(stamp, "2026-11-01T00-00-00");
    }
}
