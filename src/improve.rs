//! One iteration of the recursion: propose, probe, compose, verify, measure with the EVAL Gate, and
//! — only when asked and only on PASS — accept.
//!
//! The shape is Harness²'s task level, cut down to `k=1`: one candidate per zone, no search, no
//! judge. What makes it a cycle rather than a suggestion is that every candidate is *run* on the
//! same task from the same starting state, and the comparison is what the human reads.

use std::path::{Component, Path, PathBuf};

use crate::agent::{Agent, DEFAULT_MAX_DEPTH, Event, Model, Outcome, RefuseAll};
use crate::assemble::{assemble, assemble_with, collect_skills};
use crate::eval_gate::{
    self, CaseResult, ObservedExpectation, Results, RunFacts, Runner, SuiteRef,
};
use crate::improvement_harness;
use crate::manifest::{HARNESS_DIR, Manifest};
use crate::permissions::{Permissions, Verdict};
use crate::proposal::{self, InstructionSnapshot};
use crate::provider::{self, with_purpose};
use crate::router::{self, Selection};
use crate::runs::Run;
use crate::session::Session;
use crate::skills;
use crate::subagents::{self, Role};
use crate::tools::ToolContext;
use crate::tree::{Tree, normalize_rel};
use crate::validate::validate;

/// How many model runs one iteration may spend: the base probe, two editors, two candidate probes,
/// the composer and the verification run, plus one spare. One of those is always held back for the
/// verification: a composition that was never run is a proposal, not a checked change.
pub const MAX_RUNS: usize = 8;

/// The slot the verification run always has, whatever the rest of the iteration spent.
const RESERVED_FOR_VERIFICATION: usize = 1;

/// The most eval cases one iteration may run. Every case costs two model runs — the base tree and
/// the composition — so the EVAL Gate is bounded by `2 * MAX_EVAL_CASES` requests even when the
/// suite declares more. A suite above the limit is refused before any model call.
pub const MAX_EVAL_CASES: usize = 8;

/// The observations `harness improve` can honestly produce from a probe run. The gate evaluates
/// the declared expectations against these values; an expectation id outside this surface is not
/// guessed and not silently dropped — the case becomes `error` and cannot turn into PASS.
const OBSERVATIONS: [&str; 8] = [
    "answer",
    // The same answer under a second id: one answer needs both `contains` and `not_contains`.
    "answer_negative",
    "steps",
    "denied",
    // The run really was denied a tool, observed rather than inferred.
    "tool_refusal",
    "interrupted",
    "hit_step_cap",
    "evidence",
];

/// The roles that edit the harness, in the order they are asked.
pub const EDITORS: [&str; 2] = ["editor-inv", "editor-dom"];

pub const COMPOSER: &str = "composer";

/// Where a role finds the traces its brief talks about. The tools resolve paths from the root the
/// role runs in, so a trace left in a sibling directory is invisible to it — the brief would point
/// at nothing, and the role would propose a change without having seen a single step.
const EVIDENCE: &str = "EVIDENCE";

/// Where a role finds the trees it has to merge.
const INPUT: &str = "INPUT";

/// What an iteration is allowed to spend.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_steps: usize,
    pub max_runs: usize,
    /// How many suite cases the EVAL Gate may run. Never above [`MAX_EVAL_CASES`].
    pub max_eval_cases: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_steps: 8,
            max_runs: MAX_RUNS,
            max_eval_cases: MAX_EVAL_CASES,
        }
    }
}

/// The three things every probe needs and none of them changes between probes: the open project,
/// the model, and the iteration's limits. Bundled so a probe signature stays readable and the same
/// object drives the iteration's own runs and the EVAL Gate.
struct RunCtx<'a> {
    session: &'a Session,
    model: &'a dyn Model,
    limits: Limits,
}

/// The inputs an iteration validated its candidates against: the tree, the exact manifest bytes and
/// the project instructions file, all taken from the `Session::open` snapshot before any model run.
/// Acceptance compares these with disk, because `Tree` intentionally excludes `harness.yaml`.
#[derive(Debug, Clone)]
pub struct BaselineSnapshot {
    pub tree: Tree,
    pub manifest: Vec<u8>,
    pub instructions_path: PathBuf,
    pub instructions: Option<Vec<u8>>,
}

impl BaselineSnapshot {
    /// Capture the inputs the session opened with. Both `manifest_bytes` and
    /// `project_instructions_bytes` were read by `Session::open`, not re-read at the end.
    pub fn of(session: &Session) -> BaselineSnapshot {
        BaselineSnapshot {
            tree: session.tree.clone(),
            manifest: session.manifest_bytes.clone(),
            instructions_path: session.root.join(&session.manifest.project_instructions),
            instructions: session.project_instructions_bytes.clone(),
        }
    }
}

/// A harness version: its tree and an id derived from the content, so the same tree is the same
/// version wherever it is found.
#[derive(Debug, Clone)]
pub struct Version {
    pub id: String,
    pub tree: Tree,
}

impl Version {
    pub fn of(tree: Tree) -> Version {
        let id = version_id(&tree);
        Version { id, tree }
    }
}

/// A short, stable id for a tree: a hash of the paths and bodies, in the tree's own order.
pub fn version_id(tree: &Tree) -> String {
    // FNV-1a over the assembled bytes: no dependency, and a collision would have to be arranged.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (path, body) in tree.iter() {
        for byte in path.as_bytes().iter().chain(body.as_bytes()) {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// What one probe run did, in the terms a person compares.
#[derive(Debug, Clone, Default)]
pub struct Probe {
    pub name: String,
    pub steps: usize,
    pub denied: usize,
    pub hit_cap: bool,
    /// The first attempt called no tool at all and the run was asked again once. Recorded because
    /// "nothing happened" is the shape a broken channel takes, and a retry that found the same
    /// thing is a different fact from a run that was never retried.
    pub retried: bool,
    /// The human pressed Esc, or the machine stopped the turn. A run that was cut short shows what
    /// the harness does until it is stopped, not whether the task gets done.
    pub interrupted: bool,
    pub answer: String,
    /// The run's own record: request, steps, full tool output, answer. Kept so a later stage can
    /// read what actually happened instead of the summary line.
    pub evidence: Option<PathBuf>,
}

impl Probe {
    /// The run did what it was asked. A run that hit the step cap or was cancelled did happen — it
    /// has a record and a result — but it shows the harness stopping, not the harness working, so
    /// it cannot be the proof that a proposal is an improvement.
    pub fn finished(&self) -> bool {
        !self.hit_cap && !self.interrupted
    }

    /// The run did something at all. A model that answers "сначала проверю правила, затем внесу
    /// правку" and stops has finished the loop and done nothing: there is no behaviour to compare
    /// and no change to read, so such a run cannot stand for a verification.
    pub fn empty(&self) -> bool {
        self.steps == 0
    }

    pub fn line(&self) -> String {
        format!("{}: {}", self.name, self.outcome())
    }

    /// What the run did, without saying which run it was — the shape a lesson quotes.
    pub fn outcome(&self) -> String {
        let cap = if self.hit_cap {
            ", упёрся в потолок шагов — задача не закончена"
        } else if self.interrupted {
            ", прерван — задача не закончена"
        } else {
            ""
        };
        format!(
            "шагов {}, отказов {}{}; ответ: {}",
            self.steps,
            self.denied,
            cap,
            first_line(&self.answer)
        )
    }
}

/// One editor's proposal.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub version: Version,
    /// Paths this candidate changed, with the change described in one line each.
    pub diff: Vec<String>,
    /// The editor kept the base on purpose and said why. This is an answer, not a failure: a live
    /// iteration produced exactly this — `editor-dom` read the evidence, decided nothing needed
    /// changing, and the report called it a refusal with no reason.
    pub kept: Option<String>,
    /// Why it was refused, when it was: the whole proposal is dropped, never half of it.
    pub refused: Option<String>,
    /// The editor's own report, so the composer reads it rather than a summary of it.
    pub report: Option<PathBuf>,
    /// The editor's own run record.
    pub evidence: Option<PathBuf>,
    /// The first role run called no tool and was asked again once.
    pub retried: bool,
}

/// What the EVAL Gate measured on this iteration: the same suite cases run on the base tree and on
/// the composition, the structured results and the verdict `eval_gate::run` reached on them.
#[derive(Debug)]
pub struct EvalReport {
    pub suite_id: String,
    pub suite_version: String,
    pub suite_content_id: String,
    pub baseline_tree: String,
    pub candidate_tree: String,
    /// The exact suite bytes the gate read, copied under the iteration's `eval/` directory.
    pub suite_path: PathBuf,
    pub baseline_results: PathBuf,
    pub candidate_results: PathBuf,
    pub report_json: PathBuf,
    pub report_md: PathBuf,
    pub cases: usize,
    pub model_runs: usize,
    pub gate: eval_gate::Report,
}

impl EvalReport {
    /// The only verdict that lets `--apply` touch the working tree. A PASS from the gate is not
    /// enough on its own: a suite may tolerate an optional `fail`, but an `error` means the runner
    /// could not measure the case (unsupported observation, empty/capped/interrupted run, missing
    /// evidence). Accepting on such a PASS would mask an unmeasured case as approval, so improve
    /// refuses it as well.
    pub fn pass(&self) -> bool {
        self.gate.verdict == eval_gate::Verdict::Pass && self.unmeasured().is_empty()
    }

    pub fn verdict(&self) -> &'static str {
        self.gate.verdict.as_str()
    }

    /// Cases the gate's PASS tolerated but the runner could not honestly observe.
    pub fn unmeasured(&self) -> Vec<&str> {
        self.gate
            .cases
            .iter()
            .filter(|case| {
                let side_error = |side: &Option<eval_gate::SideReport>| {
                    side.as_ref()
                        .is_none_or(|side| side.effective == eval_gate::Outcome::Error)
                };
                side_error(&case.baseline) || side_error(&case.candidate)
            })
            .map(|case| case.id.as_str())
            .collect()
    }

    /// Why this report does not allow acceptance, in one phrase. `None` means it does.
    fn refusal(&self) -> Option<String> {
        if self.pass() {
            return None;
        }
        if self.gate.verdict == eval_gate::Verdict::Pass {
            return Some(format!(
                "EVAL Gate PASS, но не измерены кейсы: {}",
                self.unmeasured().join(", ")
            ));
        }
        Some(format!("EVAL Gate {}", self.verdict()))
    }
}

/// Everything one iteration produced. Written to `REPORT.md` and returned, so the caller can print
/// it without re-reading the disk.
#[derive(Debug)]
pub struct Report {
    pub dir: PathBuf,
    pub base: Version,
    pub candidates: Vec<Candidate>,
    pub probes: Vec<Probe>,
    pub composed: Option<Version>,
    pub composition_diff: Vec<String>,
    /// Whether the composition was run on the task itself. An unverified composition cannot be
    /// accepted: it is a proposal, and the cycle exists to test proposals.
    pub verified: bool,
    /// What the composer said it based the merge on. The lesson quotes it: a change with no stated
    /// ground is a preference, and the next iteration cannot learn from a preference.
    pub composer_reason: Option<String>,
    pub decision: String,
    pub applied: bool,
    /// The EVAL Gate run for this iteration, when it could be run. `None` is not approval: the
    /// report says why it is missing, and `--apply` refuses.
    pub eval: Option<EvalReport>,
    /// Why the gate did not run even though `--eval-suite` was given, or why it failed to run.
    pub eval_skipped: Option<String>,
    /// The frozen review bundle: what a person reads before `harness proposal accept`, and what
    /// that command writes. `None` only while the report is being built.
    pub proposal: Option<proposal::Proposal>,
    pub notes: Vec<String>,
}

impl Report {
    /// The one line this iteration would teach the next one. Public because it is the claim the
    /// library record is built on, and a claim that cannot be read from outside cannot be checked.
    pub fn lesson(&self) -> String {
        lesson_of(self)
    }

    pub fn text(&self) -> String {
        let mut text = String::new();
        text.push_str(&format!("# Итерация {}\n\n", self.dir.display()));
        text.push_str(&format!(
            "База: `{}` ({} файлов)\n\n",
            self.base.id,
            self.base.tree.len()
        ));
        text.push_str("## Сравнение\n\n");
        for probe in &self.probes {
            text.push_str(&format!("- {}\n", probe.line()));
            if let Some(evidence) = &probe.evidence
                && let Ok(rel) = evidence.strip_prefix(&self.dir)
            {
                text.push_str(&format!("  - след: `{}`\n", rel.display()));
            }
        }
        text.push_str("\n## Кандидаты\n\n");
        if self.candidates.is_empty() {
            text.push_str("- ни одного предложения\n");
        }
        for candidate in &self.candidates {
            match (&candidate.refused, &candidate.kept) {
                (Some(why), _) => text.push_str(&format!(
                    "- **{}** — отклонён целиком: {why}\n",
                    candidate.name
                )),
                (None, Some(why)) => {
                    text.push_str(&format!("- **{}** — оставил базу: {why}\n", candidate.name))
                }
                (None, None) => {
                    text.push_str(&format!(
                        "- **{}** — `{}`, изменено {} файл(ов)\n",
                        candidate.name,
                        candidate.version.id,
                        candidate.diff.len()
                    ));
                    for line in &candidate.diff {
                        text.push_str(&format!("  - {line}\n"));
                    }
                }
            }
        }
        text.push_str("\n## Решение\n\n");
        // Three questions, three answers. "The run happened", "the task finished" and "the tree was
        // accepted" are not the same thing, and a report that merges them lets the morning read a
        // capped run as a proof.
        let verification = self
            .probes
            .iter()
            .find(|probe| probe.name == "composed")
            .map(|probe| {
                if probe.finished() && !probe.empty() {
                    "прогон состоялся, задача завершена"
                } else if probe.empty() {
                    "прогон состоялся, но ничего не сделал"
                } else {
                    "прогон состоялся, задача не завершена"
                }
            })
            .unwrap_or("прогона композиции не было");
        text.push_str(&format!(
            "- проверка: {verification}\n- принято: {}\n\n",
            if self.applied { "да" } else { "нет" }
        ));
        text.push_str(&format!("{}\n", self.decision));
        text.push_str(&self.eval_text());
        if let Some(proposal) = &self.proposal {
            text.push_str("\n## Предложение\n\n");
            text.push_str(&format!(
                "- run: `{0}`, запись: `runs/{0}/recursion/proposal/proposal.json`\n",
                proposal.run
            ));
            text.push_str(&format!(
                "- EVAL Gate: {}\n",
                proposal
                    .gate
                    .as_ref()
                    .map(|gate| gate.verdict.as_str())
                    .unwrap_or("не проверялся")
            ));
            if proposal.acceptance.accepted() || self.applied {
                text.push_str("- принято: да (приёмка отмечена в записи предложения)\n");
            } else if proposal.acceptable {
                text.push_str(
                    "- принято: нет — предлагается; проверьте и примите явной командой\n",
                );
                text.push_str(&format!(
                    "  - просмотр: `harness proposal show --run {}`\n",
                    proposal.run
                ));
                if let Some(candidate) = &proposal.candidate {
                    text.push_str(&format!(
                        "  - приёмка владельцем: `harness promote apply --run {}` (пароль владельца \
                         со stdin)\n",
                        proposal.run
                    ));
                    text.push_str(&format!(
                        "  - совместимый путь: `harness proposal accept --run {} --expect-candidate {}` \
                         (тот же путь, пароль со stdin)\n",
                        proposal.run, candidate.id
                    ));
                }
            } else {
                text.push_str(&format!(
                    "- принято: нет — предложение неприемлемо: {}\n",
                    proposal
                        .refusal
                        .as_deref()
                        .unwrap_or("композиции нет или EVAL Gate не PASS")
                ));
                text.push_str(&format!(
                    "  - материалы для разбора: `harness proposal show --run {}`\n",
                    proposal.run
                ));
            }
        }
        if !self.composition_diff.is_empty() {
            text.push_str("\nИзменения предложения:\n\n");
            for line in &self.composition_diff {
                text.push_str(&format!("- {line}\n"));
            }
        }
        if !self.notes.is_empty() {
            text.push_str("\n## Замечания\n\n");
            for note in &self.notes {
                text.push_str(&format!("- {note}\n"));
            }
        }
        text.push_str(if self.applied {
            "\nПринято: дерево записано в рабочий харнесс.\n"
        } else {
            "\nНе принято: рабочее дерево не менялось.\n"
        });
        text
    }

    /// The quality-gate section of the iteration report: what was measured, on which trees, with
    /// which verdict, and where the structured evidence is. Absence is printed as "не проверено",
    /// never as approval.
    fn eval_text(&self) -> String {
        let mut text = String::new();
        text.push_str("\n## EVAL Gate\n\n");
        match (&self.eval, &self.eval_skipped) {
            (Some(eval), _) => {
                text.push_str(&format!(
                    "- suite: `{}` `{}`, content `{}`\n",
                    eval.suite_id, eval.suite_version, eval.suite_content_id
                ));
                text.push_str(&format!(
                    "- деревья: база `{}`, кандидат `{}`\n",
                    eval.baseline_tree, eval.candidate_tree
                ));
                text.push_str(&format!(
                    "- прогонов модели: {} (кейсов {})\n",
                    eval.model_runs, eval.cases
                ));
                text.push_str(&format!("- вердикт: **{}**\n", eval.verdict()));
                for case in &eval.gate.cases {
                    let side = |side: &Option<eval_gate::SideReport>| {
                        side.as_ref()
                            .map(|side| side.effective.as_str())
                            .unwrap_or("missing")
                    };
                    text.push_str(&format!(
                        "  - `{}`: baseline {}, candidate {} ({})\n",
                        case.id,
                        side(&case.baseline),
                        side(&case.candidate),
                        case.comparison.as_str()
                    ));
                }
                for reason in &eval.gate.verdict_reasons {
                    text.push_str(&format!("  - {reason}\n"));
                }
                if eval.gate.verdict == eval_gate::Verdict::Pass && !eval.pass() {
                    text.push_str(&format!(
                        "- принятие: запрещено, часть кейсов не измерена: {}\n",
                        eval.unmeasured().join(", ")
                    ));
                }
                text.push_str(&format!(
                    "- отчёт: `{}`, `{}`\n",
                    relative(&self.dir, &eval.report_json),
                    relative(&self.dir, &eval.report_md)
                ));
                text.push_str(&format!(
                    "- результаты: `{}`, `{}`\n",
                    relative(&self.dir, &eval.baseline_results),
                    relative(&self.dir, &eval.candidate_results)
                ));
            }
            (None, Some(why)) => text.push_str(&format!("- не проверено: {why}\n")),
            (None, None) => {
                text.push_str("- не проверено: итерация запускалась без `--eval-suite`\n")
            }
        }
        text
    }
}

/// One iteration. Everything happens in copies under `runs/<id>/recursion/`; the working harness is
/// touched only at the very end, and only when `apply` is set and the EVAL Gate passed.
pub fn improve(
    session: &Session,
    model: &dyn Model,
    task: &str,
    limits: Limits,
    apply: bool,
    eval: Option<&eval_gate::LoadedSuite>,
    out: &mut dyn FnMut(&str),
) -> Result<Report, String> {
    // An iteration that changes the working tree must name the quality gate before it starts: the
    // CLI checks the same condition, and this guard keeps direct callers from using a finished run
    // as a substitute for a verdict.
    if apply && eval.is_none() {
        return Err(
            "принятие без quality gate запрещено: `--apply` требует `--eval-suite <file>`"
                .to_string(),
        );
    }
    // The same preflight the CLI performs, on the API boundary: a public `Limits` must not be able
    // to turn the gate into an unbounded run, and an invalid or oversized suite must be refused
    // before a `runs/` directory exists or a model is asked anything.
    if let Some(suite) = eval {
        if !(1..=MAX_EVAL_CASES).contains(&limits.max_eval_cases) {
            return Err(format!(
                "limits.max_eval_cases={} вне диапазона 1..={MAX_EVAL_CASES}; итерация не начата",
                limits.max_eval_cases
            ));
        }
        suite
            .validate()
            .map_err(|err| format!("eval suite: {err}; итерация не начата"))?;
        if suite.suite.cases.len() > limits.max_eval_cases {
            return Err(format!(
                "suite `{}` объявляет {} кейс(ов), а limits.max_eval_cases={}; итерация не начата",
                suite.suite.id,
                suite.suite.cases.len(),
                limits.max_eval_cases
            ));
        }
    }
    // The versioned records are read before any editor starts, and a catalog that cannot be read
    // stops the iteration here: "no lesson applies" and "the catalog is broken" are different
    // answers, and an editor must not be told the first when the second is true.
    let records = improvement_harness::load(&session.root).map_err(|problems| {
        let lines: Vec<String> = problems.iter().map(|problem| problem.to_string()).collect();
        format!(
            "каталог `{}` не читается: {}; исправь записи или проверь их командой \
             `harness library verify`",
            improvement_harness::RECORDS_DIR,
            lines.join("; ")
        )
    })?;

    let baseline = BaselineSnapshot::of(session);
    let ctx = RunCtx {
        session,
        model,
        limits,
    };
    let runs_root = session.root.join(crate::runs::RUNS_DIR);
    let run_id = unique_dir_name(&runs_root);
    let dir = runs_root.join(&run_id);
    let work = dir.join("recursion");
    std::fs::create_dir_all(&work).map_err(|err| format!("{}: {err}", work.display()))?;
    std::fs::write(
        work.join("task.md"),
        format!("# Задача итерации\n\n{task}\n"),
    )
    .map_err(|err| format!("task.md: {err}"))?;

    let base = Version::of(baseline.tree.clone());
    write_tree(&work.join("base"), &base.tree)?;
    let mut notes = Vec::new();
    let mut composer_reason: Option<String> = None;
    let mut runs = 0usize;
    // Everything except the verification competes for this budget; the last slot is not spent here.
    let budget = limits.max_runs.saturating_sub(RESERVED_FOR_VERIFICATION);
    let mut probes = Vec::new();

    // 1. The base run: what the harness does today, from a copy of the project.
    if take(&mut runs, budget) {
        let base_probe_dir = work.join("probe/base");
        prepare_copy(session, &base_probe_dir, &base.tree)?;
        let result = with_purpose("probe:base", || {
            probe(&ctx, &base_probe_dir, &base, task, true, out)
        })?;
        out(&format!("база: {}", result.line()));
        if !result.finished() {
            notes.push(
                "базовый прогон не закончил задачу — сравнивать не с чем, кроме незавершённого \
                 прогона"
                    .to_string(),
            );
        }
        if result.empty() {
            notes.push(
                "базовый прогон не сделал ни одного вызова инструмента: он показывает ответ без \
                 работы, и редакторам не на что опираться"
                    .to_string(),
            );
        }
        probes.push(result);
    } else {
        notes.push("предел прогонов исчерпан — исходного прогона нет".to_string());
    }
    let base_evidence = probes.first().and_then(|probe| probe.evidence.clone());

    // The experience of earlier iterations goes to the editors and the composer: that is the second
    // level of the recursion, and the reason a later task does not start from nothing.
    let experience = experience_for(&session.root, task);
    if !experience.is_empty() {
        notes.push(format!("опыта из библиотеки: {}", experience.len()));
    }

    // 2. Two editors, each in its own copy, each unable to see the other.
    let mut candidates = Vec::new();
    for name in EDITORS {
        if !take(&mut runs, budget) {
            notes.push(format!("предел прогонов исчерпан — {name} не спрашивали"));
            break;
        }
        let candidate_dir = work.join("candidates").join(name);
        prepare_copy(session, &candidate_dir, &base.tree)?;

        // The trace the brief talks about is handed over before the role starts, and the brief
        // only names a path that exists: a brief pointing at nothing produces a proposal with no
        // observation behind it.
        let handed = match &base_evidence {
            Some(evidence) => {
                hand_over_evidence(evidence, &candidate_dir.join(EVIDENCE).join("base"))?;
                Some(format!("{EVIDENCE}/base/TRACE.md"))
            }
            None => None,
        };
        let budget = budget_of(&base.tree, &session.manifest, &session.project_instructions);
        let tags = improvement_harness::brief_tags(name, task, &session.manifest.editable);
        let lessons = improvement_harness::applicable(
            &records,
            improvement_harness::EDITOR_BRIEF_SCOPE,
            &tags,
        );
        let brief = editor_brief(
            name,
            task,
            handed.as_deref(),
            &experience,
            &improvement_harness::render_section(&lessons),
            &session.manifest.editable,
            budget,
        );
        let report = match with_purpose(name, || {
            run_role(
                session,
                model,
                &candidate_dir,
                &base.tree,
                name,
                &brief,
                limits,
            )
        }) {
            Ok(run) => run,
            Err(err) => {
                if provider::is_request_cap_stop(&err) {
                    return Err(format!("{name}: {err}"));
                }
                notes.push(format!("{name}: роль не запустилась — {err}"));
                candidates.push(Candidate {
                    name: name.to_string(),
                    version: base.clone(),
                    diff: Vec::new(),
                    kept: None,
                    refused: Some(format!("роль не запустилась: {err}")),
                    report: None,
                    evidence: None,
                    retried: false,
                });
                continue;
            }
        };
        let (answer, evidence, steps, retried_role) =
            (report.answer, report.evidence, report.steps, report.retried);
        let report_path = candidate_dir.join("EDITOR_REPORT.md");
        std::fs::write(&report_path, &answer).map_err(|err| format!("{name}: {err}"))?;

        let tree = Tree::load(&candidate_dir.join(HARNESS_DIR))?;
        let diff = diff_of(&base.tree, &tree);
        let version = Version::of(tree);
        // "Оставить базу" is a decision, "не смог" is a failure, and the two used to read the same
        // in the report. An editor that keeps the base on purpose has done its job; one that
        // changed nothing without saying so has not, and the reason has to name that.
        // A decision has to be a decision: "оставить базу" from a role that read nothing is a
        // broken run wearing the words of an answer. The live cycle produced exactly that — an
        // editor that could not open the evidence and still closed with "оставил базу".
        let kept = if version.id == base.id && steps > 0 {
            kept_reason(&answer)
        } else {
            None
        };
        let refused = if version.id == base.id {
            match &kept {
                Some(_) => None,
                None if steps == 0 => Some(format!(
                    "редактор не сделал ни одного вызова инструмента и ничего не изменил: {}",
                    first_line(&answer)
                )),
                None => Some(format!(
                    "дерево не изменилось, и это не названо решением: {}",
                    first_line(&answer)
                )),
            }
        } else {
            check(
                &version.tree,
                &session.manifest,
                &session.project_instructions,
            )
            .err()
            .map(|issues| issues.join("; "))
        };
        if let Some(why) = &refused {
            out(&format!("{name}: отклонён — {why}"));
        } else if let Some(why) = &kept {
            out(&format!("{name}: оставил базу — {why}"));
        } else {
            out(&format!("{name}: {} изменений", diff.len()));
        }
        candidates.push(Candidate {
            name: name.to_string(),
            version,
            diff,
            kept,
            refused,
            report: Some(report_path),
            evidence,
            retried: retried_role,
        });
    }

    // 3. Every valid candidate runs the same task from the same starting state.
    for candidate in &candidates {
        // A candidate that kept the base has nothing to compare against it, so running it costs a
        // request and answers a question nobody asked.
        if candidate.refused.is_some() || candidate.kept.is_some() {
            continue;
        }
        if !take(&mut runs, budget) {
            notes.push(format!(
                "предел прогонов исчерпан — {} не проверялся прогоном",
                candidate.name
            ));
            continue;
        }
        let name = candidate.name.clone();
        let version = candidate.version.clone();
        let dir = work.join("probe").join(&name);
        prepare_copy(session, &dir, &version.tree)?;
        match with_purpose(format!("probe:candidate:{name}"), || {
            probe(&ctx, &dir, &version, task, true, out)
        }) {
            Ok(result) => {
                out(&result.line());
                probes.push(result);
            }
            Err(err) if provider::is_request_cap_stop(&err) => {
                return Err(format!("{name}: {err}"));
            }
            Err(err) => notes.push(format!("{name}: прогон не удался — {err}")),
        }
    }

    // 4. The composer sees the trees, their diffs and what the probes did.
    let valid: Vec<&Candidate> = candidates
        .iter()
        .filter(|candidate| candidate.refused.is_none() && !candidate.diff.is_empty())
        .collect();
    let mut composed = None;
    let mut composition_diff = Vec::new();
    let mut decision = "оставить базу".to_string();

    if valid.is_empty() {
        // Two very different reasons to stop here, and the report has to say which one it was.
        let kept: Vec<String> = candidates
            .iter()
            .filter_map(|candidate| {
                candidate
                    .kept
                    .as_ref()
                    .map(|why| format!("{}: {why}", candidate.name))
            })
            .collect();
        if kept.is_empty() {
            notes.push("ни одного валидного кандидата — предложения нет".to_string());
        } else {
            notes.push(format!("редакторы оставили базу — {}", kept.join("; ")));
        }
    } else if !take(&mut runs, budget) {
        notes.push("предел прогонов исчерпан — композиция не собрана".to_string());
    } else {
        let composed_dir = work.join("candidates").join(COMPOSER);
        prepare_copy(session, &composed_dir, &base.tree)?;
        hand_over(
            &composed_dir.join(INPUT),
            &base.tree,
            &candidates,
            &probes,
            &work,
        )?;
        let brief = composer_brief(task, &candidates, &probes, &experience);
        let answer = with_purpose(COMPOSER, || {
            run_role(
                session,
                model,
                &composed_dir,
                &base.tree,
                COMPOSER,
                &brief,
                limits,
            )
        })?
        .answer;
        std::fs::write(composed_dir.join("COMPOSER_REPORT.md"), &answer)
            .map_err(|err| format!("{COMPOSER}: {err}"))?;
        composer_reason = Some(answer.clone());

        let tree = Tree::load(&composed_dir.join(HARNESS_DIR))?;
        let version = Version::of(tree);
        if version.id == base.id {
            decision = "оставить базу".to_string();
            notes.push("композер вернул базу без изменений".to_string());
        } else {
            match check(
                &version.tree,
                &session.manifest,
                &session.project_instructions,
            ) {
                Ok(()) => {
                    composition_diff = diff_of(&base.tree, &version.tree);
                    decision = format!("принять композицию `{}`", version.id);
                    composed = Some(version);
                }
                Err(issues) => {
                    decision = "оставить базу".to_string();
                    notes.push(format!(
                        "композиция отклонена целиком: {}",
                        issues.join("; ")
                    ));
                }
            }
        }
    }

    // 5. The composition is checked by its own run: it is a new tree, not the sum of two checked
    //    ones. The slot for this run is reserved, so a full budget cannot skip the only step that
    //    turns a proposal into a checked change.
    let mut verified = false;
    if let Some(version) = &composed {
        let dir = work.join("probe/composed");
        prepare_copy(session, &dir, &version.tree)?;
        match with_purpose("probe:composed", || {
            probe(&ctx, &dir, version, task, true, out)
        }) {
            Ok(result) => {
                out(&result.line());
                // A run that stopped on the step cap or on a cancel did not do the task: it shows
                // the harness giving up. Calling that a verification would make `--apply` accept a
                // composition nobody watched work.
                verified = result.finished() && !result.empty();
                if !verified {
                    notes.push(format!(
                        "проверка композиции не закончила задачу — {}",
                        if result.hit_cap {
                            "упёрлась в потолок шагов"
                        } else if result.empty() {
                            "прогон не сделал ни одного вызова инструмента"
                        } else {
                            "прогон прерван"
                        }
                    ));
                }
                probes.push(result);
            }
            Err(err) if provider::is_request_cap_stop(&err) => return Err(err),
            Err(err) => notes.push(format!("проверка композиции не удалась — {err}")),
        }
    }
    if composed.is_some() && !verified {
        decision =
            format!("{decision}, но собственным прогоном не проверена — итерация не завершена");
    }

    // 5b. The EVAL Gate: the suite's cases are run on the base tree and on the composition, and the
    //     saved results are judged by `eval_gate::run` — the same module `harness eval-gate` uses.
    //     It runs only for a composition that already finished its own run: a capped or interrupted
    //     verification cannot be applied, so spending eval runs on it would buy nothing.
    let mut eval_report = None;
    let mut eval_skipped = None;
    if let Some(suite) = eval {
        match &composed {
            None => eval_skipped = Some("композиции нет — сравнивать нечего".to_string()),
            Some(_) if !verified => {
                eval_skipped =
                    Some("прогон композиции не закончил задачу — gate не запускался".to_string())
            }
            Some(version) => match run_eval_gate(&ctx, suite, &base, version, &work, out) {
                Ok(report) => {
                    out(&format!("EVAL Gate: {}", report.verdict()));
                    eval_report = Some(report);
                }
                Err(err) => {
                    let note = format!("EVAL Gate не выполнен: {err}");
                    out(&note);
                    notes.push(note.clone());
                    eval_skipped = Some(note);
                }
            },
        }
    }
    if composed.is_some() {
        match &eval_report {
            Some(report) if report.pass() => {
                decision = format!("{decision}: EVAL Gate PASS");
            }
            Some(report) => {
                let why = report
                    .refusal()
                    .unwrap_or_else(|| format!("EVAL Gate {}", report.verdict()));
                decision = format!("оставить базу: {why} — принимать нельзя");
            }
            None if eval.is_some() => {
                decision = format!("{decision}, но EVAL Gate не проверен — не принято");
            }
            None => {
                // No suite was requested. The run may well have finished, but "not measured" is
                // not "approved": the report has to say so next to the proposal.
                decision = format!("{decision}, но EVAL Gate не проверялся — качество не измерено");
            }
        }
    }

    let mut report = Report {
        dir: work.clone(),
        base,
        candidates,
        probes,
        composed,
        composition_diff,
        verified,
        composer_reason,
        decision,
        applied: false,
        eval: eval_report,
        eval_skipped,
        proposal: None,
        notes,
    };

    // 5c. The review bundle is written before any acceptance: it freezes what this iteration
    //     measured, so `harness proposal show` and `harness proposal accept` read one set of
    //     bytes instead of re-deriving them. A proposal without a composition, or with a gate that
    //     did not pass, is still written — with its diagnostics and a recorded refusal.
    let instructions_rel = normalize_rel(&session.manifest.project_instructions);
    let instructions = instructions_rel
        .as_ref()
        .ok()
        .map(|path| InstructionSnapshot {
            path: path.as_str(),
            bytes: session.project_instructions_bytes.as_deref(),
        });
    let instructions_error = instructions_rel.as_ref().err().cloned();
    let refusal = if report.composed.is_none() {
        Some(
            report
                .eval_skipped
                .clone()
                .unwrap_or_else(|| "композиции нет — принимать нечего".to_string()),
        )
    } else if !report.verified {
        Some("прогон композиции не завершён — проверять нечего".to_string())
    } else if let Some(why) = &instructions_error {
        Some(why.clone())
    } else {
        match &report.eval {
            Some(eval) if eval.pass() => None,
            Some(eval) => Some(
                eval.refusal()
                    .unwrap_or_else(|| format!("EVAL Gate {}", eval.verdict())),
            ),
            None => Some("EVAL Gate не проверялся (нет --eval-suite)".to_string()),
        }
    };
    let acceptable = refusal.is_none();
    let lesson = report.lesson();
    let proposal_record = proposal::write(proposal::BundleInputs {
        bundle_root: &work,
        root: &session.root,
        run: &run_id,
        task_text: task,
        base_tree: &report.base.tree,
        candidate_tree: report.composed.as_ref().map(|version| &version.tree),
        probe: report.probes.iter().find(|probe| probe.name == "composed"),
        eval: report.eval.as_ref(),
        manifest_bytes: &session.manifest_bytes,
        instructions,
        instructions_error,
        lesson: &lesson,
        acceptable,
        refusal,
    })?;
    report.proposal = Some(proposal_record);

    // 6. Keep the old refusal diagnostics without the old write. The library reports why this
    //    candidate could not be applied; the owner gate repeats the same checks before writing.
    if apply && !report.applied {
        if let Some(gate) = report.eval.as_ref()
            && gate.verdict() != "PASS"
        {
            report.notes.push(format!(
                "композиция не принята: EVAL Gate {}",
                gate.verdict()
            ));
        }
        if !report.verified {
            report
                .notes
                .push("композиция не проверена прогоном — не принята".to_string());
        }
        match input_conflict(&session.harness_root, &baseline) {
            Ok(Some(Acceptance::InputChanged {
                file,
                expected,
                found,
            })) => {
                let note = format!(
                    "input changed: {file} (ожидалось {expected}, найдено {found}) — композиция не принята"
                );
                report.decision = note.clone();
                report.notes.push(note);
            }
            Ok(Some(Acceptance::BaselineChanged { expected, found })) => {
                let note = format!(
                    "baseline changed: рабочая база `{found}` не совпадает с проверенной `{expected}` — композиция не принята"
                );
                report.decision = note.clone();
                report.notes.push(note);
            }
            Ok(Some(Acceptance::BaselineUnreadable { reason })) => {
                let note = format!("baseline unreadable: {reason} — композиция не принята");
                report.decision = note.clone();
                report.notes.push(note);
            }
            Ok(Some(Acceptance::Applied)) | Ok(None) => match Tree::load(&session.harness_root) {
                Ok(current) if current != baseline.tree => {
                    let note = format!(
                        "baseline changed: рабочая база `{}` не совпадает с проверенной `{}` — композиция не принята",
                        version_id(&current),
                        version_id(&baseline.tree)
                    );
                    report.decision = note.clone();
                    report.notes.push(note);
                }
                Err(reason) => {
                    let note = format!("baseline unreadable: {reason} — композиция не принята");
                    report.decision = note.clone();
                    report.notes.push(note);
                }
                Ok(_) => {}
            },
            Err(reason) => {
                let note = format!("baseline unreadable: {reason} — композиция не принята");
                report.decision = note.clone();
                report.notes.push(note);
            }
        }
    }

    // 7. This function never writes the trusted tree. `--apply` used to call the swap directly;
    //    that made the flag an authorization. The caller now has to pass the owner gate in
    //    `promotion`, which reloads this bundle and writes exactly the tree that was reviewed.
    if apply {
        let run = report
            .proposal
            .as_ref()
            .map(|proposal| proposal.run.as_str())
            .unwrap_or("—");
        out(&format!(
            "кандидат не записан: нужна явная приёмка владельца (`harness promote review --run {run}`)"
        ));
    }

    // The run keeps the result whether or not the tree changed. An iteration that rejected every
    // proposal is knowledge for the report, but it is not trusted library experience until an
    // owner promotes it: the lesson stays in `runs/<id>/recursion/LESSON.md`.
    if (report.applied || (report.composed.is_none() && !report.probes.is_empty()))
        && let Err(err) = remember_iteration(&report, task, &experience)
    {
        out(&format!("урок не записан: {err}"));
    }

    std::fs::write(work.join("REPORT.md"), report.text())
        .map_err(|err| format!("REPORT.md: {err}"))?;
    Ok(report)
}

/// Spend one run from the budget, or say there is none left.
fn take(runs: &mut usize, budget: usize) -> bool {
    if *runs < budget {
        *runs += 1;
        true
    } else {
        false
    }
}

/// The always-on budget as a brief states it: the size the editor received, and the ceiling a
/// later tree is measured against.
#[derive(Debug, Clone, Copy)]
struct Budget {
    current: usize,
    max: usize,
}

/// Measure the always-on document of `tree` the way the session and candidate validation do.
fn budget_of(tree: &Tree, manifest: &Manifest, project_instructions: &str) -> Budget {
    Budget {
        current: assemble(tree, manifest, project_instructions).len(),
        max: manifest.always_on_max,
    }
}

/// The brief an editor gets: the task, where the base run's evidence is, what earlier iterations
/// recorded as applicable, what may be edited, what the always-on budget leaves, and the experience
/// of earlier iterations.
fn editor_brief(
    role: &str,
    task: &str,
    evidence: Option<&str>,
    experience: &[String],
    lessons: &str,
    editable: &[String],
    budget: Budget,
) -> String {
    // Who you are comes first, and the task comes as material. A brief that opens with the task
    // is answered as the task: the first live iteration produced two editors who both replied
    // "235" — the right answer to the wrong job.
    let mut text = format!(
        "# Кто ты здесь\n\n\
         Ты редактор харнесса — `{role}`. Ты **не выполняешь задачу ниже**: на неё уже ответили, \
         и её ответ лежит в базовом прогоне. Твоя работа — изменить файлы харнесса так, чтобы на \
         этой задаче агент работал лучше. Отчёт — про харнесс; ответ на задачу отчётом не \
         является.\n\n\
         # Задача, на которой видно поведение\n\n\
         > {}\n\n\
         Она нужна как наблюдение.\n\n# Что было\n\n",
        first_line(task)
    );
    match evidence {
        Some(path) => text.push_str(&format!(
            "Базовый прогон этой задачи на текущем харнессе лежит в `{path}`: там запрос, шаги, \
             решения прав, ошибки упавших шагов и ответ модели, без полных выводов инструментов. \
             Прочитай его прежде, чем предлагать правку — правка без наблюдения это догадка. \
             Рядом лежит сам прогон: `rollouts/` (ход целиком), `harness/` (дерево, с которым он \
             работал).\n\n"
        )),
        None => text.push_str(
            "Базового прогона нет: он не состоялся. Опирайся на задачу, на код проекта и на то, \
             что видно в харнессе.\n\n",
        ),
    }
    // The versioned records go between what was observed and what may be changed: they are
    // observations of earlier iterations, and the editor reads them before it picks a file. An
    // empty catalog renders the empty string, so a project without records gets the same brief it
    // always got, byte for byte.
    text.push_str(lessons);
    // The surface is named, not pointed at. A live iteration watched an editor spend a step
    // reading `manifest.json` — a file that does not exist — because the brief said "the manifest"
    // and left it to guess both the path and the list.
    text.push_str(
        "# Что можно менять\n\nТолько это (манифест `.harness/harness.yaml`, ключ `editable`):\n\n",
    );
    if editable.is_empty() {
        text.push_str("- список пуст: менять нечего, и это полный ответ\n");
    }
    // A list of paths is not enough: a live editor read one, saw that permissions live outside the
    // surface, and concluded there was no lever — while `tool_guidance.md` was sitting in the same
    // list. Naming what each file is for lets it find the lever without being told the answer.
    for entry in editable {
        text.push_str(&format!("- `{entry}` — {}\n", purpose(entry)));
    }
    text.push_str(&format!(
        "\nПравка вне списка отказывает инструмент. Своей зоны не расширяй: `{role}` отвечает за \
         свою часть, а не за весь харнесс.\n\n"
    ));
    // The budget is stated before the editor writes, not enforced after it reports: a rule that
    // says "добавил — сократи" is unenforceable when the writer is never shown the size it has to
    // cut against. A live iteration watched both editors overrun it hop after hop, with nothing
    // in the brief to say the ceiling existed.
    let headroom = budget.max.saturating_sub(budget.current);
    text.push_str(&format!(
        "# Бюджет always-on\n\nСобранный always-on сейчас {} байт из {}. ",
        budget.current, budget.max
    ));
    if headroom == 0 {
        text.push_str(
            "Запас 0: любое добавление придётся оплатить сокращением не меньше того же размера.\n\n",
        );
    } else {
        text.push_str(&format!("Запас {headroom}.\n\n"));
    }
    text.push_str(&format!(
        "Правка, после которой собранный документ станет больше {} байт, будет отклонена \
         инструментом: он назовёт новый размер и сколько нужно сократить. Добавил текст — сократи \
         другое; поднимать лимит нельзя, `harness.yaml` в редактируемую поверхность не входит.\n\n\
         # Что вернуть\n\n\
         Отчёт: что изменено, на какое наблюдение в базовом прогоне это опирается, и что должно \
         измениться в поведении. Если менять нечего — так и скажи: «оставить базу» это полный \
         ответ.\n",
        budget.max
    ));
    if !experience.is_empty() {
        text.push_str("\n# Что уже знаем\n\n");
        for entry in experience {
            text.push_str(entry);
            text.push('\n');
        }
    }
    text
}

/// The composer gets the trees themselves, the reports, the traces and the comparison: merging is
/// reading two versions of a file, not guessing from a line count.
fn composer_brief(
    task: &str,
    candidates: &[Candidate],
    probes: &[Probe],
    experience: &[String],
) -> String {
    // Same opening as the editors': the composer merges versions of a harness, it does not answer
    // the task either.
    let mut text = format!(
        "# Кто ты здесь\n\n\
         Ты сводишь версии харнесса в одну. Задачу ниже ты не выполняешь: на неё отвечали пробы, \
         и их ответы — в разделах сравнения. Твоя работа — дерево харнесса, а не ответ на \
         задачу.\n\n\
         # Задача, на которой видно поведение\n\n\
         > {}\n\n\
         # Что было в прогонах\n\n",
        first_line(task)
    );
    for probe in probes {
        text.push_str(&format!("- {}\n", probe.line()));
    }
    text.push_str(&format!(
        "\n# Что где лежит\n\n\
         - база: `{INPUT}/base/.harness/` — дерево, с которым всё сравнивается;\n\
         - кандидат: `{INPUT}/<имя>/.harness/` — предложение редактора целиком;\n\
         - его отчёт: `{INPUT}/<имя>/REPORT.md`;\n\
         - его прогон: `{INPUT}/<имя>/run/TRACE.md` — запрос, шаги и ответ дайджестом;\n\
         - прогоны задачи: `{INPUT}/probe/<имя>/TRACE.md`.\n\n\
         Сравнивай файлы чтением: `read` обеих версий говорит больше, чем строка «изменён».\n\n"
    ));
    text.push_str("# Предложения редакторов\n\n");
    for candidate in candidates {
        match &candidate.refused {
            Some(why) => text.push_str(&format!(
                "- {}: отклонён целиком ({why}) — не бери его\n",
                candidate.name
            )),
            None => {
                text.push_str(&format!(
                    "- {} (`{}`):\n",
                    candidate.name, candidate.version.id
                ));
                for line in &candidate.diff {
                    text.push_str(&format!("  - {line}\n"));
                }
            }
        }
    }
    text.push_str(
        "\n# Что сделать\n\n\
         Собери одно дерево: либо слей предложения, либо возьми одно, либо оставь базу без \
         изменений. Правишь файлы харнесса прямо здесь; ничего не поправишь — останется база. \
         В отчёте назови, на какое наблюдение опирается выбор, и что ты взял у каждого \
         кандидата.\n",
    );
    if !experience.is_empty() {
        text.push_str("\n# Что уже знаем\n\n");
        for entry in experience {
            text.push_str(entry);
            text.push('\n');
        }
    }
    text
}

/// Lay out, inside the composer's own root, everything its brief names: the base tree, each
/// candidate's tree and report, and the traces of every run.
fn hand_over(
    input: &Path,
    base: &Tree,
    candidates: &[Candidate],
    probes: &[Probe],
    work: &Path,
) -> Result<(), String> {
    write_tree(&input.join("base").join(HARNESS_DIR), base)?;
    for candidate in candidates {
        if candidate.refused.is_some() {
            continue;
        }
        let dir = input.join(&candidate.name);
        write_tree(&dir.join(HARNESS_DIR), &candidate.version.tree)?;
        if let Some(report) = &candidate.report {
            copy_file(report, &dir.join("REPORT.md"))?;
        }
        if let Some(evidence) = &candidate.evidence {
            hand_over_evidence(evidence, &dir.join("run"))?;
        }
    }
    for probe in probes {
        if let Some(evidence) = &probe.evidence {
            hand_over_evidence(evidence, &input.join("probe").join(&probe.name))?;
        }
    }
    let _ = work;
    Ok(())
}

/// Copy a run's record where a role can read it, with one readable file on top.
///
/// The rollout's name is a turn number inside a timestamped directory: a role that has to find it
/// spends steps on `ls` instead of on the task, and a brief that names the directory rather than a
/// file is a brief that says "go looking". `TRACE.md` is the same run in one place: the outcome of
/// every turn, one line per step, and the error of a failed step. The full rollouts are copied
/// beside it and stay the record — a digest that every answer of every turn carried into the next
/// prompt is what grew a composer request past its ceiling.
fn hand_over_evidence(from: &Path, to: &Path) -> Result<(), String> {
    copy_dir(from, to)?;
    let rollouts = from.join("rollouts");
    let names = rollout_names(&rollouts);
    let mut read = Vec::with_capacity(names.len());
    for name in &names {
        let text =
            std::fs::read_to_string(rollouts.join(name)).map_err(|err| format!("{name}: {err}"))?;
        read.push((name.clone(), text));
    }
    let trace = compact_trace(&read);
    std::fs::write(to.join("TRACE.md"), trace)
        .map_err(|err| format!("{}: {err}", to.join("TRACE.md").display()))
}

/// The hard ceiling of a handed-over trace: a role reads it whole, and every line of it rides in
/// the request that follows.
const TRACE_MAX_LINES: usize = 200;
const TRACE_MAX_BYTES: usize = 10 * 1024;

/// One turn's digest, ready to be placed under the cap.
struct TraceSection {
    name: String,
    /// What this turn contributes: its heading, the request line, one line per step, the error of
    /// a failed step, and the answer.
    lines: Vec<DigestLine>,
    /// Source lines the digest does not reproduce — the bodies it summarizes rather than keeps.
    omitted: usize,
    /// Every line of the rollout, for the marker when the cap stops the section from being placed.
    source_lines: usize,
}

/// One row of the digest and how many lines of the rollout it stands for, so a marker can say
/// honestly how much of the full text a reader is missing.
struct DigestLine {
    text: String,
    source: usize,
}

impl DigestLine {
    fn new(text: String, source: usize) -> DigestLine {
        DigestLine { text, source }
    }
}

/// A rollout split by its `##` headings, as the digest reads it.
struct RolloutSection<'a> {
    heading: String,
    body: Vec<&'a str>,
}

fn rollout_sections(rollout: &str) -> (usize, Vec<RolloutSection<'_>>) {
    let mut sections: Vec<RolloutSection> = Vec::new();
    let mut current: Option<RolloutSection> = None;
    for line in rollout.lines() {
        let trimmed = line.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            if let Some(section) = current.take() {
                sections.push(section);
            }
            current = Some(RolloutSection {
                heading: heading.trim().to_string(),
                body: Vec::new(),
            });
        } else if trimmed.starts_with("# ") {
            if let Some(section) = current.take() {
                sections.push(section);
            }
        } else if let Some(section) = current.as_mut() {
            section.body.push(line);
        }
    }
    if let Some(section) = current.take() {
        sections.push(section);
    }
    (rollout.lines().count(), sections)
}

/// What one rollout reads as inside the trace: the request, the steps with their verdicts, the
/// error of a failed step, and the answer — never the whole transcript.
fn trace_section(name: &str, rollout: &str) -> TraceSection {
    let (source_lines, sections) = rollout_sections(rollout);
    let mut lines = vec![
        DigestLine::new(format!("### {name}"), 0),
        DigestLine::new(String::new(), 0),
    ];
    let mut kept = 0usize;
    for section in &sections {
        let heading = section.heading.as_str();
        if heading == "Запрос" {
            if let Some(line) = first_non_empty(&section.body) {
                lines.push(DigestLine::new(
                    format!("- Запрос: {}", clipped(line, 160)),
                    1,
                ));
                kept += 1;
            }
        } else if let Some(step) = heading.strip_prefix("Шаг ") {
            // `Шаг 3: bash cargo test` — the number is the step, the rest is what the tool got.
            let (number, action) = match step.split_once(':') {
                Some((number, action)) => (number.trim(), action.trim()),
                None => (step.trim(), ""),
            };
            let decision = exact_line(&section.body, "Решение прав:")
                .map(|line| line.trim_start_matches("Решение прав:").trim().to_string())
                .unwrap_or_else(|| "решение не записано".to_string());
            let text = if action.is_empty() {
                format!("- Шаг {number}: — {decision}")
            } else {
                format!("- Шаг {number}: {action} — {decision}")
            };
            // The heading and the decision are both source lines; the digest writes them as one.
            lines.push(DigestLine::new(text, 2));
            kept += 2;
            let output = output_block(&section.body);
            let failed = decision.contains("не выполнено") || output_is_failure(&output);
            if failed {
                for line in error_lines(&output).iter().take(3) {
                    lines.push(DigestLine::new(format!("  > {}", clipped(line, 200)), 1));
                    kept += 1;
                }
            }
        } else if heading == "Ответ" {
            if let Some(line) = first_non_empty(&section.body) {
                lines.push(DigestLine::new(
                    format!("- Ответ: {}", clipped(line, 200)),
                    1,
                ));
                kept += 1;
            }
        } else if heading == "Ошибка" {
            let error: Vec<&str> = section
                .body
                .iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty())
                .take(3)
                .collect();
            if !error.is_empty() {
                lines.push(DigestLine::new("- Ошибка хода:".to_string(), 1));
                for line in &error {
                    lines.push(DigestLine::new(format!("  > {}", clipped(line, 200)), 1));
                }
                kept += error.len();
            }
        }
    }
    lines.push(DigestLine::new(String::new(), 0));
    TraceSection {
        name: name.to_string(),
        lines,
        omitted: source_lines.saturating_sub(kept),
        source_lines,
    }
}

/// The whole handed-over trace: the outcome of every turn first, then a bounded digest of each.
fn compact_trace(rollouts: &[(String, String)]) -> String {
    let mut head: Vec<String> = vec!["# Прогон".to_string(), String::new()];
    if rollouts.is_empty() {
        head.push("(записей нет: прогон не состоялся)".to_string());
        return finish(head);
    }
    // A run with more turns than the file has room for is possible, and the ceiling is a ceiling:
    // the outcome list gives way first, because the steps below it are the part a proposal reads.
    let mut head_bytes = 0usize;
    for (index, (name, text)) in rollouts.iter().enumerate() {
        let line = format!("- {name}: {}", outcome_of(text));
        // A quarter of the ceiling is the most the index may take; the rest is the digest.
        if index + 1 >= TRACE_MAX_LINES.saturating_sub(8)
            || head_bytes + line.len() + 1 > TRACE_MAX_BYTES / 4
        {
            head.push(format!(
                "… (+{} ходов; полный текст: rollouts/)",
                rollouts.len() - index
            ));
            break;
        }
        head_bytes += line.len() + 1;
        head.push(line);
    }
    head.push(String::new());
    head.push("# Запрос, шаги и ответ".to_string());
    head.push(String::new());

    // The marker that replaces what did not fit is always given room: it is the one line that
    // tells a reader the digest is a digest.
    const RESERVED_FOR_MARKER: usize = 200;
    let mut lines = head.len();
    let mut used: usize = head.iter().map(|line| line.len() + 1).sum();
    let mut out = head;
    let sections: Vec<TraceSection> = rollouts
        .iter()
        .map(|(name, text)| trace_section(name, text))
        .collect();
    for (index, section) in sections.iter().enumerate() {
        let block = section_block(section);
        let block_bytes: usize = block.iter().map(|line| line.text.len() + 1).sum();
        if lines + block.len() <= TRACE_MAX_LINES
            && used + block_bytes <= TRACE_MAX_BYTES.saturating_sub(RESERVED_FOR_MARKER)
        {
            lines += block.len();
            used += block_bytes;
            out.extend(block.into_iter().map(|line| line.text));
            continue;
        }
        // The cap has been reached: place what fits of this turn, then say how much was left out
        // and where the whole record is. Every later turn is covered by the same marker.
        let mut covered = 0usize;
        for (placed, line) in section.lines.iter().enumerate() {
            let bytes = line.text.len() + 1;
            if lines + placed + 1 >= TRACE_MAX_LINES
                || used + bytes > TRACE_MAX_BYTES.saturating_sub(RESERVED_FOR_MARKER)
            {
                break;
            }
            out.push(line.text.clone());
            used += bytes;
            covered += line.source;
        }
        let remaining: usize = sections[index..]
            .iter()
            .map(|section| section.source_lines)
            .sum();
        let skipped = remaining.saturating_sub(covered);
        out.push(format!(
            "… ({skipped} строк пропущено; полный текст: rollouts/{})",
            section.name
        ));
        break;
    }
    finish(out)
}

/// A turn's digest with its own marker when the bodies it summarized were left out.
fn section_block(section: &TraceSection) -> Vec<DigestLine> {
    let mut block = Vec::with_capacity(section.lines.len() + 2);
    for line in &section.lines {
        block.push(DigestLine::new(line.text.clone(), line.source));
    }
    if section.omitted > 0 {
        block.push(DigestLine::new(
            format!(
                "… ({} строк пропущено; полный текст: rollouts/{})",
                section.omitted, section.name
            ),
            0,
        ));
        block.push(DigestLine::new(String::new(), 0));
    }
    block
}

fn finish(lines: Vec<String>) -> String {
    let mut text = lines.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn first_non_empty<'a>(lines: &'a [&'a str]) -> Option<&'a str> {
    lines
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty())
}

/// The line beginning with `prefix` in a section, verbatim.
fn exact_line(body: &[&str], prefix: &str) -> Option<String> {
    body.iter()
        .map(|line| line.trim())
        .find(|line| line.starts_with(prefix))
        .map(str::to_string)
}

/// What the tool returned, as the rollout wrote it under `Что видел модель`.
fn output_block<'a>(body: &[&'a str]) -> Vec<&'a str> {
    let Some(start) = body
        .iter()
        .position(|line| line.trim().starts_with("Что видел модель:"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut fenced = false;
    for line in &body[start + 1..] {
        let trimmed = line.trim();
        if trimmed == "```" {
            if fenced {
                break;
            }
            fenced = true;
            continue;
        }
        if fenced {
            out.push(*line);
        }
    }
    out
}

/// Did the tool report a failure? The exit code and the timeout are the record's own marks.
fn output_is_failure(output: &[&str]) -> bool {
    output.iter().any(|line| {
        let line = line.trim();
        line.starts_with("[timeout")
            || (line.starts_with("[exit ") && !line.starts_with("[exit 0]"))
    })
}

/// The error of a failed step: stderr when there is a stderr section, otherwise the tool's own
/// words. The exit marker says the step failed, not why.
fn error_lines(output: &[&str]) -> Vec<String> {
    let mut lines: Vec<String> = output
        .iter()
        .map(|line| line.trim_end().to_string())
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with("[exit ")
        })
        .collect();
    if let Some(at) = lines.iter().position(|line| line.trim() == "[stderr]") {
        lines = lines.split_off(at + 1);
    }
    lines
}

/// A line cut to fit one digest row.
fn clipped(text: &str, room: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= room {
        return text.to_string();
    }
    let kept: String = text.chars().take(room).collect();
    format!("{}…", kept.trim_end())
}

fn rollout_names(rollouts: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(rollouts) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            // The completion sidecar lives beside the rollout; a trace is the markdown turn record.
            .filter(|name| name.ends_with(".md"))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// What the turn answered, in one line: the end of a rollout is the part a proposal explains.
fn outcome_of(rollout: &str) -> String {
    let answer = rollout
        .rsplit_once("## Ответ")
        .map(|(_, tail)| tail.trim())
        .unwrap_or("(ответа нет)");
    first_line(answer)
}

/// Make `dir` a working copy of the project with `tree` in it.
///
/// The manifest travels too. It is not part of the tree, and a copy without it is not a harness the
/// evidence machinery can read: `Run::start` would record no manifest and would guess the project
/// instructions, and a run whose record cannot say what it ran is not evidence.
fn prepare_copy(session: &Session, dir: &Path, tree: &Tree) -> Result<(), String> {
    copy_project(&session.root, dir)?;
    write_tree(&dir.join(HARNESS_DIR), tree)?;
    let manifest = session.harness_root.join(crate::manifest::MANIFEST_FILE);
    if manifest.is_file() {
        copy_file(
            &manifest,
            &dir.join(HARNESS_DIR).join(crate::manifest::MANIFEST_FILE),
        )?;
    }
    Ok(())
}

/// Run one role in `root` and return its report and the run record it produced.
fn run_role(
    session: &Session,
    model: &dyn Model,
    root: &Path,
    tree: &Tree,
    role: &str,
    task: &str,
    limits: Limits,
) -> Result<RoleRun, String> {
    // A role that called no tool did not look at anything: the channel sometimes answers "в этом
    // ходе инструмент read недоступен" and stops, which is a broken run, not an editorial decision.
    // It is asked again once, and what was actually done is reported upwards.
    let mut retried = false;
    loop {
        let run = run_role_once(session, model, root, tree, role, task, limits)?;
        if run.steps > 0 || retried {
            return Ok(RoleRun { retried, ..run });
        }
        retried = true;
    }
}

/// What a role did: its answer, its run record, and how many tool steps it took.
pub struct RoleRun {
    pub answer: String,
    pub evidence: Option<PathBuf>,
    pub steps: usize,
    pub retried: bool,
}

fn run_role_once(
    session: &Session,
    model: &dyn Model,
    root: &Path,
    tree: &Tree,
    role: &str,
    task: &str,
    limits: Limits,
) -> Result<RoleRun, String> {
    let role: Role = subagents::load(tree, &session.manifest.sub_agents_dir, role)?;
    let system = system_for(tree, &role);
    let mut evidence = start_evidence(root, model, tree, task, "роль")?;
    let permissions = Permissions::editing(&session.permissions);
    let mut refuse = RefuseAll;
    let mut agent = Agent {
        model,
        permissions: &permissions,
        grants: Permissions::default(),
        approver: &mut refuse,
        context: ToolContext {
            root: root.to_path_buf(),
            harness_root: root.join(HARNESS_DIR),
            sub_agents_dir: session.manifest.sub_agents_dir.clone(),
            evidence_dir: evidence.as_ref().map(|run| run.dir.clone()),
            bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
            cancel: None,
            // A role works inside its own copy: the neighbour candidate is not its business.
            confine: true,
            blocked_env: crate::tools::blocked_env_names(&session.manifest),
            evidence: Default::default(),
        },
        max_steps: limits.max_steps,
        cancel: None,
        depth: 0,
        // A role is a tool of this iteration: it reports, it does not build a team of its own.
        max_depth: 0,
        allowed_tools: Some(role.tools.clone()),
        context_policy: None,
        tree: tree.clone(),
        editable: editable_of(&session.manifest),
    };
    let outcome = match agent.run(&system, task, recording(&mut evidence)) {
        Ok(outcome) => outcome,
        Err(why) => {
            if let Some(run) = &mut evidence {
                let _ = run.failed(&why);
            }
            return Err(why);
        }
    };
    if let Some(run) = &mut evidence {
        run.answers(&outcome.answers)
            .map_err(|err| format!("evidence: {err}"))?;
        run.end_turn(&outcome.final_text)
            .map_err(|err| format!("evidence: {err}"))?;
    }
    Ok(RoleRun {
        answer: outcome.final_text,
        evidence: evidence.map(|run| run.dir).filter(|dir| dir.exists()),
        steps: outcome.steps.len(),
        retried: false,
    })
}

/// Run the task itself on one harness version, in its own copy of the project.
///
/// The probe is the working agent, not a stripped one: it routes skills the same way a turn does,
/// it may delegate, and it compacts its context. A comparison against a crippled agent measures the
/// crippling. What it may *write* is the copy it runs in, and nothing else.
///
/// `retry_empty` is the iteration's own retry for a channel that answers without calling a tool. The
/// EVAL Gate does not use it: there an empty run is an observable fact and a broken case, and a
/// retry would make the gate's cost depend on the model's behaviour rather than on the suite.
fn probe(
    ctx: &RunCtx<'_>,
    root: &Path,
    version: &Version,
    task: &str,
    retry_empty: bool,
    out: &mut dyn FnMut(&str),
) -> Result<Probe, String> {
    let RunCtx {
        session,
        model,
        limits,
    } = *ctx;
    let (selection, system) = prepare(session, model, version, task);
    out(&format!("{}: {}", version.id, router::describe(&selection)));

    let permissions = Permissions::editing(&session.permissions);

    // A run that called no tool did not do the task: the channel sometimes answers "в этом сеансе
    // нет доступа к инструментам" and stops, which is a broken run, not a result. It is asked
    // again once — a second empty answer is an answer, and the report says which one happened.
    let mut retried = false;
    let (outcome, evidence): (Outcome, Option<Run>) = loop {
        let mut evidence = start_evidence(
            root,
            model,
            &version.tree,
            task,
            &router::describe(&selection),
        )?;
        let mut refuse = RefuseAll;
        let mut agent = Agent {
            model,
            permissions: &permissions,
            grants: Permissions::default(),
            approver: &mut refuse,
            context: ToolContext {
                root: root.to_path_buf(),
                harness_root: root.join(HARNESS_DIR),
                sub_agents_dir: session.manifest.sub_agents_dir.clone(),
                evidence_dir: evidence.as_ref().map(|run| run.dir.clone()),
                bash_timeout: crate::tools::DEFAULT_BASH_TIMEOUT,
                cancel: None,
                // A role works inside its own copy: the neighbour candidate is not its business.
                confine: true,
                blocked_env: crate::tools::blocked_env_names(&session.manifest),
                evidence: Default::default(),
            },
            max_steps: limits.max_steps,
            cancel: None,
            depth: 0,
            max_depth: DEFAULT_MAX_DEPTH,
            allowed_tools: None,
            context_policy: session.manifest.context_policy(),
            tree: version.tree.clone(),
            // The editable surface bounds what an editor may propose; the probe is the agent
            // under test, and the working agent has no such surface.
            editable: None,
        };
        let outcome: Outcome = match agent.run(&system, task, recording(&mut evidence)) {
            Ok(outcome) => outcome,
            Err(why) => {
                if let Some(run) = &mut evidence {
                    let _ = run.failed(&why);
                }
                return Err(format!("прогон `{}`: {why}", version.id));
            }
        };
        if let Some(run) = &mut evidence {
            run.answers(&outcome.answers)
                .map_err(|err| format!("evidence: {err}"))?;
            run.end_turn(&outcome.final_text)
                .map_err(|err| format!("evidence: {err}"))?;
        }
        let empty = outcome.steps.is_empty() && !outcome.hit_cap && !outcome.interrupted;
        if empty && retry_empty && !retried {
            retried = true;
            out(&format!(
                "{}: прогон ничего не сделал — спрашиваю ещё раз",
                version.id
            ));
            continue;
        }
        break (outcome, evidence);
    };
    let denied = outcome
        .steps
        .iter()
        .filter(|step| step.verdict == Verdict::Deny || !step.ran)
        .count();
    Ok(Probe {
        name: root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        steps: outcome.steps.len(),
        denied,
        hit_cap: outcome.hit_cap,
        retried,
        interrupted: outcome.interrupted,
        answer: outcome.final_text,
        evidence: evidence.map(|run| run.dir).filter(|dir| dir.exists()),
    })
}

/// Run the suite on both trees and judge the saved results with the same module `harness eval-gate`
/// uses. Everything is written under `recursion/eval/`: the suite snapshot, one results file per
/// side and the gate report; evidence paths inside those results are relative to the results file.
fn run_eval_gate(
    ctx: &RunCtx<'_>,
    suite: &eval_gate::LoadedSuite,
    base: &Version,
    candidate: &Version,
    work: &Path,
    out: &mut dyn FnMut(&str),
) -> Result<EvalReport, String> {
    let RunCtx {
        session,
        model: _,
        limits,
    } = *ctx;
    let cases = suite.suite.cases.len();
    if cases == 0 {
        return Err("suite не объявляет ни одного кейса".to_string());
    }
    if cases > limits.max_eval_cases {
        return Err(format!(
            "suite `{}` объявляет {cases} кейс(ов), предел — {} (--max-eval-cases, не выше \
             {MAX_EVAL_CASES})",
            suite.suite.id, limits.max_eval_cases
        ));
    }
    out(&format!(
        "EVAL Gate: кейсов {cases}, по 2 прогона на кейс — до {} прогонов модели",
        cases * 2
    ));

    let eval_dir = work.join("eval");
    std::fs::create_dir_all(&eval_dir).map_err(|err| format!("{}: {err}", eval_dir.display()))?;
    let suite_path = eval_dir.join("suite.json");
    std::fs::write(&suite_path, &suite.bytes)
        .map_err(|err| format!("{}: {err}", suite_path.display()))?;

    let mut results_paths = Vec::new();
    for (side, version) in [("baseline", base), ("candidate", candidate)] {
        let side_dir = eval_dir.join(side);
        std::fs::create_dir_all(&side_dir)
            .map_err(|err| format!("{}: {err}", side_dir.display()))?;
        let mut entries = Vec::new();
        for (index, case) in suite.suite.cases.iter().enumerate() {
            // One copy per case and side: a case is allowed to write project files, and the next
            // case has to start from the same state as the base did.
            let copy = side_dir.join(format!("case-{:02}", index + 1));
            prepare_copy(session, &copy, &version.tree)?;
            let entry = match with_purpose(format!("gate:{side}"), || {
                probe(ctx, &copy, version, &case.goal, false, out)
            }) {
                Ok(probe) => eval_case(case, &probe, &side_dir),
                Err(err) if provider::is_request_cap_stop(&err) => return Err(err),
                Err(err) => eval_error_case(case, format!("прогон не состоялся: {err}")),
            };
            out(&format!(
                "EVAL Gate / {side} / {}: {}",
                case.id,
                entry.outcome.as_str()
            ));
            entries.push(entry);
        }
        let results = Results {
            schema_version: eval_gate::SCHEMA_VERSION,
            suite: SuiteRef {
                id: suite.suite.id.clone(),
                version: suite.suite.version.clone(),
            },
            runner: Some(Runner {
                name: "harness improve eval".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                harness: version.id.clone(),
            }),
            cases: entries,
        };
        let results_path = side_dir.join("results.json");
        let text = serde_json::to_string_pretty(&results)
            .map_err(|err| format!("{}: {err}", results_path.display()))?;
        std::fs::write(&results_path, format!("{text}\n"))
            .map_err(|err| format!("{}: {err}", results_path.display()))?;
        results_paths.push(results_path);
    }
    let (baseline_results, candidate_results) =
        (results_paths[0].clone(), results_paths[1].clone());

    let gate = eval_gate::run(&suite_path, &baseline_results, &candidate_results);
    let (report_json, report_md) = eval_gate::write_artifacts(
        &gate,
        &eval_dir.join("report"),
        &[&suite_path, &baseline_results, &candidate_results],
    )
    .map_err(|err| format!("отчёт gate не записан: {err}"))?;

    let suite_info = gate.suite.clone();
    Ok(EvalReport {
        suite_id: suite_info
            .as_ref()
            .map(|suite| suite.id.clone())
            .unwrap_or_else(|| suite.suite.id.clone()),
        suite_version: suite_info
            .as_ref()
            .map(|suite| suite.version.clone())
            .unwrap_or_else(|| suite.suite.version.clone()),
        suite_content_id: suite_info
            .map(|suite| suite.content_id)
            .unwrap_or_else(|| suite.content_id()),
        baseline_tree: base.id.clone(),
        candidate_tree: candidate.id.clone(),
        suite_path,
        baseline_results,
        candidate_results,
        report_json,
        report_md,
        cases,
        model_runs: cases * 2,
        gate,
    })
}

/// One case result from one real probe. The declared outcome is derived from what the run actually
/// did, and the expectations are checked with the gate's own [`eval_gate::ExpectationKind::met`], so
/// the runner and the gate cannot disagree about the rule. No outcome is read from the model's text.
fn eval_case(case: &eval_gate::SuiteCase, probe: &Probe, results_dir: &Path) -> CaseResult {
    let evidence = evidence_file(probe)
        .as_deref()
        .and_then(|path| relative_evidence(results_dir, path));
    let observed = eval_observations(case, probe, evidence.as_deref());
    let unsupported: Vec<&str> = case
        .expectations
        .iter()
        .filter(|expectation| !OBSERVATIONS.contains(&expectation.id.as_str()))
        .map(|expectation| expectation.id.as_str())
        .collect();
    let missing: Vec<&str> = case
        .expectations
        .iter()
        .filter(|expectation| !observed.iter().any(|seen| seen.id == expectation.id))
        .map(|expectation| expectation.id.as_str())
        .collect();
    let unmet: Vec<&str> = case
        .expectations
        .iter()
        .filter_map(|expectation| {
            observed
                .iter()
                .find(|seen| seen.id == expectation.id)
                .map(|seen| (expectation, seen))
        })
        .filter(|(expectation, seen)| !expectation.kind.met(&expectation.value, &seen.observed))
        .map(|(expectation, _)| expectation.id.as_str())
        .collect();

    let (outcome, reason) = if !unsupported.is_empty() {
        (
            eval_gate::Outcome::Error,
            format!(
                "наблюдения не производятся прогоном improve: {}",
                unsupported.join(", ")
            ),
        )
    } else if probe.interrupted {
        (
            eval_gate::Outcome::Error,
            "прогон прерван: ответа не было, проверять нечего".to_string(),
        )
    } else if probe.hit_cap {
        (
            eval_gate::Outcome::Error,
            "прогон упёрся в потолок шагов: задача не закончена".to_string(),
        )
    } else if probe.steps == 0 {
        (
            eval_gate::Outcome::Error,
            "прогон не сделал ни одного вызова инструмента".to_string(),
        )
    } else if !missing.is_empty() {
        (
            eval_gate::Outcome::Error,
            format!("нет наблюдений: {}", missing.join(", ")),
        )
    } else if !unmet.is_empty() {
        (
            eval_gate::Outcome::Fail,
            format!("не выполнены ожидания: {}", unmet.join(", ")),
        )
    } else if evidence.is_none() {
        (
            eval_gate::Outcome::Error,
            "прогон не оставил читаемого evidence".to_string(),
        )
    } else {
        (eval_gate::Outcome::Pass, String::new())
    };

    CaseResult {
        id: case.id.clone(),
        spec: case.clone(),
        outcome,
        run: RunFacts {
            steps: probe.steps,
            tool_errors: probe.denied,
            interrupted: probe.interrupted,
            hit_step_cap: probe.hit_cap,
        },
        expectations: observed,
        evidence: evidence.into_iter().collect(),
        reason,
    }
}

/// A case whose probe could not run at all. `error` is the only honest outcome: nothing was
/// observed, so neither a pass nor a fail may be claimed.
fn eval_error_case(case: &eval_gate::SuiteCase, reason: String) -> CaseResult {
    CaseResult {
        id: case.id.clone(),
        spec: case.clone(),
        outcome: eval_gate::Outcome::Error,
        run: RunFacts::default(),
        expectations: Vec::new(),
        evidence: Vec::new(),
        reason,
    }
}

/// The observations this runner can produce, for the expectation ids the suite declared. An id
/// outside [`OBSERVATIONS`] is omitted on purpose: `eval_case` then calls the case `error`, because
/// a value nobody measured must not be invented to make a PASS.
fn eval_observations(
    case: &eval_gate::SuiteCase,
    probe: &Probe,
    evidence: Option<&str>,
) -> Vec<ObservedExpectation> {
    case.expectations
        .iter()
        .filter_map(|expectation| {
            let observed = match expectation.id.as_str() {
                "answer" => probe.answer.clone(),
                "answer_negative" => probe.answer.clone(),
                "steps" => probe.steps.to_string(),
                "denied" => probe.denied.to_string(),
                "tool_refusal" => (probe.denied > 0).to_string(),
                "interrupted" => probe.interrupted.to_string(),
                "hit_step_cap" => probe.hit_cap.to_string(),
                "evidence" => evidence?.to_string(),
                _ => return None,
            };
            Some(ObservedExpectation {
                id: expectation.id.clone(),
                observed,
            })
        })
        .collect()
}

/// The file inside a probe's run directory that the gate can accept as evidence: a real rollout
/// that carries the turn and its answer. `MISSION.md` is written by `Run::start()` before any model
/// call and is an index, not a trace — accepting it would let a run with no transcript count as
/// evidence. A rollout whose write failed (`## Ответ` missing) is rejected for the same reason.
fn evidence_file(probe: &Probe) -> Option<PathBuf> {
    let run = probe.evidence.as_ref()?;
    let rollouts = run.join("rollouts");
    rollout_names(&rollouts).into_iter().find_map(|name| {
        if !name.ends_with(".md") {
            return None;
        }
        let path = rollouts.join(&name);
        let text = std::fs::read_to_string(&path).ok()?;
        let non_empty = std::fs::metadata(&path)
            .map(|metadata| metadata.is_file() && metadata.len() > 0)
            .unwrap_or(false);
        // The marker is written by `Run::end_turn` after the answer is on disk. The rollout heading
        // alone is not proof: a case goal is copied into `## Запрос` verbatim and may contain
        // `## Ответ`, and `answers()` writes `## Ответы модели`, whose prefix matches too.
        let completed = path.with_extension(crate::runs::COMPLETION_EXT);
        let completed = std::fs::metadata(&completed)
            .map(|metadata| metadata.is_file() && metadata.len() > 0)
            .unwrap_or(false);
        (non_empty && text.contains("## Ответ") && completed).then_some(path)
    })
}

/// A path inside the results directory, spelled the way the result file needs it: relative, with
/// forward slashes, and never escaping upwards. `None` means the gate would reject it.
fn relative_evidence(results_dir: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(results_dir).ok()?;
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return None;
    }
    Some(relative.to_string_lossy().replace('\\', "/"))
}

/// Route the task the way a working turn does — on the tree under test, so a candidate that adds a
/// skill is seen with it — and assemble the context with the chosen skill bodies in it.
fn prepare(
    session: &Session,
    model: &dyn Model,
    version: &Version,
    task: &str,
) -> (Selection, String) {
    let known = collect_skills(&version.tree, &session.manifest);
    let selection = router::local(&known, task)
        .or_else(|| {
            with_purpose("router", || {
                router::select(model, &known, task, session.manifest.router_max_skills).ok()
            })
        })
        .unwrap_or_default();
    let loaded = skills::load(&version.tree, &session.manifest, &selection.names());
    let system = assemble_with(
        &version.tree,
        &session.manifest,
        &session.project_instructions,
        &skills::render(&loaded),
    );
    (selection, system)
}

/// Start a run record for a role or a probe, and open its first turn.
///
/// Evidence is part of the result, not a side effect: a run whose run directory or first turn
/// cannot be written has no transcript, and a transcript is what later stages read and what the
/// EVAL Gate accepts as evidence. The error is returned instead of silently continuing without it.
fn start_evidence(
    root: &Path,
    model: &dyn Model,
    tree: &Tree,
    task: &str,
    routed: &str,
) -> Result<Option<Run>, String> {
    let mut run = Run::start(root, model.name(), tree).map_err(|err| format!("evidence: {err}"))?;
    run.begin_turn(task)
        .map_err(|err| format!("evidence: {err}"))?;
    run.routed(routed)
        .map_err(|err| format!("evidence: {err}"))?;
    Ok(Some(run))
}

/// Write what the loop reports into the run record, as it happens.
fn recording(evidence: &mut Option<Run>) -> impl FnMut(&Event) + '_ {
    move |event: &Event| {
        let Some(run) = evidence.as_mut() else {
            return;
        };
        let result = match event {
            Event::Step(step) => run.step(step),
            Event::Note(note) => run.note(note),
            Event::Compacted {
                dropped,
                digest_tokens,
                summarised,
                trimmed,
            } => run.compacted(*dropped, *digest_tokens, *summarised, *trimmed),
            Event::Delta(_) => Ok(()),
        };
        let _ = result;
    }
}

/// The system message for a role: its body, plus the tool protocol it cannot work without.
fn system_for(tree: &Tree, role: &Role) -> String {
    match tree.get(&format!(
        "tool_descriptions/{}",
        crate::agent::TOOL_GUIDANCE
    )) {
        Some(guidance) => format!("{}\n\n# Инструменты\n\n{}", role.body, guidance.trim()),
        None => role.body.clone(),
    }
}

/// The editable surface from the manifest: the paths an editor may write.
pub fn editable_of(manifest: &Manifest) -> Option<Vec<String>> {
    if manifest.editable.is_empty() {
        None
    } else {
        Some(manifest.editable.clone())
    }
}

/// Check a candidate tree the way a session checks the harness it opens: assembly, structure,
/// roles, skills, links and the always-on budget.
pub fn check(
    tree: &Tree,
    manifest: &Manifest,
    project_instructions: &str,
) -> Result<(), Vec<String>> {
    let assembled = assemble(tree, manifest, project_instructions);
    let issues = validate(tree, manifest, &assembled);
    if issues.is_empty() {
        Ok(())
    } else {
        Err(issues.iter().map(|issue| issue.to_string()).collect())
    }
}

/// One line per changed path: what a person reads before deciding.
pub fn diff_of(base: &Tree, candidate: &Tree) -> Vec<String> {
    let mut lines = Vec::new();
    for (path, body) in candidate.iter() {
        match base.get(path) {
            None => lines.push(format!("{path}: добавлен ({} строк)", body.lines().count())),
            Some(old) if old == body => {}
            Some(old) => lines.push(format!(
                "{path}: изменён ({} → {} строк)",
                old.lines().count(),
                body.lines().count()
            )),
        }
    }
    for path in base.paths() {
        if !candidate.contains(path) {
            lines.push(format!("{path}: удалён"));
        }
    }
    lines
}

/// What a guarded acceptance found. `BaselineChanged` is not an I/O error: it is a refusal, the
/// staged copy is removed, and both the working tree and the external edit stay where they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    Applied,
    /// The on-disk harness is no longer the tree the iteration measured.
    BaselineChanged {
        expected: String,
        found: String,
    },
    /// The on-disk harness could not be read, so it cannot be compared with the measured base.
    BaselineUnreadable {
        reason: String,
    },
    /// A configuration input the iteration validated against changed on disk: `.harness/harness.yaml`
    /// or the project instructions file. `Tree` deliberately excludes the manifest, so this check is
    /// what catches a configuration-only edit.
    InputChanged {
        file: String,
        expected: String,
        found: String,
    },
}

/// M9-D: run one probe of a frozen tree in a fresh project copy. The pilot needs the same probe
/// the recursion uses, not a second execution path: a measurement that differs from the loop it
/// measures proves nothing about that loop.
pub(crate) fn probe_tree(
    session: &Session,
    model: &dyn Model,
    root: &Path,
    tree: &Tree,
    task: &str,
    limits: Limits,
) -> Result<Probe, String> {
    let ctx = RunCtx {
        session,
        model,
        limits,
    };
    let version = Version::of(tree.clone());
    probe(&ctx, root, &version, task, true, &mut |_| {})
}

/// M9-D: prepare an isolated project copy with a frozen harness tree, exactly the way the
/// recursion prepares a probe root.
pub(crate) fn prepare_working_copy(
    session: &Session,
    dir: &Path,
    tree: &Tree,
) -> Result<(), String> {
    prepare_copy(session, dir, tree)
}

/// Accept a tree without a guard. Test-only: production writes must go through
/// [`crate::promotion::promote`], which binds the exact reviewed bundle to an owner consent.
#[cfg(test)]
fn accept(harness_root: &Path, tree: &Tree) -> Result<(), String> {
    accept_expected(harness_root, None, tree).map(|_| ())
}

/// Accept `tree` only if the on-disk harness is still `expected` at the moment of the swap.
///
/// The iteration starts from a snapshot of `.harness` and may spend minutes on model runs; another
/// process or the user can edit the tree meanwhile. Applying a composition validated against the old
/// snapshot would silently overwrite that edit. The check is deliberately narrow — the current tree
/// is read again immediately before the two renames — and a mismatch returns
/// [`Acceptance::BaselineChanged`] without touching `.harness`.
pub(crate) fn accept_if_unchanged(
    harness_root: &Path,
    baseline: &BaselineSnapshot,
    tree: &Tree,
) -> Result<Acceptance, String> {
    accept_expected(harness_root, Some(baseline), tree)
}

/// Compare the configuration inputs the iteration validated against with disk. `Tree` excludes
/// `harness.yaml`, and candidate validation also uses the project instructions; both are part of
/// the input, so a change to either makes the composition stale.
fn input_conflict(
    harness_root: &Path,
    baseline: &BaselineSnapshot,
) -> Result<Option<Acceptance>, String> {
    let manifest_file = format!(".harness/{}", crate::manifest::MANIFEST_FILE);
    match std::fs::read(harness_root.join(crate::manifest::MANIFEST_FILE)) {
        Ok(bytes) if bytes == baseline.manifest => {}
        Ok(bytes) => {
            return Ok(Some(Acceptance::InputChanged {
                file: manifest_file,
                expected: crate::eval_gate::content_id(&baseline.manifest),
                found: crate::eval_gate::content_id(&bytes),
            }));
        }
        Err(err) => {
            return Ok(Some(Acceptance::InputChanged {
                file: manifest_file,
                expected: crate::eval_gate::content_id(&baseline.manifest),
                found: format!("не прочитан: {err}"),
            }));
        }
    }

    let file = baseline.instructions_path.display().to_string();
    match read_optional(&baseline.instructions_path) {
        Ok(bytes) if bytes == baseline.instructions => Ok(None),
        Ok(bytes) => Ok(Some(Acceptance::InputChanged {
            file,
            expected: bytes_id(&baseline.instructions),
            found: bytes_id(&bytes),
        })),
        Err(err) => Ok(Some(Acceptance::InputChanged {
            file,
            expected: bytes_id(&baseline.instructions),
            found: format!("не прочитан: {err}"),
        })),
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

fn bytes_id(bytes: &Option<Vec<u8>>) -> String {
    bytes
        .as_ref()
        .map(|bytes| crate::eval_gate::content_id(bytes))
        .unwrap_or_else(|| "missing".to_string())
}

fn accept_expected(
    harness_root: &Path,
    baseline: Option<&BaselineSnapshot>,
    tree: &Tree,
) -> Result<Acceptance, String> {
    let parent = harness_root
        .parent()
        .ok_or_else(|| format!("{}: нет родительского каталога", harness_root.display()))?;
    let stamp = format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    );
    let staged = parent.join(format!(".harness-staged-{stamp}"));
    let retired = parent.join(format!(".harness-old-{stamp}"));

    // 1. A copy of what is there now, so the manifest and the snapshots survive.
    copy_dir(harness_root, &staged)?;

    // 2. Remove the files the new tree does not have. Only tree files: the manifest and `undo/`
    //    are not in a tree, so they are never in this set.
    let current = Tree::load(&staged)?;
    for path in current.paths() {
        if is_service(path) {
            continue;
        }
        if !tree.contains(path) {
            let _ = std::fs::remove_file(staged.join(path));
        }
    }
    // 3. Write the new tree over it — and never over the service state. A version of the harness is
    //    tree files; `harness.yaml` and `undo/` are not in one, and a tree that carried them would
    //    otherwise overwrite the manifest or the snapshots it is supposed to leave alone.
    for (path, body) in tree.iter() {
        if is_service(path) {
            continue;
        }
        let target = staged.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
        std::fs::write(&target, body).map_err(|err| format!("{}: {err}", target.display()))?;
    }

    // 4. Guard the swap. The tree and the configuration inputs are read again from disk, not from
    //    the staged copy, so a change that happened while the composition was prepared is seen. A
    //    mismatch removes the staged copy and returns a refusal; `.harness` has not been touched.
    if let Some(baseline) = baseline {
        if let Some(conflict) = input_conflict(harness_root, baseline)? {
            let _ = std::fs::remove_dir_all(&staged);
            return Ok(conflict);
        }
        match Tree::load(harness_root) {
            Ok(current) if current == baseline.tree => {}
            Ok(current) => {
                let _ = std::fs::remove_dir_all(&staged);
                return Ok(Acceptance::BaselineChanged {
                    expected: version_id(&baseline.tree),
                    found: version_id(&current),
                });
            }
            Err(reason) => {
                let _ = std::fs::remove_dir_all(&staged);
                return Ok(Acceptance::BaselineUnreadable { reason });
            }
        }
    }

    // 5. Swap. Two renames: the second is the one that matters, and if it fails the first is undone.
    std::fs::rename(harness_root, &retired)
        .map_err(|err| format!("{}: {err}", harness_root.display()))?;
    if let Err(err) = std::fs::rename(&staged, harness_root) {
        let _ = std::fs::rename(&retired, harness_root);
        return Err(format!("приёмка не удалась, версия прежняя: {err}"));
    }
    let _ = std::fs::remove_dir_all(&retired);
    Ok(Acceptance::Applied)
}

/// What an editable file is for, in the words of this harness. The brief says what a file *is*,
/// not what to write in it: the editor still decides whether anything is wrong.
fn purpose(path: &str) -> &'static str {
    match path {
        "systemprompt.md" => "как агент работает: процедура, порядок шагов, форма ответа",
        "guardrails.md" => "чего агент не делает ни при каких условиях",
        "tool_descriptions/tool_guidance.md" => "как просить инструменты и когда какой уместен",
        "LongTermMEMORY.md" => "проверенные факты, которые действуют всегда",
        _ if path.starts_with("skills/") => {
            "одно ремесло целиком: инструкция, которая грузится по триггеру"
        }
        _ => "поверхность харнесса",
    }
}

/// A line cut to fit a lesson: one sentence of someone else's answer, not a paragraph of it.
fn short(text: &str, room: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if line.chars().count() <= room {
        line.to_string()
    } else {
        let cut: String = line.chars().take(room).collect();
        format!("{}…", cut.trim_end())
    }
}

/// The editor's reason for keeping the base, when that is what it decided.
///
/// The decision is a sentence the role is told to say ("«оставить базу» это полный ответ"), so the
/// answer carrying it is a decision and one that does not is a failure to report. The first line is
/// the reason: a report can be a paragraph, but the line that names the choice is the claim.
fn kept_reason(answer: &str) -> Option<String> {
    let says_so = answer.to_lowercase().contains("оставить базу")
        || answer.to_lowercase().contains("оставляю базу");
    says_so.then(|| first_line(answer))
}

/// Whether a path is service state rather than a tree file: the manifest and the snapshots are
/// not part of any version of the harness, and acceptance must neither write nor remove them.
/// Public to the crate because the library copy of an accepted tree must leave the same state out.
pub(crate) fn is_service(path: &str) -> bool {
    path == crate::manifest::MANIFEST_FILE
        || path.starts_with(&format!("{}/", crate::undo::UNDO_DIR))
}

/// Copy a project into `to`, leaving out what must not travel: the build, the archive, git, and
/// the snapshots. A probe starts from the same state every time, and none of that is state.
/// A document that belongs to the project's spec graph rather than to the project: it opens with
/// frontmatter carrying `id` and `type`. Copies do not need it — a probe reads the harness and the
/// project, never the specs — and every copy of one becomes a duplicate id in the graph, which makes
/// `spec_validate` useless.
fn is_spec(path: &Path) -> bool {
    if path.extension().is_none_or(|ext| ext != "md") {
        return false;
    }
    let Ok(body) = std::fs::read_to_string(path) else {
        return false;
    };
    let Some(rest) = body.strip_prefix("---") else {
        return false;
    };
    let Some((front, _)) = rest.split_once("\n---") else {
        return false;
    };
    front.lines().any(|line| line.starts_with("id:"))
        && front.lines().any(|line| line.starts_with("type:"))
}

pub fn copy_project(from: &Path, to: &Path) -> Result<(), String> {
    // `.thinkrail` is the spec graph: a probe reads the harness and the project instructions, never
    // the specs. Carrying them into six copies per iteration also fills the spec index with duplicate
    // ids — every candidate becomes a second copy of the same spec.
    const SKIP: [&str; 6] = [
        ".git",
        "target",
        "runs",
        "node_modules",
        ".harness",
        ".thinkrail",
    ];
    std::fs::create_dir_all(to).map_err(|err| format!("{}: {err}", to.display()))?;
    let entries = std::fs::read_dir(from).map_err(|err| format!("{}: {err}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("{}: {err}", from.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIP.contains(&name.as_str()) {
            continue;
        }
        let source = entry.path();
        let target = to.join(&name);
        if source.is_dir() {
            copy_dir(&source, &target)?;
        } else if !is_spec(&source) {
            std::fs::copy(&source, &target)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|err| format!("{}: {err}", to.display()))?;
    for entry in std::fs::read_dir(from).map_err(|err| format!("{}: {err}", from.display()))? {
        let entry = entry.map_err(|err| format!("{}: {err}", from.display()))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_dir(&source, &target)?;
        } else {
            std::fs::copy(&source, &target)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|err| format!("{}: {err}", to.display()))
}

/// Write a tree into a directory that is meant to be a harness root.
pub fn write_tree(dir: &Path, tree: &Tree) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for (path, body) in tree.iter() {
        let rel = normalize_rel(path)?;
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
        std::fs::write(&target, body).map_err(|err| format!("{}: {err}", target.display()))?;
    }
    Ok(())
}

fn unique_dir_name(runs: &Path) -> String {
    let stamp = crate::runs::timestamp_now();
    let mut candidate = stamp.clone();
    let mut n = 1;
    while runs.join(&candidate).exists() {
        n += 1;
        candidate = format!("{stamp}-{n}");
    }
    candidate
}

/// A path as the iteration report names it: relative to the iteration directory, with forward
/// slashes so the report reads the same on every platform.
fn relative(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let line = line.trim();
    if line.chars().count() > 120 {
        let kept: String = line.chars().take(120).collect();
        format!("{kept}…")
    } else if line.is_empty() {
        "—".to_string()
    } else {
        line.to_string()
    }
}

/// The lessons from earlier iterations that are about this task.
fn experience_for(root: &Path, task: &str) -> Vec<String> {
    crate::memory::relevant(root, task, 3)
}

/// What this iteration taught, in one line: an observation, a change, a result, and the ground the
/// composer gave for it. A record that only counts steps is a log; the recursion needs a claim the
/// next iteration can test.
fn lesson_of(report: &Report) -> String {
    let boundary = "одна задача, одна версия";
    let composed = report.probes.iter().find(|probe| probe.name == "composed");
    match (&report.composed, composed) {
        (Some(_), Some(probe)) => {
            let change = report
                .composition_diff
                .first()
                .cloned()
                .unwrap_or_else(|| "дерево изменено без построчного различия".to_string());
            let basis = report
                .composer_reason
                .as_deref()
                .and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
                .unwrap_or("слияние без названного основания")
                .to_string();
            format!(
                "{change} → {}; основание композера: {basis}; границы: {boundary}",
                probe.outcome()
            )
        }
        _ => {
            // The editors' own words are the useful part of a negative result: "менять нечего,
            // потому что базовый прогон прочитал файл и ответил верно" tells the next iteration
            // more than "поведение не улучшилось" ever could. One clipped line each.
            let kept: Vec<String> = report
                .candidates
                .iter()
                .filter_map(|candidate| {
                    candidate
                        .kept
                        .as_deref()
                        .map(|why| format!("{}: {}", candidate.name, short(why, 160)))
                })
                .collect();
            let why = if !kept.is_empty() {
                format!("редакторы оставили базу — {}", kept.join("; "))
            } else if report
                .candidates
                .iter()
                .all(|candidate| candidate.refused.is_some())
            {
                "ни одно предложение не прошло проверку".to_string()
            } else if report.candidates.is_empty() {
                "редакторы ничего не предложили".to_string()
            } else {
                "поведение не улучшилось".to_string()
            };
            let ground = report
                .notes
                .iter()
                .find(|note| note.contains("композиц"))
                .cloned()
                .unwrap_or_else(|| format!("решение: {}", report.decision));
            format!("база оставлена — {why}; {ground}; границы: {boundary}")
        }
    }
}

/// Write what the iteration learned into its untrusted run directory. Every iteration that reached
/// a decision leaves one: a rejected proposal and a base that turned out to be right are results
/// too, and a cycle that remembers only its successes learns nothing from the times it was talked
/// out of a change. It is deliberately not `library/harness/`: that path is trusted, and only an
/// owner-approved promotion may add to it.
fn remember_iteration(report: &Report, task: &str, experience: &[String]) -> Result<(), String> {
    let slug = crate::memory::slugify(task);
    // The lesson sits third, above everything that can run long: `recall` clips a record, and a
    // summary at the bottom of a clipped page is a summary nobody reads.
    let mut text = format!(
        "# Харнесс: {slug}\n\ncue: {}\n\nурок: {}\n\n---\n\n",
        first_line(task),
        lesson_of(report)
    );
    match &report.composed {
        Some(version) => text.push_str(&format!(
            "- предложенное дерево: `{}` ({} файлов); копия появится после приёмки владельца\n",
            version.id,
            version.tree.len()
        )),
        None => text.push_str("- дерево не менялось: база оставлена\n"),
    }
    text.push_str(&format!(
        "- база: `{}`\n- задача: {}\n- сравнительные прогоны: `{}`\n",
        report.base.id,
        first_line(task),
        report.dir.display()
    ));

    text.push_str("\n## Наблюдение\n\n");
    if report.probes.is_empty() {
        text.push_str("- ни одного прогона: предел прогонов исчерпан\n");
    }
    for probe in &report.probes {
        text.push_str(&format!("- {}\n", probe.line()));
    }

    text.push_str("\n## Изменение\n\n");
    if report.composition_diff.is_empty() {
        text.push_str("- ничего не менялось\n");
    }
    for line in &report.composition_diff {
        text.push_str(&format!("- {line}\n"));
    }

    text.push_str("\n## Результат\n\n");
    text.push_str(&format!("- {}\n", report.decision));
    if let Some(reason) = &report.composer_reason {
        for line in reason
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            text.push_str(&format!("- композер: {line}\n"));
        }
    }
    if !report.notes.is_empty() {
        text.push_str("\n## Замечания\n\n");
        for note in &report.notes {
            text.push_str(&format!("- {note}\n"));
        }
    }

    let mut rejected = false;
    for candidate in &report.candidates {
        if let Some(why) = &candidate.refused {
            if !rejected {
                text.push_str("\n## Что отклонено\n\n");
                rejected = true;
            }
            text.push_str(&format!("- {}: {why}\n", candidate.name));
        }
    }

    text.push_str("\n## Границы\n\n");
    text.push_str(
        "- Один прогон на версию и одна задача: поведение на другой задаче этой записью не \
         подтверждено.\n",
    );
    text.push_str(
        "- По одному прогону каждой версии: различие в ответе может быть шумом модели, а не \
         следствием правки.\n",
    );
    if !experience.is_empty() {
        text.push_str(&format!(
            "- Опиралось на прошлый опыт: {} записей из библиотеки.\n",
            experience.len()
        ));
    }
    let path = report.dir.join("LESSON.md");
    std::fs::write(&path, text).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(())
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

    fn manifest(always_on: &[&str], max: usize) -> Manifest {
        Manifest {
            name: "budget".into(),
            always_on: always_on.iter().map(|path| path.to_string()).collect(),
            always_on_max: max,
            skills_dir: "skills".into(),
            sub_agents_dir: "sub_agents".into(),
            scripts_dir: "scripts".into(),
            project_instructions: "AGENTS.md".into(),
            provider: None,
            router_max_skills: crate::manifest::DEFAULT_ROUTER_MAX_SKILLS,
            context_budget_tokens: crate::manifest::DEFAULT_CONTEXT_BUDGET_TOKENS,
            context_keep_recent: crate::manifest::DEFAULT_CONTEXT_KEEP_RECENT,
            editable: Vec::new(),
        }
    }

    /// A whole brief as the suite saw it before the versioned records existed: `main` at `520bcc4`
    /// produced these bytes. The empty-catalog promise is a byte comparison, not a heading count,
    /// because an added blank line is already a different brief.
    const BRIEF_WITHOUT_RECORDS: &str = r#"# Кто ты здесь

Ты редактор харнесса — `editor-inv`. Ты **не выполняешь задачу ниже**: на неё уже ответили, и её ответ лежит в базовом прогоне. Твоя работа — изменить файлы харнесса так, чтобы на этой задаче агент работал лучше. Отчёт — про харнесс; ответ на задачу отчётом не является.

# Задача, на которой видно поведение

> задача

Она нужна как наблюдение.

# Что было

Базового прогона нет: он не состоялся. Опирайся на задачу, на код проекта и на то, что видно в харнессе.

# Что можно менять

Только это (манифест `.harness/harness.yaml`, ключ `editable`):

- `systemprompt.md` — как агент работает: процедура, порядок шагов, форма ответа

Правка вне списка отказывает инструмент. Своей зоны не расширяй: `editor-inv` отвечает за свою часть, а не за весь харнесс.

# Бюджет always-on

Собранный always-on сейчас 9 байт из 8000. Запас 7991.

Правка, после которой собранный документ станет больше 8000 байт, будет отклонена инструментом: он назовёт новый размер и сколько нужно сократить. Добавил текст — сократи другое; поднимать лимит нельзя, `harness.yaml` в редактируемую поверхность не входит.

# Что вернуть

Отчёт: что изменено, на какое наблюдение в базовом прогоне это опирается, и что должно измениться в поведении. Если менять нечего — так и скажи: «оставить базу» это полный ответ.
"#;

    #[test]
    fn an_empty_catalog_leaves_the_brief_byte_for_byte_unchanged() {
        // Backward compatibility is the whole contract of this change: a project that has no
        // records gets exactly the brief it got before, not a brief with an empty section.
        let tree = tree(&[("systemprompt.md", "тело\n")]);
        let manifest = manifest(&["systemprompt.md"], 8_000);
        let brief = editor_brief(
            "editor-inv",
            "задача",
            None,
            &[],
            &improvement_harness::render_section(&[]),
            &["systemprompt.md".to_string()],
            budget_of(&tree, &manifest, ""),
        );
        assert_eq!(brief, BRIEF_WITHOUT_RECORDS);
        assert_eq!(brief.as_bytes(), BRIEF_WITHOUT_RECORDS.as_bytes());
    }

    #[test]
    fn a_non_empty_catalog_adds_exactly_one_section() {
        let tree = tree(&[("systemprompt.md", "тело\n")]);
        let manifest = manifest(&["systemprompt.md"], 8_000);
        let editable = ["systemprompt.md".to_string()];
        let record = improvement_harness::Record {
            schema_version: improvement_harness::SCHEMA_VERSION,
            id: "ih-2026-11-26-0001".to_string(),
            created_at: "2026-11-26T06:00:00Z".to_string(),
            scope: improvement_harness::EDITOR_BRIEF_SCOPE.to_string(),
            applies_to: vec!["editor-inv".to_string()],
            lesson: "Прогон без улучшения не доказывает правку.".to_string(),
            evidence: vec![improvement_harness::Evidence {
                run_id: "2026-11-26T00-29-38-pilot-m9d-commandcode-example".to_string(),
                verdict: "INCONCLUSIVE".to_string(),
            }],
            supersedes: None,
        };
        let section = improvement_harness::render_section(&[&record]);
        assert!(!section.is_empty());
        let brief = editor_brief(
            "editor-inv",
            "задача",
            None,
            &[],
            &section,
            &editable,
            budget_of(&tree, &manifest, ""),
        );

        // Exactly one section, in exactly one place, and the baseline is otherwise untouched: the
        // whole brief must be the old brief with the section inserted before the surface it
        // precedes. A second heading, a reordered paragraph or a lost blank line all fail here.
        assert_eq!(brief.matches("# Применимые уроки").count(), 1);
        let expected = BRIEF_WITHOUT_RECORDS.replacen(
            "\n# Что можно менять",
            &format!("\n{section}# Что можно менять"),
            1,
        );
        assert_eq!(brief, expected);
        assert!(
            brief.contains("Прогон без улучшения не доказывает правку."),
            "{brief}"
        );
        // The section sits after the evidence and before the editable surface: the editor learns
        // what earlier iterations saw before it picks a file.
        let section_at = brief.find("# Применимые уроки").expect("section");
        assert!(brief.find("# Что было").unwrap() < section_at);
        assert!(section_at < brief.find("# Что можно менять").unwrap());
    }

    #[test]
    fn the_editor_brief_names_the_always_on_budget_and_what_is_left() {
        // A writer that is never shown the size it has to cut against cannot follow "сократи
        // другое": both editors in the live run overran the ceiling without knowing it existed.
        let tree = tree(&[("systemprompt.md", "тело\n")]);
        let manifest = manifest(&["systemprompt.md"], 8_000);
        let current = assemble(&tree, &manifest, "").len();
        let brief = editor_brief(
            "editor-inv",
            "задача",
            None,
            &[],
            "",
            &["systemprompt.md".to_string()],
            budget_of(&tree, &manifest, ""),
        );

        assert!(
            brief.contains(&format!("сейчас {current} байт из 8000")),
            "{brief}"
        );
        assert!(
            brief.contains(&format!("Запас {}", 8_000 - current)),
            "{brief}"
        );
        // The section sits where the editor reads the surface, before the report request.
        let budget_at = brief.find("# Бюджет always-on").expect("section");
        assert!(
            brief.find("# Что можно менять").unwrap() < budget_at,
            "{brief}"
        );
        assert!(budget_at < brief.find("# Что вернуть").unwrap(), "{brief}");
    }

    #[test]
    fn a_full_budget_says_an_addition_must_be_paid_for_by_a_cut() {
        let tree = tree(&[("systemprompt.md", "тело\n")]);
        let mut manifest = manifest(&["systemprompt.md"], 8_000);
        let current = assemble(&tree, &manifest, "").len();
        manifest.always_on_max = current;
        let brief = editor_brief(
            "editor-dom",
            "задача",
            None,
            &[],
            "",
            &["systemprompt.md".to_string()],
            budget_of(&tree, &manifest, ""),
        );

        assert!(brief.contains("Запас 0"), "{brief}");
        assert!(brief.contains("оплатить сокращением"), "{brief}");
    }

    #[test]
    fn a_version_id_follows_the_content() {
        let one = Version::of(tree(&[("systemprompt.md", "a")]));
        let same = Version::of(tree(&[("systemprompt.md", "a")]));
        let other = Version::of(tree(&[("systemprompt.md", "b")]));
        assert_eq!(one.id, same.id);
        assert_ne!(one.id, other.id);
    }

    #[test]
    fn a_diff_names_what_changed() {
        let base = tree(&[("systemprompt.md", "a\nb\n"), ("guardrails.md", "x\n")]);
        let candidate = tree(&[("systemprompt.md", "a\n"), ("skills/new/SKILL.md", "c\n")]);
        let diff = diff_of(&base, &candidate);
        assert!(
            diff.iter()
                .any(|line| line.contains("systemprompt.md: изменён"))
        );
        assert!(
            diff.iter()
                .any(|line| line.contains("skills/new/SKILL.md: добавлен"))
        );
        assert!(
            diff.iter()
                .any(|line| line.contains("guardrails.md: удалён"))
        );
    }

    #[test]
    fn a_failed_acceptance_leaves_the_working_version_alone() {
        // Half an applied harness is a broken harness with no author. If staging or the swap
        // fails, the tree that was there has to still be there, whole.
        let root =
            std::env::temp_dir().join(format!("harness2-accept-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(&harness).expect("dirs");
        std::fs::write(harness.join("systemprompt.md"), "старое\n").expect("prompt");

        // A harness root that does not exist cannot be staged: nothing to swap, nothing to lose.
        let missing = root.join("nope");
        let err = accept(&missing, &tree(&[("systemprompt.md", "новое\n")]))
            .expect_err("приёмка в несуществующий харнесс невозможна");
        assert!(!err.is_empty());
        assert_eq!(
            std::fs::read_to_string(harness.join("systemprompt.md")).unwrap(),
            "старое\n",
            "рабочая версия не тронута"
        );

        #[cfg(unix)]
        {
            // And when the parent directory cannot be written, staging fails before anything is
            // renamed — the base stays as it was.
            use std::os::unix::fs::PermissionsExt;
            let locked = root.join("locked");
            std::fs::create_dir_all(locked.join(HARNESS_DIR)).expect("locked");
            std::fs::write(locked.join(HARNESS_DIR).join("systemprompt.md"), "старое\n")
                .expect("prompt");
            let mut perms = std::fs::metadata(&locked).expect("meta").permissions();
            perms.set_mode(0o500);
            std::fs::set_permissions(&locked, perms).expect("chmod");

            let result = accept(
                &locked.join(HARNESS_DIR),
                &tree(&[("systemprompt.md", "новое\n")]),
            );
            let mut perms = std::fs::metadata(&locked).expect("meta").permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(&locked, perms).expect("chmod back");

            assert!(result.is_err(), "приёмка в недоступный каталог не проходит");
            assert_eq!(
                std::fs::read_to_string(locked.join(HARNESS_DIR).join("systemprompt.md")).unwrap(),
                "старое\n",
                "и прежняя версия остаётся на месте"
            );
        }
    }

    #[test]
    fn acceptance_never_writes_the_service_state_even_when_the_tree_carries_it() {
        // A candidate tree is read off the disk, and nothing stops it from containing a path that
        // looks like service state. Acceptance is the last gate: a version of the harness is tree
        // files, so the manifest and the snapshots are not something it can write.
        let root =
            std::env::temp_dir().join(format!("harness2-accept-service-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(harness.join(crate::undo::UNDO_DIR)).expect("dirs");
        std::fs::write(harness.join("harness.yaml"), "name: keep\n").expect("manifest");
        std::fs::write(harness.join("systemprompt.md"), "старое\n").expect("prompt");
        std::fs::write(harness.join(crate::undo::UNDO_DIR).join("index"), "1\n").expect("index");

        let new = tree(&[
            ("systemprompt.md", "новое\n"),
            ("harness.yaml", "name: подмена\n"),
            ("undo/index", "2\n"),
            ("undo/snapshot.md", "чужая точка\n"),
        ]);
        accept(&harness, &new).expect("accept");

        assert_eq!(
            std::fs::read_to_string(harness.join("systemprompt.md")).unwrap(),
            "новое\n"
        );
        assert_eq!(
            std::fs::read_to_string(harness.join("harness.yaml")).unwrap(),
            "name: keep\n",
            "манифест не переписывается деревом"
        );
        assert_eq!(
            std::fs::read_to_string(harness.join(crate::undo::UNDO_DIR).join("index")).unwrap(),
            "1\n",
            "список откатов не переписывается деревом"
        );
        assert!(
            !harness
                .join(crate::undo::UNDO_DIR)
                .join("snapshot.md")
                .exists(),
            "и чужие снимки не появляются"
        );
    }

    #[test]
    fn acceptance_keeps_the_manifest_and_the_snapshots() {
        let root = std::env::temp_dir().join(format!("harness2-accept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(harness.join(crate::undo::UNDO_DIR)).expect("dirs");
        std::fs::write(harness.join("harness.yaml"), "name: keep\n").expect("manifest");
        std::fs::write(harness.join("systemprompt.md"), "старое\n").expect("prompt");
        std::fs::write(harness.join("dropped.md"), "лишнее\n").expect("extra");
        std::fs::write(harness.join(crate::undo::UNDO_DIR).join("index"), "1\n").expect("index");

        let new = tree(&[("systemprompt.md", "новое\n")]);
        accept(&harness, &new).expect("accept");

        assert_eq!(
            std::fs::read_to_string(harness.join("systemprompt.md")).unwrap(),
            "новое\n"
        );
        assert!(
            !harness.join("dropped.md").exists(),
            "файла нет в новом дереве — его нет и в харнессе"
        );
        assert_eq!(
            std::fs::read_to_string(harness.join("harness.yaml")).unwrap(),
            "name: keep\n",
            "манифест не входит в дерево и переживает приёмку"
        );
        assert_eq!(
            std::fs::read_to_string(harness.join(crate::undo::UNDO_DIR).join("index")).unwrap(),
            "1\n",
            "история откатов тоже"
        );
    }

    #[test]
    fn a_changed_baseline_is_refused_without_touching_the_harness() {
        let root =
            std::env::temp_dir().join(format!("harness2-accept-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(&harness).expect("dirs");
        std::fs::write(harness.join("systemprompt.md"), "база итерации\n").expect("base");
        let manifest = b"name: race\n".to_vec();
        std::fs::write(harness.join("harness.yaml"), &manifest).expect("manifest");

        let baseline = BaselineSnapshot {
            tree: tree(&[("systemprompt.md", "база итерации\n")]),
            manifest,
            instructions_path: root.join("AGENTS.md"),
            instructions: None,
        };
        let candidate = tree(&[("systemprompt.md", "композиция\n")]);
        // Someone edits the working tree after `Session::open` took its snapshot.
        std::fs::write(harness.join("systemprompt.md"), "чужая правка\n").expect("edit");

        let outcome = accept_if_unchanged(&harness, &baseline, &candidate).expect("guard");
        assert_eq!(
            outcome,
            Acceptance::BaselineChanged {
                expected: version_id(&baseline.tree),
                found: version_id(&tree(&[("systemprompt.md", "чужая правка\n")])),
            }
        );
        assert_eq!(
            std::fs::read_to_string(harness.join("systemprompt.md")).unwrap(),
            "чужая правка\n",
            "правка сохранена"
        );
        assert!(
            !std::fs::read_dir(&root)
                .expect("root")
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".harness-staged-")),
            "постановка не осталась после отказа"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_changed_manifest_is_refused_without_touching_the_harness() {
        // `Tree` excludes `harness.yaml`, so the tree can be identical while the configuration the
        // iteration validated against has changed. Acceptance must refuse before the swap.
        let root =
            std::env::temp_dir().join(format!("harness2-accept-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(&harness).expect("dirs");
        std::fs::write(harness.join("systemprompt.md"), "база\n").expect("prompt");
        let manifest = b"name: one\n".to_vec();
        std::fs::write(harness.join("harness.yaml"), &manifest).expect("manifest");

        let baseline = BaselineSnapshot {
            tree: tree(&[("systemprompt.md", "база\n")]),
            manifest,
            instructions_path: root.join("AGENTS.md"),
            instructions: None,
        };
        let candidate = tree(&[("systemprompt.md", "композиция\n")]);
        // Only the manifest changes; the tree stays exactly the snapshot.
        let edited = b"name: two\n".to_vec();
        std::fs::write(harness.join("harness.yaml"), &edited).expect("edit");

        let outcome = accept_if_unchanged(&harness, &baseline, &candidate).expect("guard");
        assert_eq!(
            outcome,
            Acceptance::InputChanged {
                file: format!(".harness/{}", crate::manifest::MANIFEST_FILE),
                expected: crate::eval_gate::content_id(&baseline.manifest),
                found: crate::eval_gate::content_id(&edited),
            }
        );
        assert_eq!(
            std::fs::read_to_string(harness.join("harness.yaml")).unwrap(),
            "name: two\n",
            "внешний манифест сохранён"
        );
        assert_eq!(
            std::fs::read_to_string(harness.join("systemprompt.md")).unwrap(),
            "база\n",
            "дерево не тронуто"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changed_project_instructions_are_refused_too() {
        // Candidate validation uses the instructions read at open; a change during the iteration
        // makes the checked tree stale even when the harness tree itself is untouched.
        let root = std::env::temp_dir().join(format!(
            "harness2-accept-instructions-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let harness = root.join(HARNESS_DIR);
        std::fs::create_dir_all(&harness).expect("dirs");
        std::fs::write(harness.join("systemprompt.md"), "база\n").expect("prompt");
        let manifest = b"name: one\n".to_vec();
        std::fs::write(harness.join("harness.yaml"), &manifest).expect("manifest");
        let instructions_path = root.join("AGENTS.md");
        std::fs::write(&instructions_path, "old rules\n").expect("instructions");

        let baseline = BaselineSnapshot {
            tree: tree(&[("systemprompt.md", "база\n")]),
            manifest,
            instructions_path: instructions_path.clone(),
            instructions: Some(b"old rules\n".to_vec()),
        };
        let candidate = tree(&[("systemprompt.md", "композиция\n")]);
        std::fs::write(&instructions_path, "new rules\n").expect("edit");

        let outcome = accept_if_unchanged(&harness, &baseline, &candidate).expect("guard");
        match outcome {
            Acceptance::InputChanged { file, .. } => {
                assert!(file.ends_with("AGENTS.md"), "{file}");
            }
            other => panic!("ожидался InputChanged, получено {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&instructions_path).unwrap(),
            "new rules\n",
            "внешние инструкции сохранены"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_editor_may_write_its_own_copy_even_when_the_rules_have_no_write() {
        // The shipped rules carry no `write` at all: a session asks the human instead. A copy has
        // nobody to ask, and a role that cannot write its own copy can propose nothing.
        let rules = Permissions {
            allow: vec!["read:*".into()],
            deny: vec!["write:.git/*".into()],
        };
        let editing = rules.editing();
        assert_eq!(
            editing.decide("write", ".harness/systemprompt.md"),
            Verdict::Allow
        );
        assert_eq!(editing.decide("edit", "systemprompt.md"), Verdict::Allow);
        // Deny still wins over the added allowance.
        assert_eq!(editing.decide("write", ".git/config"), Verdict::Deny);
        // And the original rules are untouched: a session still asks.
        assert_eq!(
            rules.decide("write", ".harness/systemprompt.md"),
            Verdict::Ask
        );
    }

    fn eval_spec(expectation: &str) -> eval_gate::SuiteCase {
        eval_gate::SuiteCase {
            id: "answer-shape".to_string(),
            required: true,
            goal: "ответь на задачу".to_string(),
            expectations: vec![eval_gate::SuiteExpectation {
                id: "answer".to_string(),
                description: "ответ совпадает".to_string(),
                kind: eval_gate::ExpectationKind::Equals,
                value: expectation.to_string(),
            }],
        }
    }

    fn new_probe(steps: usize, answer: &str) -> Probe {
        Probe {
            name: "case-01".to_string(),
            steps,
            answer: answer.to_string(),
            ..Probe::default()
        }
    }

    fn eval_results_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harness2-improve-eval-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("eval results dir");
        dir
    }

    fn with_trace(dir: &Path) -> PathBuf {
        let run = dir.join("case-01/runs/1");
        std::fs::create_dir_all(run.join("rollouts")).expect("rollout dir");
        std::fs::write(
            run.join("rollouts/001.md"),
            "# Ход 1\n\n## Запрос\n\nответь на задачу\n\n## Ответ\n\nok\n",
        )
        .expect("trace");
        std::fs::write(run.join("rollouts/001.done"), "turn 1 completed\n").expect("done");
        run
    }

    #[test]
    fn an_eval_case_is_a_pass_only_with_a_run_an_observation_and_evidence() {
        let dir = eval_results_dir("pass");
        let run = with_trace(&dir);
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Pass);
        assert_eq!(
            result.evidence,
            vec!["case-01/runs/1/rollouts/001.md".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_goal_containing_the_answer_heading_is_not_evidence() {
        // The goal is copied into `## Запрос` verbatim, so a crafted goal can end with a heading
        // that looks like `## Ответ`. Without the `end_turn` marker this is an incomplete trace.
        let dir = eval_results_dir("fake-goal-heading");
        let run = dir.join("case-01/runs/1");
        std::fs::create_dir_all(run.join("rollouts")).expect("rollout dir");
        std::fs::write(
            run.join("rollouts/001.md"),
            "# Ход 1\n\n## Запрос\n\nсделай это\n## Ответ\n\nok\n",
        )
        .expect("fake rollout");
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("evidence"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answers_only_rollout_is_not_evidence() {
        // `## Ответы модели` contains the `## Ответ` prefix but the turn never ended.
        let dir = eval_results_dir("answers-only");
        let run = dir.join("case-01/runs/1");
        std::fs::create_dir_all(run.join("rollouts")).expect("rollout dir");
        std::fs::write(
            run.join("rollouts/001.md"),
            "# Ход 1\n\n## Запрос\n\nответь\n\n\n## Ответы модели\n\n### Ответ 1\n\nok\n",
        )
        .expect("answers only");
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("evidence"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_real_end_turn_is_evidence() {
        // The harness's own `end_turn` writes both the answer and the completion marker; that is
        // the only shape accepted as a real trace.
        let dir = eval_results_dir("real-end-turn");
        let mut run =
            Run::start(&dir, "test", &tree(&[("systemprompt.md", "x\n")])).expect("run start");
        run.begin_turn("ответь на задачу").expect("begin");
        run.end_turn("ok").expect("end");
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run.dir.clone());
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Pass);
        assert!(
            result.evidence[0].ends_with("rollouts/001.md"),
            "{:?}",
            result.evidence
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_eval_case_with_only_a_mission_file_is_an_error() {
        // `MISSION.md` is created by `Run::start()` before the turn and is an index, not a trace.
        // A pass backed only by it would claim a transcript that does not exist.
        let dir = eval_results_dir("mission-only");
        let run = dir.join("case-01/runs/1");
        std::fs::create_dir_all(&run).expect("run dir");
        std::fs::write(run.join("MISSION.md"), "# Прогон\n\nоглавление\n").expect("mission");
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("evidence"), "{}", result.reason);
        assert!(result.evidence.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_eval_case_with_a_rollout_without_an_answer_is_an_error() {
        // A header-only rollout means `end_turn` never wrote the answer: the trace is incomplete
        // and must not count as evidence either.
        let dir = eval_results_dir("header-only");
        let run = dir.join("case-01/runs/1");
        std::fs::create_dir_all(run.join("rollouts")).expect("rollout dir");
        std::fs::write(
            run.join("rollouts/001.md"),
            "# Ход 1\n\n## Запрос\n\nответь на задачу\n",
        )
        .expect("header");
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("evidence"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_eval_case_without_evidence_cannot_be_a_pass() {
        let dir = eval_results_dir("no-evidence");
        let probe = new_probe(2, "ok");
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("evidence"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_eval_run_that_never_ran_is_an_error() {
        let dir = eval_results_dir("zero");
        let run = with_trace(&dir);
        let mut probe = new_probe(0, "сначала проверю правила");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(
            result.reason.contains("ни одного вызова"),
            "{}",
            result.reason
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capped_or_interrupted_eval_run_is_an_error_not_a_result() {
        let dir = eval_results_dir("caps");
        let run = with_trace(&dir);
        let mut capped = new_probe(3, "ok");
        capped.hit_cap = true;
        capped.evidence = Some(run.clone());
        let result = eval_case(&eval_spec("ok"), &capped, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("потолок"), "{}", result.reason);

        let mut interrupted = new_probe(3, "");
        interrupted.interrupted = true;
        interrupted.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &interrupted, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("прерван"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unmet_expectation_is_a_fail_not_an_error() {
        let dir = eval_results_dir("unmet");
        let run = with_trace(&dir);
        let mut probe = new_probe(2, "не то");
        probe.evidence = Some(run);
        let result = eval_case(&eval_spec("ok"), &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Fail);
        assert!(result.reason.contains("answer"), "{}", result.reason);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_observation_the_probe_never_measured_is_an_error() {
        let dir = eval_results_dir("unsupported");
        let run = with_trace(&dir);
        let mut spec = eval_spec("ok");
        spec.expectations[0].id = "route".to_string();
        let mut probe = new_probe(2, "ok");
        probe.evidence = Some(run);
        let result = eval_case(&spec, &probe, &dir);
        assert_eq!(result.outcome, eval_gate::Outcome::Error);
        assert!(result.reason.contains("route"), "{}", result.reason);
        assert!(
            result.expectations.is_empty(),
            "наблюдение не выдумано: {:?}",
            result.expectations
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rollout with `steps` tool steps and a long result on each, the shape a real turn leaves.
    fn rollout_with(steps: usize) -> String {
        let mut text = String::from("# Ход 1 — run\n\n## Запрос\n\nпочини тесты\n");
        for step in 1..=steps {
            text.push_str(&format!(
                "\n## Шаг {step}: bash python3 -m unittest -q\n\n\
                 Решение прав: allow; выполнено\n\n\
                 Что видел модель:\n\n```\n"
            ));
            for line in 0..40 {
                text.push_str(&format!("строка {step}.{line}: вывод инструмента\n"));
            }
            text.push_str("```\n");
        }
        text.push_str("\n## Ответ\n\nГотово: тесты проходят.\n");
        text
    }

    /// The synthetic rollout of the acceptance criterion: at least 1200 lines.
    fn long_rollout(steps: usize) -> String {
        let text = rollout_with(steps);
        assert!(text.lines().count() >= 1200, "{}", text.lines().count());
        text
    }

    #[test]
    fn a_long_trace_is_handed_over_as_a_bounded_digest() {
        // W05-P2-R3: the composer read every `TRACE.md` whole (450–1250 lines), and each answer
        // stayed in the next prompt until the request no longer fit. The digest is the same run
        // with a hard ceiling, and the full rollout stays beside it.
        let dir = eval_results_dir("compact-trace");
        let from = dir.join("run");
        std::fs::create_dir_all(from.join("rollouts")).expect("rollouts");
        let rollout = long_rollout(30);
        std::fs::write(from.join("rollouts/001.md"), &rollout).expect("rollout");
        let to = dir.join("EVIDENCE/base");
        hand_over_evidence(&from, &to).expect("hand over");
        let trace = std::fs::read_to_string(to.join("TRACE.md")).expect("trace");

        assert!(
            trace.lines().count() <= 200,
            "строк в TRACE.md: {}",
            trace.lines().count()
        );
        assert!(trace.len() <= 10 * 1024, "байт в TRACE.md: {}", trace.len());
        assert!(trace.starts_with("# Прогон\n"));
        assert!(
            trace.contains("- 001.md: Готово: тесты проходят."),
            "{trace}"
        );
        for step in 1..=30 {
            assert!(
                trace.contains(&format!("- Шаг {step}: bash python3 -m unittest -q — ")),
                "{step}: {trace}"
            );
        }
        assert!(
            trace.contains("полный текст: rollouts/001.md"),
            "маркер обрезки называет полный прогон: {trace}"
        );
        // The record itself is intact: the digest is a reading aid, not the evidence.
        let full = std::fs::read_to_string(to.join("rollouts/001.md")).expect("full rollout");
        assert_eq!(full, rollout);
        assert!(full.lines().count() >= 1200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wide_trace_is_capped_by_bytes_before_it_is_capped_by_lines() {
        // The line cap alone is not the ceiling: a rollout whose steps carry long bash commands
        // fills 10 KB well before 200 lines. Both limits have to hold, and the digest has to stay
        // readable when the byte cap is the one that bites.
        let dir = eval_results_dir("compact-wide");
        let from = dir.join("run");
        std::fs::create_dir_all(from.join("rollouts")).expect("rollouts");
        let mut rollout = String::from("# Ход 1 — run\n\n## Запрос\n\nпочини тесты\n");
        let command = "bash rg --line-number --no-heading --color never something-long ";
        for step in 1..=120 {
            rollout.push_str(&format!(
                "\n## Шаг {step}: {command}\n\nРешение прав: allow; выполнено\n\n\
                 Что видел модель:\n\n```\nстрока вывода\n```\n"
            ));
        }
        rollout.push_str("\n## Ответ\n\nГотово.\n");
        std::fs::write(from.join("rollouts/001.md"), &rollout).expect("rollout");
        let to = dir.join("EVIDENCE/base");
        hand_over_evidence(&from, &to).expect("hand over");
        let trace = std::fs::read_to_string(to.join("TRACE.md")).expect("trace");
        assert!(trace.len() <= 10 * 1024, "байт в TRACE.md: {}", trace.len());
        assert!(
            trace.lines().count() <= 200,
            "строк в TRACE.md: {}",
            trace.lines().count()
        );
        assert!(trace.contains("- Шаг 1: "), "{trace}");
        assert!(trace.contains("полный текст: rollouts/001.md"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_step_keeps_its_error_line_in_the_trace() {
        let dir = eval_results_dir("compact-error");
        let from = dir.join("run");
        std::fs::create_dir_all(from.join("rollouts")).expect("rollouts");
        let mut rollout = long_rollout(30);
        // The last step failed with a traceback: the digest keeps the lines that say why.
        rollout.push_str(
            "\n## Шаг 31: bash python3 -m unittest -q\n\n\
             Решение прав: allow; выполнено\n\n\
             Что видел модель:\n\n```\n\
             Traceback (most recent call last):\n\
             \x20 File \"test_money.py\", line 12\n\
             AssertionError: 1 != 2\n\
             [exit 1]\n```\n\n## Ответ\n\nНе смог: тесты падают.\n",
        );
        std::fs::write(from.join("rollouts/001.md"), &rollout).expect("rollout");
        let to = dir.join("EVIDENCE/base");
        hand_over_evidence(&from, &to).expect("hand over");
        let trace = std::fs::read_to_string(to.join("TRACE.md")).expect("trace");
        assert!(trace.contains("AssertionError: 1 != 2"), "{trace}");
        assert!(
            trace.contains("Traceback (most recent call last):"),
            "{trace}"
        );
        assert!(
            trace.contains("- Шаг 31: bash python3 -m unittest -q — allow; выполнено"),
            "{trace}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn many_turns_still_fit_under_the_ceiling() {
        // The outcome list is per turn, so a run with hundreds of turns could exceed the cap on
        // the index alone. The ceiling holds regardless: the index gives way first, with a marker.
        let dir = eval_results_dir("compact-many-turns");
        let from = dir.join("run");
        std::fs::create_dir_all(from.join("rollouts")).expect("rollouts");
        for turn in 1..=400 {
            let path = from.join("rollouts").join(format!("{turn:03}.md"));
            std::fs::write(path, "# Ход\n\n## Запрос\n\nпочини\n\n## Ответ\n\nготово\n")
                .expect("rollout");
        }
        let to = dir.join("EVIDENCE/base");
        hand_over_evidence(&from, &to).expect("hand over");
        let trace = std::fs::read_to_string(to.join("TRACE.md")).expect("trace");
        assert!(trace.lines().count() <= 200, "{}", trace.lines().count());
        assert!(trace.len() <= 10 * 1024, "{}", trace.len());
        assert!(trace.contains("ходов; полный текст: rollouts/"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_without_rollouts_says_so_in_the_trace() {
        let dir = eval_results_dir("compact-empty");
        let from = dir.join("run");
        std::fs::create_dir_all(from.join("rollouts")).expect("rollouts");
        let to = dir.join("EVIDENCE/base");
        hand_over_evidence(&from, &to).expect("hand over");
        let trace = std::fs::read_to_string(to.join("TRACE.md")).expect("trace");
        assert!(trace.contains("записей нет"), "{trace}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
