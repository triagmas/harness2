//! The `harness doctor` contract: a report without a model, without writes, without secrets.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Every variable the provider reads; a test that does not set one must not inherit the host's.
const PROVIDER_VARS: [&str; 6] = [
    "HARNESS_BASE_URL",
    "HARNESS_MODEL",
    "HARNESS_API_KEY",
    "HARNESS_SESSION_HEADER",
    "HARNESS_HTTP_TIMEOUT",
    "HARNESS_MAX_TOKENS",
];

const MANIFEST: &str = "name: test\n\
     always_on:\n\
     \x20 - systemprompt.md\n\
     always_on_max: 8000\n\
     skills_dir: skills\n\
     sub_agents_dir: sub_agents\n\
     scripts_dir: scripts\n\
     project_instructions: AGENTS.md\n";

const OVER_BUDGET_MANIFEST: &str = "name: test\n\
     always_on:\n\
     \x20 - systemprompt.md\n\
     always_on_max: 10\n\
     skills_dir: skills\n\
     sub_agents_dir: sub_agents\n\
     scripts_dir: scripts\n\
     project_instructions: AGENTS.md\n";

/// A throwaway repository root with a valid `.harness/` tree inside it.
struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("harness2-doctor-{}-{n}", std::process::id()));
        std::fs::create_dir_all(root.join(".harness")).expect("temp repo");
        let repo = Repo { root };
        repo.write(".harness/harness.yaml", MANIFEST);
        repo.write(".harness/systemprompt.md", "Persona.\n");
        repo.write("AGENTS.md", "Project rules.\n");
        repo
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    fn remove(&self, rel: &str) {
        std::fs::remove_file(self.root.join(rel)).expect("remove");
    }

    /// Run `harness doctor --root <repo>` with a controlled environment.
    fn doctor(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
        command
            .arg("doctor")
            .arg("--root")
            .arg(&self.root)
            .args(args);
        for name in PROVIDER_VARS {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().expect("doctor runs")
    }

    /// The same, but parse stdout as JSON: the structure is part of the contract.
    fn json(&self, args: &[&str], env: &[(&str, &str)]) -> (Value, i32) {
        let output = self.doctor(args, env);
        let text = String::from_utf8(output.stdout).expect("utf8 stdout");
        let value = serde_json::from_str(&text)
            .unwrap_or_else(|err| panic!("doctor --json is not JSON: {err}\n{text}"));
        (value, output.status.code().unwrap_or(-1))
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Every file under `root`, by relative path, with its bytes: the checkout as a value.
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

/// One named check from a `--json` report.
fn check<'a>(report: &'a Value, code: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|check| check["code"] == code)
        .unwrap_or_else(|| panic!("no check {code} in {report}"))
}

fn text(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

#[test]
fn a_valid_checkout_passes_with_a_configured_provider() {
    let repo = Repo::new();
    let env = [
        ("HARNESS_BASE_URL", "https://api.example.com/v1"),
        ("HARNESS_MODEL", "test-model"),
        ("HARNESS_API_KEY", "not-a-real-key"),
    ];

    let output = repo.doctor(&[], &env);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = text(&output);
    // A host without `git` or `sh` is a warning by design; a valid checkout has no FAIL.
    assert!(!report.contains("FAIL  ["), "{report}");

    let (json, code) = repo.json(&["--json"], &env);
    assert_eq!(code, 0);
    assert_eq!(json["summary"]["fail"], 0, "{json}");
    assert_eq!(check(&json, "provider.api_key")["status"], "PASS");
}

#[test]
fn a_missing_key_is_a_warning_and_the_value_is_never_printed() {
    let repo = Repo::new();
    let base = [
        ("HARNESS_BASE_URL", "https://api.example.com/v1"),
        ("HARNESS_MODEL", "test-model"),
    ];

    // Absent in a clean checkout: a warning, not a failure, and no request is attempted.
    let output = repo.doctor(&[], &base);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    let report = text(&output);
    assert!(report.contains("WARN"), "{report}");
    assert!(report.contains("HARNESS_API_KEY"), "{report}");

    // Present: the check passes, and the value still never reaches stdout or stderr.
    let secret = "sk-doctor-must-not-print-this-0123456789";
    let env = [base[0], base[1], ("HARNESS_API_KEY", secret)];
    let output = repo.doctor(&["--json"], &env);
    assert_eq!(output.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
    let json: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(check(&json, "provider.api_key")["status"], "PASS");

    // A `.harness.env` file is not read either, so its contents cannot leak through the report.
    repo.write(".harness.env", &format!("HARNESS_API_KEY=\"{secret}\"\n"));
    let output = repo.doctor(&[], &base);
    assert!(
        !text(&output).contains(secret),
        "the key leaked: {}",
        text(&output)
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains(secret));
}

#[test]
fn a_broken_manifest_is_a_failure_not_a_panic() {
    let repo = Repo::new();
    repo.write(".harness/harness.yaml", "name: [unclosed\n");

    let (json, code) = repo.json(&["--json"], &[]);
    assert_eq!(code, 1);
    assert_eq!(json["overall"], "FAIL");
    assert_eq!(check(&json, "manifest")["status"], "FAIL");
    let message = check(&json, "manifest")["message"]
        .as_str()
        .expect("message");
    assert!(message.contains("harness.yaml"), "{message}");

    let output = repo.doctor(&[], &[]);
    assert_eq!(output.status.code(), Some(1));
    let report = text(&output);
    assert!(report.contains("FAIL"), "{report}");
    assert!(!report.contains("panicked"), "{report}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("panicked"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn every_validation_problem_is_reported_at_once() {
    let repo = Repo::new();
    // Three independent problems: an always-on file that is not there, a skill without a
    // description, and an assembled document over its budget.
    repo.write(".harness/harness.yaml", OVER_BUDGET_MANIFEST);
    repo.remove(".harness/systemprompt.md");
    repo.write(
        ".harness/skills/broken/SKILL.md",
        "---\nname: broken\n---\n\nBody.\n",
    );

    let (json, code) = repo.json(&["--json"], &[]);
    assert_eq!(code, 1);
    assert_eq!(json["overall"], "FAIL");
    let failed: Vec<&str> = json["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .filter(|check| check["status"] == "FAIL")
        .filter_map(|check| check["message"].as_str())
        .collect();
    assert!(
        failed
            .iter()
            .any(|message| message.contains("systemprompt.md") && message.contains("always_on")),
        "{failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|message| message.contains("skills/broken/SKILL.md")
                && message.contains("description")),
        "{failed:?}"
    );
    assert!(
        failed.iter().any(|message| message.contains("budget")),
        "{failed:?}"
    );
}

#[test]
fn a_missing_root_is_reported_not_a_panic() {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "harness2-doctor-missing-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);

    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("doctor")
        .arg("--root")
        .arg(&root)
        .output()
        .expect("doctor runs");
    assert_eq!(output.status.code(), Some(1));
    let report = text(&output);
    assert!(report.contains("FAIL"), "{report}");
    assert!(report.contains("root"), "{report}");
    assert!(!report.contains("panicked"), "{report}");
}

#[test]
fn doctor_writes_nothing() {
    let repo = Repo::new();
    let before = snapshot(&repo.root);

    let output = repo.doctor(&["--json"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));

    assert_eq!(
        before,
        snapshot(&repo.root),
        "doctor must not touch the checkout"
    );
    assert!(
        !repo.root.join("runs").exists(),
        "doctor must not create runs/"
    );
    assert!(
        !repo.root.join(".harness/undo").exists(),
        "doctor must not create .harness/undo/"
    );
}

#[test]
fn the_json_shape_is_stable_on_failure() {
    let repo = Repo::new();
    repo.write(".harness/harness.yaml", "name: [unclosed\n");

    let (json, code) = repo.json(&["--json"], &[]);
    assert_eq!(code, 1);
    assert!(json.is_object(), "{json}");
    assert!(json["root"].is_string(), "{json}");
    assert!(json["overall"].is_string(), "{json}");
    assert!(json["checks"].is_array(), "{json}");
    assert!(json["summary"].is_object(), "{json}");
    for check in json["checks"].as_array().expect("checks") {
        assert!(check["code"].is_string(), "{check}");
        assert!(
            ["PASS", "WARN", "FAIL"].contains(&check["status"].as_str().expect("status")),
            "{check}"
        );
        assert!(check["message"].is_string(), "{check}");
    }
}

#[test]
fn json_belongs_to_doctor() {
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--json")
        .output()
        .expect("harness runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--json"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn doctor_does_not_mix_with_other_commands() {
    let repo = Repo::new();
    let output = repo.doctor(&["run", "--message", "hello"], &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("doctor"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_harness_shipped_in_this_repository_passes_doctor() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command.arg("doctor").arg("--root").arg(root);
    for name in PROVIDER_VARS {
        command.env_remove(name);
    }
    let output = command.output().expect("doctor runs");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}\n{}",
        text(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text(&output).contains("FAIL  ["), "{}", text(&output));
}
