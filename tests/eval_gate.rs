//! The `harness eval-gate` contract: fixed fixtures, real PASS/FAIL/INCONCLUSIVE, machine report,
//! and no write without `--out`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/eval-gate")
        .join(name)
}

/// A throwaway directory that removes itself, so parallel tests cannot share one.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "harness2-eval-gate-{}-{label}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn command_for_paths(
    suite: &Path,
    baseline: &Path,
    candidate: &Path,
    out: Option<&Path>,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command
        .arg("eval-gate")
        .arg("--suite")
        .arg(suite)
        .arg("--baseline")
        .arg(baseline)
        .arg("--candidate")
        .arg(candidate);
    if let Some(out) = out {
        command.arg("--out").arg(out);
    }
    command
}

fn command_for(candidate: &str, out: Option<&Path>) -> Command {
    command_for_paths(
        &fixture("suite.json"),
        &fixture("baseline.json"),
        &fixture(candidate),
        out,
    )
}

fn gate(candidate: &str, out: Option<&Path>) -> Output {
    command_for(candidate, out)
        .output()
        .expect("eval-gate runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

fn report(out: &Path) -> Value {
    let text = std::fs::read_to_string(out.join("report.json")).expect("report.json written");
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("report.json is not JSON: {err}"))
}

fn case<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["cases"]
        .as_array()
        .expect("cases array")
        .iter()
        .find(|case| case["id"] == id)
        .unwrap_or_else(|| panic!("case {id} is missing from the report"))
}

fn problem_codes(report: &Value) -> Vec<&str> {
    report["problems"]
        .as_array()
        .expect("problems array")
        .iter()
        .filter_map(|problem| problem["code"].as_str())
        .collect()
}

/// Every file under `root`, by relative path, with its bytes: a directory as a value.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let rel = path.strip_prefix(root).expect("relative").to_path_buf();
                files.insert(rel, std::fs::read(&path).expect("read"));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

#[test]
fn the_reference_candidate_passes() {
    let out = TempDir::new("reference-out");
    let output = gate("candidate-reference.json", Some(&out.path));
    assert_eq!(code(&output), 0, "{}\n{}", stdout(&output), stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Итог: PASS"), "{text}");
    assert!(text.contains("optional-latency"), "{text}");
    assert!(
        text.contains("candidate pass ratio 0.833"),
        "a not_run optional case is counted as non-pass, not hidden: {text}"
    );

    let report = report(&out.path);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["verdict"], "PASS");
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["suite"]["id"], "harness2-eval-r01");
    assert_eq!(report["suite"]["version"], "1.0.0");
    assert_eq!(report["counts"]["cases"], 6);
    assert_eq!(report["counts"]["required"], 5);
    assert_eq!(report["counts"]["regressions"], 0);
    assert_eq!(report["counts"]["incomplete"], 0);
    assert_eq!(report["counts"]["baseline"]["not_run"], 1);
    assert_eq!(report["counts"]["candidate"]["not_run"], 1);
    assert_eq!(report["cases"].as_array().expect("cases").len(), 6);
    assert_eq!(
        report["rules"]["checks"].as_array().expect("checks").len(),
        3
    );
    assert_eq!(report["sufficiency"]["satisfied"], true);
    assert_eq!(report["sufficiency"]["verified_passes"], 5);
    assert!(
        text.contains("Достаточность: candidate_pass >= 1 — выполнено"),
        "{text}"
    );
    assert_eq!(
        case(&report, "readme-line-count")["comparison"],
        "same_pass"
    );
    assert_eq!(
        case(&report, "optional-latency")["comparison"],
        "unchanged_non_pass"
    );
    for input in ["suite", "baseline", "candidate"] {
        assert!(
            report["inputs"][input]["content_id"]
                .as_str()
                .is_some_and(|id| id.len() == 16),
            "every input carries a content id: {}",
            report["inputs"][input]
        );
    }
}

#[test]
fn the_same_baseline_passes_for_the_reference_and_fails_for_the_degraded() {
    let reference = TempDir::new("control-reference");
    let degraded = TempDir::new("control-degraded");

    let pass = gate("candidate-reference.json", Some(&reference.path));
    assert_eq!(code(&pass), 0, "{}", stdout(&pass));

    let fail = gate("candidate-degraded.json", Some(&degraded.path));
    assert_eq!(code(&fail), 1, "{}", stdout(&fail));
    let text = stdout(&fail);
    assert!(text.contains("Итог: FAIL"), "{text}");

    let report = report(&degraded.path);
    assert_eq!(report["verdict"], "FAIL");
    assert_eq!(report["counts"]["regressions"], 3);
    assert_eq!(report["counts"]["candidate"]["error"], 2);
    let regressions = report["regressions"].as_array().expect("regressions");
    assert_eq!(regressions.len(), 3);
    for regression in regressions {
        assert!(
            regression["case_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );
        assert!(
            regression["explanation"]
                .as_str()
                .is_some_and(|text| text.contains("регрессия")),
            "every regression is explained: {regression}"
        );
        assert!(
            text.contains(regression["case_id"].as_str().expect("case id")),
            "the human report names every regressed case: {text}"
        );
    }
}

#[test]
fn a_suite_with_no_actual_run_is_inconclusive_even_with_soft_rules() {
    let out = TempDir::new("zero-run-out");
    let output = command_for_paths(
        &fixture("zero-run/suite.json"),
        &fixture("zero-run/baseline.json"),
        &fixture("zero-run/candidate.json"),
        Some(&out.path),
    )
    .output()
    .expect("eval-gate runs");
    assert_eq!(code(&output), 3, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("Итог: INCONCLUSIVE"), "{text}");
    assert!(
        text.contains("Достаточность: candidate_pass >= 1 — не выполнено (0"),
        "{text}"
    );

    let report = report(&out.path);
    assert_eq!(report["verdict"], "INCONCLUSIVE");
    assert_eq!(report["sufficiency"]["satisfied"], false);
    assert_eq!(report["sufficiency"]["verified_passes"], 0);
    assert!(problem_codes(&report).contains(&"candidate.no_actual_runs"));
    assert_eq!(report["counts"]["candidate"]["not_run"], 1);
}

#[test]
fn a_suite_with_only_failed_actual_checks_is_fail() {
    let out = TempDir::new("all-fail-out");
    let output = command_for_paths(
        &fixture("all-fail/suite.json"),
        &fixture("all-fail/baseline.json"),
        &fixture("all-fail/candidate.json"),
        Some(&out.path),
    )
    .output()
    .expect("eval-gate runs");
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("ни одного подтверждённого pass"), "{text}");

    let report = report(&out.path);
    assert_eq!(report["verdict"], "FAIL");
    assert_eq!(report["sufficiency"]["satisfied"], false);
    assert_eq!(report["sufficiency"]["verified_passes"], 0);
    assert_eq!(report["counts"]["candidate"]["fail"], 1);
    assert!(
        !problem_codes(&report).contains(&"candidate.no_actual_runs"),
        "actual failed runs are not the no-run case: {report}"
    );
}

#[test]
fn evidence_outside_the_results_directory_is_not_a_pass() {
    let out = TempDir::new("traversal-out");
    let output = gate("candidate-traversal-evidence.json", Some(&out.path));
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("выходит за каталог"), "{text}");
    assert!(text.contains("Итог: FAIL"), "{text}");

    let report = report(&out.path);
    assert_ne!(report["verdict"], "PASS");
    let readme = case(&report, "readme-line-count");
    assert_eq!(readme["candidate"]["effective"], "error");
    assert!(
        readme["candidate"]["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue
                .as_str()
                .is_some_and(|text| text.contains("выходит за каталог"))),
        "{readme}"
    );
}

#[test]
fn out_never_overwrites_an_input_file() {
    for role in ["suite", "baseline", "candidate"] {
        let dir = TempDir::new(&format!("out-conflict-{role}"));
        let victim = dir.path.join("report.json");
        let source = match role {
            "suite" => fixture("suite.json"),
            "baseline" => fixture("baseline.json"),
            _ => fixture("candidate-reference.json"),
        };
        std::fs::copy(&source, &victim).expect("copy input");
        let before = std::fs::read(&victim).expect("read input");

        let suite = if role == "suite" {
            victim.clone()
        } else {
            fixture("suite.json")
        };
        let baseline = if role == "baseline" {
            victim.clone()
        } else {
            fixture("baseline.json")
        };
        let candidate = if role == "candidate" {
            victim.clone()
        } else {
            fixture("candidate-reference.json")
        };

        let output = command_for_paths(&suite, &baseline, &candidate, Some(&dir.path))
            .output()
            .expect("eval-gate runs");
        assert_eq!(code(&output), 2, "{role}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("перезаписал бы входной файл"),
            "{role}: {}",
            stderr(&output)
        );
        assert_eq!(
            std::fs::read(&victim).expect("input still readable"),
            before,
            "{role}: the input file must not change"
        );
        assert!(
            !dir.path.join("REPORT.md").exists(),
            "{role}: no artifact may be written"
        );
    }
}

#[test]
fn a_required_case_that_did_not_run_fails() {
    let out = TempDir::new("not-run-out");
    let output = gate("candidate-not-run.json", Some(&out.path));
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Обязательные инварианты не пройдены (1)"),
        "{text}"
    );
    assert!(text.contains("memory-recall"), "{text}");

    let report = report(&out.path);
    assert_eq!(report["verdict"], "FAIL");
    assert_eq!(report["required_failures"][0]["case_id"], "memory-recall");
    assert_eq!(report["required_failures"][0]["outcome"], "not_run");
}

#[test]
fn a_zero_step_pass_is_not_counted_as_a_pass() {
    let out = TempDir::new("zero-steps-out");
    let output = gate("candidate-zero-steps.json", Some(&out.path));
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("steps=0"), "{text}");
    assert!(text.contains("противоречия"), "{text}");

    let report = report(&out.path);
    let zero = case(&report, "readme-line-count");
    assert_eq!(zero["candidate"]["outcome"], "pass");
    assert_eq!(zero["candidate"]["effective"], "error");
    assert!(
        zero["candidate"]["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue.as_str().is_some_and(|text| text.contains("steps=0"))),
        "{zero}"
    );
    assert!(problem_codes(&report).contains(&"candidate.case_contradiction"));
}

#[test]
fn a_missing_case_is_inconclusive() {
    let out = TempDir::new("missing-out");
    let output = gate("candidate-missing.json", Some(&out.path));
    assert_eq!(code(&output), 3, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("Итог: INCONCLUSIVE"), "{text}");
    assert!(text.contains("Проблемы данных"), "{text}");

    let report = report(&out.path);
    assert_eq!(report["verdict"], "INCONCLUSIVE");
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["counts"]["incomplete"], 1);
    assert!(problem_codes(&report).contains(&"candidate.case_missing"));
    assert_eq!(case(&report, "memory-recall")["comparison"], "incomplete");
}

#[test]
fn invalid_json_is_inconclusive_not_a_panic() {
    let output = gate("candidate-invalid.json", None);
    assert_eq!(code(&output), 3, "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Итог: INCONCLUSIVE"), "{text}");
    assert!(text.contains("не разобран"), "{text}");
    assert!(!text.contains("panicked"), "{text}");
    assert!(!stderr(&output).contains("panicked"), "{}", stderr(&output));
}

#[test]
fn a_spec_mismatch_is_inconclusive() {
    let out = TempDir::new("spec-out");
    let output = gate("candidate-spec-mismatch.json", Some(&out.path));
    assert_eq!(code(&output), 3, "{}", stdout(&output));
    let report = report(&out.path);
    assert_eq!(report["verdict"], "INCONCLUSIVE");
    assert!(problem_codes(&report).contains(&"candidate.spec_mismatch"));
    assert_eq!(
        case(&report, "readme-line-count")["comparison"],
        "incomplete",
        "a different specification is not compared"
    );
}

#[test]
fn results_from_another_suite_are_inconclusive() {
    let out = TempDir::new("suite-out");
    let output = gate("candidate-wrong-suite.json", Some(&out.path));
    assert_eq!(code(&output), 3, "{}", stdout(&output));
    let report = report(&out.path);
    assert!(problem_codes(&report).contains(&"candidate.suite_mismatch"));
}

#[test]
fn an_unexpected_case_is_inconclusive() {
    let out = TempDir::new("extra-out");
    let output = gate("candidate-extra-case.json", Some(&out.path));
    assert_eq!(code(&output), 3, "{}", stdout(&output));
    let report = report(&out.path);
    assert!(problem_codes(&report).contains(&"candidate.case_unexpected"));
}

#[test]
fn missing_evidence_is_not_a_pass() {
    let out = TempDir::new("evidence-out");
    let output = gate("candidate-missing-evidence.json", Some(&out.path));
    assert_eq!(code(&output), 1, "{}", stdout(&output));
    let text = stdout(&output);
    assert!(text.contains("evidence"), "{text}");
    let report = report(&out.path);
    let readme = case(&report, "readme-line-count");
    assert_eq!(readme["candidate"]["effective"], "error");
    assert!(
        readme["candidate"]["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue.as_str().is_some_and(|text| text.contains("evidence"))),
        "{readme}"
    );
}

#[test]
fn the_report_is_repeatable() {
    let first = TempDir::new("repeat-a");
    let second = TempDir::new("repeat-b");

    let one = gate("candidate-reference.json", Some(&first.path));
    let two = gate("candidate-reference.json", Some(&second.path));
    assert_eq!(code(&one), 0);
    assert_eq!(code(&two), 0);
    assert_eq!(stdout(&one), stdout(&two));

    let json_one = std::fs::read(first.path.join("report.json")).expect("first report");
    let json_two = std::fs::read(second.path.join("report.json")).expect("second report");
    assert_eq!(
        json_one, json_two,
        "the same inputs must give the same JSON"
    );
    let md_one = std::fs::read(first.path.join("REPORT.md")).expect("first markdown");
    let md_two = std::fs::read(second.path.join("REPORT.md")).expect("second markdown");
    assert_eq!(md_one, md_two);
}

#[test]
fn eval_gate_writes_nothing_without_out() {
    let fixtures_before = snapshot(&fixture(""));
    let workdir = TempDir::new("read-only");

    let output = command_for("candidate-reference.json", None)
        .current_dir(&workdir.path)
        .output()
        .expect("eval-gate runs");
    assert_eq!(code(&output), 0, "{}", stdout(&output));

    assert_eq!(
        fixtures_before,
        snapshot(&fixture("")),
        "eval-gate must not touch the fixtures"
    );
    assert!(
        snapshot(&workdir.path).is_empty(),
        "eval-gate must not write into the working directory"
    );
}

#[test]
fn with_out_only_the_two_reports_are_written() {
    let out = TempDir::new("artifacts");
    let output = gate("candidate-reference.json", Some(&out.path));
    assert_eq!(code(&output), 0);

    let mut names: Vec<String> = std::fs::read_dir(&out.path)
        .expect("out dir")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["REPORT.md", "report.json"]);

    let markdown = std::fs::read_to_string(out.path.join("REPORT.md")).expect("REPORT.md");
    assert!(markdown.starts_with("# harness eval-gate"), "{markdown}");
    assert!(markdown.contains("Итог: PASS"), "{markdown}");
    assert!(
        stderr(&output).contains("отчёт записан"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn the_json_shape_is_stable_on_inconclusive() {
    let out = TempDir::new("shape-out");
    let output = gate("candidate-invalid.json", Some(&out.path));
    assert_eq!(code(&output), 3);

    let report = report(&out.path);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["command"], "harness eval-gate");
    assert_eq!(report["verdict"], "INCONCLUSIVE");
    assert_eq!(report["exit_code"], 3);
    assert!(report["inputs"].is_object(), "{report}");
    assert!(
        report["problems"]
            .as_array()
            .is_some_and(|list| !list.is_empty()),
        "{report}"
    );
    assert!(report["counts"].is_object(), "{report}");
    assert!(report["sufficiency"].is_object(), "{report}");
    assert!(report["cases"].is_array(), "{report}");
}

#[test]
fn an_invalid_suite_is_inconclusive() {
    let broken = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("eval-gate")
        .arg("--suite")
        .arg(fixture("candidate-invalid.json"))
        .arg("--baseline")
        .arg(fixture("baseline.json"))
        .arg("--candidate")
        .arg(fixture("candidate-reference.json"))
        .output()
        .expect("harness runs");
    assert_eq!(code(&broken), 3);
    assert!(stdout(&broken).contains("suite"), "{}", stdout(&broken));

    let dir = TempDir::new("empty-suite");
    let suite = dir.path.join("suite.json");
    std::fs::write(
        &suite,
        r#"{"schema_version": 1, "id": "empty", "version": "1.0.0", "cases": []}"#,
    )
    .expect("suite file");
    let empty = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("eval-gate")
        .arg("--suite")
        .arg(&suite)
        .arg("--baseline")
        .arg(fixture("baseline.json"))
        .arg("--candidate")
        .arg(fixture("candidate-reference.json"))
        .output()
        .expect("harness runs");
    assert_eq!(code(&empty), 3);
    assert!(
        stdout(&empty).contains("ни одного кейса"),
        "{}",
        stdout(&empty)
    );
}

#[test]
fn usage_errors_exit_2() {
    let missing = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("eval-gate")
        .arg("--suite")
        .arg(fixture("suite.json"))
        .output()
        .expect("harness runs");
    assert_eq!(code(&missing), 2);
    assert!(
        stderr(&missing).contains("eval-gate needs"),
        "{}",
        stderr(&missing)
    );

    let with_root = command_for("candidate-reference.json", None)
        .arg("--root")
        .arg(".")
        .output()
        .expect("harness runs");
    assert_eq!(code(&with_root), 2);
    assert!(
        stderr(&with_root).contains("command of its own"),
        "{}",
        stderr(&with_root)
    );

    let orphan = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--suite")
        .arg(fixture("suite.json"))
        .output()
        .expect("harness runs");
    assert_eq!(code(&orphan), 2);
    assert!(
        stderr(&orphan).contains("belong to `harness eval-gate`"),
        "{}",
        stderr(&orphan)
    );

    let with_json = command_for("candidate-reference.json", None)
        .arg("--json")
        .output()
        .expect("harness runs");
    assert_eq!(code(&with_json), 2);
    assert!(
        stderr(&with_json).contains("--json"),
        "{}",
        stderr(&with_json)
    );
}

#[test]
fn an_unwritable_out_is_a_usage_error() {
    let dir = TempDir::new("unwritable");
    let blocker = dir.path.join("not-a-directory");
    std::fs::write(&blocker, "file, not a directory").expect("blocker file");

    let output = gate("candidate-reference.json", Some(&blocker));
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(
        stderr(&output).contains("не записан"),
        "{}",
        stderr(&output)
    );
}
