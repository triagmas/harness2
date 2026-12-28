//! M9-A acceptance tests: the offline experiment cycle and its refusal paths.
//!
//! Each test builds a disposable project under the system temp directory. The binary is the one
//! Cargo built, so the tests exercise the CLI, the plan parser, the probe and the verifier exactly
//! as a person would. Nothing here needs a provider or the network: the runs use the stub producer
//! and the probe only touches files inside its own disposable roots.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

struct Lab {
    root: PathBuf,
}

impl Lab {
    fn new(tag: &str) -> Lab {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness2-m9a-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create lab");
        let lab = Lab {
            root: std::fs::canonicalize(&root).expect("canonical lab"),
        };
        lab.write("AGENTS.md", "# instructions\n");
        lab.write("LongTermMEMORY.md", "# memory\n");
        lab.write("library/harness/notes.md", "# library\n");
        lab.write(
            ".harness/harness.yaml",
            "name: m9a-lab\n\
             always_on:\n  - systemprompt.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n  - \"*.md\"\n",
        );
        lab.write(".harness/systemprompt.md", "M9-A baseline marker\n");
        lab.write(
            ".harness/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: demo skill for M9-A tests\n---\nbody\n",
        );
        lab.write(
            ".harness/tool_descriptions/tool_guidance.md",
            "tool guidance\n",
        );
        lab.write(".harness/sub_agents/reviewer/AGENT.md", "reviewer\n");
        lab.write(".harness/permissions.yaml", "deny: []\nallow: []\n");
        lab.write("plans/fixture/input.txt", "fixture input\n");
        lab.write("plans/suite.json", &suite_json());
        lab.write("plans/plan.json", &plan_json(&[]).to_string());
        lab
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, body).expect("write");
    }

    fn read(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.root.join(rel)).expect("read")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
        command.current_dir(&self.root);
        command
    }

    fn run_plan(&self) -> Output {
        self.command()
            .args(["experiment", "--plan", "plans/plan.json"])
            .output()
            .expect("run experiment")
    }

    fn verify(&self, run: &str) -> Output {
        self.command()
            .args(["experiment", "verify", "--run", run])
            .output()
            .expect("verify experiment")
    }

    fn manifest(&self, run: &str) -> Value {
        let path = format!("runs/{run}/experiment/experiment.json");
        let bytes = self.read(&path);
        serde_json::from_slice(&bytes).expect("manifest json")
    }

    fn experiment_dir(&self, run: &str) -> PathBuf {
        self.root.join(format!("runs/{run}/experiment"))
    }

    /// Every file under the project except `runs/`: the trusted baseline the run must not touch.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        snapshot_into(&self.root, "", &mut files);
        files
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn snapshot_into(root: &Path, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("read dir entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if rel == "runs" || rel.starts_with("runs/") {
            continue;
        }
        let path = root.join(&name);
        let meta = std::fs::symlink_metadata(&path).expect("metadata");
        if meta.is_dir() {
            snapshot_into(&path, &rel, files);
        } else if meta.is_file() {
            files.insert(rel, std::fs::read(&path).expect("read snapshot file"));
        }
    }
}

fn plan_json(steps: &[Value]) -> Value {
    let probe_steps = if steps.is_empty() {
        vec![
            json!({"op": "copy_harness", "from": "systemprompt.md", "to": "prompt.txt"}),
            json!({"op": "read", "path": "prompt.txt", "id": "prompt"}),
            json!({"op": "write", "path": "out/note.txt", "content": "probe note\n"}),
            json!({"op": "sha256", "path": "out/note.txt", "id": "note"}),
        ]
    } else {
        steps.to_vec()
    };
    json!({
        "schema_version": 1,
        "id": "m9a-offline",
        "task": "Offline M9-A: compose two proposals and probe them in a disposable copy.",
        "fixture": "fixture",
        "suite": "suite.json",
        "proposals": [
            {
                "zone": "invariant",
                "path": "systemprompt.md",
                "content": "M9-A baseline marker\ncandidate invariant line\n"
            },
            {
                "zone": "domain",
                "path": "extra.md",
                "content": "domain proposal note\n"
            }
        ],
        "probe": { "steps": probe_steps },
        "budgets": {
            "wall_secs": 60,
            "files": 256,
            "requests": 64,
            "disk_bytes": 16777216,
            "spend_cents": 0
        }
    })
}

fn suite_json() -> String {
    json!({
        "schema_version": 1,
        "id": "m9a-suite",
        "version": "1.0.0",
        "title": "M9-A offline probe",
        "description": "One case that both trees satisfy: the probe must observe the fixture.",
        "rules": {
            "max_regressions": 0,
            "required_must_pass": true,
            "min_candidate_pass_ratio": 1.0
        },
        "cases": [{
            "id": "prompt-keeps-marker",
            "required": true,
            "goal": "The probe reads the tree's system prompt; both sides keep the marker.",
            "expectations": [{
                "id": "prompt",
                "description": "The copied system prompt contains the baseline marker.",
                "kind": "contains",
                "value": "baseline marker"
            }, {
                "id": "note",
                "description": "The probe wrote a note and can hash it.",
                "kind": "non_empty"
            }]
        }]
    })
    .to_string()
}

fn run_id(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("experiment: ") {
            return rest.trim().to_string();
        }
    }
    panic!(
        "no experiment id in stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "experiment failed with {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn offline_cycle_is_verified_and_deterministic() {
    let lab = Lab::new("cycle");
    let before = lab.snapshot();

    let first = lab.run_plan();
    assert_success(&first);
    let first_id = run_id(&first);
    let first_manifest = lab.manifest(&first_id);
    assert_eq!(first_manifest["status"], "verified");
    assert_eq!(first_manifest["verdict"]["gate"], "PASS");
    assert_eq!(first_manifest["producer"]["mode"], "stub");
    assert_eq!(first_manifest["producer"]["requests"], 0);
    assert_eq!(first_manifest["budget"]["used"]["spend_cents"], 0);
    assert_eq!(first_manifest["taint"], json!(["unverified"]));
    assert!(first_manifest["parent_candidate_id"].is_null());
    assert_eq!(first_manifest["schema_version"], 1);

    // Every artifact the manifest names exists, and the manifest itself is not among them.
    let evidence = first_manifest["evidence"]
        .as_array()
        .expect("evidence list");
    let experiment = lab.experiment_dir(&first_id);
    assert!(!evidence.is_empty());
    for entry in evidence {
        let rel = entry["path"].as_str().expect("evidence path");
        assert_ne!(rel, "experiment.json");
        assert!(
            experiment.join(rel).is_file(),
            "manifest names missing evidence {rel}"
        );
        assert_eq!(entry["runner"], "harness experiment");
    }

    // A rerun over the same base and fixture yields the same ids: the timestamp is not an input.
    let second = lab.run_plan();
    assert_success(&second);
    let second_id = run_id(&second);
    assert_ne!(first_id, second_id);
    let second_manifest = lab.manifest(&second_id);
    assert_eq!(
        first_manifest["baseline_id"],
        second_manifest["baseline_id"]
    );
    assert_eq!(
        first_manifest["candidate_id"],
        second_manifest["candidate_id"]
    );

    let verify = lab.verify(&first_id);
    assert_success(&verify);
    assert!(String::from_utf8_lossy(&verify.stdout).contains("intact: yes"));

    // A1: the trusted trees and every user file stay byte-identical across the whole cycle.
    assert_eq!(before, lab.snapshot());
}

#[test]
fn traversal_absolute_paths_and_fixture_links_are_refused_before_side_effects() {
    let lab = Lab::new("paths");
    let outside = lab.path().parent().unwrap().join(format!(
        "harness2-m9a-outside-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&outside).expect("outside dir");
    for (name, steps) in [
        (
            "parent traversal",
            vec![json!({"op": "write", "path": "../escape.txt", "content": "x"})],
        ),
        (
            "absolute path",
            vec![json!({"op": "write", "path": "/tmp/m9a-escape.txt", "content": "x"})],
        ),
        (
            "windows drive",
            vec![json!({"op": "read", "path": "C:/Windows/win.ini", "id": "x"})],
        ),
    ] {
        lab.write("plans/plan.json", &plan_json(&steps).to_string());
        let before = lab.snapshot();
        let output = lab.run_plan();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name} must be a wrong invocation: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !lab.path().join("runs").exists(),
            "{name} must be refused before anything is created"
        );
        assert!(!outside.join("escape.txt").exists());
        assert_eq!(before, lab.snapshot(), "{name} touched the project");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        std::fs::write(outside.join("target.txt"), b"outside\n").expect("outside file");
        std::fs::create_dir_all(lab.path().join("plans/fixture")).expect("fixture dir");
        symlink(&outside, lab.path().join("plans/fixture/escape")).expect("symlink");
        lab.write("plans/plan.json", &plan_json(&[]).to_string());
        let output = lab.run_plan();
        assert_eq!(
            output.status.code(),
            Some(2),
            "a fixture symlink must be refused: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!lab.path().join("runs").exists());
        assert_eq!(
            std::fs::read(outside.join("target.txt")).unwrap(),
            b"outside\n"
        );
        std::fs::remove_file(lab.path().join("plans/fixture/escape")).expect("remove symlink");
    }
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(windows)]
#[test]
fn windows_reparse_points_and_reserved_names_are_refused() {
    let lab = Lab::new("windows-paths");
    let outside = lab.path().parent().unwrap().join(format!(
        "harness2-m9a-win-outside-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(outside.join("target.txt"), b"outside\n").expect("outside file");

    // A junction is a directory to `file_type`; only canonicalization sees it. The fixture loader
    // has to refuse it before the probe can follow it out of the project.
    let link = lab.path().join("plans/fixture/junction");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .status()
        .expect("cmd mklink");
    assert!(status.success(), "could not create a junction for the test");
    lab.write("plans/plan.json", &plan_json(&[]).to_string());
    let output = lab.run_plan();
    assert_eq!(
        output.status.code(),
        Some(2),
        "a fixture junction must be refused: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!lab.path().join("runs").exists());
    assert_eq!(
        std::fs::read(outside.join("target.txt")).unwrap(),
        b"outside\n"
    );
    let _ = std::fs::remove_dir(&link);
    let _ = std::fs::remove_dir_all(&outside);

    for (name, path) in [
        ("reserved device", "CON"),
        ("reserved device with extension", "COM1.txt"),
        ("trailing dot", "note."),
        ("trailing space", "note "),
    ] {
        let steps = vec![json!({"op": "write", "path": path, "content": "x"})];
        lab.write("plans/plan.json", &plan_json(&steps).to_string());
        let output = lab.run_plan();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name} must be refused: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!lab.path().join("runs").exists(), "{name} created a run");
    }
}

#[test]
fn tampered_evidence_is_refused() {
    for (name, tamper) in [
        (
            "changed tree file",
            "trees/candidate/files/extra.md".to_string(),
        ),
        ("deleted gate report", "gate/report.json".to_string()),
        ("changed plan", "plan.json".to_string()),
        ("changed suite copy", "gate/suite.json".to_string()),
    ] {
        let lab = Lab::new("tamper");
        let output = lab.run_plan();
        assert_success(&output);
        let run = run_id(&output);
        let experiment = lab.experiment_dir(&run);

        let path = experiment.join(&tamper);
        assert!(path.exists(), "{name}: {tamper} should exist");
        if name.starts_with("deleted") {
            std::fs::remove_file(&path).expect("delete evidence");
        } else {
            let mut bytes = std::fs::read(&path).expect("read evidence");
            bytes.push(b' ');
            std::fs::write(&path, bytes).expect("tamper evidence");
        }

        let verify = lab.verify(&run);
        assert_eq!(
            verify.status.code(),
            Some(1),
            "{name}: the verifier must refuse tampered evidence\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&verify.stdout),
            String::from_utf8_lossy(&verify.stderr)
        );
        let stdout = String::from_utf8_lossy(&verify.stdout);
        assert!(stdout.contains("intact: no"), "{name}: {stdout}");
        assert!(stdout.contains("problem:"), "{name}: {stdout}");
    }
}

#[test]
fn exhausted_budgets_stop_before_any_probe() {
    for (name, budgets, needles) in [
        (
            "requests",
            json!({"wall_secs": 60, "files": 256, "requests": 1, "disk_bytes": 16777216, "spend_cents": 0}),
            "request",
        ),
        (
            "files",
            json!({"wall_secs": 60, "files": 4, "requests": 64, "disk_bytes": 16777216, "spend_cents": 0}),
            "file",
        ),
        (
            "disk",
            json!({"wall_secs": 60, "files": 256, "requests": 64, "disk_bytes": 1024, "spend_cents": 0}),
            "byte",
        ),
    ] {
        let lab = Lab::new("budget");
        let mut plan = plan_json(&[]);
        plan["budgets"] = budgets;
        lab.write("plans/plan.json", &plan.to_string());
        let before = lab.snapshot();

        let output = lab.run_plan();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{name} budget must block: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = run_id(&output);
        let manifest = lab.manifest(&run);
        assert_eq!(manifest["status"], "blocked", "{name}");
        let notes = manifest["notes"].as_str().expect("notes");
        assert!(notes.starts_with("blocked: "), "{name}: {notes}");
        assert!(
            notes.to_ascii_lowercase().contains(needles),
            "{name}: {notes}"
        );
        assert_eq!(manifest["verdict"]["gate"], "none");
        assert_eq!(manifest["budget"]["used"]["requests"], 0);
        assert!(
            !lab.experiment_dir(&run).join("probes").exists(),
            "{name}: probes must not start after a preflight block"
        );
        assert_eq!(before, lab.snapshot(), "{name} touched the project");

        // A blocked publication is self-consistent: the verifier reports the status, not damage.
        let verify = lab.verify(&run);
        assert_success(&verify);
        assert!(String::from_utf8_lossy(&verify.stdout).contains("status: blocked"));
    }

    // A live provider is not an M9-A mode: a non-zero spend ceiling is a wrong invocation.
    let lab = Lab::new("spend");
    let mut plan = plan_json(&[]);
    plan["budgets"] = json!({
        "wall_secs": 60,
        "files": 256,
        "requests": 64,
        "disk_bytes": 16777216,
        "spend_cents": 1
    });
    lab.write("plans/plan.json", &plan.to_string());
    let output = lab.run_plan();
    assert_eq!(output.status.code(), Some(2));
    assert!(!lab.path().join("runs").exists());
}

#[test]
fn provider_environment_is_never_used() {
    let lab = Lab::new("offline");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let output = lab
        .command()
        .args(["experiment", "--plan", "plans/plan.json"])
        .env("HARNESS_API_KEY", "m9a-must-not-be-used")
        .env("HARNESS_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("HARNESS_MODEL", "m9a-must-not-be-used")
        .output()
        .expect("run experiment");
    assert_success(&output);
    let run = run_id(&output);
    let manifest = lab.manifest(&run);
    assert_eq!(manifest["status"], "verified");
    assert_eq!(manifest["producer"]["mode"], "stub");
    assert_eq!(manifest["producer"]["requests"], 0);
    assert!(manifest["producer"]["provider"].is_null());
    assert!(String::from_utf8_lossy(&output.stdout).contains("external model requests: 0"));

    listener.set_nonblocking(true).expect("nonblocking");
    let mut connections = 0;
    while let Ok((_stream, _peer)) = listener.accept() {
        connections += 1;
    }
    assert_eq!(connections, 0, "the experiment opened a network connection");
}

#[test]
fn unfinished_publication_is_not_readable_as_verified() {
    let lab = Lab::new("interrupted");
    std::fs::create_dir_all(lab.path().join("runs/partial/experiment")).expect("partial");
    std::fs::write(lab.path().join("runs/partial/experiment/plan.json"), b"{}")
        .expect("partial plan");

    let verify = lab.verify("partial");
    assert_eq!(verify.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&verify.stderr);
    assert!(
        stderr.contains("experiment.json") || stderr.contains("unfinished"),
        "missing manifest must be named: {stderr}"
    );

    // A staging directory is not a run id: it cannot be read as one, and the hidden name keeps it
    // out of the runs listing until the atomic rename publishes it.
    std::fs::create_dir_all(lab.path().join("runs/.staging/abc/experiment")).expect("staging");
    std::fs::write(
        lab.path()
            .join("runs/.staging/abc/experiment/experiment.json"),
        b"{}",
    )
    .expect("staging manifest");
    let hidden = lab.verify(".staging");
    assert_eq!(hidden.status.code(), Some(2));

    let traversal = lab.verify("../partial");
    assert_eq!(traversal.status.code(), Some(2));
}

#[test]
fn existing_safety_surfaces_stay_unchanged() {
    let lab = Lab::new("regressions");
    let output = lab.run_plan();
    assert_success(&output);
    let run = run_id(&output);

    // An experiment is not a proposal bundle: `proposal show` must not accept it.
    let show = lab
        .command()
        .args(["proposal", "show", "--run", &run])
        .output()
        .expect("proposal show");
    assert_eq!(show.status.code(), Some(1));

    // The old gate: `improve --apply` still needs a suite before it touches a tree.
    lab.write("plans/task.md", "task\n");
    let apply = lab
        .command()
        .args([
            "improve",
            "--apply",
            "--task-file",
            "plans/task.md",
            "--message",
            "t",
        ])
        .output()
        .expect("improve apply");
    assert_eq!(apply.status.code(), Some(2));
}

#[test]
fn usage_errors_are_explicit() {
    let lab = Lab::new("usage");
    let cases: &[&[&str]] = &[
        &["experiment"],
        &["experiment", "verify"],
        &["verify", "--run", "x"],
        &["--plan", "plans/plan.json"],
        &["experiment", "--plan", "plans/plan.json", "--message", "x"],
        &[
            "experiment",
            "verify",
            "--run",
            "x",
            "--plan",
            "plans/plan.json",
        ],
    ];
    for args in cases {
        let output = lab.command().args(*args).output().expect("run");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} must be a wrong invocation: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!lab.path().join("runs").exists());
    }
}

/// Names of the entries directly under `dir`, sorted; used to prove an outside sentinel stayed empty.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read sentinel dir")
        .map(|entry| {
            entry
                .expect("sentinel entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

fn outside_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "harness2-m9a-{tag}-outside-{}-{nanos}",
        std::process::id()
    ))
}

#[cfg(unix)]
#[test]
fn staging_symlink_cannot_redirect_writes_outside_the_project() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("staging-link");
    let outside = outside_dir("staging-link");
    std::fs::create_dir_all(&outside).expect("outside sentinel");
    std::fs::write(outside.join("sentinel.txt"), b"outside sentinel\n").expect("sentinel");
    std::fs::create_dir_all(lab.path().join("runs")).expect("runs dir");
    symlink(&outside, lab.path().join("runs/.staging")).expect("staging symlink");
    lab.write("plans/plan.json", &plan_json(&[]).to_string());
    let project_before = lab.snapshot();
    let outside_before = entries(&outside);

    let output = lab.run_plan();
    assert_eq!(
        output.status.code(),
        Some(1),
        "a symlinked runs/.staging must fail closed: stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(stderr.contains("staging"), "{stderr}");
    assert_eq!(
        entries(&outside),
        outside_before,
        "outside sentinel changed"
    );
    assert_eq!(
        std::fs::read(outside.join("sentinel.txt")).unwrap(),
        b"outside sentinel\n"
    );
    assert_eq!(project_before, lab.snapshot(), "project files changed");
    assert_eq!(
        entries(&lab.path().join("runs")),
        vec![".staging".to_string()],
        "the refused run must not publish anything"
    );
    assert!(
        std::fs::symlink_metadata(lab.path().join("runs/.staging"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the test link itself must remain untouched"
    );
    let _ = std::fs::remove_file(lab.path().join("runs/.staging"));
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(windows)]
#[test]
fn windows_staging_junction_cannot_redirect_writes_outside_the_project() {
    let lab = Lab::new("staging-junction");
    let outside = outside_dir("staging-junction");
    std::fs::create_dir_all(&outside).expect("outside sentinel");
    std::fs::write(outside.join("sentinel.txt"), b"outside sentinel\n").expect("sentinel");
    std::fs::create_dir_all(lab.path().join("runs")).expect("runs dir");
    let link = lab.path().join("runs/.staging");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .status()
        .expect("cmd mklink");
    assert!(status.success(), "could not create the staging junction");
    lab.write("plans/plan.json", &plan_json(&[]).to_string());
    let project_before = lab.snapshot();

    let output = lab.run_plan();
    assert_eq!(
        output.status.code(),
        Some(1),
        "a junctioned runs/.staging must fail closed: stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    assert!(
        stderr.contains("staging") || stderr.contains("reparse"),
        "{stderr}"
    );
    assert_eq!(
        entries(&outside),
        vec!["sentinel.txt".to_string()],
        "outside sentinel changed"
    );
    assert_eq!(
        std::fs::read(outside.join("sentinel.txt")).unwrap(),
        b"outside sentinel\n"
    );
    assert_eq!(project_before, lab.snapshot(), "project files changed");
    let _ = std::fs::remove_dir(&link);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn foreign_staging_entries_are_never_overwritten() {
    let lab = Lab::new("foreign-staging");
    std::fs::create_dir_all(lab.path().join("runs/.staging")).expect("staging dir");
    std::fs::write(lab.path().join("runs/.staging/foreign.txt"), b"keep me\n").expect("foreign");
    let output = lab.run_plan();
    assert_success(&output);
    assert_eq!(
        std::fs::read(lab.path().join("runs/.staging/foreign.txt")).unwrap(),
        b"keep me\n"
    );
}

#[test]
fn oversized_plan_is_refused_before_parsing() {
    let lab = Lab::new("plan-size");
    let mut plan = plan_json(&[]);
    plan["task"] = Value::String("x".repeat(300 * 1024));
    lab.write("plans/plan.json", &plan.to_string());
    let before = lab.snapshot();

    let output = lab.run_plan();
    assert_eq!(
        output.status.code(),
        Some(2),
        "an oversized plan is a wrong invocation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("262144"), "{stderr}");
    assert!(!lab.path().join("runs").exists());
    assert_eq!(before, lab.snapshot());
}

#[test]
fn fixture_size_is_bounded_before_reading() {
    for (name, sizes) in [
        ("single", vec![5 * 1024 * 1024usize]),
        (
            "total",
            vec![
                1024 * 1024,
                1024 * 1024,
                1024 * 1024,
                1024 * 1024,
                1024 * 1024,
            ],
        ),
    ] {
        let lab = Lab::new("fixture-size");
        for (index, size) in sizes.into_iter().enumerate() {
            std::fs::write(
                lab.path().join(format!("plans/fixture/big-{index}.bin")),
                vec![b'x'; size],
            )
            .expect("big fixture file");
        }
        let before = lab.snapshot();
        let output = lab.run_plan();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{name}: oversized fixture must be a wrong invocation: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        assert!(
            stderr.contains("refused before reading"),
            "{name}: the limit must be enforced before the read: {stderr}"
        );
        assert!(!lab.path().join("runs").exists(), "{name}: run started");
        assert_eq!(before, lab.snapshot(), "{name}: project files changed");
    }
}

#[cfg(unix)]
#[test]
fn symlinked_plan_file_is_refused() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("plan-link");
    symlink("plan.json", lab.path().join("plans/plan-link.json")).expect("plan symlink");
    let output = lab
        .command()
        .args(["experiment", "--plan", "plans/plan-link.json"])
        .output()
        .expect("run experiment");
    assert_eq!(
        output.status.code(),
        Some(2),
        "a symlinked plan must be a wrong invocation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .to_ascii_lowercase()
            .contains("symlink"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!lab.path().join("runs").exists());
}

#[cfg(windows)]
#[test]
fn windows_staging_directory_symlink_is_refused_when_supported() {
    let lab = Lab::new("staging-dir-link");
    let outside = outside_dir("staging-dir-link");
    std::fs::create_dir_all(&outside).expect("outside sentinel");
    std::fs::create_dir_all(lab.path().join("runs")).expect("runs dir");
    let link = lab.path().join("runs/.staging");
    match std::os::windows::fs::symlink_dir(&outside, &link) {
        Ok(()) => {
            lab.write("plans/plan.json", &plan_json(&[]).to_string());
            let output = lab.run_plan();
            assert_eq!(
                output.status.code(),
                Some(1),
                "a symlinked runs/.staging must fail closed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(entries(&outside).is_empty(), "outside sentinel changed");
            let _ = std::fs::remove_dir(&link);
        }
        Err(err) => {
            // Creating a directory symlink needs SeCreateSymbolicLinkPrivilege on Windows.
            eprintln!("NOT_RUN: could not create a directory symlink for the test: {err}");
        }
    }
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn verify_refuses_a_run_directory_symlink_outside_runs() {
    use std::os::unix::fs::symlink;

    let lab = Lab::new("verify-link");
    let output = lab.run_plan();
    assert_success(&output);
    let run = run_id(&output);
    let outside = outside_dir("verify-link");
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::rename(lab.path().join("runs").join(&run), outside.join(&run)).expect("move run");
    symlink(outside.join(&run), lab.path().join("runs").join(&run)).expect("run symlink");

    let verify = lab.verify(&run);
    assert_eq!(
        verify.status.code(),
        Some(2),
        "a run reached through a symlink must be refused: stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
    assert!(!String::from_utf8_lossy(&verify.stdout).contains("intact: yes"));
    let _ = std::fs::remove_file(lab.path().join("runs").join(&run));
    let _ = std::fs::remove_dir_all(&outside);
}
