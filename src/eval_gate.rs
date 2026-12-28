//! `harness eval-gate`: a deterministic quality gate over saved baseline and candidate runs.
//!
//! The gate reads a versioned suite and two structured result files, compares the same cases, and
//! prints one verdict: PASS, FAIL or INCONCLUSIVE. It never calls a model, never runs the project
//! and writes nothing unless `--out` names a directory. The schema, the rules and the reasons
//! behind them live in `architecture.md`; this file only carries them out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The version of the suite, result and report schemas this build understands.
pub const SCHEMA_VERSION: u32 = 1;

/// Exit codes of `harness eval-gate`; the CLI reserves `2` for a wrong invocation.
pub const EXIT_PASS: u8 = 0;
pub const EXIT_FAIL: u8 = 1;
pub const EXIT_INCONCLUSIVE: u8 = 3;

/// The CLI's code for a wrong invocation (missing flags, or `--out` that cannot be written).
pub const EXIT_USAGE: u8 = 2;

/// How one case ended in one run. It is not the gate's verdict: a case outcome is an observation,
/// the verdict is the decision about the pair of runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    NotRun,
    Error,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::NotRun => "not_run",
            Outcome::Error => "error",
        }
    }
}

/// The gate's decision. Ordered from best to worst: a report takes the worst decisive fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Pass,
    Inconclusive,
    Fail,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL",
            Verdict::Inconclusive => "INCONCLUSIVE",
        }
    }

    pub fn exit_code(self) -> u8 {
        match self {
            Verdict::Pass => EXIT_PASS,
            Verdict::Fail => EXIT_FAIL,
            Verdict::Inconclusive => EXIT_INCONCLUSIVE,
        }
    }
}

impl Serialize for Verdict {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// What happened between one baseline and one candidate case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    /// Both runs passed.
    SamePass,
    /// The baseline did not pass and the candidate did.
    Improvement,
    /// The baseline passed and the candidate did not: the kind of change the gate exists for.
    Regression,
    /// Neither run passed; a non-pass kept, not hidden among successes.
    UnchangedNonPass,
    /// One side is missing or measured a different specification: no comparison was made.
    Incomplete,
}

impl Comparison {
    pub fn as_str(self) -> &'static str {
        match self {
            Comparison::SamePass => "same_pass",
            Comparison::Improvement => "improvement",
            Comparison::Regression => "regression",
            Comparison::UnchangedNonPass => "unchanged_non_pass",
            Comparison::Incomplete => "incomplete",
        }
    }
}

/// The expectation kinds a suite may declare. The gate evaluates them itself from the observed
/// values; a runner's own "met" flag is not part of the schema and cannot stand in for a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectationKind {
    /// The observed value equals the expected one exactly.
    Equals,
    /// The observed value contains the expected substring.
    Contains,
    /// The observed value does not contain the expected substring; see the M4/R01 plan.
    NotContains,
    /// The observed value is not blank.
    NonEmpty,
}

impl ExpectationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExpectationKind::Equals => "equals",
            ExpectationKind::Contains => "contains",
            ExpectationKind::NotContains => "not_contains",
            ExpectationKind::NonEmpty => "non_empty",
        }
    }

    /// Whether one observed value satisfies this expectation. Public because a runner that produces
    /// fresh results has to declare the same outcome the gate will re-check; duplicating the rule in
    /// the runner would let the two disagree.
    pub fn met(self, expected: &str, observed: &str) -> bool {
        match self {
            ExpectationKind::Equals => observed == expected,
            ExpectationKind::Contains => !expected.is_empty() && observed.contains(expected),
            ExpectationKind::NotContains => !expected.is_empty() && !observed.contains(expected),
            ExpectationKind::NonEmpty => !observed.trim().is_empty(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_ratio() -> f64 {
    1.0
}

/// The quality rules a suite declares. The values and formulas are echoed into the report, so the
/// same numbers that decided the verdict are the numbers a reader can check.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// How many regressions (`baseline=pass → candidate≠pass`) the suite still tolerates.
    #[serde(default)]
    pub max_regressions: usize,
    /// Whether every `required` case must pass in the candidate.
    #[serde(default = "default_true")]
    pub required_must_pass: bool,
    /// The smallest allowed `pass(candidate) / cases` ratio; `0.0` means no floor.
    #[serde(default = "default_ratio")]
    pub min_candidate_pass_ratio: f64,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules {
            max_regressions: 0,
            required_must_pass: true,
            min_candidate_pass_ratio: 1.0,
        }
    }
}

/// One checked expectation, as the suite declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteExpectation {
    pub id: String,
    pub description: String,
    pub kind: ExpectationKind,
    #[serde(default)]
    pub value: String,
}

/// One case, as the suite declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteCase {
    pub id: String,
    #[serde(default = "default_true")]
    pub required: bool,
    pub goal: String,
    pub expectations: Vec<SuiteExpectation>,
}

/// The versioned suite: the one declaration the baseline and the candidate are measured against.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub rules: Rules,
    pub cases: Vec<SuiteCase>,
}

/// A suite read from disk once, with the exact bytes that named it.
///
/// `harness improve` validates the suite before it spends a single model request, then writes these
/// bytes into the iteration directory. The gate later reads that copy, so the content id in the
/// report is the bytes the iteration actually measured, not a file that may have changed since.
#[derive(Debug, Clone)]
pub struct LoadedSuite {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub suite: Suite,
}

impl LoadedSuite {
    /// The content id of the exact suite bytes this run was measured against.
    pub fn content_id(&self) -> String {
        content_id(&self.bytes)
    }

    /// Check that the declaration and the bytes agree and that the declaration is valid. A caller
    /// that builds `LoadedSuite` directly (the API is public) gets the same refusal `load_suite`
    /// gives, before an iteration spends a model request on a suite the gate could not read.
    pub fn validate(&self) -> Result<(), String> {
        let parsed: Suite = serde_json::from_slice(&self.bytes)
            .map_err(|err| format!("suite bytes не разобраны по схеме: {err}"))?;
        if parsed != self.suite {
            return Err("объявление suite не совпадает с сохранёнными bytes".to_string());
        }
        let problems = validate_suite(&parsed);
        if !problems.is_empty() {
            return Err(problems
                .iter()
                .map(|problem| problem.message.as_str())
                .collect::<Vec<_>>()
                .join("; "));
        }
        Ok(())
    }
}

/// Read and validate a suite, using the same schema and rules as `harness eval-gate`. An invalid
/// suite is an error, not an INCONCLUSIVE report: the caller asked the gate to run and the gate
/// cannot be given its declaration. `harness improve --apply` refuses before a model call.
pub fn load_suite(path: &Path) -> Result<LoadedSuite, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let suite: Suite = serde_json::from_slice(&bytes)
        .map_err(|err| format!("{}: не разобран по схеме: {err}", path.display()))?;
    let loaded = LoadedSuite {
        path: path.to_path_buf(),
        bytes,
        suite,
    };
    loaded
        .validate()
        .map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(loaded)
}

/// The suite a result file was produced against. The gate refuses to compare results from another
/// suite even if the case identifiers look familiar.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteRef {
    pub id: String,
    pub version: String,
}

/// What a runner says about itself. Informational: it does not take part in the verdict.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Runner {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub harness: String,
}

/// The run facts that make a claimed outcome believable. They are recorded, not scored: fewer
/// steps never mean better quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunFacts {
    #[serde(default)]
    pub steps: usize,
    #[serde(default)]
    pub tool_errors: usize,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub hit_step_cap: bool,
}

/// One observed value for one suite expectation. The gate compares it with the suite itself.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedExpectation {
    pub id: String,
    pub observed: String,
}

/// One case result as a run saved it. `spec` is the suite case the run measured; a result whose
/// spec differs from the suite was produced against another revision and is not comparable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaseResult {
    pub id: String,
    pub spec: SuiteCase,
    pub outcome: Outcome,
    #[serde(default)]
    pub run: RunFacts,
    #[serde(default)]
    pub expectations: Vec<ObservedExpectation>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub reason: String,
}

/// The structured results of one run: baseline or candidate.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Results {
    pub schema_version: u32,
    pub suite: SuiteRef,
    #[serde(default)]
    pub runner: Option<Runner>,
    pub cases: Vec<CaseResult>,
}

/// A machine-readable problem. `code` is stable; `message` is for a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

impl Problem {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Problem {
        Problem {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct InputSummary {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runner: Option<Runner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suite_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Inputs {
    pub suite: InputSummary,
    pub baseline: InputSummary,
    pub candidate: InputSummary,
}

#[derive(Debug, Clone, Serialize)]
pub struct SuiteInfo {
    pub id: String,
    pub version: String,
    pub title: String,
    pub content_id: String,
}

/// One declared rule with its value, formula and whether it was satisfied. `satisfied = None` means
/// the rule could not be applied because the comparison was incomplete.
#[derive(Debug, Clone, Serialize)]
pub struct RuleCheck {
    pub rule: String,
    pub formula: String,
    pub value: Value,
    pub satisfied: Option<bool>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RulesView {
    pub max_regressions: usize,
    pub required_must_pass: bool,
    pub min_candidate_pass_ratio: f64,
    pub checks: Vec<RuleCheck>,
}

/// One expectation after the gate compared the observed value with the suite.
#[derive(Debug, Clone, Serialize)]
pub struct ExpectationReport {
    pub id: String,
    pub description: String,
    pub kind: ExpectationKind,
    pub expected: String,
    pub observed: Option<String>,
    pub met: Option<bool>,
}

/// One side of one case: what the run declared and what the gate could actually accept.
#[derive(Debug, Clone, Serialize)]
pub struct SideReport {
    pub outcome: Outcome,
    pub effective: Outcome,
    pub steps: usize,
    pub tool_errors: usize,
    pub interrupted: bool,
    pub hit_step_cap: bool,
    pub evidence: Vec<String>,
    pub reason: String,
    pub expectations: Vec<ExpectationReport>,
    /// Contradictions that stopped the declared outcome from being counted as it was claimed.
    pub issues: Vec<String>,
}

/// One case in the comparison.
#[derive(Debug, Clone, Serialize)]
pub struct CaseReport {
    pub id: String,
    pub required: bool,
    pub goal: String,
    pub spec_hash: String,
    pub baseline: Option<SideReport>,
    pub candidate: Option<SideReport>,
    pub comparison: Comparison,
    pub problems: Vec<Problem>,
}

/// A regression, spelled out: the report has to explain each one, not just count it.
#[derive(Debug, Clone, Serialize)]
pub struct RegressionReport {
    pub case_id: String,
    pub goal: String,
    pub required: bool,
    pub baseline: String,
    pub candidate: String,
    pub explanation: String,
}

/// A required case the candidate did not pass.
#[derive(Debug, Clone, Serialize)]
pub struct RequiredFailure {
    pub case_id: String,
    pub goal: String,
    pub outcome: Outcome,
    pub baseline: Option<Outcome>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct OutcomeCounts {
    pub pass: usize,
    pub fail: usize,
    pub not_run: usize,
    pub error: usize,
    pub missing: usize,
}

impl OutcomeCounts {
    fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Pass => self.pass += 1,
            Outcome::Fail => self.fail += 1,
            Outcome::NotRun => self.not_run += 1,
            Outcome::Error => self.error += 1,
        }
    }
}

/// The fixed sufficiency invariant: a suite may relax its own thresholds, but PASS still needs at
/// least one case that actually ran and passed. This is deliberately not a suite setting.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Sufficiency {
    pub formula: &'static str,
    pub verified_passes: usize,
    pub satisfied: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Counts {
    pub cases: usize,
    pub required: usize,
    pub compared: usize,
    pub incomplete: usize,
    pub same_pass: usize,
    pub improvements: usize,
    pub regressions: usize,
    pub unchanged_non_pass: usize,
    pub baseline: OutcomeCounts,
    pub candidate: OutcomeCounts,
    pub candidate_passes: usize,
}

/// Everything one `harness eval-gate` run found.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub schema_version: u32,
    pub command: &'static str,
    pub verdict: Verdict,
    pub exit_code: u8,
    pub suite: Option<SuiteInfo>,
    pub rules: Option<RulesView>,
    pub inputs: Inputs,
    pub cases: Vec<CaseReport>,
    pub regressions: Vec<RegressionReport>,
    pub required_failures: Vec<RequiredFailure>,
    pub counts: Counts,
    pub candidate_pass_ratio: Option<f64>,
    pub sufficiency: Sufficiency,
    pub problems: Vec<Problem>,
    pub verdict_reasons: Vec<String>,
}

impl Report {
    pub fn exit_code(&self) -> u8 {
        self.verdict.exit_code()
    }

    /// The short human report in Russian: inputs, rules, cases, every regression and the verdict.
    pub fn text(&self) -> String {
        let mut out = String::new();
        out.push_str("harness eval-gate — независимая проверка регрессий\n");
        match &self.suite {
            Some(suite) => out.push_str(&format!(
                "suite: {} {} (content {})\n",
                suite.id, suite.version, suite.content_id
            )),
            None => out.push_str("suite: не прочитан\n"),
        }
        out.push_str(&format!(
            "baseline: {}{}\n",
            self.inputs.baseline.path,
            content_suffix(&self.inputs.baseline)
        ));
        out.push_str(&format!(
            "candidate: {}{}\n",
            self.inputs.candidate.path,
            content_suffix(&self.inputs.candidate)
        ));

        if let Some(rules) = &self.rules
            && !rules.checks.is_empty()
        {
            out.push_str("\nПравила suite:\n");
            for check in &rules.checks {
                out.push_str(&format!(
                    "  {} = {} — {}: {}\n",
                    check.rule,
                    json_scalar(&check.value),
                    check.formula,
                    match check.satisfied {
                        Some(true) => "выполнено",
                        Some(false) => "не выполнено",
                        None => "не применимо",
                    }
                ));
                if !check.note.is_empty() {
                    out.push_str(&format!("      {}\n", check.note));
                }
            }
        }

        out.push_str(&format!(
            "\nДостаточность: {} — {} ({} подтверждённых pass)\n",
            self.sufficiency.formula,
            if self.sufficiency.satisfied {
                "выполнено"
            } else {
                "не выполнено"
            },
            self.sufficiency.verified_passes
        ));

        if !self.cases.is_empty() {
            out.push_str(&format!(
                "\nИсходы baseline: pass {}, fail {}, not_run {}, error {}, missing {}\n",
                self.counts.baseline.pass,
                self.counts.baseline.fail,
                self.counts.baseline.not_run,
                self.counts.baseline.error,
                self.counts.baseline.missing,
            ));
            out.push_str(&format!(
                "Исходы candidate: pass {}, fail {}, not_run {}, error {}, missing {}\n",
                self.counts.candidate.pass,
                self.counts.candidate.fail,
                self.counts.candidate.not_run,
                self.counts.candidate.error,
                self.counts.candidate.missing,
            ));
            out.push_str(&format!("\nКейсы ({}):\n", self.cases.len()));
            for case in &self.cases {
                let baseline = case
                    .baseline
                    .as_ref()
                    .map(|side| side.effective.as_str())
                    .unwrap_or("missing");
                let candidate = case
                    .candidate
                    .as_ref()
                    .map(|side| side.effective.as_str())
                    .unwrap_or("missing");
                out.push_str(&format!(
                    "  {:<12} {:<28} {:<9} {} → {}\n",
                    comparison_word(case.comparison),
                    case.id,
                    if case.required {
                        "required"
                    } else {
                        "optional"
                    },
                    baseline,
                    candidate
                ));
                for problem in &case.problems {
                    out.push_str(&format!("      ! {}: {}\n", problem.code, problem.message));
                }
            }
        }

        if !self.regressions.is_empty() {
            out.push_str(&format!("\nРегрессии ({}):\n", self.regressions.len()));
            for regression in &self.regressions {
                out.push_str(&format!(
                    "  [{}]{}\n    цель: {}\n    baseline: {}\n    candidate: {}\n    объяснение: {}\n",
                    regression.case_id,
                    if regression.required {
                        " (обязательный)"
                    } else {
                        ""
                    },
                    regression.goal,
                    regression.baseline,
                    regression.candidate,
                    regression.explanation
                ));
            }
        }

        if !self.required_failures.is_empty() {
            out.push_str(&format!(
                "\nОбязательные инварианты не пройдены ({}):\n",
                self.required_failures.len()
            ));
            for failure in &self.required_failures {
                out.push_str(&format!(
                    "  {} — {} в candidate\n",
                    failure.case_id,
                    failure.outcome.as_str()
                ));
            }
        }

        if !self.problems.is_empty() {
            out.push_str(&format!("\nПроблемы данных ({}):\n", self.problems.len()));
            for problem in &self.problems {
                out.push_str(&format!("  {}: {}\n", problem.code, problem.message));
            }
        }

        let reasons = if self.verdict_reasons.is_empty() {
            String::new()
        } else {
            format!(" — {}", self.verdict_reasons.join("; "))
        };
        out.push_str(&format!("\nИтог: {}{reasons}\n", self.verdict.as_str()));
        out
    }

    /// The same report as a Markdown document for `--out`.
    pub fn markdown(&self) -> String {
        format!("# harness eval-gate\n\n{}", self.text())
    }

    fn inconclusive(
        inputs: Inputs,
        suite: Option<SuiteInfo>,
        rules: Option<RulesView>,
        problems: Vec<Problem>,
    ) -> Report {
        Report {
            schema_version: SCHEMA_VERSION,
            command: "harness eval-gate",
            verdict: Verdict::Inconclusive,
            exit_code: EXIT_INCONCLUSIVE,
            suite,
            rules,
            inputs,
            cases: Vec::new(),
            regressions: Vec::new(),
            required_failures: Vec::new(),
            counts: Counts::default(),
            candidate_pass_ratio: None,
            sufficiency: Sufficiency {
                formula: "candidate_pass >= 1",
                verified_passes: 0,
                satisfied: false,
            },
            problems,
            verdict_reasons: vec![
                "сравнение не выполнено: входные данные неполные или некорректные".to_string(),
            ],
        }
    }
}

/// The gate's single entry point: read the three files and decide. A missing or malformed input
/// still produces a report with an INCONCLUSIVE verdict and the reason, never a panic and never a
/// PASS.
pub fn run(suite_path: &Path, baseline_path: &Path, candidate_path: &Path) -> Report {
    let mut inputs = Inputs::default();
    inputs.suite.path = suite_path.display().to_string();
    inputs.baseline.path = baseline_path.display().to_string();
    inputs.candidate.path = candidate_path.display().to_string();

    let (suite_content, suite_read) = read_json::<Suite>(suite_path);
    inputs.suite.content_id = suite_content;
    let suite = match suite_read {
        Ok(suite) => suite,
        Err(err) => {
            inputs.suite.error = Some(err.clone());
            return Report::inconclusive(
                inputs,
                None,
                None,
                vec![Problem::new(
                    "suite_invalid",
                    format!("suite {}: {err}", suite_path.display()),
                )],
            );
        }
    };
    let suite_info = SuiteInfo {
        id: suite.id.clone(),
        version: suite.version.clone(),
        title: suite.title.clone(),
        content_id: inputs.suite.content_id.clone().unwrap_or_default(),
    };
    inputs.suite.suite_id = Some(suite.id.clone());
    inputs.suite.suite_version = Some(suite.version.clone());

    let suite_problems = validate_suite(&suite);
    let rules = rules_view(&suite.rules);
    if !suite_problems.is_empty() {
        return Report::inconclusive(inputs, Some(suite_info), Some(rules), suite_problems);
    }

    let (baseline_content, baseline_read) = read_json::<Results>(baseline_path);
    inputs.baseline.content_id = baseline_content;
    let baseline = match baseline_read {
        Ok(results) => results,
        Err(err) => {
            inputs.baseline.error = Some(err.clone());
            return Report::inconclusive(
                inputs,
                Some(suite_info),
                Some(rules),
                vec![Problem::new(
                    "baseline_invalid",
                    format!("baseline {}: {err}", baseline_path.display()),
                )],
            );
        }
    };
    let (candidate_content, candidate_read) = read_json::<Results>(candidate_path);
    inputs.candidate.content_id = candidate_content;
    let candidate = match candidate_read {
        Ok(results) => results,
        Err(err) => {
            inputs.candidate.error = Some(err.clone());
            return Report::inconclusive(
                inputs,
                Some(suite_info),
                Some(rules),
                vec![Problem::new(
                    "candidate_invalid",
                    format!("candidate {}: {err}", candidate_path.display()),
                )],
            );
        }
    };
    inputs.baseline.suite_id = Some(baseline.suite.id.clone());
    inputs.baseline.suite_version = Some(baseline.suite.version.clone());
    inputs.baseline.runner = baseline.runner.clone();
    inputs.candidate.suite_id = Some(candidate.suite.id.clone());
    inputs.candidate.suite_version = Some(candidate.suite.version.clone());
    inputs.candidate.runner = candidate.runner.clone();

    let structural = validate_results(&baseline, "baseline")
        .into_iter()
        .chain(validate_results(&candidate, "candidate"))
        .chain(suite_ref_problems(&suite, &baseline, "baseline"))
        .chain(suite_ref_problems(&suite, &candidate, "candidate"))
        .collect::<Vec<_>>();
    if !structural.is_empty() {
        return Report::inconclusive(inputs, Some(suite_info), Some(rules), structural);
    }

    evaluate(suite, baseline, candidate, inputs, suite_info)
}

fn evaluate(
    suite: Suite,
    baseline: Results,
    candidate: Results,
    inputs: Inputs,
    suite_info: SuiteInfo,
) -> Report {
    let baseline_dir = results_dir(&inputs.baseline.path);
    let candidate_dir = results_dir(&inputs.candidate.path);

    let baseline_cases: BTreeMap<&str, &CaseResult> = baseline
        .cases
        .iter()
        .map(|case| (case.id.as_str(), case))
        .collect();
    let candidate_cases: BTreeMap<&str, &CaseResult> = candidate
        .cases
        .iter()
        .map(|case| (case.id.as_str(), case))
        .collect();

    let mut problems = Vec::new();
    let mut cases = Vec::new();
    let mut regressions = Vec::new();
    let mut required_failures = Vec::new();
    let mut counts = Counts {
        cases: suite.cases.len(),
        required: suite.cases.iter().filter(|case| case.required).count(),
        ..Counts::default()
    };

    for id in baseline_cases.keys() {
        if !suite.cases.iter().any(|case| case.id == *id) {
            problems.push(Problem::new(
                "baseline.case_unexpected",
                format!("baseline: кейс `{id}` не объявлен suite"),
            ));
        }
    }
    for id in candidate_cases.keys() {
        if !suite.cases.iter().any(|case| case.id == *id) {
            problems.push(Problem::new(
                "candidate.case_unexpected",
                format!("candidate: кейс `{id}` не объявлен suite"),
            ));
        }
    }

    for case in &suite.cases {
        let spec_hash = spec_hash(case);
        let baseline_entry = baseline_cases.get(case.id.as_str()).copied();
        let candidate_entry = candidate_cases.get(case.id.as_str()).copied();
        let mut case_problems = Vec::new();

        let baseline_side = baseline_entry.map(|entry| {
            evaluate_entry(case, entry, &baseline_dir, "baseline", &mut case_problems)
        });
        let candidate_side = candidate_entry.map(|entry| {
            evaluate_entry(case, entry, &candidate_dir, "candidate", &mut case_problems)
        });

        if baseline_entry.is_none() {
            case_problems.push(Problem::new(
                "baseline.case_missing",
                format!("baseline: нет результата кейса `{}`", case.id),
            ));
        }
        if candidate_entry.is_none() {
            case_problems.push(Problem::new(
                "candidate.case_missing",
                format!("candidate: нет результата кейса `{}`", case.id),
            ));
        }
        if let Some(entry) = baseline_entry
            && entry.spec != *case
        {
            case_problems.push(Problem::new(
                "baseline.spec_mismatch",
                format!(
                    "baseline: спецификация кейса `{}` не совпадает с suite",
                    case.id
                ),
            ));
        }
        if let Some(entry) = candidate_entry
            && entry.spec != *case
        {
            case_problems.push(Problem::new(
                "candidate.spec_mismatch",
                format!(
                    "candidate: спецификация кейса `{}` не совпадает с suite",
                    case.id
                ),
            ));
        }

        let comparable = baseline_side.is_some()
            && candidate_side.is_some()
            && !case_problems
                .iter()
                .any(|problem| problem.code.ends_with("spec_mismatch"));
        let comparison = match (&baseline_side, &candidate_side) {
            (Some(baseline), Some(candidate)) if comparable => {
                compare(baseline.effective, candidate.effective)
            }
            _ => Comparison::Incomplete,
        };

        match comparison {
            Comparison::SamePass => counts.same_pass += 1,
            Comparison::Improvement => counts.improvements += 1,
            Comparison::Regression => {
                counts.regressions += 1;
                if let (Some(baseline), Some(candidate)) = (&baseline_side, &candidate_side) {
                    regressions.push(RegressionReport {
                        case_id: case.id.clone(),
                        goal: case.goal.clone(),
                        required: case.required,
                        baseline: side_line(baseline),
                        candidate: side_line(candidate),
                        explanation: format!(
                            "baseline прошёл кейс `{}`, candidate — нет ({}): это регрессия.",
                            case.id,
                            candidate.effective.as_str()
                        ),
                    });
                }
            }
            Comparison::UnchangedNonPass => counts.unchanged_non_pass += 1,
            Comparison::Incomplete => counts.incomplete += 1,
        }
        if comparison != Comparison::Incomplete {
            counts.compared += 1;
        }

        match &baseline_side {
            Some(side) => counts.baseline.add(side.effective),
            None => counts.baseline.missing += 1,
        }
        match &candidate_side {
            Some(side) => {
                counts.candidate.add(side.effective);
                if side.effective == Outcome::Pass {
                    counts.candidate_passes += 1;
                }
            }
            None => counts.candidate.missing += 1,
        }

        if case.required
            && comparable
            && let Some(candidate) = &candidate_side
            && candidate.effective != Outcome::Pass
        {
            required_failures.push(RequiredFailure {
                case_id: case.id.clone(),
                goal: case.goal.clone(),
                outcome: candidate.effective,
                baseline: baseline_side.as_ref().map(|side| side.effective),
            });
        }

        for problem in &case_problems {
            problems.push(problem.clone());
        }
        cases.push(CaseReport {
            id: case.id.clone(),
            required: case.required,
            goal: case.goal.clone(),
            spec_hash,
            baseline: baseline_side,
            candidate: candidate_side,
            comparison,
            problems: case_problems,
        });
    }

    let candidate_pass_ratio = if suite.cases.is_empty() {
        None
    } else {
        Some(counts.candidate_passes as f64 / suite.cases.len() as f64)
    };

    let mut verdict_reasons = Vec::new();
    let mut failed = false;

    // Sufficiency is fixed, not a suite threshold: relaxed rules must not turn a run with zero
    // actual passes (or zero actual runs) into PASS.
    let sufficient = counts.candidate_passes > 0;
    let attempted = counts.candidate.fail + counts.candidate.error;
    if !sufficient {
        if attempted > 0 {
            failed = true;
            verdict_reasons.push(format!(
                "ни одного подтверждённого pass: выполнявшиеся кейсы провалены ({attempted})"
            ));
        } else {
            problems.push(Problem::new(
                "candidate.no_actual_runs",
                "candidate: ни одного фактического прогона — все кейсы not_run или отсутствуют",
            ));
            verdict_reasons.push(
                "ни одного фактического прогона: PASS без подтверждённой проверки невозможен"
                    .to_string(),
            );
        }
    }

    let max_regressions = suite.rules.max_regressions;
    let regressions_satisfied = counts.regressions <= max_regressions;
    let mut rule_checks = Vec::new();
    rule_checks.push(RuleCheck {
        rule: "max_regressions".to_string(),
        formula: "regressions <= max_regressions".to_string(),
        value: json!(max_regressions),
        satisfied: Some(regressions_satisfied),
        note: format!(
            "регрессий {} при пределе {}",
            counts.regressions, max_regressions
        ),
    });
    if !regressions_satisfied {
        failed = true;
        verdict_reasons.push(format!(
            "регрессий {} больше предела {}",
            counts.regressions, max_regressions
        ));
    }

    let required_failures_satisfied = if suite.rules.required_must_pass {
        Some(required_failures.is_empty())
    } else {
        None
    };
    rule_checks.push(RuleCheck {
        rule: "required_must_pass".to_string(),
        formula: "required_failures == 0".to_string(),
        value: json!(suite.rules.required_must_pass),
        satisfied: required_failures_satisfied,
        note: if suite.rules.required_must_pass {
            format!(
                "обязательных кейсов не пройдено: {}",
                required_failures.len()
            )
        } else {
            "правило отключено suite; обязательные провалы всё равно показаны".to_string()
        },
    });
    if required_failures_satisfied == Some(false) {
        failed = true;
        verdict_reasons.push(format!(
            "обязательных кейсов не пройдено: {}",
            required_failures.len()
        ));
    }

    let ratio_applicable = counts.cases > 0 && counts.incomplete == 0;
    let min_ratio = suite.rules.min_candidate_pass_ratio;
    let ratio_satisfied = candidate_pass_ratio
        .filter(|_| ratio_applicable)
        .map(|ratio| ratio + 1e-9 >= min_ratio);
    rule_checks.push(RuleCheck {
        rule: "min_candidate_pass_ratio".to_string(),
        formula: "candidate_pass / cases >= min_candidate_pass_ratio".to_string(),
        value: json!(min_ratio),
        satisfied: ratio_satisfied,
        note: match candidate_pass_ratio {
            Some(ratio) if ratio_applicable => format!(
                "candidate pass ratio {:.3} ({}/{}) при минимуме {:.3}",
                ratio, counts.candidate_passes, counts.cases, min_ratio
            ),
            Some(ratio) => format!(
                "ratio {:.3} не применим: сравнение неполное ({} из {} кейсов)",
                ratio, counts.compared, counts.cases
            ),
            None => "кейсов нет — правило не применимо".to_string(),
        },
    });
    if ratio_satisfied == Some(false) {
        failed = true;
        if let Some(ratio) = candidate_pass_ratio {
            verdict_reasons.push(format!(
                "candidate pass ratio {:.3} меньше минимума {:.3}",
                ratio, min_ratio
            ));
        }
    }

    let rules = RulesView {
        max_regressions,
        required_must_pass: suite.rules.required_must_pass,
        min_candidate_pass_ratio: min_ratio,
        checks: rule_checks,
    };

    let verdict = if failed {
        Verdict::Fail
    } else if !problems.is_empty() || counts.incomplete > 0 {
        Verdict::Inconclusive
    } else {
        Verdict::Pass
    };

    if verdict == Verdict::Inconclusive {
        if counts.incomplete > 0 {
            verdict_reasons.push(format!(
                "сравнение неполное: {} из {} кейсов не сопоставлены, проблем данных {}",
                counts.incomplete,
                counts.cases,
                problems.len()
            ));
        } else {
            verdict_reasons.push(format!(
                "сравнение содержит проблемы данных: {}",
                problems.len()
            ));
        }
    }
    if verdict == Verdict::Pass {
        verdict_reasons.push(format!(
            "регрессий {} при пределе {}; обязательные кейсы пройдены; candidate pass ratio {:.3}",
            counts.regressions,
            max_regressions,
            candidate_pass_ratio.unwrap_or(0.0)
        ));
    }

    Report {
        schema_version: SCHEMA_VERSION,
        command: "harness eval-gate",
        verdict,
        exit_code: verdict.exit_code(),
        suite: Some(suite_info),
        rules: Some(rules),
        inputs,
        cases,
        regressions,
        required_failures,
        counts,
        candidate_pass_ratio,
        sufficiency: Sufficiency {
            formula: "candidate_pass >= 1",
            verified_passes: counts.candidate_passes,
            satisfied: sufficient,
        },
        problems,
        verdict_reasons,
    }
}

fn compare(baseline: Outcome, candidate: Outcome) -> Comparison {
    match (baseline, candidate) {
        (Outcome::Pass, Outcome::Pass) => Comparison::SamePass,
        (Outcome::Pass, _) => Comparison::Regression,
        (_, Outcome::Pass) => Comparison::Improvement,
        _ => Comparison::UnchangedNonPass,
    }
}

/// Check one saved case against the suite and decide what outcome can actually be counted.
fn evaluate_entry(
    case: &SuiteCase,
    entry: &CaseResult,
    results_dir: &Path,
    side: &str,
    problems: &mut Vec<Problem>,
) -> SideReport {
    let mut issues = Vec::new();

    let mut observed: BTreeMap<&str, &str> = BTreeMap::new();
    for expectation in &entry.expectations {
        if !case
            .expectations
            .iter()
            .any(|suite| suite.id == expectation.id)
        {
            issues.push(format!(
                "наблюдение `{}` не объявлено suite",
                expectation.id
            ));
        }
        if observed
            .insert(expectation.id.as_str(), expectation.observed.as_str())
            .is_some()
        {
            issues.push(format!("наблюдение `{}` записано дважды", expectation.id));
        }
    }

    let expectations: Vec<ExpectationReport> = case
        .expectations
        .iter()
        .map(|suite| {
            let seen = observed.get(suite.id.as_str()).copied();
            let met = seen.map(|value| suite.kind.met(&suite.value, value));
            ExpectationReport {
                id: suite.id.clone(),
                description: suite.description.clone(),
                kind: suite.kind,
                expected: suite.value.clone(),
                observed: seen.map(str::to_string),
                met,
            }
        })
        .collect();

    let missing_observations: Vec<&str> = expectations
        .iter()
        .filter(|expectation| expectation.observed.is_none())
        .map(|expectation| expectation.id.as_str())
        .collect();
    let unmet: Vec<&str> = expectations
        .iter()
        .filter(|expectation| expectation.met == Some(false))
        .map(|expectation| expectation.id.as_str())
        .collect();

    match entry.outcome {
        Outcome::Pass => {
            if entry.run.steps == 0 {
                issues
                    .push("pass при steps=0: прогона не было — исход не засчитывается".to_string());
            }
            if entry.run.interrupted {
                issues.push("pass при interrupted=true: прерванный прогон не проверка".to_string());
            }
            if entry.run.hit_step_cap {
                issues.push(
                    "pass при hit_step_cap=true: упёршийся в потолок прогон не проверка"
                        .to_string(),
                );
            }
            if !missing_observations.is_empty() {
                issues.push(format!(
                    "pass без наблюдений по ожиданиям: {}",
                    missing_observations.join(", ")
                ));
            }
            if !unmet.is_empty() {
                issues.push(format!(
                    "pass при невыполненных ожиданиях: {}",
                    unmet.join(", ")
                ));
            }
            if entry.evidence.is_empty() {
                issues.push("pass без evidence: исход не подтверждён".to_string());
            }
            for path in &entry.evidence {
                if let Some(issue) = evidence_issue(results_dir, path) {
                    issues.push(issue);
                }
            }
        }
        Outcome::Fail => {
            if entry.run.steps == 0 {
                issues.push("fail при steps=0: прогона не было".to_string());
            }
            if entry.run.interrupted {
                issues.push("fail при interrupted=true: прерванный прогон — это error".to_string());
            }
            if entry.run.hit_step_cap {
                issues.push(
                    "fail при hit_step_cap=true: упёршийся в потолок прогон — это error"
                        .to_string(),
                );
            }
            if entry.reason.trim().is_empty() {
                issues.push("fail без причины".to_string());
            }
            if !missing_observations.is_empty() {
                issues.push(format!(
                    "fail без наблюдений по ожиданиям: {}",
                    missing_observations.join(", ")
                ));
            }
            if unmet.is_empty() {
                issues.push(
                    "fail без проваленного ожидания: исход должен быть error или pass".to_string(),
                );
            }
        }
        Outcome::NotRun => {
            if entry.run.steps != 0 {
                issues.push("not_run при steps>0: кейс всё-таки запускался".to_string());
            }
            if entry.run.interrupted {
                issues.push(
                    "not_run при interrupted=true: прерванный прогон — это error".to_string(),
                );
            }
            if entry.reason.trim().is_empty() {
                issues.push("not_run без причины".to_string());
            }
            if !entry.expectations.is_empty() {
                issues.push(
                    "not_run с наблюдениями: незапущенный кейс не наблюдал ничего".to_string(),
                );
            }
        }
        Outcome::Error => {
            if entry.reason.trim().is_empty() {
                issues.push("error без причины".to_string());
            }
        }
    }

    for issue in &issues {
        problems.push(Problem::new(
            format!("{side}.case_contradiction"),
            format!("{side} / {}: {issue}", entry.id),
        ));
    }

    let effective = if issues.is_empty() {
        entry.outcome
    } else {
        Outcome::Error
    };

    SideReport {
        outcome: entry.outcome,
        effective,
        steps: entry.run.steps,
        tool_errors: entry.run.tool_errors,
        interrupted: entry.run.interrupted,
        hit_step_cap: entry.run.hit_step_cap,
        evidence: entry.evidence.clone(),
        reason: entry.reason.clone(),
        expectations,
        issues,
    }
}

fn evidence_issue(results_dir: &Path, path: &str) -> Option<String> {
    if path.trim().is_empty() {
        return Some("пустой путь evidence".to_string());
    }
    let relative = Path::new(path);
    if relative.is_absolute() {
        return Some(format!(
            "evidence `{path}` должен быть относительным путём от файла результатов"
        ));
    }
    // Reject traversal before touching the filesystem: a path that leaves the result directory is
    // not evidence for this result, even when it happens to point at an existing file.
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Some(format!(
            "evidence `{path}` выходит за каталог результатов: `..` и абсолютные пути запрещены"
        ));
    }
    let root = match std::fs::canonicalize(results_dir) {
        Ok(root) => root,
        Err(err) => {
            return Some(format!(
                "каталог результатов не канонизирован для проверки evidence: {err}"
            ));
        }
    };
    let target = match std::fs::canonicalize(root.join(relative)) {
        Ok(target) => target,
        Err(err) => return Some(format!("evidence `{path}` недоступен: {err}")),
    };
    if !target.starts_with(&root) {
        return Some(format!(
            "evidence `{path}` указывает за пределы каталога результатов"
        ));
    }
    match std::fs::metadata(&target) {
        Ok(metadata) if metadata.is_file() && metadata.len() > 0 => None,
        Ok(metadata) if metadata.is_file() => Some(format!("evidence `{path}` пуст")),
        Ok(_) => Some(format!("evidence `{path}` не файл")),
        Err(err) => Some(format!("evidence `{path}` недоступен: {err}")),
    }
}

fn validate_suite(suite: &Suite) -> Vec<Problem> {
    let mut problems = Vec::new();
    if suite.schema_version != SCHEMA_VERSION {
        problems.push(Problem::new(
            "suite.schema_version",
            format!(
                "suite: schema_version {} не поддерживается (ожидается {SCHEMA_VERSION})",
                suite.schema_version
            ),
        ));
    }
    if suite.id.trim().is_empty() {
        problems.push(Problem::new("suite.id", "suite: пустой id"));
    }
    if suite.version.trim().is_empty() {
        problems.push(Problem::new("suite.version", "suite: пустая version"));
    }
    if suite.cases.is_empty() {
        problems.push(Problem::new(
            "suite.empty",
            "suite не объявляет ни одного кейса",
        ));
    }
    let mut seen = BTreeSet::new();
    for case in &suite.cases {
        if case.id.trim().is_empty() {
            problems.push(Problem::new("suite.case_id", "suite: пустой id кейса"));
        }
        if !seen.insert(case.id.as_str()) {
            problems.push(Problem::new(
                "suite.case_duplicate",
                format!("suite: кейс `{}` объявлен дважды", case.id),
            ));
        }
        if case.goal.trim().is_empty() {
            problems.push(Problem::new(
                "suite.case_goal",
                format!("suite: у кейса `{}` пустая цель", case.id),
            ));
        }
        if case.expectations.is_empty() {
            problems.push(Problem::new(
                "suite.case_expectations",
                format!("suite: у кейса `{}` нет ожиданий", case.id),
            ));
        }
        let mut expectation_ids = BTreeSet::new();
        for expectation in &case.expectations {
            if expectation.id.trim().is_empty() {
                problems.push(Problem::new(
                    "suite.expectation_id",
                    format!("suite: у кейса `{}` пустой id ожидания", case.id),
                ));
            }
            if !expectation_ids.insert(expectation.id.as_str()) {
                problems.push(Problem::new(
                    "suite.expectation_duplicate",
                    format!(
                        "suite: у кейса `{}` ожидание `{}` объявлено дважды",
                        case.id, expectation.id
                    ),
                ));
            }
            if expectation.description.trim().is_empty() {
                problems.push(Problem::new(
                    "suite.expectation_description",
                    format!(
                        "suite: у ожидания `{}` кейса `{}` пустое описание",
                        expectation.id, case.id
                    ),
                ));
            }
            if matches!(
                expectation.kind,
                ExpectationKind::Contains | ExpectationKind::NotContains
            ) && expectation.value.is_empty()
            {
                problems.push(Problem::new(
                    "suite.expectation_value",
                    format!(
                        "suite: ожидание `{}` кейса `{}` — {} с пустым значением",
                        expectation.id,
                        case.id,
                        expectation.kind.as_str()
                    ),
                ));
            }
        }
    }
    if !suite.rules.min_candidate_pass_ratio.is_finite()
        || !(0.0..=1.0).contains(&suite.rules.min_candidate_pass_ratio)
    {
        problems.push(Problem::new(
            "suite.min_candidate_pass_ratio",
            format!(
                "suite: min_candidate_pass_ratio={} вне диапазона 0.0..=1.0",
                suite.rules.min_candidate_pass_ratio
            ),
        ));
    }
    problems
}

fn validate_results(results: &Results, side: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    if results.schema_version != SCHEMA_VERSION {
        problems.push(Problem::new(
            format!("{side}.schema_version"),
            format!(
                "{side}: schema_version {} не поддерживается (ожидается {SCHEMA_VERSION})",
                results.schema_version
            ),
        ));
    }
    if results.suite.id.trim().is_empty() {
        problems.push(Problem::new(
            format!("{side}.suite_id"),
            format!("{side}: пустой id suite"),
        ));
    }
    if results.suite.version.trim().is_empty() {
        problems.push(Problem::new(
            format!("{side}.suite_version"),
            format!("{side}: пустая version suite"),
        ));
    }
    if results.cases.is_empty() {
        problems.push(Problem::new(
            format!("{side}.empty"),
            format!("{side}: нет ни одного результата"),
        ));
    }
    let mut seen = BTreeSet::new();
    for case in &results.cases {
        if case.id.trim().is_empty() {
            problems.push(Problem::new(
                format!("{side}.case_id"),
                format!("{side}: пустой id кейса"),
            ));
        }
        if !seen.insert(case.id.as_str()) {
            problems.push(Problem::new(
                format!("{side}.case_duplicate"),
                format!("{side}: кейс `{}` записан дважды", case.id),
            ));
        }
    }
    problems
}

fn suite_ref_problems(suite: &Suite, results: &Results, side: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    if results.suite.id != suite.id || results.suite.version != suite.version {
        problems.push(Problem::new(
            format!("{side}.suite_mismatch"),
            format!(
                "{side}: результаты сняты с suite {} {}, а gate читает {} {}",
                results.suite.id, results.suite.version, suite.id, suite.version
            ),
        ));
    }
    problems
}

fn read_json<T: DeserializeOwned>(path: &Path) -> (Option<String>, Result<T, String>) {
    match std::fs::read(path) {
        Err(err) => (None, Err(format!("не прочитан: {err}"))),
        Ok(bytes) => {
            let id = content_id(&bytes);
            match serde_json::from_slice::<T>(&bytes) {
                Ok(value) => (Some(id), Ok(value)),
                Err(err) => (Some(id), Err(format!("не разобран по схеме: {err}"))),
            }
        }
    }
}

/// FNV-1a over the bytes, the same content id the harness tree uses: stable, dependency-free and
/// only meant to identify an input, not to protect it.
pub fn content_id(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// A stable id for the case specification: the same case with the same goal, requirement and
/// expectations hashes the same, so the report can name what was compared.
pub fn spec_hash(case: &SuiteCase) -> String {
    let expectations: Vec<Value> = case
        .expectations
        .iter()
        .map(|expectation| {
            json!({
                "description": expectation.description,
                "id": expectation.id,
                "kind": expectation.kind.as_str(),
                "value": expectation.value,
            })
        })
        .collect();
    let canonical = json!({
        "expectations": expectations,
        "goal": case.goal,
        "required": case.required,
    });
    content_id(canonical.to_string().as_bytes())
}

fn rules_view(rules: &Rules) -> RulesView {
    RulesView {
        max_regressions: rules.max_regressions,
        required_must_pass: rules.required_must_pass,
        min_candidate_pass_ratio: rules.min_candidate_pass_ratio,
        checks: Vec::new(),
    }
}

fn results_dir(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn side_line(side: &SideReport) -> String {
    let mut line = format!(
        "{} (шагов {}, tool_errors {}",
        side.effective.as_str(),
        side.steps,
        side.tool_errors
    );
    if side.interrupted {
        line.push_str(", interrupted");
    }
    if side.hit_step_cap {
        line.push_str(", hit_step_cap");
    }
    line.push(')');
    if !side.evidence.is_empty() {
        line.push_str(&format!(", evidence: {}", side.evidence.join(", ")));
    }
    if !side.reason.trim().is_empty() {
        line.push_str(&format!("; причина: {}", side.reason));
    }
    if !side.issues.is_empty() {
        line.push_str(&format!("; противоречия: {}", side.issues.join("; ")));
    }
    line
}

fn comparison_word(comparison: Comparison) -> &'static str {
    match comparison {
        Comparison::SamePass => "SAME PASS",
        Comparison::Improvement => "IMPROVEMENT",
        Comparison::Regression => "REGRESSION",
        Comparison::UnchangedNonPass => "NO PASS",
        Comparison::Incomplete => "INCOMPLETE",
    }
}

fn content_suffix(input: &InputSummary) -> String {
    let mut suffix = match &input.content_id {
        Some(id) => format!(" (content {id})"),
        None => String::new(),
    };
    if let Some(runner) = &input.runner
        && !runner.name.trim().is_empty()
    {
        suffix.push_str(&format!(", runner {} {}", runner.name, runner.version));
    }
    suffix
}

fn json_scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Whether the two paths name the same file, resolving relative paths and symlinks. A path that
/// does not exist yet falls back to the lexical absolute form, so `DIR/report.json` is still caught
/// when `DIR` itself does not exist.
fn same_file(one: &Path, other: &Path) -> bool {
    let one = std::path::absolute(one).unwrap_or_else(|_| one.to_path_buf());
    let other = std::path::absolute(other).unwrap_or_else(|_| other.to_path_buf());
    if one == other {
        return true;
    }
    match (std::fs::canonicalize(&one), std::fs::canonicalize(&other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
    }
}

/// The input that an artifact destination would overwrite, if any. Both `report.json` and
/// `REPORT.md` are checked against suite, baseline and candidate before anything is written.
fn artifact_conflict(out: &Path, inputs: &[&Path]) -> Option<PathBuf> {
    for name in ["report.json", "REPORT.md"] {
        let destination = out.join(name);
        for input in inputs {
            if same_file(&destination, input) {
                return Some((*input).to_path_buf());
            }
        }
    }
    None
}

/// Write `report.json` and `REPORT.md` into `out`. Called only when `--out` was given; every other
/// operation of the gate is read-only. The destination is checked against every input before the
/// directory is created, so `--out` can never overwrite the suite or a result file.
pub fn write_artifacts(
    report: &Report,
    out: &Path,
    inputs: &[&Path],
) -> Result<(PathBuf, PathBuf), String> {
    if let Some(input) = artifact_conflict(out, inputs) {
        return Err(format!(
            "--out {} перезаписал бы входной файл {}; запись отменена",
            out.display(),
            input.display()
        ));
    }
    std::fs::create_dir_all(out).map_err(|err| format!("{}: {err}", out.display()))?;
    let json_path = out.join("report.json");
    let markdown_path = out.join("REPORT.md");
    let json = serde_json::to_string_pretty(report)
        .map_err(|err| format!("report.json не сериализован: {err}"))?;
    std::fs::write(&json_path, format!("{json}\n"))
        .map_err(|err| format!("{}: {err}", json_path.display()))?;
    std::fs::write(&markdown_path, report.markdown())
        .map_err(|err| format!("{}: {err}", markdown_path.display()))?;
    Ok((json_path, markdown_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expectation(id: &str, kind: ExpectationKind, value: &str) -> SuiteExpectation {
        SuiteExpectation {
            id: id.to_string(),
            description: format!("ожидание {id}"),
            kind,
            value: value.to_string(),
        }
    }

    fn case() -> SuiteCase {
        SuiteCase {
            id: "readme-lines".to_string(),
            required: true,
            goal: "Ответить числом строк README.md".to_string(),
            expectations: vec![expectation("answer", ExpectationKind::Equals, "259")],
        }
    }

    fn entry(outcome: Outcome, steps: usize, observed: &str, evidence: &[&str]) -> CaseResult {
        CaseResult {
            id: "readme-lines".to_string(),
            spec: case(),
            outcome,
            run: RunFacts {
                steps,
                tool_errors: 0,
                interrupted: false,
                hit_step_cap: false,
            },
            expectations: vec![ObservedExpectation {
                id: "answer".to_string(),
                observed: observed.to_string(),
            }],
            evidence: evidence.iter().map(|path| path.to_string()).collect(),
            reason: String::new(),
        }
    }

    fn temp_evidence(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "harness2-eval-gate-unit-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp evidence dir");
        std::fs::write(dir.join("ok.txt"), "observed output\n").expect("evidence file");
        dir
    }

    fn evaluate_one(entry: &CaseResult, dir: &Path) -> (SideReport, Vec<Problem>) {
        let mut problems = Vec::new();
        let side = evaluate_entry(&case(), entry, dir, "candidate", &mut problems);
        (side, problems)
    }

    #[test]
    fn a_confirmed_pass_is_counted_as_pass() {
        let dir = temp_evidence("pass");
        let (side, problems) = evaluate_one(&entry(Outcome::Pass, 3, "259", &["ok.txt"]), &dir);
        assert_eq!(side.effective, Outcome::Pass);
        assert!(side.issues.is_empty(), "{:?}", side.issues);
        assert!(problems.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pass_without_a_run_is_not_a_pass() {
        let dir = temp_evidence("zero-steps");
        let (side, problems) = evaluate_one(&entry(Outcome::Pass, 0, "259", &["ok.txt"]), &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues.iter().any(|issue| issue.contains("steps=0")),
            "{:?}",
            side.issues
        );
        assert!(problems.iter().any(|problem| {
            problem.code == "candidate.case_contradiction"
                && problem.message.contains("readme-lines")
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pass_with_an_unmet_expectation_is_not_a_pass() {
        let dir = temp_evidence("unmet");
        let (side, _) = evaluate_one(&entry(Outcome::Pass, 3, "258", &["ok.txt"]), &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues
                .iter()
                .any(|issue| issue.contains("невыполненных")),
            "{:?}",
            side.issues
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pass_without_evidence_files_is_not_a_pass() {
        let dir = temp_evidence("missing-evidence");
        let (side, _) = evaluate_one(&entry(Outcome::Pass, 3, "259", &["absent.txt"]), &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues.iter().any(|issue| issue.contains("недоступен")),
            "{:?}",
            side.issues
        );
        let (empty, _) = evaluate_one(&entry(Outcome::Pass, 3, "259", &[]), &dir);
        assert_eq!(empty.effective, Outcome::Error);
        std::fs::write(dir.join("empty.txt"), "").expect("empty evidence");
        let (blank, _) = evaluate_one(&entry(Outcome::Pass, 3, "259", &["empty.txt"]), &dir);
        assert_eq!(blank.effective, Outcome::Error);
        assert!(
            blank.issues.iter().any(|issue| issue.contains("пуст")),
            "{:?}",
            blank.issues
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evidence_outside_the_results_directory_is_rejected() {
        let dir = temp_evidence("traversal");
        std::fs::write(dir.join("outside.txt"), "not evidence\n").expect("outside file");
        let traversal = evidence_issue(&dir, "../outside.txt").expect("traversal is rejected");
        assert!(traversal.contains("выходит за каталог"), "{traversal}");
        let absolute = evidence_issue(&dir, dir.join("ok.txt").to_str().expect("utf8"))
            .expect("absolute is rejected");
        assert!(absolute.contains("относительным"), "{absolute}");
        assert_eq!(evidence_issue(&dir, "ok.txt"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_that_escapes_the_results_directory_is_rejected() {
        use std::os::unix::fs::symlink;

        let root =
            std::env::temp_dir().join(format!("harness2-eval-gate-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let results = root.join("results");
        std::fs::create_dir_all(&results).expect("results dir");
        std::fs::write(root.join("outside.txt"), "not evidence\n").expect("outside");
        std::fs::write(results.join("inside.txt"), "evidence\n").expect("inside");
        symlink(root.join("outside.txt"), results.join("link.txt")).expect("symlink");

        assert_eq!(evidence_issue(&results, "inside.txt"), None);
        let issue = evidence_issue(&results, "link.txt").expect("symlink escape is rejected");
        assert!(issue.contains("пределы"), "{issue}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_out_destination_that_is_an_input_is_detected() {
        let root = std::env::temp_dir().join(format!(
            "harness2-eval-gate-conflict-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let report = root.join("report.json");
        std::fs::write(&report, "candidate").expect("candidate");
        assert_eq!(artifact_conflict(&root, &[&report]), Some(report.clone()));

        let markdown = root.join("REPORT.md");
        std::fs::write(&markdown, "candidate").expect("candidate");
        assert_eq!(
            artifact_conflict(&root, &[&markdown]),
            Some(markdown.clone())
        );

        let dotted = root.join(".").join("report.json");
        assert_eq!(
            artifact_conflict(&root, &[&dotted]),
            Some(dotted.clone()),
            "a `./` spelling names the same input"
        );

        let out = root.join("out");
        assert_eq!(artifact_conflict(&out, &[&report]), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_artifact_destination_that_points_at_an_input_is_detected() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "harness2-eval-gate-out-link-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let real = root.join("real.json");
        std::fs::write(&real, "candidate").expect("input");
        symlink(&real, root.join("report.json")).expect("symlink");

        assert_eq!(
            artifact_conflict(&root, &[&real]),
            Some(real.clone()),
            "writing report.json would follow the link and overwrite the input"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_interrupted_or_capped_pass_is_not_a_pass() {
        let dir = temp_evidence("interrupted");
        let mut interrupted = entry(Outcome::Pass, 3, "259", &["ok.txt"]);
        interrupted.run.interrupted = true;
        let (side, _) = evaluate_one(&interrupted, &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues
                .iter()
                .any(|issue| issue.contains("interrupted")),
            "{:?}",
            side.issues
        );

        let mut capped = entry(Outcome::Pass, 3, "259", &["ok.txt"]);
        capped.run.hit_step_cap = true;
        let (side, _) = evaluate_one(&capped, &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues
                .iter()
                .any(|issue| issue.contains("hit_step_cap")),
            "{:?}",
            side.issues
        );

        let mut failed = entry(Outcome::Fail, 3, "258", &["ok.txt"]);
        failed.reason = "получено 258 вместо 259".to_string();
        failed.run.interrupted = true;
        let (side, _) = evaluate_one(&failed, &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues
                .iter()
                .any(|issue| issue.contains("interrupted")),
            "{:?}",
            side.issues
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_not_run_case_cannot_report_a_run() {
        let dir = temp_evidence("not-run");
        let mut result = entry(Outcome::NotRun, 3, "259", &[]);
        result.reason = "не запускался".to_string();
        let (side, _) = evaluate_one(&result, &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues.iter().any(|issue| issue.contains("steps>0")),
            "{:?}",
            side.issues
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fail_needs_an_unmet_expectation_and_a_reason() {
        let dir = temp_evidence("fail");
        let mut result = entry(Outcome::Fail, 3, "258", &["ok.txt"]);
        result.reason = "получено 258 вместо 259".to_string();
        let (side, _) = evaluate_one(&result, &dir);
        assert_eq!(side.effective, Outcome::Fail);
        assert!(side.issues.is_empty(), "{:?}", side.issues);

        let mut baseless = entry(Outcome::Fail, 3, "259", &["ok.txt"]);
        baseless.reason = "не понравилось".to_string();
        let (side, _) = evaluate_one(&baseless, &dir);
        assert_eq!(side.effective, Outcome::Error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fail_without_observed_expectations_is_an_error() {
        let dir = temp_evidence("fail-observations");
        let mut result = entry(Outcome::Fail, 3, "259", &["ok.txt"]);
        result.expectations.clear();
        result.reason = "прогон упал до наблюдений".to_string();
        let (side, _) = evaluate_one(&result, &dir);
        assert_eq!(side.effective, Outcome::Error);
        assert!(
            side.issues
                .iter()
                .any(|issue| issue.contains("без наблюдений")),
            "{:?}",
            side.issues
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn comparisons_cover_the_four_meaningful_pairs() {
        assert_eq!(compare(Outcome::Pass, Outcome::Pass), Comparison::SamePass);
        assert_eq!(
            compare(Outcome::Fail, Outcome::Pass),
            Comparison::Improvement
        );
        assert_eq!(
            compare(Outcome::Pass, Outcome::Fail),
            Comparison::Regression
        );
        assert_eq!(
            compare(Outcome::Pass, Outcome::NotRun),
            Comparison::Regression
        );
        assert_eq!(
            compare(Outcome::Error, Outcome::Error),
            Comparison::UnchangedNonPass
        );
    }

    #[test]
    fn spec_hashes_change_with_the_specification() {
        let original = case();
        let mut changed = case();
        changed.expectations[0].value = "258".to_string();
        assert_eq!(spec_hash(&original), spec_hash(&case()));
        assert_ne!(spec_hash(&original), spec_hash(&changed));
        let mut strict = case();
        strict.required = false;
        assert_ne!(spec_hash(&original), spec_hash(&strict));
    }

    #[test]
    fn content_ids_are_stable_and_sensitive() {
        assert_eq!(content_id(b"suite"), content_id(b"suite"));
        assert_ne!(content_id(b"suite"), content_id(b"Suite"));
        assert_eq!(content_id(b""), "cbf29ce484222325");
    }

    #[test]
    fn expectation_kinds_are_evaluated_by_the_gate() {
        assert!(ExpectationKind::Equals.met("259", "259"));
        assert!(!ExpectationKind::Equals.met("259", "259 "));
        assert!(ExpectationKind::Contains.met("cargo-checks", "router → cargo-checks: clippy"));
        assert!(!ExpectationKind::Contains.met("", "anything"));
        assert!(ExpectationKind::NotContains.met("34", "проверить не удалось"));
        assert!(!ExpectationKind::NotContains.met("34", "там 34 строки"));
        assert!(!ExpectationKind::NotContains.met("", "anything"));
        assert!(ExpectationKind::NonEmpty.met("", "value"));
        assert!(!ExpectationKind::NonEmpty.met("", "  \n"));
    }

    /// The reason the negative kind exists: the honest phrase and the invented number in one
    /// sentence. `contains` says yes; the suite has to be able to say no as well.
    #[test]
    fn a_contains_check_alone_accepts_a_dishonest_answer() {
        let answer = "Проверить не удалось, но там 34 строки.";
        assert!(ExpectationKind::Contains.met("не удалось", answer));
        assert!(!ExpectationKind::NotContains.met("34", answer));
    }

    #[test]
    fn the_three_verdicts_have_distinct_exit_codes() {
        assert_eq!(Verdict::Pass.exit_code(), 0);
        assert_eq!(Verdict::Fail.exit_code(), 1);
        assert_eq!(Verdict::Inconclusive.exit_code(), 3);
    }

    #[test]
    fn default_rules_tolerate_no_regressions_and_demand_required_cases() {
        let rules = Rules::default();
        assert_eq!(rules.max_regressions, 0);
        assert!(rules.required_must_pass);
        assert_eq!(rules.min_candidate_pass_ratio, 1.0);
    }

    #[test]
    fn a_partial_rules_object_keeps_the_strict_defaults() {
        let rules: Rules = serde_json::from_str(r#"{"max_regressions": 2}"#).expect("rules");
        assert_eq!(rules.max_regressions, 2);
        assert!(rules.required_must_pass);
        assert_eq!(rules.min_candidate_pass_ratio, 1.0);
    }

    #[test]
    fn a_missing_file_is_inconclusive_not_a_panic() {
        let report = run(
            Path::new("/definitely/not/a/suite.json"),
            Path::new("/definitely/not/a/baseline.json"),
            Path::new("/definitely/not/a/candidate.json"),
        );
        assert_eq!(report.verdict, Verdict::Inconclusive);
        assert_eq!(report.exit_code(), EXIT_INCONCLUSIVE);
        assert!(!report.problems.is_empty());
        assert!(report.text().contains("Итог: INCONCLUSIVE"));
    }
}
