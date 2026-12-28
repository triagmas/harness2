//! The two-stage acceptance flow: `improve` proposes a self-contained review bundle, a person
//! reads it, and `harness proposal accept` writes exactly the tree that was shown.
//!
//! The module has two halves and they never share a model. [`write`] is called at the end of an
//! iteration and freezes what the iteration measured: the base and the candidate tree, the exact
//! manifest and instructions bytes, the suite snapshot, the structured results, the gate report and
//! the ids. [`show`] and [`accept`] read that bundle offline — no provider, no network, no new
//! generation. `accept` recomputes the gate from the frozen suite and results instead of trusting
//! the verdict string this module wrote earlier, checks the frozen trees against their recorded
//! ids, and only then calls the same guarded swap `improve --apply` uses.
//!
//! The bundle is not cryptographically attested: it is a directory under `runs/` that the local
//! user can edit. The checks here close accidental staleness and the concrete tampering a person
//! can do by hand (`report.json` rewritten to PASS, a suite or results file swapped, a stored tree
//! edited, a path that escapes the bundle); they do not pretend to be a signature.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::eval_gate::{self, Verdict};
use crate::improve::{BaselineSnapshot, EvalReport, check, version_id, write_tree};
use crate::manifest::{HARNESS_DIR, MANIFEST_FILE, Manifest};
use crate::permissions::glob_matches;
use crate::runs::{RUNS_DIR, timestamp_now};
use crate::tree::{Tree, normalize_rel};

/// Version of the `proposal.json` schema. A bundle written by a newer harness is refused, not
/// guessed at.
pub const SCHEMA_VERSION: u32 = 1;

/// Where the bundle lives inside one iteration directory.
pub const BUNDLE_DIR: &str = "proposal";

/// The machine-readable record a bundle is opened by.
pub const PROPOSAL_FILE: &str = "proposal.json";

/// The directory `improve` writes everything else under, and the bundle's parent.
pub const RECURSION_DIR: &str = "recursion";

/// One frozen tree: the id a person reads before accepting, and where the tree itself is kept.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TreeRef {
    pub id: String,
    /// Path relative to the iteration directory, ending in the harness directory itself.
    pub tree: String,
}

/// A file copied into the bundle, with the id of the bytes it was copied from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileRef {
    /// Path as the harness refers to it: relative to the project root for instructions, and
    /// relative to the iteration directory for the frozen copy.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    pub content_id: String,
}

/// What the verification run of the composition did. `accept` re-reads the evidence marker: the
/// stored booleans are a claim, and a bundle whose transcript is gone is not a bundle that was
/// verified.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub finished: bool,
    pub empty: bool,
    pub steps: usize,
    /// The composed probe's run directory, relative to the iteration directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// The quality-gate inputs and ids frozen at propose time. The verdict itself is informational:
/// `accept` recomputes it with [`eval_gate::run`] from these files.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GateRef {
    pub suite: String,
    pub baseline_results: String,
    pub candidate_results: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_md: Option<String>,
    pub verdict: String,
    pub suite_id: String,
    pub suite_version: String,
    pub suite_content_id: String,
    pub baseline_results_id: String,
    pub candidate_results_id: String,
}

/// Whether the proposal was taken up, and how. `proposed` is the state a human reviews; `accepted`
/// is written only after the tree was swapped in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// Steps that failed after the working tree was swapped. Empty means the accept completed:
    /// the tree is in the library and the lesson/report agree with it. A non-empty list is a
    /// partial success, never a refusal: the working tree really is the accepted one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

impl Default for Acceptance {
    fn default() -> Acceptance {
        Acceptance {
            status: "proposed".to_string(),
            accepted_at: None,
            tree: None,
            via: None,
            problems: Vec::new(),
        }
    }
}

impl Acceptance {
    pub fn accepted(&self) -> bool {
        self.status == "accepted"
    }
}

/// Everything the review and the acceptance need, frozen in one file.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub schema_version: u32,
    /// The run directory name under `runs/`.
    pub run: String,
    /// Canonical project root the proposal belongs to. A run copied under another root is not the
    /// same proposal: its baseline, manifest and instructions were read from this one.
    pub root: String,
    pub created_at: String,
    /// The task text itself, because it is what the lesson and the review talk about.
    pub task_text: String,
    /// The task file inside the iteration directory.
    pub task: String,
    pub base: TreeRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<TreeRef>,
    pub verified: Verification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateRef>,
    pub manifest: FileRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<FileRef>,
    /// Why the project instructions could not be frozen (an absolute path or one that escapes the
    /// project root). Present means the proposal is not acceptable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_error: Option<String>,
    /// The full unified diff, written for a human and recomputed by `show` from the frozen trees.
    pub diff: String,
    /// One line per changed file, the same shape the iteration report uses.
    pub changes: Vec<String>,
    /// Whether `accept` may consider this proposal. False is a diagnosed proposal, not a failure:
    /// the bundle stays for review and no command can apply it.
    pub acceptable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// The claim this iteration would teach the next one. Recorded here so a later explicit accept
    /// can leave the lesson in the library without re-running the iteration.
    pub lesson: String,
    pub acceptance: Acceptance,
}

/// The pieces of one finished iteration the bundle is built from.
pub struct BundleInputs<'a> {
    /// The iteration directory: `runs/<id>/recursion/`.
    pub bundle_root: &'a Path,
    pub root: &'a Path,
    pub run: &'a str,
    pub task_text: &'a str,
    pub base_tree: &'a Tree,
    pub candidate_tree: Option<&'a Tree>,
    pub probe: Option<&'a crate::improve::Probe>,
    pub eval: Option<&'a EvalReport>,
    pub manifest_bytes: &'a [u8],
    pub instructions: Option<InstructionSnapshot<'a>>,
    pub instructions_error: Option<String>,
    pub lesson: &'a str,
    pub acceptable: bool,
    pub refusal: Option<String>,
}

/// The instructions file as it was read when the session opened.
pub struct InstructionSnapshot<'a> {
    /// Normalised path relative to the project root.
    pub path: &'a str,
    /// The bytes, or `None` when the file did not exist.
    pub bytes: Option<&'a [u8]>,
}

/// Freeze one iteration into a review bundle. Returns the written record.
///
/// The tree copies are made now, not referenced: a candidate directory is working state of the
/// iteration, and the bundle has to stay reviewable after the iteration is over.
pub fn write(input: BundleInputs<'_>) -> Result<Proposal, String> {
    let bundle = input.bundle_root;
    let dir = bundle.join(BUNDLE_DIR);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    }
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;

    let base_id = version_id(input.base_tree);
    let candidate_id = input.candidate_tree.map(version_id);
    if let Some(eval) = input.eval {
        if eval.baseline_tree != base_id {
            return Err(format!(
                "EVAL Gate снят с базы `{}`, а в предложении база `{base_id}`",
                eval.baseline_tree
            ));
        }
        if let Some(candidate_id) = &candidate_id
            && eval.candidate_tree != *candidate_id
        {
            return Err(format!(
                "EVAL Gate снят с кандидата `{}`, а в предложении кандидат `{candidate_id}`",
                eval.candidate_tree
            ));
        }
    }

    write_tree(&dir.join("base").join(HARNESS_DIR), input.base_tree)?;
    if let Some(tree) = input.candidate_tree {
        write_tree(&dir.join("tree").join(HARNESS_DIR), tree)?;
    }

    let manifest_copy = dir.join(MANIFEST_FILE);
    std::fs::write(&manifest_copy, input.manifest_bytes)
        .map_err(|err| format!("{}: {err}", manifest_copy.display()))?;
    let manifest = FileRef {
        path: format!(".harness/{MANIFEST_FILE}"),
        copy: Some(format!("{BUNDLE_DIR}/{MANIFEST_FILE}")),
        content_id: eval_gate::content_id(input.manifest_bytes),
    };

    let mut instructions = None;
    if let Some(snapshot) = input.instructions {
        let copy = match snapshot.bytes {
            Some(bytes) => {
                let copy_rel = format!("{BUNDLE_DIR}/instructions/{}", snapshot.path);
                let copy_path = bundle.join(&copy_rel);
                if let Some(parent) = copy_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| format!("{}: {err}", parent.display()))?;
                }
                std::fs::write(&copy_path, bytes)
                    .map_err(|err| format!("{}: {err}", copy_path.display()))?;
                Some(copy_rel)
            }
            None => None,
        };
        let content_id = snapshot
            .bytes
            .map(eval_gate::content_id)
            .unwrap_or_else(|| "missing".to_string());
        instructions = Some(FileRef {
            path: snapshot.path.to_string(),
            copy,
            content_id,
        });
    }

    let changes = match input.candidate_tree {
        Some(tree) => crate::improve::diff_of(input.base_tree, tree),
        None => Vec::new(),
    };
    let diff_body = match input.candidate_tree {
        Some(tree) => diff_text(input.base_tree, tree),
        None => String::new(),
    };
    let diff_rel = format!("{BUNDLE_DIR}/DIFF.md");
    let mut diff_file = String::from("# Изменения предложения\n\n");
    if changes.is_empty() {
        diff_file.push_str("Изменений нет.\n");
    } else {
        for line in &changes {
            diff_file.push_str(&format!("- {line}\n"));
        }
        diff_file.push_str("\n```diff\n");
        diff_file.push_str(&diff_body);
        diff_file.push_str("```\n");
    }
    let diff_path = bundle.join(&diff_rel);
    std::fs::write(&diff_path, diff_file)
        .map_err(|err| format!("{}: {err}", diff_path.display()))?;

    let verified = match input.probe {
        Some(probe) => Verification {
            finished: probe.finished(),
            empty: probe.empty(),
            steps: probe.steps,
            evidence: probe
                .evidence
                .as_deref()
                .and_then(|path| relative(bundle, path)),
        },
        None => Verification {
            finished: false,
            empty: true,
            steps: 0,
            evidence: None,
        },
    };

    let gate = match input.eval {
        Some(eval) => {
            let baseline_results_id = read_id(&eval.baseline_results)?;
            let candidate_results_id = read_id(&eval.candidate_results)?;
            Some(GateRef {
                suite: relative(bundle, &eval.suite_path)
                    .ok_or_else(|| "suite EVAL Gate вне каталога предложения".to_string())?,
                baseline_results: relative(bundle, &eval.baseline_results)
                    .ok_or_else(|| "baseline results вне каталога предложения".to_string())?,
                candidate_results: relative(bundle, &eval.candidate_results)
                    .ok_or_else(|| "candidate results вне каталога предложения".to_string())?,
                report_json: relative(bundle, &eval.report_json),
                report_md: relative(bundle, &eval.report_md),
                verdict: eval.verdict().to_string(),
                suite_id: eval.suite_id.clone(),
                suite_version: eval.suite_version.clone(),
                suite_content_id: eval.suite_content_id.clone(),
                baseline_results_id,
                candidate_results_id,
            })
        }
        None => None,
    };

    let root = std::fs::canonicalize(input.root)
        .map_err(|err| format!("{}: {err}", input.root.display()))?;
    let task_rel = "task.md".to_string();
    let record = Proposal {
        schema_version: SCHEMA_VERSION,
        run: input.run.to_string(),
        root: root.to_string_lossy().into_owned(),
        created_at: timestamp_now(),
        task_text: input.task_text.to_string(),
        task: task_rel,
        base: TreeRef {
            id: base_id,
            tree: format!("{BUNDLE_DIR}/base/{HARNESS_DIR}"),
        },
        candidate: candidate_id.map(|id| TreeRef {
            id,
            tree: format!("{BUNDLE_DIR}/tree/{HARNESS_DIR}"),
        }),
        verified,
        gate,
        manifest,
        instructions,
        instructions_error: input.instructions_error,
        diff: diff_rel,
        changes,
        acceptable: input.acceptable,
        refusal: input.refusal,
        lesson: input.lesson.to_string(),
        acceptance: Acceptance::default(),
    };
    write_record(bundle, &record)?;
    Ok(record)
}

fn read_id(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(eval_gate::content_id(&bytes))
}

fn write_record(bundle: &Path, record: &Proposal) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(record).map_err(|err| format!("proposal.json: {err}"))?;
    let dir = bundle.join(BUNDLE_DIR);
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let path = dir.join(PROPOSAL_FILE);
    std::fs::write(&path, format!("{text}\n")).map_err(|err| format!("{}: {err}", path.display()))
}

/// A path relative to the iteration directory, with forward slashes. `None` when it is outside.
fn relative(bundle: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(bundle).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// A loaded and structurally verified bundle: the record, the frozen trees, and the gate verdict
/// recomputed from the frozen suite and results.
pub struct Loaded {
    pub bundle_root: PathBuf,
    pub record: Proposal,
    pub base_tree: Tree,
    pub candidate_tree: Option<Tree>,
    pub gate: Option<GateCheck>,
}

/// The gate as `accept` and `show` see it: recomputed now, not read from the stored verdict.
#[derive(Debug, Clone)]
pub struct GateCheck {
    pub verdict: Verdict,
    /// A PASS that measured every case and agreed with the stored record. The only verdict that
    /// opens acceptance.
    pub pass: bool,
    pub problems: Vec<String>,
    pub unmeasured: Vec<String>,
}

/// Read and verify a bundle. Every persisted path is resolved inside the iteration directory and
/// every frozen tree is checked against the id the record claims for it, so a tampered or partial
/// bundle fails closed before `show` prints anything or `accept` looks at the working tree.
pub fn load(root: &Path, run: &str) -> Result<Loaded, String> {
    validate_run_id(run)?;
    let root = std::fs::canonicalize(root).map_err(|err| format!("{}: {err}", root.display()))?;
    let runs = root.join(RUNS_DIR);
    let runs_root =
        std::fs::canonicalize(&runs).map_err(|err| format!("{}: {err}", runs.display()))?;
    let bundle_candidate = runs.join(run).join(RECURSION_DIR);
    let bundle_root = std::fs::canonicalize(&bundle_candidate)
        .map_err(|err| format!("прогон `{run}` не найден: {err}"))?;
    if !bundle_root.starts_with(&runs_root) {
        return Err(format!(
            "прогон `{run}` указывает за пределы `{}`",
            runs.display()
        ));
    }

    let record_path = resolve_inside(&bundle_root, &format!("{BUNDLE_DIR}/{PROPOSAL_FILE}"))?;
    let text = std::fs::read_to_string(&record_path)
        .map_err(|err| format!("{}: {err}", record_path.display()))?;
    let record: Proposal = serde_json::from_str(&text)
        .map_err(|err| format!("{PROPOSAL_FILE}: не разобран по схеме: {err}"))?;
    if record.schema_version != SCHEMA_VERSION {
        return Err(format!(
            "proposal.json: schema_version {} не поддерживается (ожидается {SCHEMA_VERSION})",
            record.schema_version
        ));
    }
    if record.run != run {
        return Err(format!(
            "proposal.json: предложение `{}` лежит в прогоне `{run}`",
            record.run
        ));
    }
    let canonical_root = root.to_string_lossy().into_owned();
    if record.root != canonical_root {
        return Err(format!(
            "предложение сделано для корня `{}`, а не для `{canonical_root}` — приёмка под другим \
             root запрещена",
            record.root
        ));
    }

    resolve_inside(&bundle_root, &record.task)?;
    resolve_inside(&bundle_root, &record.diff)?;
    let base_tree = read_tree(&bundle_root, &record.base)?;
    let candidate_tree = match &record.candidate {
        Some(candidate) => Some(read_tree(&bundle_root, candidate)?),
        None => None,
    };
    check_file(
        &bundle_root,
        record.manifest.copy.as_deref(),
        &record.manifest.content_id,
    )?;
    if let Some(instructions) = &record.instructions {
        // The path is relative to the project root; it still has to be a normalised relative path
        // before `accept` joins it to the root.
        normalize_rel(&instructions.path)
            .map_err(|err| format!("project_instructions: {err}; предложение неприемлемо"))?;
        if let Some(copy) = instructions.copy.as_deref() {
            check_file(&bundle_root, Some(copy), &instructions.content_id)?;
        } else if instructions.content_id != "missing" {
            return Err("project_instructions: копия отсутствует у непустого файла".to_string());
        }
    }
    if let Some(gate) = &record.gate {
        for path in [&gate.suite, &gate.baseline_results, &gate.candidate_results] {
            resolve_inside(&bundle_root, path)?;
        }
        for path in [&gate.report_json, &gate.report_md].into_iter().flatten() {
            resolve_inside(&bundle_root, path)?;
        }
    }
    if let Some(evidence) = &record.verified.evidence {
        resolve_inside(&bundle_root, evidence)?;
    }

    let gate = recompute_gate(&bundle_root, &record)?;
    Ok(Loaded {
        bundle_root,
        record,
        base_tree,
        candidate_tree,
        gate,
    })
}

fn check_file(bundle: &Path, copy: Option<&str>, expected: &str) -> Result<(), String> {
    let Some(copy) = copy else {
        return Err("копия файла отсутствует в записи предложения".to_string());
    };
    let path = resolve_inside(bundle, copy)?;
    let bytes = std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let id = eval_gate::content_id(&bytes);
    if id != expected {
        return Err(format!(
            "`{copy}` изменён после предложения: content id `{id}` вместо `{expected}`"
        ));
    }
    Ok(())
}

fn read_tree(bundle: &Path, tree: &TreeRef) -> Result<Tree, String> {
    let dir = resolve_inside(bundle, &tree.tree)?;
    if !dir.is_dir() {
        return Err(format!("{}: не каталог", dir.display()));
    }
    let loaded = Tree::load(&dir)?;
    let id = version_id(&loaded);
    if id != tree.id {
        return Err(format!(
            "дерево `{}` изменено после предложения: id `{id}` вместо `{}`",
            tree.tree, tree.id
        ));
    }
    Ok(loaded)
}

/// Recompute the gate from the frozen suite and results. The stored `verdict` string is compared
/// with the fresh one: a mismatch means the bundle's record and its evidence disagree, which is a
/// refusal rather than a reason to pick one.
fn recompute_gate(bundle: &Path, record: &Proposal) -> Result<Option<GateCheck>, String> {
    let Some(gate) = &record.gate else {
        return Ok(None);
    };
    let suite_path = resolve_inside(bundle, &gate.suite)?;
    let baseline_path = resolve_inside(bundle, &gate.baseline_results)?;
    let candidate_path = resolve_inside(bundle, &gate.candidate_results)?;

    let suite = eval_gate::load_suite(&suite_path)?;
    if suite.suite.id != gate.suite_id
        || suite.suite.version != gate.suite_version
        || suite.content_id() != gate.suite_content_id
    {
        return Err(format!(
            "suite изменена после предложения: `{}` `{}` content `{}` вместо `{}` `{}` content `{}`",
            suite.suite.id,
            suite.suite.version,
            suite.content_id(),
            gate.suite_id,
            gate.suite_version,
            gate.suite_content_id
        ));
    }
    for (path, side) in [(&baseline_path, "baseline"), (&candidate_path, "candidate")] {
        let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
        let id = eval_gate::content_id(&bytes);
        let expected = if side == "baseline" {
            &gate.baseline_results_id
        } else {
            &gate.candidate_results_id
        };
        if id != *expected {
            return Err(format!(
                "результаты {side} изменены после предложения: content id `{id}` вместо `{expected}`"
            ));
        }
    }

    let report = eval_gate::run(&suite_path, &baseline_path, &candidate_path);
    let mut problems = Vec::new();
    if report.verdict.as_str() != gate.verdict {
        problems.push(format!(
            "записанный вердикт {} не совпадает с пересчитанным {}",
            gate.verdict,
            report.verdict.as_str()
        ));
    }
    let base_runner = report
        .inputs
        .baseline
        .runner
        .as_ref()
        .map(|runner| runner.harness.as_str());
    if base_runner != Some(record.base.id.as_str()) {
        problems.push(format!(
            "результаты baseline сняты с дерева `{}`, а база предложения `{}`",
            base_runner.unwrap_or("(не указано)"),
            record.base.id
        ));
    }
    if let Some(candidate) = &record.candidate {
        let candidate_runner = report
            .inputs
            .candidate
            .runner
            .as_ref()
            .map(|runner| runner.harness.as_str());
        if candidate_runner != Some(candidate.id.as_str()) {
            problems.push(format!(
                "результаты candidate сняты с дерева `{}`, а кандидат предложения `{}`",
                candidate_runner.unwrap_or("(не указано)"),
                candidate.id
            ));
        }
    }
    let unmeasured: Vec<String> = report
        .cases
        .iter()
        .filter(|case| {
            let missing = |side: &Option<eval_gate::SideReport>| {
                side.as_ref()
                    .is_none_or(|side| side.effective == eval_gate::Outcome::Error)
            };
            missing(&case.baseline) || missing(&case.candidate)
        })
        .map(|case| case.id.clone())
        .collect();
    let pass = report.verdict == Verdict::Pass && unmeasured.is_empty() && problems.is_empty();
    Ok(Some(GateCheck {
        verdict: report.verdict,
        pass,
        problems,
        unmeasured,
    }))
}

/// The review a person reads: what the proposal would change, on which ids, with the gate
/// recomputed now. Reads the project only to warn about drift; it writes nothing and calls no
/// model.
pub fn show(root: &Path, run: &str) -> Result<String, String> {
    let loaded = load(root, run)?;
    let record = &loaded.record;
    let mut out = String::new();
    out.push_str(&format!("# Предложение `{run}`\n\n"));
    out.push_str(&format!(
        "- путь: `{}`\n",
        loaded
            .bundle_root
            .join(BUNDLE_DIR)
            .join(PROPOSAL_FILE)
            .display()
    ));
    out.push_str(&format!("- задача: {}\n", first_line(&record.task_text)));
    out.push_str(&format!(
        "- база: `{}` ({} файлов)\n",
        record.base.id,
        loaded.base_tree.len()
    ));
    match &record.candidate {
        Some(candidate) => out.push_str(&format!(
            "- кандидат: `{}` ({} файлов)\n",
            candidate.id,
            loaded.candidate_tree.as_ref().map(Tree::len).unwrap_or(0)
        )),
        None => out.push_str("- кандидат: отсутствует\n"),
    }
    out.push_str(&format!(
        "- проверено собственным прогоном: {}\n",
        if record.verified.finished && !record.verified.empty {
            "да"
        } else {
            "нет"
        }
    ));
    let gate = loaded.gate.as_ref();
    out.push_str(&format!(
        "- EVAL Gate (пересчитан): {}\n",
        gate.map(|gate| gate.verdict.as_str())
            .unwrap_or("не проверялся")
    ));
    if let Some(gate) = gate {
        if !gate.unmeasured.is_empty() {
            out.push_str(&format!(
                "- не измерены кейсы: {}\n",
                gate.unmeasured.join(", ")
            ));
        }
        for problem in &gate.problems {
            out.push_str(&format!("- несогласованность: {problem}\n"));
        }
    }
    if let Some(gate_ref) = &record.gate
        && let Some(report) = &gate_ref.report_json
    {
        out.push_str(&format!("- отчёт gate: `{report}`\n"));
    }
    if record.acceptance.accepted() {
        if record.acceptance.problems.is_empty() {
            out.push_str(&format!(
                "- принято: да ({}, `{}`)\n",
                record.acceptance.accepted_at.as_deref().unwrap_or("—"),
                record.acceptance.tree.as_deref().unwrap_or("—")
            ));
        } else {
            out.push_str(&format!(
                "- принято: частично ({}, `{}`); не завершено:\n",
                record.acceptance.accepted_at.as_deref().unwrap_or("—"),
                record.acceptance.tree.as_deref().unwrap_or("—")
            ));
            for problem in &record.acceptance.problems {
                out.push_str(&format!("  - {problem}\n"));
            }
        }
    } else {
        out.push_str("- принято: нет\n");
    }

    // The same readiness `accept` checks before it touches the working tree, so `show` never
    // prints "приемлемо: да" for a bundle that `accept` already knows it must refuse.
    let refusal = acceptance_refusal(&loaded);
    match &refusal {
        None => out.push_str("- приемлемо: да\n"),
        Some(why) => out.push_str(&format!("- приемлемо: нет — {why}\n")),
    }

    // The file list is recomputed from the frozen trees, like the diff: a stored summary is a
    // convenience, not the thing the person is deciding to write.
    let changes = match &loaded.candidate_tree {
        Some(candidate) => crate::improve::diff_of(&loaded.base_tree, candidate),
        None => Vec::new(),
    };
    out.push_str("\n## Файлы\n\n");
    if changes.is_empty() {
        out.push_str("Изменений нет.\n");
    } else {
        for line in &changes {
            out.push_str(&format!("- {line}\n"));
        }
    }

    out.push_str("\n## Точный diff\n\n");
    if record.candidate.is_none() {
        out.push_str("Изменений нет: композиции не было.\n");
    } else {
        let diff = diff_text(&loaded.base_tree, loaded.candidate_tree.as_ref().unwrap());
        if diff.is_empty() {
            out.push_str("Изменений нет.\n");
        } else {
            out.push_str("```diff\n");
            out.push_str(&diff);
            out.push_str("```\n");
        }
    }

    // An accepted proposal is supposed to differ from its base: the working tree was changed by
    // that very acceptance, so drift warnings would be describing the intended result.
    let warnings = if record.acceptance.accepted() {
        Vec::new()
    } else {
        drift_warnings(root, record)
    };
    if !warnings.is_empty() {
        out.push_str("\n## Предупреждения\n\n");
        for warning in &warnings {
            out.push_str(&format!("- {warning}\n"));
        }
    }

    out.push_str("\n## Как принять\n\n");
    if record.acceptance.accepted() {
        out.push_str("Предложение уже принято; повторная приёмка безопасно подтвердит это, ничего не меняя.\n");
    } else if refusal.is_none() {
        out.push_str(&format!(
            "`harness promote review --run {run}` — только review, без записи. Приёмка читает \
             пароль владельца со stdin и пишет ровно показанное дерево: новой генерации при \
             приёмке нет.\n\n\
             `harness proposal accept --run {run} --expect-candidate {}` — тот же путь (пароль со \
             stdin). Без owner store запись отказывает `OWNER_AUTH_NOT_CONFIGURED`.\n",
            record
                .candidate
                .as_ref()
                .map(|candidate| candidate.id.as_str())
                .unwrap_or("—")
        ));
    } else {
        out.push_str(
            "Принять это предложение нельзя: в нём нет проверенной композиции или EVAL Gate не \
             PASS. Материалы сохранены для разбора.\n",
        );
    }
    out.push_str(
        "\nГраницы: bundle и evidence не подписаны криптографически, это локальная проверка; \
         один прогон на версию — модельный шум, а не статистика.\n",
    );
    Ok(out)
}

fn refusal_reason(loaded: &Loaded, gate: Option<&GateCheck>) -> String {
    let record = &loaded.record;
    if record.instructions_error.is_some() {
        return record.instructions_error.clone().unwrap_or_default();
    }
    if record.candidate.is_none() {
        return record
            .refusal
            .clone()
            .unwrap_or_else(|| "композиции нет".to_string());
    }
    if !record.verified.finished || record.verified.empty {
        return "прогон композиции не завершён — проверять нечего".to_string();
    }
    match gate {
        None => "EVAL Gate не проверялся".to_string(),
        Some(gate) if gate.pass => record.refusal.clone().unwrap_or_else(|| "нет".to_string()),
        Some(gate) => {
            if !gate.unmeasured.is_empty() {
                format!(
                    "EVAL Gate {}: не измерены кейсы {}",
                    gate.verdict.as_str(),
                    gate.unmeasured.join(", ")
                )
            } else if !gate.problems.is_empty() {
                format!(
                    "EVAL Gate {}: {}",
                    gate.verdict.as_str(),
                    gate.problems.join("; ")
                )
            } else {
                format!("EVAL Gate {}", gate.verdict.as_str())
            }
        }
    }
}

/// The reasons `accept` would refuse right now, in the order a person should read them.
pub(crate) fn acceptance_refusal(loaded: &Loaded) -> Option<String> {
    let record = &loaded.record;
    if record.instructions_error.is_some() {
        return record.instructions_error.clone();
    }
    if record.instructions.is_none() {
        return Some("project_instructions не заморожены — приёмка по ним невозможна".to_string());
    }
    if !record.acceptable {
        return Some(
            record
                .refusal
                .clone()
                .unwrap_or_else(|| "предложение помечено неприемлемым".to_string()),
        );
    }
    if record.candidate.is_none() {
        return Some(
            record
                .refusal
                .clone()
                .unwrap_or_else(|| "композиции нет — принимать нечего".to_string()),
        );
    }
    if !record.verified.finished || record.verified.empty {
        return Some(
            "прогон композиции не завершён или ничего не сделал — принимать нечего".to_string(),
        );
    }
    if !evidence_completed(&loaded.bundle_root, &record.verified) {
        return Some("evidence проверочного прогона отсутствует или не завершён".to_string());
    }
    match &loaded.gate {
        None => {
            return Some("EVAL Gate не проверялся — приёмка без вердикта запрещена".to_string());
        }
        Some(gate) if !gate.pass => return Some(refusal_reason(loaded, Some(gate))),
        Some(_) => {}
    }
    None
}

/// Whether the composed probe left a completed rollout: a non-empty markdown turn plus the `.done`
/// sidecar `Run::end_turn` writes after the answer. The stored booleans say what the iteration saw;
/// this says the transcript it saw is still there.
fn evidence_completed(bundle: &Path, verification: &Verification) -> bool {
    let Some(evidence) = &verification.evidence else {
        return false;
    };
    let Ok(dir) = resolve_inside(bundle, evidence) else {
        return false;
    };
    let rollouts = dir.join("rollouts");
    let Ok(entries) = std::fs::read_dir(&rollouts) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let completed = path.with_extension(crate::runs::COMPLETION_EXT);
        let completed = std::fs::metadata(&completed)
            .map(|metadata| metadata.is_file() && metadata.len() > 0)
            .unwrap_or(false);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let non_empty = std::fs::metadata(&path)
            .map(|metadata| metadata.is_file() && metadata.len() > 0)
            .unwrap_or(false);
        if completed && non_empty && text.contains("## Ответ") {
            return true;
        }
    }
    false
}

/// What one accept did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// The frozen tree was written into the working harness and the library/report/lesson agree.
    Applied { tree: String },
    /// The working harness already holds exactly the frozen candidate: a repeated accept is
    /// idempotent when it can prove that, and only then.
    Already { tree: String },
    /// The working tree was swapped, but a later step (library copy, report, lesson, metadata)
    /// failed. The tree really is accepted; the caller must say so instead of "nothing accepted".
    Partial { tree: String, problems: Vec<String> },
}

impl Accepted {
    pub fn line(&self) -> String {
        match self {
            Accepted::Applied { tree } => format!("принято: `{tree}`"),
            Accepted::Already { tree } => {
                format!("уже принято: рабочее дерево совпадает с `{tree}`, ничего не менялось")
            }
            Accepted::Partial { tree, problems } => {
                let mut text = format!(
                    "частично принято: рабочее дерево записано (`{tree}`), но не всё сохранено:"
                );
                for problem in problems {
                    text.push_str(&format!("\n- {problem}"));
                }
                text.push_str(
                    "\nПовторите `harness proposal accept` — шаги идемпотентны и завершат \
                     сохранение.",
                );
                text
            }
        }
    }
}

/// Accept exactly the reviewed tree, with no model call and no new composition.
///
/// The pre-write checks are the contract: the expected id must match, the bundle must be intact,
/// the gate must recompute to a PASS that measured every case, the candidate must still validate
/// against the frozen manifest and instructions, every changed path must still be inside the
/// manifest's `editable` surface, and the working tree and configuration inputs must still be the
/// baseline the iteration measured.
pub(crate) fn accept_loaded(root: &Path, loaded: &Loaded, via: &str) -> Result<Accepted, String> {
    let record = &loaded.record;
    let candidate = record
        .candidate
        .as_ref()
        .ok_or_else(|| "в предложении нет композиции — принимать нечего".to_string())?;
    if let Some(why) = acceptance_refusal(loaded) {
        return Err(format!("{why} — ничего не принято"));
    }
    let Some(candidate_tree) = &loaded.candidate_tree else {
        return Err("замороженное дерево кандидата отсутствует — ничего не принято".to_string());
    };

    let manifest_bytes = read_copy(&loaded.bundle_root, &record.manifest)?;
    let manifest = parse_manifest(&manifest_bytes)?;
    let (instructions_path, instructions_bytes) = frozen_instructions(loaded)?;
    let instructions_text = instructions_bytes
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default();

    check(candidate_tree, &manifest, instructions_text).map_err(|issues| {
        format!(
            "кандидат не проходит проверку харнесса: {} — ничего не принято",
            issues.join("; ")
        )
    })?;
    if let Some(conflict) = editable_conflict(&manifest, &loaded.base_tree, candidate_tree) {
        return Err(format!("{conflict} — ничего не принято"));
    }

    // A repeated accept is safe when the metadata already says accepted and the tree still matches.
    // If the library copy or lesson is missing (an earlier partial failure, or someone removed
    // them), the same idempotent finalization repairs it; a healthy repeat writes nothing at all.
    let library_root = Path::new(&record.root);
    if record.acceptance.accepted() {
        if !already_current(root, record, candidate_tree)? {
            return Err(format!(
                "предложение уже принято, но рабочее дерево не совпадает с `{}` — ничего не принято",
                candidate.id
            ));
        }
        let library_ok = library_state(library_root, candidate_tree)?;
        let lesson_ok = lesson_path(library_root, &record.task_text).is_file();
        if library_ok == LibraryState::Present && lesson_ok && record.acceptance.problems.is_empty()
        {
            return Ok(Accepted::Already {
                tree: candidate.id.clone(),
            });
        }
        let problems = finalize_acceptance(loaded, via, true);
        return Ok(if problems.is_empty() {
            Accepted::Already {
                tree: candidate.id.clone(),
            }
        } else {
            Accepted::Partial {
                tree: candidate.id.clone(),
                problems,
            }
        });
    }
    if already_current(root, record, candidate_tree)? {
        let problems = finalize_acceptance(loaded, via, true);
        return Ok(if problems.is_empty() {
            Accepted::Already {
                tree: candidate.id.clone(),
            }
        } else {
            Accepted::Partial {
                tree: candidate.id.clone(),
                problems,
            }
        });
    }

    // Preflight the durable copy before touching the working tree: a foreign version with the same
    // id must be refused while `.harness` is still the measured baseline.
    library_state(library_root, candidate_tree)
        .map_err(|err| format!("{err} — ничего не принято"))?;

    let harness_root = std::fs::canonicalize(root)
        .map_err(|err| format!("{}: {err}", root.display()))?
        .join(HARNESS_DIR);
    let baseline = BaselineSnapshot {
        tree: loaded.base_tree.clone(),
        manifest: manifest_bytes,
        instructions_path,
        instructions: instructions_bytes,
    };
    match crate::improve::accept_if_unchanged(&harness_root, &baseline, candidate_tree)? {
        crate::improve::Acceptance::Applied => {
            let problems = finalize_acceptance(loaded, via, true);
            Ok(if problems.is_empty() {
                Accepted::Applied {
                    tree: candidate.id.clone(),
                }
            } else {
                Accepted::Partial {
                    tree: candidate.id.clone(),
                    problems,
                }
            })
        }
        crate::improve::Acceptance::BaselineChanged { expected, found } => Err(format!(
            "baseline changed: рабочая база `{found}` не совпадает с проверенной `{expected}` — \
             ничего не принято"
        )),
        crate::improve::Acceptance::BaselineUnreadable { reason } => {
            Err(format!("baseline unreadable: {reason} — ничего не принято"))
        }
        crate::improve::Acceptance::InputChanged {
            file,
            expected,
            found,
        } => Err(format!(
            "input changed: {file} (`{found}` вместо `{expected}`) — ничего не принято"
        )),
    }
}

pub(crate) fn read_copy(bundle: &Path, file: &FileRef) -> Result<Vec<u8>, String> {
    let copy = file
        .copy
        .as_deref()
        .ok_or_else(|| format!("{}: копия отсутствует", file.path))?;
    let path = resolve_inside(bundle, copy)?;
    std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))
}

pub(crate) fn frozen_instructions(loaded: &Loaded) -> Result<(PathBuf, Option<Vec<u8>>), String> {
    let root = Path::new(&loaded.record.root);
    let Some(instructions) = &loaded.record.instructions else {
        return Err("project_instructions не заморожены — приёмка по ним невозможна".to_string());
    };
    let path = root.join(normalize_rel(&instructions.path)?);
    let bytes = match &instructions.copy {
        Some(_) => Some(read_copy(&loaded.bundle_root, instructions)?),
        None => None,
    };
    Ok((path, bytes))
}

fn parse_manifest(bytes: &[u8]) -> Result<Manifest, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| format!(".harness/{MANIFEST_FILE}: не UTF-8: {err}"))?;
    serde_norway::from_str(text)
        .map_err(|err| format!(".harness/{MANIFEST_FILE}: не разобран по схеме: {err}"))
}

/// Changed paths must be inside the editable surface the manifest declared when the proposal was
/// made. `check` validates the candidate as a harness; this checks that the composer stayed inside
/// the surface an editor is limited to.
fn editable_conflict(manifest: &Manifest, base: &Tree, candidate: &Tree) -> Option<String> {
    if manifest.editable.is_empty() {
        return None;
    }
    let mut changed = Vec::new();
    for (path, body) in candidate.iter() {
        match base.get(path) {
            Some(old) if old == body => {}
            _ => changed.push(path.clone()),
        }
    }
    for path in base.paths() {
        if !candidate.contains(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed.dedup();
    for path in changed {
        if !manifest
            .editable
            .iter()
            .any(|pattern| glob_matches(pattern, &path))
        {
            return Some(format!(
                "изменён путь `{path}` вне editable ({})",
                manifest.editable.join(", ")
            ));
        }
    }
    None
}

/// Whether the working harness already is the frozen candidate and its configuration inputs are
/// the frozen ones. Proves a repeated accept from the files, not from the stored status.
fn already_current(root: &Path, record: &Proposal, candidate: &Tree) -> Result<bool, String> {
    let root = std::fs::canonicalize(root).map_err(|err| format!("{}: {err}", root.display()))?;
    let harness_root = root.join(HARNESS_DIR);
    let current = match Tree::load(&harness_root) {
        Ok(current) => current,
        Err(_) => return Ok(false),
    };
    if version_id(&current)
        != record
            .candidate
            .as_ref()
            .map(|c| c.id.as_str())
            .unwrap_or("")
    {
        return Ok(false);
    }
    if version_id(&current) != version_id(candidate) {
        return Ok(false);
    }
    let manifest = std::fs::read(harness_root.join(MANIFEST_FILE)).unwrap_or_default();
    if eval_gate::content_id(&manifest) != record.manifest.content_id {
        return Ok(false);
    }
    if let Some(instructions) = &record.instructions {
        let path = root.join(normalize_rel(&instructions.path)?);
        let bytes = std::fs::read(path).ok();
        let id = bytes
            .as_deref()
            .map(eval_gate::content_id)
            .unwrap_or_else(|| "missing".to_string());
        if id != instructions.content_id {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The durable copy of an accepted tree: `library/harness/trees/<version id>/`.
///
/// Service state (`harness.yaml`, `.harness/undo/`) is not part of a version and is never copied:
/// the library keeps what can be restored, not a snapshot of local undo history.
fn version_tree(tree: &Tree) -> Result<Tree, String> {
    let mut version = Tree::default();
    for (path, body) in tree.iter() {
        if crate::improve::is_service(path) {
            continue;
        }
        version.insert(path, body.clone())?;
    }
    Ok(version)
}

/// Resolve `library/harness/trees` under the project root, refusing a path that has been replaced
/// by a symlink out of the root. With `create`, the directory is created first.
fn library_trees(root: &Path, create: bool) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(root).map_err(|err| format!("{}: {err}", root.display()))?;
    let library = root
        .join(crate::memory::LIBRARY_DIR)
        .join("harness")
        .join("trees");
    if create {
        std::fs::create_dir_all(&library).map_err(|err| format!("{}: {err}", library.display()))?;
    }
    if let Ok(path) = std::fs::canonicalize(&library) {
        if !path.starts_with(&root) {
            return Err(format!(
                "{} указывает за пределы проекта",
                library.display()
            ));
        }
        if !path.is_dir() {
            return Err(format!("{} занят не каталогом", library.display()));
        }
        return Ok(path);
    }
    // The trees directory does not exist yet. Check the nearest existing ancestor so a symlinked
    // `library/harness` cannot redirect the copy outside the project once it is created, and a
    // file in the way is refused before the working tree is touched.
    let mut probe = library.as_path();
    while let Some(parent) = probe.parent() {
        probe = parent;
        if let Ok(path) = std::fs::canonicalize(probe) {
            if !path.starts_with(&root) {
                return Err(format!("{} указывает за пределы проекта", probe.display()));
            }
            if !path.is_dir() {
                return Err(format!("{} занят не каталогом", probe.display()));
            }
            break;
        }
    }
    Ok(library)
}

/// Resolve `library/harness` under the project root, with the same symlink-escape check as the
/// tree store: the lesson is written next to the durable tree and must not leave the project.
fn library_harness(root: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(root).map_err(|err| format!("{}: {err}", root.display()))?;
    let library = root.join(crate::memory::LIBRARY_DIR).join("harness");
    std::fs::create_dir_all(&library).map_err(|err| format!("{}: {err}", library.display()))?;
    let library =
        std::fs::canonicalize(&library).map_err(|err| format!("{}: {err}", library.display()))?;
    if !library.starts_with(&root) || !library.is_dir() {
        return Err(format!(
            "{} указывает за пределы проекта",
            library.display()
        ));
    }
    Ok(library)
}

/// Whether the library already holds this version, and with the same content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryState {
    Missing,
    Present,
}

fn library_state(root: &Path, tree: &Tree) -> Result<LibraryState, String> {
    let library = library_trees(root, false)?;
    let id = version_id(tree);
    let target = library.join(&id);
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(LibraryState::Missing),
        Err(err) => return Err(format!("{}: {err}", target.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "library/harness/trees/{id} — символическая ссылка, не дерево"
        ));
    }
    if !meta.is_dir() {
        return Err(format!("library/harness/trees/{id} занят не каталогом"));
    }
    let existing =
        Tree::load(&target).map_err(|err| format!("library/harness/trees/{id}: {err}"))?;
    if version_tree(&existing)? == version_tree(tree)? {
        Ok(LibraryState::Present)
    } else {
        Err(format!(
            "дерево `{id}` уже есть в library/harness/trees и отличается от принятого — не \
             перезаписываю чужую версию"
        ))
    }
}

/// Store the version-bearing part of `tree` under `library/harness/trees/<id>/`. Idempotent: an
/// identical version is left untouched; a different version with the same id is refused.
pub(crate) fn store_library_tree(root: &Path, tree: &Tree) -> Result<(), String> {
    match library_state(root, tree)? {
        LibraryState::Present => Ok(()),
        LibraryState::Missing => {
            let library = library_trees(root, true)?;
            let id = version_id(tree);
            let version = version_tree(tree)?;
            let stamp = format!(
                "{}-{}-{}",
                std::process::id(),
                timestamp_now(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|since| since.as_nanos())
                    .unwrap_or(0)
            );
            let temp = library.join(format!(".tmp-{id}-{stamp}"));
            if temp.exists() {
                let _ = std::fs::remove_dir_all(&temp);
            }
            let written = write_tree(&temp, &version).and_then(|()| {
                std::fs::rename(&temp, library.join(&id))
                    .map_err(|err| format!("library/harness/trees/{id}: {err}"))
            });
            if let Err(err) = written {
                let _ = std::fs::remove_dir_all(&temp);
                return Err(err);
            }
            let stored = Tree::load(&library.join(&id))
                .map_err(|err| format!("library/harness/trees/{id}: {err}"))?;
            if stored != version {
                return Err(format!(
                    "library/harness/trees/{id}: записанное дерево не совпало с принятым"
                ));
            }
            Ok(())
        }
    }
}

fn lesson_path(root: &Path, task: &str) -> PathBuf {
    root.join(crate::memory::LIBRARY_DIR)
        .join("harness")
        .join(format!("{}.md", crate::memory::slugify(task)))
}

/// Write the acceptance into the bundle metadata and report, store the accepted tree in the
/// library, and (for the explicit command) leave the lesson. Every step is idempotent; a step that
/// fails after the swap is collected instead of aborting the others, because the working tree has
/// already changed and the caller must be able to report a partial success rather than "nothing
/// was accepted".
fn finalize_acceptance(loaded: &Loaded, via: &str, write_lesson: bool) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(tree) = loaded
        .record
        .candidate
        .as_ref()
        .map(|candidate| candidate.id.clone())
    else {
        return vec!["в предложении нет кандидата".to_string()];
    };
    let root = Path::new(&loaded.record.root);
    let Some(candidate_tree) = &loaded.candidate_tree else {
        return vec!["замороженное дерево кандидата отсутствует".to_string()];
    };
    let mut record = loaded.record.clone();
    let first = !record.acceptance.accepted();
    let had_problems = !record.acceptance.problems.is_empty();

    // The tree copy is the durable record: it is what makes the accepted version survive `runs/`.
    if let Err(err) = store_library_tree(root, candidate_tree) {
        problems.push(format!("дерево не сохранено в библиотеке: {err}"));
    }

    let at = timestamp_now();
    record.acceptance = Acceptance {
        status: "accepted".to_string(),
        accepted_at: Some(at.clone()),
        tree: Some(tree.clone()),
        via: Some(via.to_string()),
        problems: problems.clone(),
    };
    if let Err(err) = annotate_report(&loaded.bundle_root, &tree, &at, via) {
        problems.push(format!("REPORT.md не обновлён: {err}"));
    }
    if write_lesson
        && (first || had_problems || !problems.is_empty())
        && let Err(err) = write_lesson_record(loaded, &record)
    {
        problems.push(format!("урок не записан: {err}"));
    }
    // Write the metadata last, with every problem known so far. If this write itself fails, the
    // proposed status remains and a repeated accept repairs it; the caller still reports the swap.
    record.acceptance.problems = problems.clone();
    if let Err(err) = write_record(&loaded.bundle_root, &record) {
        problems.push(format!("proposal.json не обновлён: {err}"));
    }
    problems
}

fn annotate_report(bundle: &Path, tree: &str, at: &str, via: &str) -> Result<(), String> {
    let path = bundle.join("REPORT.md");
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    // A partial accept may be retried; the section is written once, not once per attempt.
    if text.contains("## Приёмка") && text.contains(&format!("- дерево: `{tree}`")) {
        return Ok(());
    }
    let pending = "\nНе принято: рабочее дерево не менялось.\n";
    if text.contains(pending) {
        text = text.replace(
            pending,
            "\nПринято: дерево записано в рабочий харнесс (см. «Приёмка»).\n",
        );
    }
    text.push_str(&format!(
        "\n## Приёмка\n\n- принято: {at}\n- дерево: `{tree}`\n- способ: `{via}`\n"
    ));
    std::fs::write(&path, text).map_err(|err| format!("{}: {err}", path.display()))
}

fn write_lesson_record(loaded: &Loaded, record: &Proposal) -> Result<(), String> {
    let root = Path::new(&record.root);
    let library = library_harness(root)?;
    let cue = first_line(&record.task_text);
    let tree = record
        .candidate
        .as_ref()
        .map(|candidate| candidate.id.as_str())
        .unwrap_or("—");
    let path = library.join(format!("{}.md", crate::memory::slugify(&record.task_text)));
    // An iteration that was already applied wrote its full lesson (probes, change, result,
    // boundaries) before asking the owner. Promotion must not replace that record with a thinner
    // one: the durable copy and the accepted tree id are already in it.
    if path.is_file() {
        return Ok(());
    }
    let composer = record
        .lesson
        .split("основание композера: ")
        .nth(1)
        .and_then(|rest| rest.split("; границы").next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("не назван");
    let changes = if record.changes.is_empty() {
        "- ничего не менялось".to_string()
    } else {
        record
            .changes
            .iter()
            .map(|line| format!("- {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let text = format!(
        "# Харнесс: {}\n\ncue: {cue}\n\nурок: {}\n\n---\n\n\
         - принятое дерево: `{tree}`\n- копия: `library/harness/trees/{tree}`\n\
         - база: `{}`\n- предложение: `{}`\n\
         - EVAL Gate: PASS\n- приёмка: человек, `harness promote`\n\
         - композер: {composer}\n\n\
         ## Наблюдение\n\n- кандидат проверен собственным прогоном до приёмки\n\n\
         ## Изменение\n\n{changes}\n\n\
         ## Результат\n\n- {}\n\n\
         ## Границы\n\n\
         - Один прогон на версию и одна задача: поведение на другой задаче этой записью не \
         подтверждено.\n\
         - Приёмка не криптографически аттестована: bundle лежит в `runs/` и проверяется \
         локальными правилами, а не подписью.\n",
        crate::memory::slugify(&record.task_text),
        record.lesson,
        record.base.id,
        loaded.bundle_root.display(),
        record.lesson
    );
    std::fs::write(&path, text).map_err(|err| format!("{}: {err}", path.display()))
}
/// The warnings `show` prints when the project moved on after the proposal was frozen. They are
/// warnings rather than errors because reading a stale proposal is useful; `accept` re-checks the
/// same things and refuses.
fn drift_warnings(root: &Path, record: &Proposal) -> Vec<String> {
    let mut warnings = Vec::new();
    if let Ok(current) = Tree::load(&root.join(HARNESS_DIR)) {
        let id = version_id(&current);
        if id != record.base.id {
            warnings.push(format!(
                "рабочее дерево изменилось после предложения: `{id}` вместо базы `{}`; accept \
                 откажет",
                record.base.id
            ));
        }
    }
    let manifest = std::fs::read(root.join(HARNESS_DIR).join(MANIFEST_FILE)).ok();
    let manifest_id = manifest
        .as_deref()
        .map(eval_gate::content_id)
        .unwrap_or_else(|| "missing".to_string());
    if manifest_id != record.manifest.content_id {
        warnings.push(
            "`.harness/harness.yaml` изменился после предложения; accept откажет".to_string(),
        );
    }
    if let Some(instructions) = &record.instructions
        && let Ok(path) = normalize_rel(&instructions.path)
    {
        let bytes = std::fs::read(root.join(path)).ok();
        let id = bytes
            .as_deref()
            .map(eval_gate::content_id)
            .unwrap_or_else(|| "missing".to_string());
        if id != instructions.content_id {
            warnings.push(format!(
                "файл инструкций `{}` изменился после предложения; accept откажет",
                instructions.path
            ));
        }
    }
    warnings
}

/// A run id is one directory name under `runs/`: no separators, no `.` or `..`, nothing that could
/// name a path outside the runs directory before the canonical check even runs.
fn validate_run_id(run: &str) -> Result<(), String> {
    let normalized = normalize_rel(run).map_err(|_| format!("недопустимый run id: {run:?}"))?;
    if run == "." || run == ".." || normalized != run || run.contains('/') {
        return Err(format!("недопустимый run id: {run:?}"));
    }
    Ok(())
}

/// Resolve a persisted relative path inside the bundle and refuse anything that leaves it, whether
/// by `..`, an absolute path or a symlink. The path must exist: a missing piece is a partial
/// bundle, not an empty one.
pub(crate) fn resolve_inside(bundle: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = normalize_rel(rel)?;
    let joined = bundle.join(&rel);
    let root =
        std::fs::canonicalize(bundle).map_err(|err| format!("{}: {err}", bundle.display()))?;
    let path =
        std::fs::canonicalize(&joined).map_err(|err| format!("`{rel}` недоступен: {err}"))?;
    if !path.starts_with(&root) {
        return Err(format!("`{rel}` указывает за пределы предложения"));
    }
    Ok(path)
}

/// A unified diff between two trees: one hunk per group of changes, three lines of context, and a
/// marker when a side has no trailing newline. A file large enough to make the LCS table expensive
/// is shown as a whole-file replacement instead of silently summarised.
pub fn diff_text(base: &Tree, candidate: &Tree) -> String {
    let mut paths: Vec<&String> = base
        .paths()
        .chain(candidate.paths())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    paths.sort();
    paths.dedup();
    let mut out = String::new();
    for path in paths {
        let old = base.get(path);
        let new = candidate.get(path);
        if old == new {
            continue;
        }
        match (old, new) {
            (None, Some(new)) => {
                out.push_str(&format!("--- /dev/null\n+++ b/.harness/{path}\n"));
                out.push_str(&diff_body("", new));
            }
            (Some(old), None) => {
                out.push_str(&format!("--- a/.harness/{path}\n+++ /dev/null\n"));
                out.push_str(&diff_body(old, ""));
            }
            (Some(old), Some(new)) => {
                out.push_str(&format!("--- a/.harness/{path}\n+++ b/.harness/{path}\n"));
                out.push_str(&diff_body(old, new));
            }
            (None, None) => {}
        }
    }
    out
}

const CONTEXT: usize = 3;
/// Above this many lines on either side the LCS table is not worth its memory: the file is shown
/// as removed and re-added, which is still the exact content.
const MAX_DIFF_LINES: usize = 4_000;

fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

fn diff_body(old: &str, new: &str) -> String {
    let a = split_lines(old);
    let b = split_lines(new);
    let ops = if a.len() > MAX_DIFF_LINES || b.len() > MAX_DIFF_LINES {
        let mut ops = Vec::new();
        let (mut old_pos, mut new_pos) = (1, 1);
        for line in &a {
            ops.push(('-', line.clone(), old_pos, new_pos));
            old_pos += 1;
        }
        for line in &b {
            ops.push(('+', line.clone(), old_pos, new_pos));
            new_pos += 1;
        }
        ops
    } else {
        lcs_ops(&a, &b)
    };
    render_ops(&ops)
}

/// One edit script operation. `old_pos` and `new_pos` are the 1-based line numbers the op starts at
/// before it consumes anything, which is what the hunk header needs.
fn lcs_ops(a: &[String], b: &[String]) -> Vec<(char, String, usize, usize)> {
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    let (mut old_pos, mut new_pos) = (1, 1);
    while i < m && j < n {
        if a[i] == b[j] {
            ops.push((' ', a[i].clone(), old_pos, new_pos));
            i += 1;
            j += 1;
            old_pos += 1;
            new_pos += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(('-', a[i].clone(), old_pos, new_pos));
            i += 1;
            old_pos += 1;
        } else {
            ops.push(('+', b[j].clone(), old_pos, new_pos));
            j += 1;
            new_pos += 1;
        }
    }
    while i < m {
        ops.push(('-', a[i].clone(), old_pos, new_pos));
        i += 1;
        old_pos += 1;
    }
    while j < n {
        ops.push(('+', b[j].clone(), old_pos, new_pos));
        j += 1;
        new_pos += 1;
    }
    ops
}

fn render_ops(ops: &[(char, String, usize, usize)]) -> String {
    if ops.is_empty() {
        return String::new();
    }
    // A hunk is a change plus `CONTEXT` lines around it; two changes close enough that their
    // context would touch belong to the same hunk.
    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| op.0 != ' ')
        .map(|(index, _)| index)
        .collect();
    if changes.is_empty() {
        return String::new();
    }
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for index in changes {
        match hunks.last_mut() {
            Some((_, end)) if index <= *end + 1 + 2 * CONTEXT => *end = index,
            _ => hunks.push((index, index)),
        }
    }
    let mut out = String::new();
    for (first, last) in hunks {
        let start = first.saturating_sub(CONTEXT);
        let end = (last + CONTEXT + 1).min(ops.len());
        let hunk = &ops[start..end];
        let old_count = hunk.iter().filter(|op| op.0 != '+').count();
        let new_count = hunk.iter().filter(|op| op.0 != '-').count();
        let old_start = match hunk.iter().find(|op| op.0 != '+') {
            // Before the first added line there are this many old lines.
            Some(op) => op.2,
            None => hunk[0].2.saturating_sub(1),
        };
        let new_start = match hunk.iter().find(|op| op.0 != '-') {
            Some(op) => op.3,
            None => hunk[0].3.saturating_sub(1),
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in hunk {
            let line = &op.1;
            out.push(op.0);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if line.chars().count() > 120 {
        let kept: String = line.chars().take(120).collect();
        format!("{kept}…")
    } else if line.is_empty() {
        "—".to_string()
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(pairs: &[(&str, &str)]) -> Tree {
        let mut tree = Tree::default();
        for (path, body) in pairs {
            tree.insert(path, *body).expect("insert");
        }
        tree
    }

    #[test]
    fn a_diff_shows_the_exact_change_with_context() {
        let base = tree(&[("systemprompt.md", "a\nb\nc\nd\n")]);
        let candidate = tree(&[("systemprompt.md", "a\nB\nc\nd\n")]);
        let diff = diff_text(&base, &candidate);
        assert!(diff.contains("--- a/.harness/systemprompt.md"), "{diff}");
        assert!(diff.contains("+++ b/.harness/systemprompt.md"), "{diff}");
        assert!(diff.contains("-b\n"), "{diff}");
        assert!(diff.contains("+B\n"), "{diff}");
        assert!(diff.contains(" a\n"), "{diff}");
    }

    #[test]
    fn an_added_and_a_deleted_file_are_named() {
        let base = tree(&[("old.md", "x\n")]);
        let candidate = tree(&[("new.md", "y\n")]);
        let diff = diff_text(&base, &candidate);
        assert!(
            diff.contains("--- /dev/null\n+++ b/.harness/new.md"),
            "{diff}"
        );
        assert!(
            diff.contains("--- a/.harness/old.md\n+++ /dev/null"),
            "{diff}"
        );
    }

    #[test]
    fn a_missing_final_newline_is_marked_not_hidden() {
        let base = tree(&[("x.md", "a")]);
        let candidate = tree(&[("x.md", "b")]);
        let diff = diff_text(&base, &candidate);
        assert!(diff.contains("\\ No newline at end of file"), "{diff}");
    }

    #[test]
    fn a_run_id_cannot_name_a_path() {
        for run in ["", ".", "..", "a/b", "../x", "a\\b", "/abs"] {
            assert!(validate_run_id(run).is_err(), "run {run:?} принят");
        }
        assert!(validate_run_id("2026-11-05T04-24-11").is_ok());
        assert!(validate_run_id("2026-11-05T04-24-11-2").is_ok());
    }

    #[test]
    fn a_persisted_path_cannot_escape_the_bundle() {
        let root =
            std::env::temp_dir().join(format!("harness2-proposal-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proposal")).expect("bundle");
        std::fs::write(root.join("proposal/x"), "x").expect("file");
        assert!(resolve_inside(&root, "proposal/x").is_ok());
        for bad in ["../x", "/etc/passwd", "a/../../x"] {
            assert!(resolve_inside(&root, bad).is_err(), "путь {bad:?} прошёл");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_cannot_escape_the_bundle() {
        use std::os::unix::fs::symlink;
        let root =
            std::env::temp_dir().join(format!("harness2-proposal-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bundle = root.join("bundle");
        std::fs::create_dir_all(&bundle).expect("bundle");
        std::fs::write(root.join("outside"), "secret").expect("outside");
        symlink(root.join("outside"), bundle.join("link")).expect("symlink");
        assert!(resolve_inside(&bundle, "link").is_err());
    }

    #[test]
    fn editable_conflict_names_a_path_outside_the_surface() {
        let manifest = Manifest {
            name: "x".to_string(),
            always_on: vec!["systemprompt.md".to_string()],
            always_on_max: 8000,
            skills_dir: "skills".to_string(),
            sub_agents_dir: "sub_agents".to_string(),
            scripts_dir: "scripts".to_string(),
            project_instructions: "AGENTS.md".to_string(),
            provider: None,
            router_max_skills: 3,
            context_budget_tokens: 32000,
            context_keep_recent: 6,
            editable: vec!["systemprompt.md".to_string()],
        };
        let base = tree(&[("systemprompt.md", "a\n")]);
        let ok = tree(&[("systemprompt.md", "b\n")]);
        assert!(editable_conflict(&manifest, &base, &ok).is_none());
        let outside = tree(&[("systemprompt.md", "b\n"), ("guardrails.md", "x\n")]);
        assert!(
            editable_conflict(&manifest, &base, &outside)
                .is_some_and(|why| why.contains("guardrails.md"))
        );
    }
}
