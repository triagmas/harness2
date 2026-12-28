//! The command-line half of the EVAL Gate contract: a request that cannot be checked must be
//! refused before the project is opened and before a model is asked.
//!
//! These are the failures a person actually types: `--apply` without a suite, a missing suite file,
//! a suite that does not parse, and a suite larger than the explicit case budget. Each has to end
//! with exit 2 and a message naming the flag; exit 1 would mean the iteration started, and a model
//! call would already have been made.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("harness-cli-gate-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch root");
    std::fs::write(root.join("TASK.md"), "сократи ответ до одной строки\n").expect("task");
    root
}

fn harness(root: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_MODEL")
        .env_remove("HARNESS_API_KEY")
        .output()
        .expect("run harness");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn suite_file(root: &Path, name: &str, text: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::write(&path, text).expect("suite file");
    path
}

fn one_case_suite(cases: usize) -> String {
    let mut cases_json = Vec::new();
    for index in 0..cases {
        cases_json.push(format!(
            r#"{{
  "id": "case-{index}",
  "required": true,
  "goal": "ответь на задачу",
  "expectations": [
    {{ "id": "answer", "description": "ответ не пуст", "kind": "non_empty", "value": "" }}
  ]
}}"#
        ));
    }
    format!(
        r#"{{
  "schema_version": 1,
  "id": "cli-suite",
  "version": "1.0.0",
  "cases": [{}]
}}"#,
        cases_json.join(",")
    )
}

#[test]
fn apply_without_a_suite_is_refused_before_anything_runs() {
    let root = scratch("no-suite");
    let (code, _, stderr) = harness(&root, &["improve", "--task-file", "TASK.md", "--apply"]);
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("--eval-suite"), "{stderr}");
}

#[test]
fn a_missing_suite_is_refused_before_anything_runs() {
    let root = scratch("missing-suite");
    let (code, _, stderr) = harness(
        &root,
        &[
            "improve",
            "--task-file",
            "TASK.md",
            "--apply",
            "--eval-suite",
            "absent.json",
        ],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("absent.json"), "{stderr}");
}

#[test]
fn an_invalid_suite_is_refused_before_anything_runs() {
    let root = scratch("invalid-suite");
    let path = suite_file(&root, "broken.json", "{ not json");
    let (code, _, stderr) = harness(
        &root,
        &[
            "improve",
            "--task-file",
            "TASK.md",
            "--apply",
            "--eval-suite",
            path.to_str().expect("utf8"),
        ],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("не разобран по схеме"), "{stderr}");
}

#[test]
fn a_suite_above_the_case_budget_is_refused_before_anything_runs() {
    let root = scratch("too-many");
    let path = suite_file(&root, "many.json", &one_case_suite(9));
    let (code, _, stderr) = harness(
        &root,
        &[
            "improve",
            "--task-file",
            "TASK.md",
            "--apply",
            "--eval-suite",
            path.to_str().expect("utf8"),
            "--max-eval-cases",
            "8",
        ],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("--max-eval-cases"), "{stderr}");
}

#[test]
fn a_zero_case_budget_is_refused() {
    let root = scratch("zero-budget");
    let path = suite_file(&root, "one.json", &one_case_suite(1));
    let (code, _, stderr) = harness(
        &root,
        &[
            "improve",
            "--task-file",
            "TASK.md",
            "--apply",
            "--eval-suite",
            path.to_str().expect("utf8"),
            "--max-eval-cases",
            "0",
        ],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("--max-eval-cases"), "{stderr}");
}

#[test]
fn the_gate_flags_do_not_attach_to_other_commands() {
    let root = scratch("other-command");
    let path = suite_file(&root, "one.json", &one_case_suite(1));
    let (code, _, stderr) = harness(
        &root,
        &[
            "run",
            "--message",
            "привет",
            "--eval-suite",
            path.to_str().expect("utf8"),
        ],
    );
    assert_eq!(code, 2, "stderr: {stderr}");
    assert!(stderr.contains("harness improve"), "{stderr}");
}
