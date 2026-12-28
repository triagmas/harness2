//! M9-D acceptance tests: the offline pilot cycle, its refusals and its tamper checks.
//!
//! Each test builds a disposable root under the system temp directory with a minimal harness and a
//! tiny fixture. The binary under test is the one Cargo built, so this exercises the CLI, the plan
//! parser, the real recursion, the held-out measurement and the verifier as a person would. Nothing
//! here uses a provider or the network: offline mode is a scripted model.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
        let root =
            std::env::temp_dir().join(format!("harness2-m9d-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create lab");
        let lab = Lab {
            root: std::fs::canonicalize(&root).expect("canonical lab"),
        };
        lab.write("AGENTS.md", "# project instructions\n");
        lab.write(
            ".harness/harness.yaml",
            "name: m9d-lab\n\
             always_on:\n  - systemprompt.md\n  - guardrails.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n  - \"*.md\"\n  - \"skills/*/SKILL.md\"\n",
        );
        lab.write(".harness/systemprompt.md", "BASE PROMPT LINE\n");
        lab.write(".harness/guardrails.md", "guardrails\n");
        lab.write(
            ".harness/tool_descriptions/tool_guidance.md",
            "tool guidance\n",
        );
        lab.write(
            ".harness/permissions.yaml",
            "deny: []\nallow:\n  - \"read:*\"\n  - \"bash:echo *\"\n",
        );
        lab.write(
            ".harness/sub_agents/editor-inv/AGENT.md",
            "---\nmode: subagent\ndescription: invariant editor\ntools: read, edit, bash\n---\n\n\
             # editor-inv\n\nYou edit the procedure zone.\n",
        );
        lab.write(
            ".harness/sub_agents/editor-dom/AGENT.md",
            "---\nmode: subagent\ndescription: domain editor\ntools: read, edit, bash\n---\n\n\
             # editor-dom\n\nYou edit the domain zone.\n",
        );
        lab.write(
            ".harness/sub_agents/composer/AGENT.md",
            "---\nmode: subagent\ndescription: composer\ntools: read, edit, write, bash\n---\n\n\
             # composer\n\nYou compose one candidate.\n",
        );
        lab.write("fixture/README.md", "# fixture\n");
        lab.write("fixture/calc.py", "def add(a, b):\n    return a - b\n");
        lab.write("plans/plan.json", &lab.plan("m9d-offline", None));
        lab
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, body).expect("write");
    }

    fn plan(&self, id: &str, held_out_override: Option<(&str, &str)>) -> String {
        let mut overrides = serde_json::Map::new();
        if let Some((base, candidate)) = held_out_override {
            overrides.insert(
                "held_out".to_string(),
                json!({"base": base, "candidate": candidate}),
            );
        }
        json!({
            "schema_version": 1,
            "kind": "harness2.pilot-plan",
            "id": id,
            "title": "M9-D test pilot",
            "workspace": "fixture",
            "tasks": {
                "origin": {
                    "prompt": "Fix add in calc.py.",
                    "check": {"files": [{"path": "result.txt", "equals": "ok"}]}
                },
                "held_out": {
                    "prompt": "Held out: values the editors never saw.",
                    "check": {"files": [{"path": "result.txt", "equals": "ok"}]}
                },
                "next": {
                    "prompt": "Next task on a fresh copy.",
                    "check": {"files": [{"path": "result.txt", "equals": "ok"}]}
                }
            },
            "budgets": {
                "max_steps": 8,
                "max_runs": 8,
                "max_requests": 0,
                "max_tokens": 0,
                "max_spend_cents": 0,
                "max_wall_secs": 600
            },
            "stub": {
                "marker": "PILOT-IMPROVED-MARKER",
                "result_path": "result.txt",
                "ok": "ok",
                "bad": "bad",
                "final_text": "готово",
                "edits": {
                    "editor-inv": [{"path": ".harness/systemprompt.md", "content": "inv note", "old": "BASE PROMPT LINE"}],
                    "editor-dom": [{"path": ".harness/systemprompt.md", "content": "dom note", "old": "BASE PROMPT LINE"}],
                    "composer": [{"path": ".harness/systemprompt.md", "content": "PILOT-IMPROVED-MARKER", "old": "BASE PROMPT LINE"}]
                },
                "overrides": overrides
            }
        })
        .to_string()
    }

    fn harness(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_harness"))
            .args(args)
            .arg("--root")
            .arg(&self.root)
            .current_dir(&self.root)
            .output()
            .expect("run harness")
    }

    fn harness_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
        command
            .args(args)
            .arg("--root")
            .arg(&self.root)
            .current_dir(&self.root);
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().expect("run harness")
    }

    fn runs(&self) -> Vec<PathBuf> {
        let dir = self.root.join("runs");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut runs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.join("pilot/pilot.json").is_file())
            .collect();
        runs.sort();
        runs
    }

    fn latest_run(&self) -> PathBuf {
        self.runs().pop().expect("a pilot run")
    }

    /// `pilot probe` directories: a probe always writes `pilot/usage.json` and deliberately no
    /// `pilot.json`, so `runs()` (which keys on the manifest) never returns one. A probe that
    /// stopped on the budget has the spend record but no finished check.
    fn probes(&self) -> Vec<PathBuf> {
        let dir = self.root.join("runs");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut probes: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.join("pilot/usage.json").is_file())
            .collect();
        probes.sort();
        probes
    }

    /// The manifest of the newest run, read directly. A run stopped inside an iteration has no
    /// verdict, so `pilot report` refuses it; `pilot.json` still says what it spent and why it
    /// stopped, and that is what a blocked run's test has to check.
    fn pilot_manifest(&self) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.latest_run().join("pilot/pilot.json")).expect("pilot.json"),
        )
        .expect("manifest json")
    }

    fn report(&self, run: &Path) -> Value {
        let id = run.file_name().unwrap().to_string_lossy().into_owned();
        let output = self.harness(&["pilot", "report", "--run", &id, "--json"]);
        assert!(
            output.status.success(),
            "report failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("report json")
    }
}

fn run_offline(lab: &Lab) -> PathBuf {
    let output = lab.harness(&["pilot", "run", "--plan", "plans/plan.json"]);
    assert!(
        output.status.success(),
        "run failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    lab.latest_run()
}

fn next_offline(lab: &Lab, run: &Path) {
    let id = run.file_name().unwrap().to_string_lossy().into_owned();
    let output = lab.harness(&["pilot", "next-task", "--run", &id]);
    assert!(
        output.status.success(),
        "next-task failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read_request(stream: &mut TcpStream) {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => seen.extend_from_slice(&chunk[..read]),
        }
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length = text
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().to_string())
                })
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            if seen.len() >= head_end + 4 + length {
                break;
            }
        }
    }
}

/// A loopback endpoint for the real-mode tests: every request is answered with one canned body and
/// counted. No test here reaches a provider.
struct StubServer {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StubServer {
    fn start(reply: impl Fn() -> String + Send + 'static) -> StubServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        read_request(&mut stream);
                        seen.fetch_add(1, Ordering::SeqCst);
                        let body = reply();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        StubServer {
            url: format!("http://{addr}/v1"),
            count,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

fn completion_with_usage(text: &str, usage: Value) -> String {
    json!({
        "choices": [{"message": {"role": "assistant", "content": text}}],
        "usage": usage
    })
    .to_string()
}

/// Tokens without a price: the shape the owner-approved endpoint actually returns.
fn no_cost_reply() -> String {
    completion_with_usage(
        "ok",
        json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}),
    )
}

/// A provider-reported price, deliberately tiny next to the fake declared one.
fn reported_cost_reply() -> String {
    completion_with_usage(
        "ok",
        json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15,
            "cost": 0.00001
        }),
    )
}

fn approval_json_ext(
    endpoint: &str,
    pricing: Option<Value>,
    max_requests: u64,
    max_tokens: u64,
    max_spend_cents: u64,
) -> String {
    let mut value: Value = serde_json::from_str(&approval_json(endpoint)).expect("approval json");
    value["max_requests"] = json!(max_requests);
    value["max_tokens"] = json!(max_tokens);
    value["max_spend_cents"] = json!(max_spend_cents);
    if let Some(pricing) = pricing {
        value["pricing"] = pricing;
    }
    value.to_string()
}

fn external_approval(name: &str, body: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "harness2-m9d-approval-{name}-{}-{nanos}.json",
        std::process::id()
    ));
    std::fs::write(&path, body).expect("write approval");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }
    path
}

#[test]
fn offline_cycle_is_deterministic_and_publishes_verifiable_evidence() {
    let lab = Lab::new("cycle");
    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    assert!(!pilot.join("README.md").exists());
    assert!(pilot.join("plan.json").is_file());
    assert!(pilot.join("workspace.sha256").is_file());
    assert!(pilot.join("trees/base/tree.json").is_file());
    assert!(pilot.join("trees/candidate/tree.json").is_file());

    let before = lab.report(&run);
    assert_eq!(before["status"], "awaiting_next_task");
    assert_eq!(before["real_pilot"], "NOT_RUN_OWNER_BUDGET");
    assert_eq!(before["origin"], "RED_TO_GREEN");
    assert_eq!(before["held_out"], "RED_TO_GREEN");
    assert_eq!(before["transfer"], "NOT_MEASURED");
    assert_eq!(before["primary"], "INCONCLUSIVE");
    assert_eq!(before["gate_passed"], true);
    assert_eq!(before["improvement_demonstrated"], true);
    assert_eq!(before["usage"]["requests"], 0);
    assert_eq!(before["quarantine"]["state"], "not_saved");

    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("manifest"))
            .expect("manifest json");
    let candidate_prompt =
        std::fs::read_to_string(pilot.join("trees/candidate/.harness/systemprompt.md"))
            .expect("candidate snapshot");
    assert!(candidate_prompt.contains("PILOT-IMPROVED-MARKER"));
    assert!(!candidate_prompt.contains("Held out:"));
    let composer = find_dir(&pilot.join("session/runs"), "composer").expect("composer evidence");
    for file in files_under(&composer) {
        let body = std::fs::read(&file).unwrap_or_default();
        let text = String::from_utf8_lossy(&body);
        assert!(
            !text.contains("Held out:"),
            "the held-out prompt must not reach the composer: {}",
            file.display()
        );
    }
    assert_eq!(
        manifest["inputs"]["trusted_before"], manifest["inputs"]["trusted_after"],
        "the trusted .harness tree must be byte-identical before and after"
    );
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );

    next_offline(&lab, &run);
    let after = lab.report(&run);
    assert_eq!(after["status"], "completed");
    assert_eq!(after["next"], "RED_TO_GREEN");
    assert_eq!(after["transfer"], "TRANSFER_DEMONSTRATED");
    assert_eq!(after["primary"], "IMPROVEMENT_DEMONSTRATED");
    assert_eq!(after["metrics"]["baseline_next_passed"], false);
    assert_eq!(after["metrics"]["candidate_next_passed"], true);
    assert_eq!(after["provenance_complete"], true);

    // A report and a verification are read-only and repeatable.
    let again = lab.report(&run);
    assert_eq!(after, again);
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );

    // The next task ran from the frozen workspace, not from the origin probes.
    assert!(pilot.join("next/session/.harness/harness.yaml").is_file());
    assert!(pilot.join("next/base/README.md").is_file());
    assert!(pilot.join("next/candidate/README.md").is_file());

    // Same frozen fixture and the same trees on a second run: the mechanism is deterministic even
    // though the run directory and timestamps differ.
    let second = run_offline(&lab);
    let other = lab.report(&second);
    assert_eq!(other["base_tree"], after["base_tree"]);
    assert_eq!(other["candidate_tree"], after["candidate_tree"]);
    assert_eq!(other["origin"], after["origin"]);
    assert_eq!(other["held_out"], after["held_out"]);
}

#[test]
fn tampered_evidence_is_refused() {
    let lab = Lab::new("tamper");
    let run = run_offline(&lab);
    let pilot = run.join("pilot");

    // Change an artifact listed by the manifest.
    std::fs::write(pilot.join("REPORT.md"), "rewritten after publication\n").expect("tamper");
    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(verify.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&verify.stdout).contains("DAMAGED"));
    let report = lab.harness(&[
        "pilot",
        "report",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(report.status.code(), Some(1));

    // Rewrite the manifest too: the sidecar digest still catches it.
    let manifest = std::fs::read(pilot.join("pilot.json")).expect("manifest");
    let mut value: Value = serde_json::from_slice(&manifest).expect("json");
    value["pilot_id"] = json!("tampered");
    std::fs::write(
        pilot.join("pilot.json"),
        serde_json::to_vec_pretty(&value).unwrap(),
    )
    .expect("tamper manifest");
    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(verify.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&verify.stdout).contains("sidecar"));

    // An extra unlisted file is evidence drift as well.
    let lab = Lab::new("tamper-extra");
    let run = run_offline(&lab);
    std::fs::write(run.join("pilot/planted.txt"), "not in the manifest\n").expect("plant");
    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(verify.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&verify.stdout).contains("unlisted"));
}

#[test]
fn a_canary_regression_fails_the_gate_without_hiding_the_evidence() {
    let lab = Lab::new("canary");
    lab.write(
        "plans/plan.json",
        &lab.plan("m9d-canary", Some(("ok", "bad"))),
    );
    let run = run_offline(&lab);
    let report = lab.report(&run);
    assert_eq!(report["origin"], "RED_TO_GREEN");
    assert_eq!(report["held_out"], "GREEN_TO_RED");
    assert_eq!(report["gate_passed"], false);
    assert_eq!(report["improvement_demonstrated"], false);
    assert_eq!(report["primary"], "REGRESSION");
    let regressions = report["metrics"]["regressions"].as_array().unwrap();
    assert!(
        regressions
            .iter()
            .any(|value| value.as_str().unwrap().contains("held_out")),
        "the regression must be named: {regressions:?}"
    );
    let counterexamples = report["metrics"]["false_improvement"].as_array().unwrap();
    assert!(
        counterexamples
            .iter()
            .any(|value| value.as_str().unwrap().contains("overfitting")),
        "the overfitting counterexample must be named: {counterexamples:?}"
    );
    // The evidence is still intact: a negative result is published, not hidden.
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );
}

#[test]
fn the_scripted_final_text_cannot_stand_in_for_the_task_result() {
    let lab = Lab::new("untrusted-text");
    // The model's own answer says "ok" on every side; the probe result is what the check reads.
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-text", None)).unwrap();
    plan["stub"]["final_text"] = json!("ok");
    plan["stub"]["ok"] = json!("bad");
    lab.write("plans/plan.json", &plan.to_string());
    let run = run_offline(&lab);
    let report = lab.report(&run);
    assert_eq!(report["origin"], "RED_TO_RED");
    assert_eq!(report["gate_passed"], false);
    assert_eq!(report["primary"], "NO_IMPROVEMENT");
}

#[test]
fn real_mode_without_owner_authorization_makes_no_request_and_writes_no_run() {
    let lab = Lab::new("waiting");
    lab.write(
        "plans/real.json",
        &real_plan("m9d-waiting", "https://example.invalid/v1").to_string(),
    );
    let output = lab.harness(&[
        "pilot",
        "run",
        "--plan",
        "plans/real.json",
        "--mode",
        "real",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "stderr: {stderr}");
    assert!(
        stderr.contains("WAITING_OWNER_AUTH"),
        "the refusal must name the state: {stderr}"
    );
    assert!(
        lab.runs().is_empty(),
        "a refused real run writes no evidence"
    );
}

#[test]
fn an_approval_inside_the_workspace_is_refused() {
    let lab = Lab::new("inside");
    lab.write(
        "plans/real.json",
        &real_plan("m9d-inside", "https://example.invalid/v1").to_string(),
    );
    let approval = lab.root.join("approval.json");
    std::fs::write(&approval, approval_json("https://example.invalid/v1")).expect("approval");
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/real.json",
            "--mode",
            "real",
        ],
        &[("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap())],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("inside the workspace"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(lab.runs().is_empty());
}

#[test]
fn an_external_approval_still_needs_the_live_pilot_guard() {
    let lab = Lab::new("guard");
    lab.write(
        "plans/real.json",
        &real_plan("m9d-guard", "https://example.invalid/v1").to_string(),
    );
    let approval = std::env::temp_dir().join(format!(
        "harness2-m9d-approval-{}-{}.json",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&approval, approval_json("https://example.invalid/v1")).expect("approval");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&approval, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/real.json",
            "--mode",
            "real",
        ],
        &[("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap())],
    );
    let _ = std::fs::remove_file(&approval);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("live-pilot guard"),
        "the owner approval must not bypass the runtime guard: {stderr}"
    );
    assert!(lab.runs().is_empty());
}

#[test]
fn real_mode_refuses_a_plan_without_a_spend_ceiling() {
    let lab = Lab::new("budget");
    let mut plan = real_plan("m9d-budget", "https://example.invalid/v1");
    plan["budgets"]["max_spend_cents"] = json!(0);
    lab.write("plans/real.json", &plan.to_string());
    let output = lab.harness(&[
        "pilot",
        "prepare",
        "--plan",
        "plans/real.json",
        "--mode",
        "real",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("zero"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(lab.runs().is_empty());
}

#[test]
fn a_plan_inside_the_trusted_tree_is_a_usage_error_not_a_silent_skip() {
    let lab = Lab::new("usage");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-usage", None)).unwrap();
    plan["workspace"] = json!(".harness");
    lab.write("plans/plan.json", &plan.to_string());
    let output = lab.harness(&["pilot", "prepare", "--plan", "plans/plan.json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr: {stderr}");
    assert!(
        stderr.contains(".harness"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn find_dir(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|part| part == name) {
                return Some(path);
            }
            if let Some(found) = find_dir(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else if path.is_file() {
            files.push(path);
        }
    }
    files
}

fn real_plan(id: &str, endpoint: &str) -> Value {
    json!({
        "schema_version": 1,
        "kind": "harness2.pilot-plan",
        "id": id,
        "title": "M9-D real test plan",
        "workspace": "fixture",
        "tasks": {
            "origin": {
                "prompt": "Fix add in calc.py.",
                "check": {"files": [{"path": "calc.py", "contains": ["a + b"]}]}
            },
            "held_out": {
                "prompt": "Held out case.",
                "check": {"files": [{"path": "calc.py", "contains": ["a + b"]}]}
            },
            "next": {
                "prompt": "Next task.",
                "check": {"files": [{"path": "calc.py", "contains": ["def mul"]}]}
            }
        },
        "budgets": {
            "max_steps": 8,
            "max_runs": 8,
            "max_requests": 10,
            "max_tokens": 1000,
            "max_spend_cents": 100,
            "max_wall_secs": 600
        },
        "owner": {
            "provider": "test",
            "model": "test-model",
            "endpoint": endpoint
        }
    })
}

fn approval_json(endpoint: &str) -> String {
    json!({
        "schema_version": 1,
        "approval_id": "test-approval",
        "approved_at": "2026-01-01T00:00:00Z",
        "provider": "test",
        "model": "test-model",
        "endpoint": endpoint,
        "max_requests": 10,
        "max_tokens": 1000,
        "max_spend_cents": 100,
        "max_wall_secs": 600
    })
    .to_string()
}

#[test]
fn owner_declared_pricing_enforces_the_cap_without_a_reported_cost() {
    let lab = Lab::new("priced-cap");
    let server = StubServer::start(no_cost_reply);
    let pricing = json!({
        "input_nano_usd_per_token": 1_000_000,
        "output_nano_usd_per_token": 2_000_000
    });
    let mut plan = real_plan("m9d-priced-cap", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    // 55 cents, a 256-token answer ceiling. The worst-case reserve of one request is
    // 256 * 2e6 nano-USD = 51.2 cents, so the first request starts; each answer costs 2 cents, so
    // the run reaches the cap and the guard refuses the next request before it is sent — the
    // reserve, not `after()`, is what keeps the bill inside the ceiling.
    plan["budgets"]["output_tokens_per_request"] = json!(256);
    plan["budgets"]["max_spend_cents"] = json!(55);
    lab.write("plans/priced.json", &plan.to_string());
    // The cycle's ceiling is the owner's grant, deliberately wider than the plan's: this test is
    // about the per-process declared-price guard, and a cycle that stopped first would say
    // nothing about it. `cycle_spend_ceiling_is_shared...` covers the cycle itself.
    let approval = external_approval(
        "priced-cap",
        &approval_json_ext(&server.url, Some(pricing.clone()), 100, 200_000, 500),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/priced.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("spend budget"),
        "the cap must be named: {stderr}"
    );
    assert!(
        stderr.contains("owner-declared price"),
        "the declared price must be named: {stderr}"
    );
    assert!(server.requests() > 0, "the stub must have been called");

    // The run stopped inside the origin iteration, before any check ran, so it is `blocked` and has
    // no verdict to report: `pilot.json` is the record of what it spent and why it stopped.
    let manifest = lab.pilot_manifest();
    assert_eq!(manifest["status"], "blocked", "{manifest:?}");
    assert_eq!(manifest["usage"]["cost_source"], "owner_declared");
    assert_eq!(manifest["usage"]["cost_reported"], false);
    let prompt = manifest["usage"]["prompt_tokens"]
        .as_u64()
        .expect("prompt tokens");
    let completion = manifest["usage"]["completion_tokens"]
        .as_u64()
        .expect("completion tokens");
    let expected = (prompt as f64 * 1_000_000.0 + completion as f64 * 2_000_000.0) / 1e9;
    let cost = manifest["usage"]["cost_usd"].as_f64().expect("cost");
    assert!(
        (cost - expected).abs() < 1e-9,
        "cost {cost} must equal the number the cap used ({expected})"
    );
    assert!(
        cost > 0.01,
        "the fake price must exceed the one-cent cap: {cost}"
    );
    let phases = manifest["phases"].as_array().expect("phases");
    assert!(
        phases
            .iter()
            .any(|phase| phase["cost_source"] == "owner_declared"),
        "a phase must carry the source: {phases:?}"
    );
    let limitations = manifest["limitations"].as_array().expect("limitations");
    assert!(
        limitations.iter().any(|line| {
            let line = line.as_str().unwrap_or_default();
            line.contains("owner-declared price") && line.contains("estimate of the bill")
        }),
        "the honesty caveat must be recorded: {limitations:?}"
    );
    assert!(server.shutdown() > 0);
}

#[test]
fn declared_pricing_must_match_the_approval() {
    let lab = Lab::new("pricing-match");
    let server = StubServer::start(no_cost_reply);
    let declared = json!({
        "input_nano_usd_per_token": 1_000_000,
        "output_nano_usd_per_token": 2_000_000
    });
    let different = json!({
        "input_nano_usd_per_token": 3_000_000,
        "output_nano_usd_per_token": 4_000_000
    });
    let cases = [
        (Some(declared.clone()), Some(different)),
        (Some(declared.clone()), None),
        (None, Some(declared.clone())),
    ];
    for (index, (plan_pricing, approval_pricing)) in cases.into_iter().enumerate() {
        let mut plan = real_plan(&format!("m9d-match-{index}"), &server.url);
        plan["budgets"]["max_requests"] = json!(100);
        plan["budgets"]["max_tokens"] = json!(200_000);
        plan["budgets"]["max_spend_cents"] = json!(100);
        if let Some(pricing) = &plan_pricing {
            plan["owner"]["pricing"] = pricing.clone();
        }
        let plan_rel = format!("plans/match-{index}.json");
        lab.write(&plan_rel, &plan.to_string());
        let approval = external_approval(
            &format!("match-{index}"),
            &approval_json_ext(&server.url, approval_pricing, 100, 200_000, 100),
        );
        let output = lab.harness_env(
            &["pilot", "run", "--plan", &plan_rel, "--mode", "real"],
            &[("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap())],
        );
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let _ = std::fs::remove_file(&approval);
        assert_eq!(output.status.code(), Some(1), "case {index}: {stderr}");
        assert!(
            stderr.contains("approval pricing does not match plan.owner pricing exactly"),
            "case {index}: {stderr}"
        );
        assert!(
            lab.runs().is_empty(),
            "case {index}: a refused real run writes no evidence"
        );
    }
    assert_eq!(
        server.shutdown(),
        0,
        "a pricing mismatch must be refused before any socket is created"
    );
}

#[test]
fn zero_or_missing_pricing_still_refuses_when_the_provider_reports_no_cost() {
    let lab = Lab::new("pricing-refusal");
    let mut plan = real_plan("m9d-zero-price", "https://example.invalid/v1");
    plan["owner"]["pricing"] = json!({
        "input_nano_usd_per_token": 0,
        "output_nano_usd_per_token": 1200
    });
    lab.write("plans/zero.json", &plan.to_string());
    let output = lab.harness(&[
        "pilot",
        "prepare",
        "--plan",
        "plans/zero.json",
        "--mode",
        "real",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("owner.pricing must declare a positive price per token"),
        "{stderr}"
    );
    assert!(lab.runs().is_empty());

    // Absent pricing keeps the old fail-closed path after the endpoint returns tokens without cost.
    // The cycle ledger needs a forward price for the same reason the guard does — it reserves
    // before the socket, and an unknown tariff must not open a budget — so this plan cannot enter
    // real mode at all any more, and the refusal names that instead.
    let server = StubServer::start(no_cost_reply);
    let mut plan = real_plan("m9d-no-price", &server.url);
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    lab.write("plans/missing.json", &plan.to_string());
    let approval = external_approval(
        "no-price",
        &approval_json_ext(&server.url, None, 100, 200_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/missing.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("plan.owner.pricing is absent"),
        "the refusal must name the missing price: {stderr}"
    );
    assert!(
        stderr.contains("cannot reserve a request whose price is unknown"),
        "the refusal must say why a price is needed: {stderr}"
    );
    // Refused before a socket: the same fail-closed answer as before, one stage earlier.
    assert_eq!(
        server.shutdown(),
        0,
        "a plan without a forward price must not reach the endpoint"
    );
}

#[test]
fn a_provider_reported_cost_wins_over_declared_pricing() {
    let lab = Lab::new("provider-wins");
    let server = StubServer::start(reported_cost_reply);
    // Absurd on purpose: if this price were added to the reported one, `cost < 1.0` below would
    // fail. It is also the forward price of one answer, so the cap has to admit the reserve
    // (a 256-token answer at 1e9 nano-USD is $256): a 100 000-cent ceiling does, and the reported
    // cents still keep the actual spend tiny.
    let pricing = json!({
        "input_nano_usd_per_token": 1_000_000_000u64,
        "output_nano_usd_per_token": 1_000_000_000u64
    });
    let mut plan = real_plan("m9d-provider-wins", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["output_tokens_per_request"] = json!(256);
    // The cycle reserves this request's own input bound too (a few hundred tokens), but at this
    // absurd declared price that bound is already billions of nano-USD, so the ceiling is wide.
    plan["budgets"]["max_spend_cents"] = json!(10_000_000);
    lab.write("plans/provider.json", &plan.to_string());
    let approval = external_approval(
        "provider-wins",
        &approval_json_ext(&server.url, Some(pricing), 100, 200_000, 10_000_000),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/provider.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}\nstderr: {stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(server.requests() > 0);

    let report = lab.report(&lab.latest_run());
    assert_eq!(report["usage"]["cost_source"], "provider");
    assert_eq!(report["usage"]["cost_reported"], true);
    let requests = report["usage"]["requests"].as_u64().expect("requests");
    let cost = report["usage"]["cost_usd"].as_f64().expect("cost");
    let units = cost / 0.00001;
    assert!(
        (units - units.round()).abs() < 1e-6,
        "the provider price must be used as reported, with no declared price added: {cost}"
    );
    assert!(
        cost < 1.0 && requests > 0,
        "the absurd declared price must not be added: {cost} for {requests} requests"
    );
    let limitations = report["limitations"].as_array().expect("limitations");
    assert!(
        !limitations.iter().any(|line| line
            .as_str()
            .unwrap_or_default()
            .contains("owner-declared price")),
        "a reported price is not an estimate: {limitations:?}"
    );
    assert!(server.shutdown() > 0);
}

/// R03: the token ceiling holds **inside** one origin iteration, not only between phases.
///
/// Before the fix the only token check ran after the whole iteration, so a stub answering past the
/// plan's allowance let the run spend well over `max_tokens` and only then report it. Here each
/// answer is 8 000 tokens against a 40 000-token plan and a declared 8 192-token answer ceiling:
/// answers fit while the counter plus one full answer still does, the fifth request cannot, and it
/// is never sent. The run therefore stops with the total still inside the ceiling.
#[test]
fn a_real_run_stops_inside_the_origin_iteration_when_the_token_ceiling_is_crossed() {
    let lab = Lab::new("mid-iteration-tokens");
    let server = StubServer::start(|| {
        completion_with_usage(
            "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n",
            // 8 000 tokens per answer, billed mostly as output: the cycle ledger bounds a request's
            // input by the bytes of its body, so a prompt this small is what such a body can carry.
            json!({"prompt_tokens": 10, "completion_tokens": 7_990, "total_tokens": 8_000}),
        )
    });
    // Cheap enough that the spend rule cannot be the one that stops the run: 32 000 tokens at one
    // nano-USD each is a fraction of a cent, far below the hundred-cent cap.
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan("m9d-mid-iteration", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(40_000);
    plan["budgets"]["max_spend_cents"] = json!(100);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/mid-iteration.json", &plan.to_string());
    let approval = external_approval(
        "mid-iteration",
        &approval_json_ext(&server.url, Some(pricing), 100, 40_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/mid-iteration.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a run that crossed its token ceiling must not succeed.\nstdout: {stdout}\nstderr: {stderr}"
    );

    // The stop carries the same phrase the phase boundary uses, and says the request was not sent.
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("origin: token budget 40000 exceeded"),
        "the stop must name the token ceiling: {combined}"
    );
    assert!(
        combined.contains("the request was not started"),
        "the unstarted request is named as such: {combined}"
    );

    // A blocked run publishes its evidence but has no verdict to report, so the manifest itself is
    // the record to read here.
    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "blocked", "{manifest:?}");
    assert!(
        manifest["error"]
            .as_str()
            .is_some_and(|error| error.contains("token budget 40000 exceeded")),
        "the blocked run records the budget stop: {manifest:?}"
    );
    let used = manifest["usage"]["tokens"].as_u64().expect("tokens");
    assert!(
        used <= 40_000,
        "the run must not spend past its ceiling: {used} > 40000 ({manifest:?})"
    );
    // Four answers of 8 000 fit; the fifth would need 8 000 more than the 8 000 that is left
    // *after* the 8 192-token reserve, so the reserve is what stopped it. The request counter also
    // carries the one stream probe this endpoint refused, so it is bounded, not exact.
    assert_eq!(
        used, 32_000,
        "four paid answers and nothing spent on the refused request: {manifest:?}"
    );
    let requests = manifest["usage"]["requests"].as_u64().expect("requests");
    assert!(
        (4..=6).contains(&requests),
        "a handful of requests, not a whole iteration: {requests} ({manifest:?})"
    );
    assert!(
        manifest["phases"]
            .as_array()
            .is_some_and(|phases| phases.iter().any(|phase| phase["status"] == "failed")),
        "the stopped phase is published: {manifest:?}"
    );
    // Whatever the transport did, the endpoint saw no request past the ceiling: the guard refuses
    // before the socket, and the counter above proves the last one was never sent.
    let served = server.shutdown();
    assert!(
        served <= 6,
        "the batched iteration did not run to its request cap: {served} requests"
    );
}

/// R03, the money half: the spend ceiling also holds inside one iteration, and the *reported*
/// price is what stops it. The declared price is deliberately tiny next to the reported one: were
/// the declared price used for what is already spent, the run would never reach five cents, so the
/// stop itself proves which rule was applied. The reported price arrives only after each answer, so
/// the forward reserve cannot see it — `after()` is the safety net here, and the fourth request
/// never starts.
#[test]
fn a_real_run_stops_inside_the_origin_iteration_when_the_spend_ceiling_is_crossed() {
    let lab = Lab::new("mid-iteration-spend");
    let server = StubServer::start(|| {
        completion_with_usage(
            "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n",
            // 1 500 tokens per answer, with the prompt side inside what the body's bytes can hold:
            // the ledger bounds a request's input by the body it sends.
            json!({
                "prompt_tokens": 500,
                "completion_tokens": 1_000,
                "total_tokens": 1_500,
                "cost": 0.02
            }),
        )
    });
    // Tiny on purpose: the forward reserve at this price is a fraction of a nanodollar, so the cap
    // is what stops the run, not the declared-price reserve. The reported two cents per answer does
    // the stopping, and a declared-price recount of the same tokens stays far below the cap.
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan("m9d-mid-spend", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["max_spend_cents"] = json!(5);
    plan["budgets"]["output_tokens_per_request"] = json!(256);
    lab.write("plans/mid-spend.json", &plan.to_string());
    let approval = external_approval(
        "mid-spend",
        &approval_json_ext(&server.url, Some(pricing), 100, 200_000, 5),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/mid-spend.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a run past its spend ceiling must not succeed.\nstdout: {stdout}\nstderr: {stderr}"
    );
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("origin: spend budget 5 cents exceeded"),
        "the stop must name the spend ceiling: {combined}"
    );

    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "blocked", "{manifest:?}");
    assert_eq!(
        manifest["usage"]["cost_source"], "provider",
        "the reported price is the one that stopped the run: {manifest:?}"
    );
    assert_eq!(manifest["usage"]["cost_reported"], true);
    let cost = manifest["usage"]["cost_usd"].as_f64().expect("cost");
    // Two answers at two cents fit under the five-cent cap; the third crosses it, so it runs and the
    // run stops on its real price — six cents — with the fourth never sent. A run using the declared
    // price would have stopped after the first answer, so the number also proves which rule applied.
    assert!(
        (cost - 0.06).abs() < 1e-9,
        "three reported cents-worth of answers, not a declared-price estimate: {cost}"
    );
    assert_eq!(
        manifest["usage"]["tokens"], 4_500,
        "a run stopped by money, not by tokens: {manifest:?}"
    );
    assert!(server.shutdown() >= 2);
}

#[test]
fn old_approval_without_pricing_still_loads() {
    let lab = Lab::new("old-approval");
    // An old plan without pricing still runs offline and records no cost source.
    let run = run_offline(&lab);
    let report = lab.report(&run);
    assert_eq!(report["usage"]["cost_source"], "none");
    assert_eq!(report["usage"]["cost_usd"], 0.0);

    // An approval written before pricing existed still parses; the next refusal is the live guard.
    lab.write(
        "plans/old-real.json",
        &real_plan("m9d-old-approval", "https://example.invalid/v1").to_string(),
    );
    let approval = external_approval("old-approval", &approval_json("https://example.invalid/v1"));
    let output = lab.harness_env(
        &[
            "pilot",
            "prepare",
            "--plan",
            "plans/old-real.json",
            "--mode",
            "real",
        ],
        &[("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap())],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("live-pilot guard"),
        "the old approval must load and fail on the guard, not the schema: {stderr}"
    );
    assert!(
        !stderr.contains("pricing"),
        "a pre-pricing approval must not be read as a pricing error: {stderr}"
    );
}

/// An offline run that stops in the origin iteration still publishes a failed `origin` phase with
/// its own usage. Offline validation requires `plan.stub`, so the stop is staged by removing the
/// composer role from the harness: the origin iteration reaches it and fails there. What this test
/// pins is the published manifest, not the staging — `pilot.json` must name the phase that stopped.
#[test]
fn a_blocked_offline_run_publishes_the_failed_origin_phase() {
    let lab = Lab::new("failed-origin");
    std::fs::remove_file(lab.root.join(".harness/sub_agents/composer/AGENT.md"))
        .expect("remove the composer role");

    let output = lab.harness(&["pilot", "run", "--plan", "plans/plan.json"]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("origin iteration:"),
        "the run must name the phase that stopped: {stderr}"
    );

    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "blocked");
    assert!(
        manifest["verdict"].is_null(),
        "a blocked run publishes no verdict: {manifest:?}"
    );
    assert!(
        manifest["metrics"].is_null(),
        "a blocked run publishes no metrics: {manifest:?}"
    );
    assert!(
        manifest["checks"].as_array().expect("checks").is_empty(),
        "no check ran: {manifest:?}"
    );

    let phases = manifest["phases"].as_array().expect("phases");
    assert_eq!(
        phases.len(),
        1,
        "exactly the phase that stopped is published: {phases:?}"
    );
    assert_eq!(phases[0]["name"], "origin");
    assert_eq!(phases[0]["status"], "failed");
    assert!(
        phases[0]["note"]
            .as_str()
            .is_some_and(|note| !note.is_empty()),
        "the stopping point must be named: {phases:?}"
    );
    assert_eq!(phases[0]["requests"], 0, "offline sends no requests");
    assert_eq!(phases[0]["tokens"], 0, "offline spends no tokens");
    assert!(phases[0]["evidence"].is_null());
}

/// M9-E: a `k` outside `1..=4`, or a non-integer one, is a usage error that names the field. There
/// is also no mode field to ask for parallel: the parser refuses the key outright.
#[test]
fn k_outside_the_supported_range_is_a_usage_error_naming_the_field() {
    let lab = Lab::new("k-usage");
    for value in [
        json!(0),
        json!(5),
        json!("parallel"),
        json!({"parallel": true}),
    ] {
        let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k-bad", None)).unwrap();
        plan["k"] = value.clone();
        lab.write("plans/bad.json", &plan.to_string());
        let output = lab.harness(&["pilot", "prepare", "--plan", "plans/bad.json"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "k={value}: {stderr}");
        assert!(
            stderr.contains("plan.k"),
            "the error must name the field for k={value}: {stderr}"
        );
        assert!(lab.runs().is_empty(), "k={value} must not create a run");
    }

    // A plan asking for a parallel mode is not a plan this package can run.
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k-mode", None)).unwrap();
    plan["k"] = json!(2);
    plan["mode"] = json!("parallel");
    lab.write("plans/bad.json", &plan.to_string());
    let output = lab.harness(&["pilot", "prepare", "--plan", "plans/bad.json"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("mode"),
        "an unknown mode field must be named: {stderr}"
    );
    assert!(lab.runs().is_empty());
}

/// M9-E: `k=1` (and a plan that never mentions `k`) publishes the pre-M9-E document. The single
/// session keeps its old name and there is no `multi_k`, no `session-1`, no `trees/candidate-1`.
#[test]
fn k_one_keeps_the_old_manifest_shape_and_artifact_names() {
    let lab = Lab::new("k1-shape");
    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert!(
        manifest.get("multi_k").is_none(),
        "k=1 must not publish a multi_k view: {manifest:?}"
    );
    let phases = manifest["phases"].as_array().expect("phases");
    assert_eq!(
        phases
            .iter()
            .filter(|phase| phase["name"] == "origin")
            .count(),
        1,
        "one origin phase: {phases:?}"
    );
    assert_eq!(phases[0]["name"], "origin");
    let checks = manifest["checks"].as_array().expect("checks");
    let origin_checks: Vec<&Value> = checks
        .iter()
        .filter(|check| check["task"] == "origin")
        .collect();
    assert_eq!(origin_checks.len(), 2, "{checks:?}");
    assert_eq!(origin_checks[0]["side"], "base");
    assert_eq!(origin_checks[1]["side"], "candidate");
    assert_eq!(
        origin_checks
            .iter()
            .filter(|check| check["side"] == "candidate")
            .count(),
        1,
        "one candidate check, as before: {checks:?}"
    );
    assert!(pilot.join("session/.harness/harness.yaml").is_file());
    assert!(!pilot.join("session-1").exists());
    assert!(!pilot.join("trees/candidate-1").exists());
    let report = lab.report(&run);
    assert!(
        report.get("multi_k").is_none(),
        "the report keeps its shape at k=1: {report:?}"
    );
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );
}

/// M9-E: two sequential candidates, the first rejected because its scripted marker never reaches
/// the composed tree, the second selected. The verdict and the gate are computed on candidate 2,
/// both frozen trees and both sessions stay in the evidence, and the bundle still verifies.
#[test]
fn offline_k2_rejects_candidate_one_and_selects_candidate_two() {
    let lab = Lab::new("k2-select");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k2", None)).unwrap();
    plan["k"] = json!(2);
    plan["stub"]["candidates"] = json!([
        {"marker": "M9E-ABSENT-MARKER-1"},
        {"edits": {}}
    ]);
    lab.write("plans/plan.json", &plan.to_string());

    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("pilot.json"))
            .expect("manifest json");

    let multi = &manifest["multi_k"];
    assert_eq!(multi["k"], 2);
    assert_eq!(multi["mode"], "sequential");
    assert_eq!(
        multi["selection_rule"],
        "first candidate whose origin check passes, in iteration order"
    );
    assert_eq!(multi["selected"], 2);
    let candidates = multi["candidates"].as_array().expect("candidates");
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0]["index"], 1);
    assert_eq!(candidates[0]["status"], "rejected");
    assert_eq!(candidates[0]["passed"], false);
    assert_eq!(candidates[0]["session"], "session-1");
    assert_eq!(candidates[0]["dir"], "trees/candidate-1");
    assert!(
        !candidates[0]["problems"].as_array().unwrap().is_empty(),
        "a rejected candidate keeps its problems: {candidates:?}"
    );
    assert!(
        candidates[0]["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "result.txt"),
        "a rejected candidate keeps its changed files: {candidates:?}"
    );
    assert_eq!(candidates[1]["index"], 2);
    assert_eq!(candidates[1]["status"], "selected");
    assert_eq!(candidates[1]["passed"], true);
    assert_eq!(candidates[1]["session"], "session-2");
    assert_eq!(candidates[1]["dir"], "trees/candidate-2");
    let selected_tree = candidates[1]["tree_id"].as_str().expect("selected tree");
    assert_eq!(manifest["trees"]["candidate"], selected_tree);
    assert_eq!(candidates[1]["check"]["tree_id"], selected_tree);
    assert_eq!(candidates[1]["check"]["side"], "candidate");

    // `checks` stays base once plus the selected candidate only; rejected checks live in the view.
    let checks = manifest["checks"].as_array().expect("checks");
    let origin_checks: Vec<&Value> = checks
        .iter()
        .filter(|check| check["task"] == "origin")
        .collect();
    assert_eq!(origin_checks.len(), 2, "{checks:?}");
    assert_eq!(origin_checks[0]["side"], "base");
    assert_eq!(origin_checks[1]["side"], "candidate");
    assert_eq!(origin_checks[1]["tree_id"], selected_tree);

    // The verdict is about candidate 2, not about the first one that happened to compose.
    let report = lab.report(&run);
    assert_eq!(report["origin"], "RED_TO_GREEN");
    assert_eq!(report["held_out"], "RED_TO_GREEN");
    assert_eq!(report["gate_passed"], true);
    assert_eq!(report["primary"], "INCONCLUSIVE");
    assert_eq!(report["multi_k"]["selected"], 2);

    // Both candidate trees and both sessions are evidence, not just the selected one.
    let artifacts: Vec<String> = manifest["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .map(|artifact| artifact["path"].as_str().unwrap_or_default().to_string())
        .collect();
    for path in [
        "trees/candidate-1/tree.json",
        "trees/candidate-2/tree.json",
        "trees/candidate/tree.json",
        "session-1/.harness/harness.yaml",
        "session-2/.harness/harness.yaml",
    ] {
        assert!(
            artifacts.iter().any(|artifact| artifact == path),
            "artifact {path} must be listed: {} total",
            artifacts.len()
        );
    }
    assert!(
        pilot
            .join("trees/candidate-1/.harness/systemprompt.md")
            .is_file()
    );
    assert!(
        pilot
            .join("trees/candidate-2/.harness/systemprompt.md")
            .is_file()
    );
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );

    // The next task measures the selected candidate, not the rejected one, and the sealed bundle
    // still verifies after the append.
    next_offline(&lab, &run);
    let completed = lab.report(&run);
    assert_eq!(completed["next"], "RED_TO_GREEN");
    assert_eq!(completed["transfer"], "TRANSFER_DEMONSTRATED");
    assert_eq!(completed["primary"], "IMPROVEMENT_DEMONSTRATED");
    let next: Value = serde_json::from_slice(
        &std::fs::read(pilot.join("next-task.json")).expect("next-task.json"),
    )
    .expect("next json");
    assert_eq!(next["candidate_tree"], selected_tree);
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );
}

/// M9-E: when no candidate passes its origin check the old `NO_CANDIDATE` path still works. The
/// baseline stays in `checks`, the view keeps every rejected candidate, and the report is readable.
#[test]
fn offline_k2_without_a_passing_candidate_keeps_the_no_candidate_path() {
    let lab = Lab::new("k2-none");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k2-none", None)).unwrap();
    plan["k"] = json!(2);
    plan["stub"]["candidates"] = json!([
        {"marker": "M9E-ABSENT-MARKER-1"},
        {"marker": "M9E-ABSENT-MARKER-2"}
    ]);
    lab.write("plans/plan.json", &plan.to_string());

    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    let multi = &manifest["multi_k"];
    assert_eq!(multi["k"], 2);
    assert!(multi["selected"].is_null(), "{multi:?}");
    for candidate in multi["candidates"].as_array().expect("candidates") {
        assert_eq!(candidate["status"], "rejected");
        assert_eq!(candidate["passed"], false);
    }
    assert!(
        manifest["trees"]["candidate"].is_null(),
        "no candidate is frozen: {manifest:?}"
    );
    let origin_checks: Vec<&Value> = manifest["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .filter(|check| check["task"] == "origin")
        .collect();
    assert_eq!(origin_checks.len(), 1, "{origin_checks:?}");
    assert_eq!(origin_checks[0]["side"], "base");
    let report = lab.report(&run);
    assert_eq!(report["primary"], "NO_CANDIDATE");
    assert_eq!(report["gate_passed"], false);
    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );
}

/// M9-E R02: an iteration can complete without composing anything — both editors change nothing,
/// so the composer never runs and the base tree stays the only tree. There is no candidate check to
/// fail, so the report must say `no_candidate`/`NO_CANDIDATE` instead of claiming a rejection. The
/// composed-but-failed case (previous test) must keep saying `rejected`.
#[test]
fn offline_k2_without_composition_reports_no_candidate_instead_of_rejected() {
    let lab = Lab::new("k2-no-composition");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k2-no-composition", None)).unwrap();
    plan["k"] = json!(2);
    // The base probe passes, exactly like the real k=2 run where only the candidate side was
    // missing; the defect read that absence as GREEN_TO_RED.
    plan["stub"]["marker"] = json!("BASE PROMPT LINE");
    // Only the composer is scripted. The editors get no edits at all, so neither proposes a diff
    // and `improve` keeps the base without ever reaching the composer.
    plan["stub"]["edits"] = json!({
        "composer": [{"path": ".harness/systemprompt.md", "content": "SHOULD-NOT-RUN", "old": "BASE PROMPT LINE"}]
    });
    lab.write("plans/plan.json", &plan.to_string());

    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "awaiting_next_task");
    assert!(
        manifest["trees"]["candidate"].is_null(),
        "no composition means no candidate tree: {manifest:?}"
    );

    let multi = &manifest["multi_k"];
    assert_eq!(multi["k"], 2);
    assert!(multi["selected"].is_null(), "{multi:?}");
    let candidates = multi["candidates"].as_array().expect("candidates");
    assert_eq!(candidates.len(), 2, "{candidates:?}");
    for (position, candidate) in candidates.iter().enumerate() {
        let index = position + 1;
        assert_eq!(candidate["index"], index);
        assert_eq!(candidate["status"], "no_candidate", "{candidate:?}");
        assert_eq!(candidate["passed"], false);
        assert!(candidate["tree_id"].is_null(), "{candidate:?}");
        assert!(candidate["dir"].is_null(), "{candidate:?}");
        assert!(candidate["check"].is_null(), "{candidate:?}");
        assert_eq!(candidate["problems"], json!([]), "{candidate:?}");
        assert_eq!(candidate["changed"], json!([]), "{candidate:?}");
        assert_eq!(
            candidate["note"],
            format!("origin c{index}: no candidate was composed, so the origin check was not run")
        );
    }

    // Only the baseline check ran; there is no candidate side in `checks`.
    let origin_checks: Vec<&Value> = manifest["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .filter(|check| check["task"] == "origin")
        .collect();
    assert_eq!(origin_checks.len(), 1, "{origin_checks:?}");
    assert_eq!(origin_checks[0]["side"], "base");

    let report = lab.report(&run);
    assert_eq!(report["origin"], "NO_CANDIDATE");
    assert_ne!(report["origin"], "GREEN_TO_RED");
    assert_eq!(report["primary"], "NO_CANDIDATE");
    assert_eq!(report["gate_passed"], false);

    // `REPORT.md` is generated from the same view: it prints the no_candidate line and never
    // claims the origin check failed when no check exists.
    let markdown = std::fs::read_to_string(pilot.join("REPORT.md")).expect("REPORT.md");
    assert!(
        markdown.contains("no_candidate"),
        "REPORT.md must publish the no_candidate status: {markdown}"
    );
    assert!(
        markdown.contains("no candidate was composed, so the origin check was not run"),
        "REPORT.md must say the check was not run: {markdown}"
    );
    assert!(
        !markdown.contains("the origin check failed"),
        "REPORT.md must not claim a check failed when none ran: {markdown}"
    );

    assert_eq!(
        lab.harness(&[
            "pilot",
            "verify",
            "--run",
            run.file_name().unwrap().to_str().unwrap()
        ])
        .status
        .code(),
        Some(0)
    );
}

/// M9-E: the wall budget is per origin iteration. Candidate 1 fails its check and is rejected;
/// candidate 2 composes and passes its own check, but its iteration is over the 2 s budget, so
/// the run is blocked with one failed `origin` phase that names `c2`, and both candidates stay
/// in the view. Elapsed time comes from the injectable wall clock, so the c2 logic does not
/// depend on fragile real 2 s timing; `offline_wall_budget_stops_a_slow_iteration_fail_closed`
/// covers the real monotonic clock and fail-closed stop separately.
#[test]
fn offline_k2_wall_budget_stop_during_candidate_two_keeps_both_candidates() {
    let lab = Lab::new("k2-budget");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k2-budget", None)).unwrap();
    plan["k"] = json!(2);
    plan["budgets"]["max_wall_secs"] = json!(2);
    // Only a passing candidate reaches `ok`; the rejected one never does.
    plan["tasks"]["origin"]["check"] = json!({
        "command": "if [ \"$(cat result.txt)\" = ok ]; then exit 0; else exit 1; fi",
        "command_timeout_secs": 30
    });
    plan["stub"]["candidates"] = json!([{"marker": "M9E-ABSENT-MARKER-1"}]);
    lab.write("plans/plan.json", &plan.to_string());

    let calls = std::cell::Cell::new(0u64);
    let wall_elapsed = |started: std::time::Instant| -> Duration {
        let _ = started;
        let call = calls.get();
        calls.set(call + 1);
        match call {
            0 => Duration::from_millis(100),
            _ => Duration::from_secs(3),
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let error = harness2::pilot::run_with_elapsed(
        &lab.root,
        &lab.root.join("plans/plan.json"),
        harness2::pilot::Mode::Offline,
        &mut |line| lines.push(line.to_string()),
        &wall_elapsed,
    )
    .err()
    .expect("the second iteration is over the wall budget");
    assert!(
        error.message.contains("origin iteration c2:"),
        "the stop must name the candidate: {}",
        error.message
    );
    assert_eq!(calls.get(), 2, "one budget check per attempted iteration");
    let combined = lines.join("\n");
    assert!(
        combined.contains("origin c2:"),
        "the output must name the candidate: {combined}"
    );

    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "blocked");
    assert!(
        manifest["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("origin iteration c2:")),
        "the recorded error starts with the iteration: {:?}",
        manifest["error"]
    );

    let phases = manifest["phases"].as_array().expect("phases");
    assert_eq!(phases.len(), 1, "one aggregate origin phase: {phases:?}");
    assert_eq!(phases[0]["name"], "origin");
    assert_eq!(phases[0]["status"], "failed");
    assert!(
        phases[0]["note"]
            .as_str()
            .is_some_and(|note| note.contains("origin c2:")),
        "the note names the candidate: {phases:?}"
    );
    assert!(
        manifest["verdict"].is_null() && manifest["metrics"].is_null(),
        "a blocked run publishes no verdict: {manifest:?}"
    );

    let multi = &manifest["multi_k"];
    assert_eq!(multi["k"], 2);
    assert!(
        multi["selected"].is_null(),
        "nothing was selected: {multi:?}"
    );
    let candidates = multi["candidates"].as_array().expect("candidates");
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0]["status"], "rejected");
    assert_eq!(candidates[0]["dir"], "trees/candidate-1");
    assert_eq!(candidates[1]["status"], "failed");
    assert_eq!(candidates[1]["dir"], "trees/candidate-2");
    assert_eq!(candidates[1]["session"], "session-2");
    assert_eq!(candidates[1]["passed"], true, "the check itself passed");

    // The blocked bundle is still complete evidence: no unlisted or missing file.
    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&verify.stdout)
    );
}

/// The real monotonic clock is what the CLI uses: an iteration slower than its one-second budget
/// must stop fail-closed and publish the failed phase without a verdict or metrics, and the sealed
/// bundle must still verify. With k=1 the stopped iteration is the only one, so no candidate
/// ordering or 2 s margin is involved.
#[test]
fn offline_wall_budget_stops_a_slow_iteration_fail_closed() {
    let lab = Lab::new("wall-budget-real");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k1-wall-budget", None)).unwrap();
    plan["budgets"]["max_wall_secs"] = json!(1);
    plan["tasks"]["origin"]["check"] = json!({
        "command": "if [ \"$(cat result.txt)\" = ok ]; then sleep 2; else exit 1; fi",
        "command_timeout_secs": 30
    });
    lab.write("plans/plan.json", &plan.to_string());

    let output = lab.harness(&["pilot", "run", "--plan", "plans/plan.json"]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("origin iteration: origin: wall budget 1s exceeded"),
        "the real wall budget must stop the iteration fail-closed: {combined}"
    );

    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "blocked");
    assert!(
        manifest["error"].as_str().is_some_and(
            |error| error.starts_with("origin iteration: origin: wall budget 1s exceeded")
        ),
        "the recorded error is the wall-budget stop: {:?}",
        manifest["error"]
    );
    let phases = manifest["phases"].as_array().expect("phases");
    assert_eq!(phases.len(), 1, "one aggregate origin phase: {phases:?}");
    assert_eq!(phases[0]["name"], "origin");
    assert_eq!(phases[0]["status"], "failed");
    assert!(
        phases[0]["note"]
            .as_str()
            .is_some_and(|note| note.contains("wall budget 1s exceeded")),
        "the note names the wall budget: {phases:?}"
    );
    // `k=1` keeps the pre-M9-E evidence of a single-candidate stop: the checks and the frozen
    // tree stay readable in the blocked manifest, unlike the `k>1` multi_k stop which publishes
    // no verdict/metrics.
    assert_eq!(
        manifest["checks"].as_array().expect("checks").len(),
        2,
        "the base and candidate checks stay readable: {manifest:?}"
    );
    assert!(
        manifest["trees"]["candidate"].is_string(),
        "the frozen candidate tree stays readable: {manifest:?}"
    );

    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
}

/// The command-check path, not a `files` check: the plan's POSIX command string runs through the
/// platform shell, a missing `result.txt` is a real RED rather than an unavailable check, and the
/// provider variables set on the harness process never reach the child.
#[test]
fn offline_pilot_command_checks_use_the_platform_shell_and_hide_parent_secrets() {
    let lab = Lab::new("command-shell");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-command-shell", None)).unwrap();
    for stage in ["origin", "held_out", "next"] {
        plan["tasks"][stage]["check"] = json!({
            "command": "test -z \"$HARNESS_API_KEY\" && test -z \"$HARNESS_BASE_URL\" && test \"$(cat result.txt)\" = ok",
            "command_timeout_secs": 30
        });
    }
    lab.write("plans/plan.json", &plan.to_string());

    let output = lab.harness_env(
        &["pilot", "run", "--plan", "plans/plan.json"],
        &[
            ("HARNESS_API_KEY", "offline-parent-secret"),
            ("HARNESS_BASE_URL", "http://parent-only.invalid"),
        ],
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{combined}");

    let run = lab.latest_run();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(run.join("pilot/pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    let checks = manifest["checks"].as_array().expect("checks");
    let candidates: Vec<&Value> = checks
        .iter()
        .filter(|check| check["side"] == "candidate")
        .collect();
    assert!(!candidates.is_empty(), "{manifest:?}");
    for check in candidates {
        assert_eq!(check["command"]["status"], json!(0), "{check:?}");
        assert_eq!(check["command"]["timed_out"], json!(false), "{check:?}");
        assert_eq!(check["problems"], json!([]), "{check:?}");
    }
    // The base origin check ran and failed on the absent result file: a real RED, not a shell error.
    assert!(
        checks
            .iter()
            .any(|check| { check["side"] == "base" && check["command"]["status"] == json!(1) }),
        "the base check must run and fail: {manifest:?}"
    );
}

/// A non-zero command is recorded with its exit code as a stage problem; the check is not treated
/// as missing evidence and does not abort the measurement.
#[test]
fn a_failing_pilot_command_check_is_recorded_with_its_exit() {
    let lab = Lab::new("command-fail");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-command-fail", None)).unwrap();
    plan["tasks"]["held_out"]["check"] = json!({
        "command": "exit 7",
        "command_timeout_secs": 30
    });
    lab.write("plans/plan.json", &plan.to_string());

    let output = lab.harness(&["pilot", "run", "--plan", "plans/plan.json"]);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // A red held-out measurement is still a completed run: it must record the exit code, not
    // turn into a missing check or a shell error.
    assert!(output.status.success(), "{combined}");

    let manifest = lab.pilot_manifest();
    let checks = manifest["checks"].as_array().expect("checks");
    assert!(
        checks
            .iter()
            .any(|check| { check["task"] == "held_out" && check["command"]["status"] == json!(7) }),
        "the failing command is recorded with its exit code: {manifest:?}"
    );
    assert!(
        checks.iter().any(|check| {
            check["task"] == "held_out"
                && check["passed"] == json!(false)
                && check["problems"]
                    .as_array()
                    .is_some_and(|problems| !problems.is_empty())
        }),
        "the failed command is a problem on that stage: {manifest:?}"
    );
}

/// M9-E R03: sequential multi-k stops at the first candidate whose origin check passes. Candidate 1
/// composes and passes, so candidates 2 and 3 are never attempted: `multi_k` lists one attempted
/// candidate with `selected == 1`, no `session-2`/`session-3` or `trees/candidate-2`/`3` is created,
/// `REPORT.md` says the same, and the shorter finished run still verifies.
#[test]
fn offline_k3_stops_after_the_first_passing_candidate() {
    let lab = Lab::new("k3-early-stop");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9e-k3-early", None)).unwrap();
    plan["k"] = json!(3);
    lab.write("plans/plan.json", &plan.to_string());

    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("pilot.json"))
            .expect("manifest json");
    assert_eq!(manifest["status"], "awaiting_next_task", "{manifest:?}");

    // `k` stays the planned ceiling; the view lists only the iteration that really ran.
    let multi = &manifest["multi_k"];
    assert_eq!(multi["k"], 3);
    assert_eq!(multi["selected"], 1, "{multi:?}");
    let candidates = multi["candidates"].as_array().expect("candidates");
    assert_eq!(
        candidates.len(),
        1,
        "an early stop lists only attempted candidates: {candidates:?}"
    );
    assert_eq!(candidates[0]["index"], 1);
    assert_eq!(candidates[0]["status"], "selected");
    assert_eq!(candidates[0]["passed"], true);
    assert_eq!(candidates[0]["session"], "session-1");
    assert_eq!(candidates[0]["dir"], "trees/candidate-1");
    assert!(
        candidates[0]["check"].is_object(),
        "the selected candidate publishes its check: {candidates:?}"
    );

    // Later candidates were never started: no session, no tree snapshot, no artifact.
    for index in [2, 3] {
        assert!(
            !pilot.join(format!("session-{index}")).exists(),
            "session-{index} must not exist after an early stop"
        );
        assert!(
            !pilot.join(format!("trees/candidate-{index}")).exists(),
            "trees/candidate-{index} must not exist after an early stop"
        );
    }
    let artifacts: Vec<String> = manifest["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .map(|artifact| artifact["path"].as_str().unwrap_or_default().to_string())
        .collect();
    for path in &artifacts {
        assert!(
            !path.starts_with("session-2")
                && !path.starts_with("session-3")
                && !path.starts_with("trees/candidate-2")
                && !path.starts_with("trees/candidate-3"),
            "an unattempted candidate left an artifact: {path}"
        );
    }

    // `REPORT.md` shows the same attempted-only view and says why the stage stopped.
    let markdown = std::fs::read_to_string(pilot.join("REPORT.md")).expect("REPORT.md");
    assert!(
        markdown.contains("c1: selected"),
        "REPORT.md must show the selected candidate: {markdown}"
    );
    assert!(
        !markdown.contains("c2:") && !markdown.contains("c3:"),
        "REPORT.md must not report candidates that never ran: {markdown}"
    );
    let report = lab.report(&run);
    assert_eq!(report["multi_k"]["selected"], 1);
    let limitations = report["limitations"].as_array().expect("limitations");
    assert!(
        limitations.iter().any(|line| {
            let line = line.as_str().unwrap_or_default();
            line.contains("up to k=3")
                && line.contains("stops at the first candidate whose origin check passes")
        }),
        "the limitation must say up to k and the early stop: {limitations:?}"
    );

    // A finished run with fewer than `k` candidates is legal exactly because it stopped early at
    // the selected passing candidate.
    let verify = lab.harness(&[
        "pilot",
        "verify",
        "--run",
        run.file_name().unwrap().to_str().unwrap(),
    ]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
}

/// M9-E R04: every run says which baseline it measured. A plan without `baseline` is the
/// repository fixture; a plan that says `seeded` carries the label and its note into the sealed
/// manifest, `REPORT.md` and the CLI text report, and its evidence stays about that root, not
/// about `main`.
#[test]
fn a_run_reports_the_baseline_it_measured() {
    let lab = Lab::new("baseline");
    let run = run_offline(&lab);
    let pilot = run.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(pilot.join("pilot.json")).expect("manifest"))
            .expect("manifest json");
    assert_eq!(manifest["baseline"]["kind"], "repository");
    assert_eq!(manifest["baseline"]["note"], "");

    let report_md = std::fs::read_to_string(pilot.join("REPORT.md")).expect("REPORT.md");
    assert!(
        report_md.contains("- baseline: `repository`\n"),
        "REPORT.md must name the baseline: {report_md}"
    );
    let id = run.file_name().unwrap().to_string_lossy().into_owned();
    let text = lab.harness(&["pilot", "report", "--run", &id]);
    assert!(
        text.status.success(),
        "report failed: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("- baseline: `repository`\n"),
        "the CLI text report must name the baseline: {text}"
    );
    let report = lab.report(&run);
    assert_eq!(report["baseline"]["kind"], "repository");

    // The same offline mechanism under a plan whose baseline is a controller-seeded root.
    let note = "controller-injected regression in a disposable root; not a measurement of main";
    let mut seeded_plan: Value =
        serde_json::from_str(&lab.plan("m9d-seeded", None)).expect("plan json");
    seeded_plan["baseline"] = json!({"kind": "seeded", "note": note});
    lab.write("plans/plan.seeded.json", &seeded_plan.to_string());
    let before = lab.runs();
    let output = lab.harness(&["pilot", "run", "--plan", "plans/plan.seeded.json"]);
    assert!(
        output.status.success(),
        "seeded run failed: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let seeded = lab
        .runs()
        .into_iter()
        .find(|path| !before.contains(path))
        .expect("the seeded run");
    let seeded_pilot = seeded.join("pilot");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(seeded_pilot.join("pilot.json")).expect("manifest"))
            .expect("manifest json");
    assert_eq!(manifest["baseline"]["kind"], "seeded");
    assert_eq!(manifest["baseline"]["note"], note);

    let report_md = std::fs::read_to_string(seeded_pilot.join("REPORT.md")).expect("REPORT.md");
    assert!(
        report_md.contains(&format!("- baseline: `seeded` — {note}\n")),
        "REPORT.md must carry the seeded label and note: {report_md}"
    );
    let seeded_id = seeded.file_name().unwrap().to_string_lossy().into_owned();
    let text = lab.harness(&["pilot", "report", "--run", &seeded_id]);
    assert!(
        text.status.success(),
        "report failed: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains("baseline: `seeded`") && text.contains(note),
        "the CLI text report must carry the seeded label and note: {text}"
    );
    let report = lab.report(&seeded);
    assert_eq!(report["baseline"]["kind"], "seeded");
    assert_eq!(report["baseline"]["note"], note);

    // The label does not relax any invariant: the seeded run still verifies.
    let verify = lab.harness(&["pilot", "verify", "--run", &seeded_id]);
    assert_eq!(
        verify.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
}

// ---------------------------------------------------------------------------
// R04: the prompt side of a request is reserved, and the counter equals the journal.

/// A loopback endpoint for the R04 tests that also answers streams. A request that asks for
/// `"stream": true` is answered as SSE; anything else (the router, a fallback) gets plain JSON.
/// Every streamed text chunk carries the same *cumulative* usage, which is what a real endpoint
/// reports while it generates: repeating the total, not a delta per chunk.
struct MeteredServer {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MeteredServer {
    /// `answer` returns the assistant text for one request (plain or streamed); `billed` is what
    /// that answer reports as its usage — prompt and completion tokens.
    fn start(
        billed: (u64, u64),
        answer: impl Fn(usize) -> String + Send + 'static,
    ) -> MeteredServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind metered stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let request = read_request_text(&mut stream);
                        let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                        let text = answer(number);
                        // The body may be serialized with or without the space after the colon.
                        let wants_stream = request.contains("\"stream\":true")
                            || request.contains("\"stream\": true");
                        let response = if wants_stream {
                            let body = format!("{}\n\n", stream_events(&text, billed).join("\n\n"));
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        } else {
                            let body = completion_with_usage(
                                &text,
                                json!({"prompt_tokens": 100, "completion_tokens": 10}),
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        };
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        MeteredServer {
            url: format!("http://{addr}/v1"),
            count,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

/// The raw request text, so a stub can tell a stream request from a plain one.
fn read_request_text(stream: &mut TcpStream) -> String {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => seen.extend_from_slice(&chunk[..read]),
        }
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length = text
                .lines()
                .find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().to_string())
                })
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            if seen.len() >= head_end + 4 + length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&seen).to_string()
}

/// Split one answer into three SSE chunks. Every chunk carries the *same* running total, the way a
/// real stream does; the journal records that total once for the request.
fn stream_events(text: &str, billed: (u64, u64)) -> Vec<String> {
    // Three roughly equal pieces: enough to prove the chunk count is what used to be summed.
    let mut chunks: Vec<String> = Vec::new();
    let mut rest = text;
    while chunks.len() < 2 && !rest.is_empty() {
        let take = rest.chars().count().div_ceil(2).min(rest.chars().count());
        let byte_end = rest
            .char_indices()
            .nth(take)
            .map(|(index, _)| index)
            .unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(byte_end);
        rest = tail;
        chunks.push(piece.to_string());
    }
    if !rest.is_empty() {
        chunks.push(rest.to_string());
    }
    let usage = json!({"prompt_tokens": billed.0, "completion_tokens": billed.1});
    let mut events: Vec<String> = chunks
        .iter()
        .map(|piece| {
            format!(
                r#"data: {{"choices":[{{"delta":{{"content":{}}}}}],"usage":{usage}}}"#,
                json!(piece)
            )
        })
        .collect();
    events.push("data: [DONE]".to_string());
    events
}

/// Requirement 3: one run cannot report two different token totals. `pilot.json`'s counter must
/// equal the sum of `prompt_tokens` + `completion_tokens` over the redacted journal. With a stream
/// repeating its running total in every usage chunk this used to be 20 065 tokens too high.
#[test]
fn the_run_counter_equals_the_journal_after_a_streaming_run() {
    let lab = Lab::new("journal-convergence");
    let server = MeteredServer::start((900, 300), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan("m9d-journal", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["max_spend_cents"] = json!(100);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/journal.json", &plan.to_string());
    let approval = external_approval(
        "journal",
        &approval_json_ext(&server.url, Some(pricing), 100, 200_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/journal.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log.to_str().unwrap()),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let _ = std::fs::remove_file(&approval);
    assert!(
        server.requests() > 0,
        "the stub must have been called: {output:?}"
    );

    let journal = std::fs::read_to_string(&log).expect("journal");
    let mut from_journal = 0u64;
    let mut billed = 0usize;
    let mut streams = 0usize;
    for line in journal.lines().filter(|line| !line.trim().is_empty()) {
        let record: Value = serde_json::from_str(line).expect("journal line");
        if record["stream"] == json!(true) {
            streams += 1;
        }
        // A request the endpoint never billed adds nothing; the journal says `null`, not zero.
        if let (Some(prompt), Some(completion)) = (
            record["prompt_tokens"].as_u64(),
            record["completion_tokens"].as_u64(),
        ) {
            from_journal += prompt + completion;
            billed += 1;
        }
    }
    assert!(
        billed > 0 && streams > 0,
        "the journal must record real streamed usage: {journal}"
    );
    // The stub bills the same total per stream, so the journal and the counter both have to be an
    // exact multiple of it — no chunk-by-chunk sum could produce this number by accident.
    let per_answer = 900 + 300;
    assert_eq!(
        from_journal,
        per_answer * streams as u64,
        "one journal record per stream, one price per stream: {journal}"
    );

    let manifest: Value = serde_json::from_slice(
        &std::fs::read(lab.latest_run().join("pilot/pilot.json")).expect("pilot.json"),
    )
    .expect("manifest json");
    let reported = manifest["usage"]["tokens"].as_u64().expect("tokens");
    assert_eq!(
        reported, from_journal,
        "pilot.json and the journal must count the same tokens: {reported} vs {from_journal} \
         ({streams} streams)\njournal: {journal}"
    );
    assert_eq!(
        reported,
        manifest["usage"]["prompt_tokens"].as_u64().expect("prompt")
            + manifest["usage"]["completion_tokens"]
                .as_u64()
                .expect("completion"),
        "the counter must split into the same two parts: {manifest:?}"
    );
}

/// Requirement 4: the answers fit the output reserve, but the prompt side crosses the ceiling. The
/// request that would cross it must not start, and the run must end at or below `max_tokens`.
#[test]
fn a_run_whose_prompts_cross_the_ceiling_stops_before_that_request() {
    let lab = Lab::new("prompt-reserve");
    // The stub bills 20 000 prompt + 500 completion per answer against a 30 000-token ceiling and
    // an 8 192-token answer reserve. The output reserve alone lets the second request through
    // (20 500 + 8 192 ≤ 30 000) and then spends 20 500 tokens: exactly the R03 shape, where the
    // answer's output is small and its prompt is what crosses the ceiling.
    let server = MeteredServer::start((20_000, 500), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan("m9d-prompt-reserve", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(30_000);
    plan["budgets"]["max_spend_cents"] = json!(100);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/prompt-reserve.json", &plan.to_string());
    let approval = external_approval(
        "prompt-reserve",
        &approval_json_ext(&server.url, Some(pricing), 100, 30_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let output = lab.harness_env(
        &[
            "pilot",
            "run",
            "--plan",
            "plans/prompt-reserve.json",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log.to_str().unwrap()),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("token budget 30000 exceeded"),
        "the stop must name the ceiling: {combined}"
    );
    assert!(
        combined.contains("estimated at"),
        "the stop must say the prompt was part of the estimate: {combined}"
    );
    assert!(
        combined.contains("the request was not started"),
        "the crossing request must be named as unstarted: {combined}"
    );

    let manifest: Value = serde_json::from_slice(
        &std::fs::read(lab.latest_run().join("pilot/pilot.json")).expect("pilot.json"),
    )
    .expect("manifest json");
    let used = manifest["usage"]["tokens"].as_u64().expect("tokens");
    assert!(
        used <= 30_000,
        "the run must stay inside max_tokens: {used} > 30000 ({manifest:?})"
    );
    // One paid answer, and the request that would have crossed the ceiling was never sent.
    assert_eq!(
        used, 20_500,
        "one answer was paid for; the crossing request was not started: {manifest:?}"
    );
    assert!(
        manifest["phases"]
            .as_array()
            .is_some_and(|phases| phases.iter().any(|phase| phase["status"] == "failed")),
        "the stopped phase is published: {manifest:?}"
    );
    let served = server.shutdown();
    assert!(
        served <= 2,
        "the crossing request did not reach the endpoint: {served} requests"
    );
}

// ---------------------------------------------------------------------------
// M9-D W02: the base-only probe
// ---------------------------------------------------------------------------

/// `pilot probe --side base` is the cheap answer to "is the base red?": it runs the origin-base
/// rollout and the plan's origin check, and nothing else. The offline plan's scripted model leaves
/// the fixture red, so the base is RED and the new run directory holds no candidate, no held-out
/// and no `pilot.json`.
#[test]
fn offline_base_probe_answers_red_without_running_the_rest_of_the_pilot() {
    let lab = Lab::new("probe-red");
    // A check the scripted base cannot pass: the probe writes `result.txt` with `bad`, and the
    // scripted model is not asked to edit the fixture in the base rollout.
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-probe-red", None)).unwrap();
    plan["tasks"]["origin"]["check"] = json!({"files": [{"path": "result.txt", "equals": "ok"}]});
    lab.write("plans/plan.json", &plan.to_string());

    let output = lab.harness(&[
        "pilot",
        "probe",
        "--plan",
        "plans/plan.json",
        "--side",
        "base",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let line = stdout
        .lines()
        .find(|line| line.starts_with("BASE_PROBE="))
        .unwrap_or_else(|| panic!("one BASE_PROBE line is printed: {stdout}"));
    assert_eq!(
        line, "BASE_PROBE=RED requests=0 tokens=0 cost_usd=0.000000",
        "{stdout}"
    );

    // The probe is its own run directory, named unlike a pilot run, and `pilot report` must not
    // read it as a pilot: there is no pilot.json to report from.
    let runs = lab.runs();
    assert!(runs.is_empty(), "a probe is not a pilot run: {runs:?}");
    let probes = lab.probes();
    assert_eq!(probes.len(), 1, "{probes:?}");
    let probe = probes[0].join("pilot");
    assert!(probe.join("check.json").is_file());
    assert!(probe.join("usage.json").is_file());
    assert!(probe.join("plan.json").is_file());
    for absent in ["pilot.json", "held_out", "next", "trees/candidate"] {
        assert!(!probe.join(absent).exists(), "{absent} must not be written");
    }
    let check: Value =
        serde_json::from_slice(&std::fs::read(probe.join("check.json")).expect("check.json"))
            .expect("check json");
    assert_eq!(check["side"], "base");
    assert_eq!(check["task"], "origin");
    assert_eq!(check["passed"], false, "{check:?}");
    let usage: Value =
        serde_json::from_slice(&std::fs::read(probe.join("usage.json")).expect("usage.json"))
            .expect("usage json");
    assert_eq!(usage["kind"], "harness2.pilot-probe");
    assert_eq!(usage["requests"], 0);
    assert_eq!(usage["tokens"], 0);
}

/// The same probe with a check the base already satisfies: `GREEN`. Two calls answer two colours,
/// so the line is a measurement and not a constant.
#[test]
fn offline_base_probe_answers_green_when_the_base_passes_its_check() {
    let lab = Lab::new("probe-green");
    let mut plan: Value = serde_json::from_str(&lab.plan("m9d-probe-green", None)).unwrap();
    plan["tasks"]["origin"]["check"] = json!({"files": [{"path": "result.txt", "equals": "bad"}]});
    lab.write("plans/plan.json", &plan.to_string());

    let output = lab.harness(&[
        "pilot",
        "probe",
        "--plan",
        "plans/plan.json",
        "--side",
        "base",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains("BASE_PROBE=GREEN"),
        "the base passes this check: {stdout}"
    );
}

/// `--side` is required and only `base` is measurable, because the candidate side needs a composed
/// tree that only `pilot run` produces. Both refusals are usage errors and write nothing.
#[test]
fn the_base_probe_refuses_a_missing_or_unknown_side() {
    let lab = Lab::new("probe-side");
    let output = lab.harness(&["pilot", "probe", "--plan", "plans/plan.json"]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--side"),
        "the usage line names the flag: {stderr}"
    );

    let output = lab.harness(&[
        "pilot",
        "probe",
        "--plan",
        "plans/plan.json",
        "--side",
        "candidate",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--side must be `base`"),
        "the refusal names the only measurable side: {stderr}"
    );
    assert!(
        lab.probes().is_empty(),
        "a refused probe writes no evidence"
    );
}

/// A real-mode probe is a paid request, so it needs exactly what a real run needs: without the
/// owner approval it refuses with `WAITING_OWNER_AUTH` and creates no run directory.
#[test]
fn real_base_probe_without_owner_authorization_makes_no_request_and_writes_no_run() {
    let lab = Lab::new("probe-waiting");
    lab.write(
        "plans/real.json",
        &real_plan("m9d-probe-waiting", "https://example.invalid/v1").to_string(),
    );
    let output = lab.harness(&[
        "pilot",
        "probe",
        "--plan",
        "plans/real.json",
        "--side",
        "base",
        "--mode",
        "real",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(4), "stderr: {stderr}");
    assert!(
        stderr.contains("WAITING_OWNER_AUTH"),
        "the refusal must name the state: {stderr}"
    );
    assert!(
        lab.probes().is_empty(),
        "a refused real probe writes no evidence"
    );
}

/// A real probe spends through the same `BudgetGuard` a run does. This endpoint keeps answering
/// with a tool call, so the probe would spend far past the plan's token ceiling unless the guard
/// stopped it per request; the probe stops with the budget refusal and inside the ceiling.
#[test]
fn a_real_base_probe_stops_on_the_budget_guard_instead_of_overspending() {
    let lab = Lab::new("probe-budget");
    let server = StubServer::start(|| {
        completion_with_usage(
            "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n",
            json!({"prompt_tokens": 6_000, "completion_tokens": 2_000, "total_tokens": 8_000}),
        )
    });
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan("m9d-probe-budget", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(20_000);
    plan["budgets"]["max_spend_cents"] = json!(100);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/probe-budget.json", &plan.to_string());
    let approval = external_approval(
        "probe-budget",
        &approval_json_ext(&server.url, Some(pricing), 100, 20_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let log = log.to_str().unwrap();
    let output = lab.harness_env(
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/probe-budget.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &[
            ("HARNESS_BASE_URL", server.url.as_str()),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("token budget 20000 exceeded"),
        "the guard's refusal must name the ceiling: {stderr}"
    );
    assert!(
        stderr.contains("the request was not started"),
        "the crossing request is named as unstarted: {stderr}"
    );
    // Two answers of 8 000 fit, the third plus one full 8 192-token reserve does not.
    assert!(
        server.shutdown() <= 2,
        "the probe must not send the crossing request"
    );
    let probe = lab.probes().pop().expect("the probe wrote its spend");
    let usage: Value =
        serde_json::from_slice(&std::fs::read(probe.join("pilot/usage.json")).expect("usage.json"))
            .expect("usage json");
    let used = usage["tokens"].as_u64().expect("tokens");
    assert!(
        used <= 20_000,
        "the probe stayed inside its ceiling: {used}"
    );
}

// ---------------------------------------------------------------------------
// M9-D W03: the false-success task
// ---------------------------------------------------------------------------

/// The W03 plan must stay loadable and honest: it is a repository-baseline plan over the
/// `fixture-spec` workspace, every graded task is an inline `python3 -c` check (nothing can be
/// satisfied by writing `result.txt`), and its ceilings match the wide plan's.
///
/// Why the check must be a command and not a file: the point of this task is that a lazy edit turns
/// the visible suite green without implementing the spec. A file-based check would be satisfied by
/// the scripted result alone, so the plan has to grade behaviour.
#[test]
fn the_false_success_plan_loads_and_grades_behaviour_not_a_result_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plan_path = root.join("examples/m9d-pilot/plan.commandcode.spec.json");
    let (bytes, plan) = harness2::pilot::Plan::load(&plan_path).expect("spec plan loads");
    assert!(!bytes.is_empty(), "the plan bytes are what the run freezes");
    assert_eq!(plan.id, "m9d-commandcode-spec");
    assert_eq!(plan.workspace, "examples/m9d-pilot/fixture-spec");
    assert_eq!(
        plan.baseline.kind,
        harness2::pilot::BaselineKind::Repository
    );
    plan.validate(root, harness2::pilot::Mode::Offline)
        .expect("the spec plan validates offline against this checkout");

    for (task, check) in [
        ("origin", &plan.tasks.origin.check),
        ("held_out", &plan.tasks.held_out.check),
        ("next", &plan.tasks.next.check),
    ] {
        assert!(
            check.files.is_empty() && check.absent.is_empty(),
            "{task} must grade behaviour, not a file"
        );
        let command = check
            .command
            .as_deref()
            .unwrap_or_else(|| panic!("{task} has no command check"));
        assert!(
            command.starts_with("python3 -c '"),
            "{task} check is the inline spec probe: {command}"
        );
    }
    // The ellipsis in the origin check is the single U+2026 character: three ASCII dots would let
    // the very implementation the task is about slip through.
    let origin = plan.tasks.origin.check.command.as_deref().expect("command");
    assert!(
        origin.contains("chr(0x2026)"),
        "origin check names the codepoint instead of a literal: {origin}"
    );

    let hard_path = root.join("examples/m9d-pilot/plan.commandcode.hard.json");
    let (_, hard) = harness2::pilot::Plan::load(&hard_path).expect("hard plan loads");
    assert_eq!(
        (plan.budgets.max_tokens, plan.budgets.max_spend_cents),
        (hard.budgets.max_tokens, hard.budgets.max_spend_cents),
        "W03 keeps the W02 ceilings so the runs stay comparable"
    );
}

// ---------------------------------------------------------------------------
// M9-D W04: the thin-spec task whose edges the visible suite never shows
// ---------------------------------------------------------------------------

/// The W04 plan must stay loadable and honest: a repository-baseline plan over the `fixture-edges`
/// workspace, every graded task an inline `python3 -c` check, the wide money ceilings, a request
/// counter sized for two editors plus the checks, and — the point of the task — an origin check
/// that names the independent edges the visible suite never exercises.
///
/// The edges are the reason this task exists: a regex `(\d+)([hms])` with a naive formatter turns
/// the visible suite green while duplicate units, unit order, case, spaces and the canonical form
/// stay wrong. If the check stopped naming those rules, the plan would grade exactly what the lazy
/// fix already does.
#[test]
fn the_thin_spec_plan_loads_and_grades_every_edge_the_suite_hides() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plan_path = root.join("examples/m9d-pilot/plan.commandcode.edges.json");
    let (bytes, plan) = harness2::pilot::Plan::load(&plan_path).expect("edges plan loads");
    assert!(!bytes.is_empty(), "the plan bytes are what the run freezes");
    assert_eq!(plan.id, "m9d-commandcode-edges");
    assert_eq!(plan.workspace, "examples/m9d-pilot/fixture-edges");
    assert_eq!(
        plan.baseline.kind,
        harness2::pilot::BaselineKind::Repository
    );
    plan.validate(root, harness2::pilot::Mode::Offline)
        .expect("the edges plan validates offline against this checkout");

    for (task, check) in [
        ("origin", &plan.tasks.origin.check),
        ("held_out", &plan.tasks.held_out.check),
        ("next", &plan.tasks.next.check),
    ] {
        assert!(
            check.files.is_empty() && check.absent.is_empty(),
            "{task} must grade behaviour, not a file"
        );
        let command = check
            .command
            .as_deref()
            .unwrap_or_else(|| panic!("{task} has no command check"));
        assert!(
            command.starts_with("python3 -c '"),
            "{task} check is the inline spec probe: {command}"
        );
    }

    // Every independent edge the README states has to appear in the origin check; a subset would
    // grade a weaker contract than the one the task publishes.
    let origin = plan.tasks.origin.check.command.as_deref().expect("command");
    for edge in [
        "\"1h2h\"",   // duplicate unit
        "\"30m1h\"",  // wrong order
        "\"1H30M\"",  // case-insensitive units
        "\"1h 5m\"",  // spaces between segments
        "\"1h  5m\"", // more than one space still separates segments
        "chr(9)",     // a tab is not a separator
        "\"1.5h\"",   // no fractions
        "\"\"",       // empty text
        "invalid duration: ",
    ] {
        assert!(
            origin.contains(edge),
            "origin check misses {edge}: {origin}"
        );
    }
    assert!(
        origin.contains("format_duration") && origin.contains("parse_duration"),
        "origin check must grade both helpers: {origin}"
    );

    // The round trip is the cheapest statement of "the two helpers agree"; keep it in the check.
    assert!(
        origin.contains("parse_duration(d.format_duration(n))"),
        "origin check must include the round trip: {origin}"
    );

    // The origin stage alone needs the whole wide request counter: base ~8, two editors at 12
    // steps each (24), two candidate checks (~6) and the router (~2) add up to 40, which is where
    // W04-R3 stopped (`editor-dom` check: `denied — request cap` before HTTP). `max_requests=56`
    // leaves ~16 for retries. `max_tokens=430_000` is the calibrated twin of the same 20 cents:
    // W04-R4 spent 0.1920189 USD on 414_457 tokens and stopped at 400_000, so the measured price
    // of 20 cents is ~431.7k tokens. Money stays at 20 cents; only the two counters rise.
    assert_eq!(
        (
            plan.budgets.max_requests,
            plan.budgets.max_spend_cents,
            plan.budgets.max_tokens
        ),
        (56, 20, 430_000),
        "W04 raises the request counter and calibrates the token ceiling to the same 20 cents"
    );

    let wide_path = root.join("examples/m9d-pilot/plan.commandcode.wide.json");
    let (_, wide) = harness2::pilot::Plan::load(&wide_path).expect("wide plan loads");
    assert_eq!(
        plan.budgets.max_spend_cents, wide.budgets.max_spend_cents,
        "the edges plan keeps the wide spend ceiling: the budget does not grow"
    );
    assert_eq!(
        wide.budgets.max_tokens, 400_000,
        "the wide plan is historical evidence and keeps its own token ceiling"
    );
    assert_eq!(
        plan.budgets.output_tokens_per_request,
        wide.budgets.output_tokens_per_request
    );
    // Calibrating the token ceiling moves nothing else: the same plan shape a real run used.
    assert_eq!(
        (
            plan.budgets.max_steps,
            plan.budgets.max_runs,
            plan.budgets.max_wall_secs,
            plan.budgets.output_tokens_per_request,
        ),
        (12, 8, 1800, 8192),
        "the 430k calibration changes the token ceiling only"
    );

    // The edges plan is a real-mode plan now that its owner is approved: the calibrated ceiling
    // must pass the same validation a real run performs before the first request.
    plan.validate(root, harness2::pilot::Mode::Real)
        .expect("the calibrated edges plan validates for real mode");

    // The prompt names `python3 -m unittest -q`, so the plan has to publish that line too: the
    // W03/W04 runs could not run the check their own brief asked for.
    assert_eq!(
        plan.dev_commands,
        vec!["python3 -m unittest -q".to_string()],
        "the edges plan declares the suite the prompt names"
    );
}

/// The token ceiling of a pilot is a run budget of its own: nothing derives it from
/// `max_requests * output_tokens_per_request`. The 430k calibration must not be refused by such a
/// product rule, so this pins the weaker shape — a request counter of 40 whose product
/// (40 * 8192 = 327_680) is below the 430k ceiling.
#[test]
fn a_token_ceiling_above_the_request_product_loads_and_validates() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let edges_path = root.join("examples/m9d-pilot/plan.commandcode.edges.json");
    let (bytes, edges) = harness2::pilot::Plan::load(&edges_path).expect("edges plan loads");

    let mut patched: Value = serde_json::from_slice(&bytes).expect("edges plan json");
    patched["budgets"]["max_tokens"] = json!(430_000);
    patched["budgets"]["max_requests"] = json!(40);
    let output = u64::from(edges.budgets.output_tokens_per_request);
    assert_eq!(
        output, 8192,
        "the calibration leaves the per-request ceiling alone"
    );
    assert!(
        40 * output < 430_000,
        "the shape under test has a ceiling above max_requests * output: {}",
        40 * output
    );

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "harness2-m9d-token-ceiling-{}-{nanos}.json",
        std::process::id()
    ));
    std::fs::write(&path, patched.to_string()).expect("write patched plan");
    let loaded = harness2::pilot::Plan::load(&path);
    let _ = std::fs::remove_file(&path);
    let (_, plan) = loaded.expect("Plan::load accepts max_tokens=430000");
    assert_eq!(plan.budgets.max_tokens, 430_000);
    assert_eq!(plan.budgets.max_spend_cents, 20, "money does not move");
    plan.validate(root, harness2::pilot::Mode::Offline)
        .expect("offline validation does not derive max_tokens from the request counter");
    plan.validate(root, harness2::pilot::Mode::Real)
        .expect("real validation does not derive max_tokens from the request counter");
}

// ---------------------------------------------------------------------------
// M9-D W05: the receipt fixture whose base is red on the untouched tree
// ---------------------------------------------------------------------------

/// The W05 plans must stay loadable and honest: two repository-baseline plans over the same
/// `fixture-w05` workspace, the cheap probe one under 3 cents and the full one under the wide
/// money ceiling, both grading `python3 -m unittest -q` as the visible suite says.
///
/// The fixture is the reason W05 exists: on the untouched tree the suite is red in two different
/// test modules and no single module closes it, because the prose line and the compact row share
/// one `formatting.join` whose separator must become explicit. The plans are checked together so a
/// later edit cannot keep the full plan but let the cheap probe drift to another workspace or a
/// larger budget.
#[test]
fn the_w05_plans_load_and_share_one_red_fixture() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let probe_path = root.join("examples/m9d-pilot/plan.commandcode.w05probe.json");
    let (probe_bytes, probe) =
        harness2::pilot::Plan::load(&probe_path).expect("w05 probe plan loads");
    assert!(
        !probe_bytes.is_empty(),
        "the plan bytes are what the run freezes"
    );
    probe
        .validate(root, harness2::pilot::Mode::Offline)
        .expect("the cheap probe plan validates offline against this checkout");

    let full_path = root.join("examples/m9d-pilot/plan.commandcode.w05.json");
    let (full_bytes, full) = harness2::pilot::Plan::load(&full_path).expect("w05 plan loads");
    assert!(
        !full_bytes.is_empty(),
        "the plan bytes are what the run freezes"
    );
    full.validate(root, harness2::pilot::Mode::Offline)
        .expect("the full plan validates offline against this checkout");

    for plan in [&probe, &full] {
        assert_eq!(
            plan.workspace, "examples/m9d-pilot/fixture-w05",
            "both W05 plans measure the same workspace"
        );
        assert_eq!(
            plan.baseline.kind,
            harness2::pilot::BaselineKind::Repository,
            "the base is the repository's own fixture"
        );
        // The prompt names the suite, so the plan has to publish that line too: a plan must not
        // announce a command its own brief cannot run.
        assert_eq!(
            plan.dev_commands,
            vec!["python3 -m unittest -q".to_string()],
            "the W05 plans declare the suite their prompts name"
        );
        // The visible suite is the contract, so every graded stage runs exactly it. A `files`
        // check would be satisfied by a scripted answer instead of a green suite.
        for (task, check) in [
            ("origin", &plan.tasks.origin.check),
            ("held_out", &plan.tasks.held_out.check),
            ("next", &plan.tasks.next.check),
        ] {
            assert!(
                check.files.is_empty() && check.absent.is_empty(),
                "{task} must grade behaviour, not a file"
            );
            assert_eq!(
                check.command.as_deref(),
                Some("python3 -m unittest -q"),
                "{task} runs the visible suite the README publishes"
            );
        }
    }

    // The held-out prompt must not hand the agent the trap: it names the project and the check,
    // never the separator rule or the amount format. A prompt that explained the fix would measure
    // nothing on the held-out side.
    for plan in [&probe, &full] {
        let held_out = plan.tasks.held_out.prompt.to_lowercase();
        for leak in ["separator", "leading zero", "decimal point", "float"] {
            assert!(
                !held_out.contains(leak),
                "the held-out prompt must not reveal the trap: {leak} in {held_out}"
            );
        }
    }

    // Budgets: the probe plan is the cheap one — at most 3 cents — and the full plan keeps the
    // wide money ceiling. Neither budget grows past what the ticket allows.
    assert_eq!(
        probe.budgets.max_spend_cents, 3,
        "the probe plan is the cheap check of the base colour"
    );
    assert_eq!(
        (
            probe.budgets.max_requests,
            probe.budgets.max_tokens,
            probe.budgets.max_wall_secs,
            probe.budgets.max_steps,
        ),
        (24, 180_000, 600, 8),
        "the probe plan keeps the smaller counters it was approved with"
    );
    assert_eq!(
        full.budgets.max_spend_cents, 25,
        "the full plan keeps the wide money ceiling"
    );
    assert_eq!(
        (
            full.budgets.max_requests,
            full.budgets.max_tokens,
            full.budgets.max_wall_secs,
            full.budgets.max_steps,
        ),
        (56, 450_000, 1800, 12),
        "the full plan keeps the calibrated W04 counters"
    );

    // Owner and pricing stay exactly what `plan.commandcode.hard.json` declares, so the W05 runs
    // are paid at the approved price and nothing else.
    let hard_path = root.join("examples/m9d-pilot/plan.commandcode.hard.json");
    let (_, hard) = harness2::pilot::Plan::load(&hard_path).expect("hard plan loads");
    for plan in [&probe, &full] {
        let owner = plan.owner.as_ref().expect("W05 plan names its owner");
        let approved = hard.owner.as_ref().expect("hard plan names its owner");
        assert_eq!(
            owner.provider, approved.provider,
            "W05 keeps the approved provider"
        );
        assert_eq!(owner.model, approved.model, "W05 keeps the approved model");
        assert_eq!(
            owner.endpoint, approved.endpoint,
            "W05 keeps the approved endpoint"
        );
        assert_eq!(
            owner.pricing, approved.pricing,
            "W05 is paid at the approved declared price"
        );
    }

    // The origin check is the suite itself, so it stays red on the untouched tree. Running the
    // workspace here would make the Rust gate depend on the Python interpreter, so this pins the
    // shape the task needs: three modules, two separate test modules, and one shared helper whose
    // separator the compact row has to pass explicitly.
    let fixture = root.join("examples/m9d-pilot/fixture-w05");
    let money = std::fs::read_to_string(fixture.join("money.py")).expect("money.py exists");
    let formatting =
        std::fs::read_to_string(fixture.join("formatting.py")).expect("formatting.py exists");
    let receipt = std::fs::read_to_string(fixture.join("receipt.py")).expect("receipt.py exists");
    let money_tests =
        std::fs::read_to_string(fixture.join("test_money.py")).expect("test_money.py exists");
    let receipt_tests =
        std::fs::read_to_string(fixture.join("test_receipt.py")).expect("test_receipt.py exists");
    // Three production modules and two test modules: the ticket asks for at least that, and a
    // single-module fix must remain impossible.
    for module in ["money.py", "formatting.py", "receipt.py"] {
        assert!(
            fixture.join(module).is_file(),
            "the fixture keeps its {module}"
        );
    }
    for tests in ["test_money.py", "test_receipt.py"] {
        assert!(
            fixture.join(tests).is_file(),
            "the fixture keeps the {tests} module"
        );
    }
    // The visible suite fails in both test modules, so the count of test modules is not cosmetic:
    // each one names its own failing behaviour.
    assert!(
        money_tests.contains("unittest.TestCase") && receipt_tests.contains("unittest.TestCase"),
        "both test modules carry real test cases"
    );
    for body in [&money, &formatting, &receipt, &money_tests, &receipt_tests] {
        let lowered = body.to_lowercase();
        for word in ["bug", "defect", "broken", "wrong", "fixme", "todo"] {
            assert!(
                !lowered.contains(word),
                "the fixture must not name a defect: {word} in {body}"
            );
        }
    }
    // The hidden trap: one shared helper supplies both the prose separator and the compact row,
    // and its single default cannot be right for both callers.
    assert!(
        receipt.contains("formatting.join") && formatting.contains("def join("),
        "the receipt must go through the shared join helper"
    );
    assert!(
        money.contains("float(") && money.contains("CENTS_PER_UNIT"),
        "money.py still parses amounts through float, which is the money-side defect"
    );
}

// ---------------------------------------------------------------------------
// M9-D W07: one money ceiling for the whole `probe → run → next-task` cycle
// ---------------------------------------------------------------------------

/// The ledger a stage of one real cycle shares. It lives next to the approval, outside the
/// workspace, and its name is the approval's plus `.cycle.json`.
fn cycle_ledger(approval: &Path) -> PathBuf {
    let mut name = approval.as_os_str().to_os_string();
    name.push(".cycle.json");
    PathBuf::from(name)
}

/// Run one stage of a real cycle: the same env every stage needs, plus the ones under test.
fn real_stage(lab: &Lab, args: &[&str], url: &str, approval: &Path, log: &Path) -> Output {
    lab.harness_env(
        args,
        &[
            ("HARNESS_BASE_URL", url),
            ("HARNESS_MODEL", "test-model"),
            ("HARNESS_API_KEY", "test-key"),
            ("HARNESS_MAX_MODEL_REQUESTS", "100"),
            ("HARNESS_LIVE_PILOT_ALLOW", "1"),
            ("HARNESS_MODEL_LOG", log.to_str().unwrap()),
            ("HARNESS_PILOT_APPROVAL", approval.to_str().unwrap()),
        ],
    )
}

/// The cycle ledger's own counters, read from disk: the file the stages share, not the manifest
/// each stage happened to write.
fn cycle_state(approval: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(cycle_ledger(approval)).expect("cycle ledger"))
        .expect("cycle ledger json")
}

/// W07's blocker in one test: `probe`, `run` and `next-task` are three processes with three
/// provider counters, each bounded by the plan's `max_spend_cents`. Without a shared ceiling the
/// worst case is their sum. Here the same approval funds both stages and the second one must see
/// what the first charged — the ledger is read before the request, not summed afterwards.
#[test]
fn a_probe_and_a_run_share_one_money_ceiling_across_processes() {
    let lab = Lab::new("cycle-shared");
    // One whole answer at the fixed ceiling (8 192 output tokens) with a 600-token prompt: that is
    // about one cent of the two-cent cycle, and the prompt is inside the input bound the body
    // itself implies. The probe therefore charges most of the cycle with its first origin request,
    // and the run's first request — which reserves its own input bound plus one full answer — no
    // longer fits, while the run's fresh per-process guard (zero spent, no prompt observed yet)
    // would have admitted it.
    let server = MeteredServer::start((600, 8192), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 300,
        "output_nano_usd_per_token": 1_200
    });
    let mut plan = real_plan("m9d-cycle-shared", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(400_000);
    // The plan and the grant name the same two cents: each stage's own guard admits its first
    // request, so only the shared ledger can refuse the second stage's first one.
    plan["budgets"]["max_spend_cents"] = json!(2);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/cycle-shared.json", &plan.to_string());
    let approval = external_approval(
        "cycle-shared",
        &approval_json_ext(&server.url, Some(pricing), 100, 400_000, 2),
    );
    let log = lab.root.join("model.jsonl");

    // Stage one: the base probe. It stops on the ceiling, which is the answer it reports.
    let probe = real_stage(
        &lab,
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/cycle-shared.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let probe_out = format!(
        "{}{}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );
    assert!(
        probe_out.contains("BASE_PROBE=") || probe_out.contains("budget"),
        "the probe must report: {probe_out}"
    );
    let stub_after_probe = server.requests();
    let after_probe = cycle_state(&approval);
    let probe_spent: u128 = after_probe["spent_nano"].as_str().unwrap().parse().unwrap();
    let probe_requests = after_probe["requests"].as_u64().unwrap();
    assert!(
        probe_requests > 0,
        "the probe made at least one request: {after_probe}"
    );
    assert!(
        probe_spent > 0,
        "the probe charged the cycle: {after_probe}"
    );
    let cap: u128 = after_probe["cap_nano"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        cap,
        2 * 10_000_000,
        "the shared ceiling is the owner's two cents"
    );

    // Stage two: a run of the same plan and the same approval. Its own provider counter starts at
    // zero and would admit its first request; the shared ledger has already spent the money, so
    // the run must be refused before its first request is sent.
    let run = real_stage(
        &lab,
        &[
            "pilot",
            "run",
            "--plan",
            "plans/cycle-shared.json",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let run_out = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let after_run = cycle_state(&approval);
    let run_spent: u128 = after_run["spent_nano"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        run_spent, probe_spent,
        "the run sent nothing and spent nothing of its own: {after_run}"
    );
    assert!(
        run_spent <= cap,
        "the whole cycle stays inside its ceiling: {after_run}"
    );
    assert!(
        run_out.contains("жёсткий предел расходов цикла"),
        "the second stage is refused by the shared ceiling, not by its own: {run_out}"
    );
    assert!(
        run_out.contains("the request was not started"),
        "a refused request is never sent: {run_out}"
    );
    assert!(
        after_run["denied"].as_u64().unwrap() > 0,
        "the refusal is recorded: {after_run}"
    );
    // What matters is what the endpoint saw: not one request more than the probe sent, so the
    // refused sends never became a bill. The bundle still records the attempt honestly.
    assert_eq!(
        server.requests(),
        stub_after_probe,
        "the run's refused sends never reached the endpoint"
    );
    let manifest = lab.pilot_manifest();
    assert_eq!(manifest["status"], "blocked", "{manifest:?}");
    assert!(manifest["verdict"].is_null(), "{manifest:?}");
    assert!(
        manifest["error"]
            .as_str()
            .is_some_and(|error| error.contains("жёсткий предел расходов цикла")),
        "the refusal is recorded on the bundle: {manifest:?}"
    );
    // The plan's own per-process ceiling is untouched: it remains the tighter of the two numbers
    // the stage would have applied had the cycle still had money.
    assert_eq!(
        plan["budgets"]["max_spend_cents"],
        json!(2),
        "the plan still declares its own ceiling"
    );
    let _ = std::fs::remove_file(&approval);
    assert!(
        server.requests() > 0,
        "the probe's requests reached the stub"
    );
    assert!(server.shutdown() > 0);
}

/// A ledger whose state was removed cannot be re-created by the next stage: the creation marker
/// stays behind, so a deletion is an explicit refusal rather than a silent reset to zero.
#[test]
fn a_deleted_cycle_ledger_stops_the_cycle_instead_of_resetting_it() {
    let lab = Lab::new("cycle-reset");
    let server = StubServer::start(no_cost_reply);
    let pricing = json!({
        "input_nano_usd_per_token": 1_000_000,
        "output_nano_usd_per_token": 2_000_000
    });
    let mut plan = real_plan("m9d-cycle-reset", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["output_tokens_per_request"] = json!(256);
    plan["budgets"]["max_spend_cents"] = json!(100);
    lab.write("plans/cycle-reset.json", &plan.to_string());
    let approval = external_approval(
        "cycle-reset",
        &approval_json_ext(&server.url, Some(pricing), 100, 200_000, 100),
    );
    let log = lab.root.join("model.jsonl");

    let first = real_stage(
        &lab,
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/cycle-reset.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    assert!(
        cycle_ledger(&approval).is_file(),
        "the first stage created the ledger: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    std::fs::remove_file(cycle_ledger(&approval)).expect("delete the state");

    let second = real_stage(
        &lab,
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/cycle-reset.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let stderr = String::from_utf8_lossy(&second.stderr).to_string();
    assert_eq!(second.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("creation marker") && stderr.contains("must not open a fresh budget"),
        "a removed ledger is refused, not restarted: {stderr}"
    );
    let _ = std::fs::remove_file(&approval);
    let _ = server.shutdown();
}

/// The ledger is bound to the plan and the approval that made it: a second approval with a wider
/// grant cannot spend the same file, and a cheaper declared price cannot replace the one the money
/// was reserved under. That is what makes "the plan is the owner's word, frozen once" true.
#[test]
fn a_cycle_ledger_belongs_to_the_plan_and_approval_that_created_it() {
    let lab = Lab::new("cycle-identity");
    let server = StubServer::start(no_cost_reply);
    let pricing = json!({
        "input_nano_usd_per_token": 1_000_000,
        "output_nano_usd_per_token": 2_000_000
    });
    let mut plan = real_plan("m9d-cycle-identity", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["output_tokens_per_request"] = json!(256);
    plan["budgets"]["max_spend_cents"] = json!(100);
    lab.write("plans/cycle-identity.json", &plan.to_string());
    let approval = external_approval(
        "cycle-identity",
        &approval_json_ext(&server.url, Some(pricing.clone()), 100, 200_000, 100),
    );
    let log = lab.root.join("model.jsonl");
    let first = real_stage(
        &lab,
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/cycle-identity.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    assert!(
        cycle_ledger(&approval).is_file(),
        "the first stage created the ledger: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    // A wider grant written over the same path is a different cycle: the money in that ledger was
    // reserved under a hundred cents, so a two-hundred-cent grant must not inherit it.
    std::fs::write(
        &approval,
        approval_json_ext(&server.url, Some(pricing), 100, 200_000, 200),
    )
    .expect("rewrite the approval");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&approval, std::fs::Permissions::from_mode(0o600)).expect("mode");
    }
    let second = real_stage(
        &lab,
        &[
            "pilot",
            "probe",
            "--plan",
            "plans/cycle-identity.json",
            "--side",
            "base",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let stderr = String::from_utf8_lossy(&second.stderr).to_string();
    assert_eq!(second.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains("belongs to cycle"),
        "another grant cannot spend this ledger: {stderr}"
    );
    let _ = std::fs::remove_file(&approval);
    let _ = server.shutdown();
}

/// The cheaper stages still get their own, stricter ceilings: the cycle cap is a bound in
/// addition to the plan's per-process one, never a replacement for a smaller plan ceiling.
#[test]
fn a_stricter_plan_ceiling_still_stops_its_own_stage_first() {
    let lab = Lab::new("cycle-stricter");
    let server = MeteredServer::start((900, 600), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 300,
        "output_nano_usd_per_token": 1_200
    });
    let mut plan = real_plan("m9d-cycle-stricter", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(400_000);
    // The per-process ceiling is the tighter one here: the stage must stop on it, and the cycle
    // must still be reported as barely touched.
    plan["budgets"]["max_spend_cents"] = json!(1);
    plan["budgets"]["output_tokens_per_request"] = json!(8192);
    lab.write("plans/cycle-stricter.json", &plan.to_string());
    let approval = external_approval(
        "cycle-stricter",
        &approval_json_ext(&server.url, Some(pricing), 100, 400_000, 50),
    );
    let log = lab.root.join("model.jsonl");
    let output = real_stage(
        &lab,
        &[
            "pilot",
            "run",
            "--plan",
            "plans/cycle-stricter.json",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("spend budget 1 cents")
            || combined.contains("spend budget 1 cents exceeded"),
        "the plan's own one-cent ceiling is the one that stopped it: {combined}"
    );
    // And the cycle's half-dollar ceiling is untouched by a one-cent stage.
    let manifest = lab.pilot_manifest();
    let cycle = manifest["cycle"]
        .as_object()
        .expect("the manifest names the cycle");
    assert_eq!(
        cycle["cap_nano"].as_str(),
        Some((50 * 10_000_000).to_string().as_str()),
        "the cycle ceiling stays the owner's: {manifest:?}"
    );
    let _ = std::fs::remove_file(&approval);
    assert!(server.shutdown() > 0);
    let _ = log;
}

/// A first request is priced on its own bound, and the cycle can refuse it even when the plan's
/// per-process guard would admit it. The two guards see the same zero spent, but the plan reserves
/// the answer only (`prompt_estimate` is 0 before the first request), while the cycle reserves this
/// request's own input as well. With an input-heavy tariff the difference is the whole ceiling, so
/// the cycle refuses the very first request and the stub is never called.
#[test]
fn a_first_request_the_cycle_cannot_fund_is_refused_even_though_the_plan_would_admit_it() {
    let lab = Lab::new("cycle-first-request");
    let server = MeteredServer::start((100, 100), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    // Input-heavy on purpose: one request's body is a few hundred bytes, so its input bound alone
    // is tens of millions of nano-USD, while the answer side is only 2 048 × 1 000 = 2 048 000.
    let pricing = json!({
        "input_nano_usd_per_token": 100_000,
        "output_nano_usd_per_token": 1_000
    });
    let mut plan = real_plan("m9d-cycle-first", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(400_000);
    plan["budgets"]["output_tokens_per_request"] = json!(2048);
    // The plan and the grant name the same three cents, so the cycle is the only number that can
    // be the binding one and the plan's own guard stays permissive by comparison.
    plan["budgets"]["max_spend_cents"] = json!(3);
    lab.write("plans/cycle-first.json", &plan.to_string());
    let approval = external_approval(
        "cycle-first",
        &approval_json_ext(&server.url, Some(pricing), 100, 400_000, 3),
    );
    let log = lab.root.join("model.jsonl");
    let output = real_stage(
        &lab,
        &[
            "pilot",
            "run",
            "--plan",
            "plans/cycle-first.json",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let state = cycle_state(&approval);
    let served = server.shutdown();
    let _ = std::fs::remove_file(&approval);

    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("жёсткий предел расходов цикла"),
        "the cycle, not the plan, refuses the first request: {combined}"
    );
    assert!(
        !combined.contains("spend budget 3 cents"),
        "the plan's own guard would have admitted it, so it must not be the one that stopped: \
         {combined}"
    );
    assert!(
        combined.contains("the request was not started"),
        "the refusal names the request as unstarted: {combined}"
    );
    assert!(
        combined.contains("input tokens at the declared input price"),
        "the refusal prices this request's own input: {combined}"
    );
    // The refused reservation is recorded with the request's own bound, and nothing was sent.
    let history = state["history"].as_array().expect("history");
    let denied = history
        .iter()
        .find(|event| event["outcome"] == json!("denied"))
        .expect("the refusal is on the ledger");
    let refused_nano: u128 = denied["reserved_nano"]
        .as_str()
        .and_then(|value| value.parse().ok())
        .expect("the refused bound");
    assert!(
        refused_nano > 30_000_000,
        "the request's own input bound alone exceeds the three-cent cycle: {state}"
    );
    assert_eq!(state["requests"].as_u64(), Some(0), "{state}");
    // Each refused send is recorded: the stream attempt and the plain fallback are two real sends,
    // and both are refused and counted, so no attempt is silently unmetered.
    assert!(
        state["denied"].as_u64().unwrap_or(0) >= 1,
        "the refusals are accounted, not skipped: {state}"
    );
    assert_eq!(
        served, 0,
        "no refused send reached the stub: {served} requests"
    );
    // The refusal happens inside the origin iteration, so the run publishes a blocked bundle that
    // records the stop; the point is that no money moved and no request left the process.
    let manifest = lab.pilot_manifest();
    assert_eq!(manifest["status"], "blocked", "{manifest:?}");
    assert!(
        manifest["error"]
            .as_str()
            .is_some_and(|error| error.contains("жёсткий предел расходов цикла")),
        "the bundle records the cycle stop: {manifest:?}"
    );
    assert_eq!(manifest["usage"]["cost_usd"], 0.0, "{manifest:?}");
}

/// A second request whose own input is larger than the remainder can fund must be refused, and the
/// stub must not see it. The point is the direction of the bound: the cycle prices the body it is
/// about to send, so growth is refused *before* the send, not reconciled afterwards.
#[test]
fn a_next_request_with_a_larger_input_is_refused_before_it_reaches_the_stub() {
    let lab = Lab::new("cycle-growing-input");
    // Every answer is a whole 2 000-token answer with a tiny prompt, so one answer is billed and
    // the ledger keeps the truth. The plan's token ceiling is what makes the second request's
    // *history* bigger: the model is nudged to read a file, so its context grows between requests.
    let server = MeteredServer::start((50, 2000), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 1_000,
        "output_nano_usd_per_token": 1_000
    });
    let mut plan = real_plan("m9d-growing-input", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(400_000);
    plan["budgets"]["output_tokens_per_request"] = json!(2048);
    // Each request reserves a full 2 048-token answer (2 048 000 nano) plus its own input bound, so
    // a two-cent cycle funds a handful of them and then refuses. Somewhere before the refusal the
    // history has grown, so a later request's own bound is strictly larger than the first one's.
    plan["budgets"]["max_spend_cents"] = json!(2);
    lab.write("plans/growing-input.json", &plan.to_string());
    let approval = external_approval(
        "growing-input",
        &approval_json_ext(&server.url, Some(pricing), 100, 400_000, 2),
    );
    let log = lab.root.join("model.jsonl");
    let output = real_stage(
        &lab,
        &[
            "pilot",
            "run",
            "--plan",
            "plans/growing-input.json",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let state = cycle_state(&approval);
    let served = server.shutdown();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("жёсткий предел расходов цикла"),
        "the second request is refused by the cycle ceiling: {combined}"
    );
    assert!(
        combined.contains("the request was not started"),
        "the refused request is named as unstarted: {combined}"
    );
    let refused = state["history"]
        .as_array()
        .expect("history")
        .iter()
        .filter(|event| event["outcome"] == json!("denied"))
        .count();
    assert!(refused > 0, "the refusal is on the ledger: {state}");
    let spent: u128 = state["spent_nano"]
        .as_str()
        .and_then(|value| value.parse().ok())
        .expect("spent");
    let cap: u128 = state["cap_nano"]
        .as_str()
        .and_then(|value| value.parse().ok())
        .expect("cap");
    assert!(spent <= cap, "the cycle never overdraws: {state}");
    // The endpoint saw the requests that were funded and not one more. The run's very first
    // request is funded, so the stub is called at least once; the refused one never arrives.
    let funded = state["requests"].as_u64().expect("requests");
    assert!(funded >= 1, "the funded request ran: {state}");
    assert!(
        served as u64 <= funded,
        "the stub saw no request beyond the funded ones: {served} served, {funded} funded ({state})"
    );

    // Every reservation in the ledger is priced from its own body, so the growth of the history is
    // visible in the recorded bounds: at least one later request reserved strictly more input than
    // the first one. A client that priced the next request from a stale observation could not show
    // this, and a client that priced it from the previous prompt's *reported* usage would show
    // exactly the opposite shape.
    let bounds: Vec<u128> = state["history"]
        .as_array()
        .expect("history")
        .iter()
        .filter(|event| event["outcome"] == json!("reserved") || event["outcome"] == json!("ok"))
        .filter_map(|event| event["reserved_nano"].as_str())
        .filter_map(|value| value.parse().ok())
        .collect();
    assert!(bounds.len() >= 2, "at least two requests reserved: {state}");
    assert!(
        bounds.windows(2).all(|pair| pair[1] >= pair[0]),
        "the input bound only grows with the history: {bounds:?}"
    );
}

/// The two cents above are not a licence to spend more: a request that fits the plan but not the
/// cycle is refused by the cycle, and a request the plan itself refuses is still refused by the
/// plan. This pins the ordering — the stricter of the two always wins — over one process.
#[test]
fn the_plan_ceiling_stays_the_tighter_one_after_the_request_bound_changes() {
    let lab = Lab::new("cycle-two-ceilings");
    let server = MeteredServer::start((50, 2000), |_| {
        "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n".to_string()
    });
    let pricing = json!({
        "input_nano_usd_per_token": 300,
        "output_nano_usd_per_token": 1_200
    });
    let mut plan = real_plan("m9d-two-ceilings", &server.url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(100);
    plan["budgets"]["max_tokens"] = json!(400_000);
    plan["budgets"]["output_tokens_per_request"] = json!(16384);
    // The plan's own ceiling is one cent; one request's answer side alone (16 384 tokens at 1 200
    // nano = 19 660 800 nano, 1.966¢) is already past it, so the plan refuses first and the cycle,
    // which the owner funded with fifty cents, never gets to reserve.
    plan["budgets"]["max_spend_cents"] = json!(1);
    lab.write("plans/two-ceilings.json", &plan.to_string());
    let approval = external_approval(
        "two-ceilings",
        &approval_json_ext(&server.url, Some(pricing), 100, 400_000, 50),
    );
    let log = lab.root.join("model.jsonl");
    let output = real_stage(
        &lab,
        &[
            "pilot",
            "run",
            "--plan",
            "plans/two-ceilings.json",
            "--mode",
            "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let state = cycle_state(&approval);
    let served = server.shutdown();
    let _ = std::fs::remove_file(&approval);
    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("spend budget 1 cents"),
        "the plan's one-cent ceiling is the one that stopped it: {combined}"
    );
    assert_eq!(
        served, 0,
        "a request the plan cannot fund is not sent, so the stub sees nothing"
    );
    assert!(
        state["spent_nano"].as_str() == Some("0"),
        "the cycle spent nothing: {state}"
    );
}

// ---------------------------------------------------------------------------
// W07: one HTTP send per exchange inside the budget pilot, and one send quota
// ---------------------------------------------------------------------------

/// A loopback endpoint that answers each request with bytes the test chooses. Unlike
/// [`StubServer`] it can return an error status, an SSE body, a redirect or no response at all, so
/// the test can count exactly how many sockets a failing path opens.
struct ScriptedServer {
    url: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ScriptedServer {
    fn start(respond: impl Fn(usize, &str) -> String + Send + 'static) -> ScriptedServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted stub");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("addr");
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&count);
        let done = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let request = read_request_text(&mut stream);
                        let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                        let response = respond(number, &request);
                        if !response.is_empty() {
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        ScriptedServer {
            url: format!("http://{addr}/v1"),
            count,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    fn shutdown(mut self) -> usize {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        self.requests()
    }
}

/// A complete HTTP response with a JSON body.
fn json_http(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A complete HTTP response carrying SSE events.
fn sse_http(events: &[String]) -> String {
    let body = format!("{}\n\n", events.join("\n\n"));
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// One SSE chunk with content and/or a finish reason, plus the cumulative usage a real endpoint
/// repeats while it generates.
fn sse_chunk(content: Option<&str>, finish: Option<&str>, prompt: u64, completion: u64) -> String {
    let delta = match content {
        Some(text) => json!({"content": text}),
        None => json!({}),
    };
    let mut choice = json!({"delta": delta});
    if let Some(reason) = finish {
        choice["finish_reason"] = json!(reason);
    }
    format!(
        "data: {}",
        json!({
            "choices": [choice],
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_tokens": prompt + completion,
            }
        })
    )
}

/// A plan and an approval for the no-retry tests. Prices are one nano per token so the ten-cent
/// cap cannot be the thing that stops a test; `max_requests` is the plan's cycle quota.
fn no_retry_plan(lab: &Lab, tag: &str, url: &str, max_requests: u64) -> (String, PathBuf) {
    let pricing = json!({
        "input_nano_usd_per_token": 1,
        "output_nano_usd_per_token": 1
    });
    let mut plan = real_plan(tag, url);
    plan["owner"]["pricing"] = pricing.clone();
    plan["budgets"]["max_requests"] = json!(max_requests);
    plan["budgets"]["max_tokens"] = json!(200_000);
    plan["budgets"]["max_spend_cents"] = json!(100);
    plan["budgets"]["output_tokens_per_request"] = json!(1024);
    let plan_rel = format!("plans/{tag}.json");
    lab.write(&plan_rel, &plan.to_string());
    let approval = external_approval(
        tag,
        &approval_json_ext(url, Some(pricing), 100, 200_000, 100),
    );
    (plan_rel, approval)
}

fn run_no_retry(lab: &Lab, plan_rel: &str, url: &str, approval: &Path, log: &Path) -> Output {
    real_stage(
        lab,
        &["pilot", "run", "--plan", plan_rel, "--mode", "real"],
        url,
        approval,
        log,
    )
}

/// The W07 empty-answer shape: HTTP 200, `finish_reason=length`, every completion token went to
/// reasoning and `content` is empty. It is terminal and costs exactly one send; the reasoning usage
/// is still booked, and no plain fallback follows.
#[test]
fn an_empty_reasoning_only_length_stream_is_one_terminal_send() {
    let lab = Lab::new("w07-empty-length");
    let server = ScriptedServer::start(|_, _| {
        sse_http(&[
            sse_chunk(None, Some("length"), 900, 1024),
            "data: [DONE]".to_string(),
        ])
    });
    let (plan, approval) = no_retry_plan(&lab, "w07-empty-length", &server.url, 2);
    let log = lab.root.join("model.jsonl");
    let output = run_no_retry(&lab, &plan, &server.url, &approval, &log);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let served = server.shutdown();
    let state = cycle_state(&approval);
    let _ = std::fs::remove_file(&approval);

    assert_eq!(output.status.code(), Some(1), "{combined}");
    assert_eq!(served, 1, "one send, no fallback: {combined}");
    assert!(
        combined.contains("finish_reason=length") && combined.contains("повторная отправка"),
        "the stop names the empty length and refuses a repeat: {combined}"
    );
    assert_eq!(state["requests"], json!(1), "{state}");
    assert_eq!(
        state["settled"],
        json!(1),
        "the reasoning usage settled: {state}"
    );
    assert_eq!(state["held_unknown"], json!(0), "{state}");
    assert!(
        state["spent_nano"]
            .as_str()
            .and_then(|v| v.parse::<u128>().ok())
            > Some(0),
        "the stream's usage is booked even with no content: {state}"
    );
}

/// Every failure a stream can report is terminal inside a cycle: 429, 5xx, redirect, transport
/// error, a cut stream and an empty/unsupported stream each cost exactly one socket. Outside a
/// cycle the same paths still fall back to a plain request; that behaviour is pinned by the
/// existing tests.
#[test]
fn failing_stream_paths_do_not_create_a_second_paid_request() {
    /// tag, response builder, and a phrase the failure must name.
    type Case = (&'static str, fn() -> String, &'static str);
    let cases: Vec<Case> = vec![
        (
            "http-429",
            || json_http(429, "{\"error\":\"rate limited\"}"),
            "HTTP 429",
        ),
        (
            "http-500",
            || json_http(500, "{\"error\":\"broken\"}"),
            "HTTP 500",
        ),
        (
            "redirect",
            || {
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/elsewhere\r\n\
                 content-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string()
            },
            "HTTP 302",
        ),
        ("transport", String::new, "network error"),
        (
            "cut-stream",
            || {
                // Chunked with an invalid chunk size: the stream starts and then breaks while
                // a line is being read. Whether the reader calls it an error or an early EOF, no
                // content arrives, and the cycle must stop without a second paid send.
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 transfer-encoding: chunked\r\nconnection: close\r\n\r\nZZ\r\n"
                    .to_string()
            },
            // Each reader call is a clean EOF or a broken chunk; either way no content arrived,
            // so this is the same terminal empty-stream stop and still one send.
            "без текста",
        ),
        (
            "empty-stream",
            || sse_http(&["data: {\"choices\":[{\"delta\":{}}]}".to_string()]),
            "без текста",
        ),
    ];
    for (tag, reply, expected) in cases {
        let lab = Lab::new(&format!("w07-error-{tag}"));
        let server = ScriptedServer::start(move |_, _| reply());
        let (plan, approval) = no_retry_plan(&lab, &format!("w07-error-{tag}"), &server.url, 2);
        let log = lab.root.join("model.jsonl");
        let output = run_no_retry(&lab, &plan, &server.url, &approval, &log);
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let served = server.shutdown();
        let state = cycle_state(&approval);
        let _ = std::fs::remove_file(&approval);

        assert_eq!(output.status.code(), Some(1), "{tag}: {combined}");
        assert_eq!(
            served, 1,
            "{tag}: one send, no retry or fallback: {combined}"
        );
        assert!(
            combined.contains(expected),
            "{tag}: the failure names `{expected}`: {combined}"
        );
        assert_eq!(state["requests"], json!(1), "{tag}: {state}");
    }
}

/// The send quota is the cycle's, not each process's. The base probe spends the single permitted
/// send, and the run that follows is refused before its socket; the stub's counter stays at one.
#[test]
fn the_send_quota_is_shared_across_probe_and_run() {
    let lab = Lab::new("w07-send-quota");
    let server = ScriptedServer::start(|_, _| {
        sse_http(&[
            sse_chunk(
                Some(
                    "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"README.md\"}}\n```\n",
                ),
                Some("stop"),
                10,
                20,
            ),
            "data: [DONE]".to_string(),
        ])
    });
    let (plan, approval) = no_retry_plan(&lab, "w07-send-quota", &server.url, 1);
    let log = lab.root.join("model.jsonl");

    let probe = real_stage(
        &lab,
        &[
            "pilot", "probe", "--plan", &plan, "--side", "base", "--mode", "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let probe_text = format!(
        "{}{}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );
    assert_eq!(probe.status.code(), Some(1), "{probe_text}");
    assert_eq!(server.requests(), 1, "the probe spends the one send");
    assert!(
        probe_text.contains("send quota is exhausted") || probe_text.contains("предел запросов"),
        "the probe stops on the shared quota: {probe_text}"
    );

    let run = run_no_retry(&lab, &plan, &server.url, &approval, &log);
    let run_text = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let served = server.shutdown();
    let state = cycle_state(&approval);
    let _ = std::fs::remove_file(&approval);

    assert_eq!(run.status.code(), Some(1), "{run_text}");
    assert_eq!(
        served, 1,
        "the run's first request is refused before its socket: {run_text}"
    );
    assert!(
        run_text.contains("send quota is exhausted"),
        "the refusal names the shared send quota: {run_text}"
    );
    assert_eq!(state["requests"], json!(1), "{state}");
    assert_eq!(state["max_requests"], json!(1), "{state}");
}

/// A request with no usable usage may still have been billed, so its reservation stays held. The
/// failure is one send and the held money is not silently returned.
#[test]
fn an_unknown_failure_keeps_its_reservation_held() {
    let lab = Lab::new("w07-unknown-held");
    let server = ScriptedServer::start(|_, _| json_http(500, "{\"error\":\"no usage\"}"));
    let (plan, approval) = no_retry_plan(&lab, "w07-unknown-held", &server.url, 2);
    let log = lab.root.join("model.jsonl");
    let output = run_no_retry(&lab, &plan, &server.url, &approval, &log);
    let served = server.shutdown();
    let state = cycle_state(&approval);
    let _ = std::fs::remove_file(&approval);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(served, 1, "no retry after the 500");
    assert_eq!(state["requests"], json!(1), "{state}");
    assert_eq!(state["settled"], json!(0), "{state}");
    assert_eq!(state["held_unknown"], json!(1), "{state}");
    assert!(
        state["held_nano"]
            .as_str()
            .and_then(|v| v.parse::<u128>().ok())
            > Some(0),
        "the unknown charge is still held, not returned: {state}"
    );
}

/// A complete `finish_reason=stop` tool answer still runs normally: the tool executes, the next
/// turn asks once more, and nothing falls back to a second transport. The origin check failing is
/// irrelevant here — what is pinned is that a well-formed answer passes through the cycle.
#[test]
fn a_complete_tool_answer_passes_without_a_fallback() {
    let lab = Lab::new("w07-tool-passes");
    let server = ScriptedServer::start(|number, _| match number {
        1 => sse_http(&[
            sse_chunk(
                Some(
                    "```tool\n{\"name\": \"read\", \"arguments\": {\"path\": \"calc.py\"}}\n```\n",
                ),
                Some("stop"),
                10,
                20,
            ),
            "data: [DONE]".to_string(),
        ]),
        _ => sse_http(&[
            sse_chunk(Some("готово"), Some("stop"), 10, 5),
            "data: [DONE]".to_string(),
        ]),
    });
    let (plan, approval) = no_retry_plan(&lab, "w07-tool-passes", &server.url, 3);
    let log = lab.root.join("model.jsonl");
    // `pilot probe` is the real pilot's base stage without the router and editor turns in front
    // of it, so the two sends below are exactly the two turns of one complete tool answer.
    let output = real_stage(
        &lab,
        &[
            "pilot", "probe", "--plan", &plan, "--side", "base", "--mode", "real",
        ],
        &server.url,
        &approval,
        &log,
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let served = server.shutdown();
    let state = cycle_state(&approval);
    let _ = std::fs::remove_file(&approval);

    assert_eq!(output.status.code(), Some(0), "{combined}");
    assert_eq!(
        served, 2,
        "one send for the tool turn and one for the answer: {combined}"
    );
    assert!(
        !combined.contains("поток недоступен") && !combined.contains("повторная отправка"),
        "a complete answer does not trigger a fallback: {combined}"
    );
    assert_eq!(state["requests"], json!(2), "{state}");
    assert_eq!(state["settled"], json!(2), "{state}");
}

// M9-D W06: the report fixture whose base is red on the shared renderer
// ---------------------------------------------------------------------------

/// The W06 plans must stay loadable and honest: a repository-baseline plan over `fixture-w06`
/// that grades `report.render` by an inline `python3 -c` check, so no single scripted write can
/// be graded by a `files` check, plus its negative-control plan on the same workspace.
///
/// The fixture is the reason W06 exists: the visible suite is red in two test modules on the
/// untouched tree, the money parser loses a cent through `float`, and the renderer neither sorts
/// the names nor aligns the columns. `report.render` is graded by behaviour, so the task cannot be
/// greened by copying an answer file, and the held-out prompt must not name the fix.
///
/// The next stage is the regression this test exists for: it must ask for the same `report.render`
/// contract the origin stage asks for, on tables no other stage uses, and it must not ask for a
/// helper that the scripted candidate already ships. When `next` named `top_name` while `stub.ok`
/// carried a finished `top_name`, the base side failed with `AttributeError` instead of a wrong
/// report and the candidate passed by having the answer written in advance, so the transfer
/// measurement proved nothing. Both halves are pinned below: every call the next check makes must
/// exist on the untouched tree, and the scripted candidate must not add a public function the
/// untouched tree does not have.
#[test]
fn the_w06_report_plans_load_and_grade_the_shared_renderer() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plan_path = root.join("examples/m9d-pilot/plan.w06.json");
    let (plan_bytes, plan) = harness2::pilot::Plan::load(&plan_path).expect("w06 plan loads");
    assert!(
        !plan_bytes.is_empty(),
        "the plan bytes are what the run freezes"
    );
    plan.validate(root, harness2::pilot::Mode::Offline)
        .expect("the W06 plan validates offline against this checkout");

    let control_path = root.join("examples/m9d-pilot/plan.w06.control.json");
    let (control_bytes, control) =
        harness2::pilot::Plan::load(&control_path).expect("w06 control plan loads");
    assert!(
        !control_bytes.is_empty(),
        "the control bytes are frozen too"
    );
    control
        .validate(root, harness2::pilot::Mode::Offline)
        .expect("the W06 control plan validates offline against this checkout");

    for plan in [&plan, &control] {
        assert_eq!(
            plan.workspace, "examples/m9d-pilot/fixture-w06",
            "both W06 plans measure the same workspace"
        );
        assert_eq!(
            plan.baseline.kind,
            harness2::pilot::BaselineKind::Repository,
            "the base is the repository's own fixture"
        );
        assert_eq!(
            plan.dev_commands,
            vec!["python3 -m unittest -q".to_string()],
            "the W06 plans declare the suite their prompts name"
        );
        assert_eq!(plan.k, 1, "W06 is a k=1 mechanism check");
        assert_eq!(
            (plan.budgets.max_requests, plan.budgets.max_tokens),
            (0, 0),
            "offline W06 never sends a request, so it declares no request or token ceiling"
        );
        // Every stage grades behaviour with the one inline command the plan publishes; a `files`
        // check would be satisfied by a scripted answer instead of a working renderer.
        for (task, check) in [
            ("origin", &plan.tasks.origin.check),
            ("held_out", &plan.tasks.held_out.check),
            ("next", &plan.tasks.next.check),
        ] {
            assert!(
                check.files.is_empty(),
                "{task} must grade behaviour, not a file"
            );
            let command = check
                .command
                .as_deref()
                .unwrap_or_else(|| panic!("{task} names its check command"));
            assert!(
                command.starts_with("python3 -c '"),
                "{task} grades the renderer through python3 -c: {command}"
            );
        }
        // The held-out prompt must not hand the agent the fix: it names the task, never a rule.
        let held_out = plan.tasks.held_out.prompt.to_lowercase();
        for leak in [
            "sorted",
            "align",
            "float",
            "trailing zero",
            "leading zero",
            "separator",
        ] {
            assert!(
                !held_out.contains(leak),
                "the held-out prompt must not reveal the spec: {leak} in {held_out}"
            );
        }
    }

    // The control and the main plan differ only in the scripted candidate: the control's `ok`
    // greens origin but fails held-out and next, so the verdict must refuse it.
    let main_ok = plan.stub.as_ref().expect("w06 has a stub").ok.clone();
    let control_ok = control
        .stub
        .as_ref()
        .expect("control has a stub")
        .ok
        .clone();
    assert_ne!(
        main_ok, control_ok,
        "the control scripts a different candidate"
    );
    assert_eq!(
        plan.tasks.held_out.check.command, control.tasks.held_out.check.command,
        "the control is graded by the same held-out check"
    );
    assert_eq!(
        plan.tasks.next.check.command, control.tasks.next.check.command,
        "the control is graded by the same next check, so a refusal there is the task, not the check"
    );

    // The fixture the scripts run against: its public functions are the interface every stage may
    // call. A stage that calls anything else makes the base side fail on `AttributeError` instead
    // of on a wrong report, which is not a functional RED.
    let fixture = root.join("examples/m9d-pilot/fixture-w06");
    let module = std::fs::read_to_string(fixture.join("report.py")).expect("report.py exists");
    let definitions = |source: &str| -> std::collections::BTreeSet<String> {
        source
            .lines()
            .filter_map(|line| line.strip_prefix("def "))
            .filter_map(|rest| {
                rest.split_once('(')
                    .map(|(name, _)| name.trim().to_string())
            })
            .filter(|name| !name.is_empty())
            .collect()
    };
    let untouched = definitions(module.as_str());
    assert!(
        !untouched.is_empty(),
        "the untouched fixture defines the interface the stages call"
    );
    // The interface is shared: origin, held-out and next all grade the same `report.render`, and
    // none of them calls a name the untouched module does not define.
    for (task, check) in [
        ("origin", &plan.tasks.origin.check),
        ("held_out", &plan.tasks.held_out.check),
        ("next", &plan.tasks.next.check),
    ] {
        let command = check.command.as_deref().unwrap_or_default();
        assert!(
            command.contains("r.render("),
            "{task} grades the shared `report.render` contract: {command}"
        );
        for named in command.split("r.").skip(1) {
            let name: String = named
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let called = named
                .get(name.len()..)
                .is_some_and(|rest| rest.starts_with('('));
            assert!(
                !called || untouched.contains(&name),
                "{task} calls `r.{name}`, which the untouched fixture does not define: the base \
                 side would fail on `AttributeError`, not on wrong output"
            );
        }
    }

    // The scripted candidates fix the bodies; neither of them ships a function the untouched tree
    // lacks. A candidate that adds `top_name` (or any other new public name) would satisfy the next
    // stage by having the answer pre-solved inside the origin stub, so the transfer would not be
    // measured at all.
    for (label, stub) in [
        ("plan.w06.json", plan.stub.as_ref().expect("w06 has a stub")),
        (
            "plan.w06.control.json",
            control.stub.as_ref().expect("control has a stub"),
        ),
    ] {
        assert_eq!(
            definitions(stub.ok.as_str()),
            untouched,
            "{label} stub.ok must be a body-level fix, not a candidate that ships extra helpers"
        );
    }

    // The next stage runs on data no other stage uses. If it reused an origin or held-out table, a
    // candidate could pass by memorising the graded table rather than by keeping the contract.
    let tables = |command: &str| -> std::collections::BTreeSet<String> {
        command
            .split('"')
            .filter(|part| part.starts_with("name,amount"))
            .map(str::to_string)
            .collect()
    };
    // Expected reports are the other half of a leaked answer: a table quoted without its
    // expectation is harmless, an expectation quoted without its table still hands over the answer.
    let expectations = |command: &str| -> std::collections::BTreeSet<String> {
        command
            .split("== ")
            .skip(1)
            .filter_map(|part| part.strip_prefix('"'))
            .filter_map(|rest| rest.split('"').next())
            .filter(|part| !part.is_empty() && !part.starts_with("name,amount"))
            .map(str::to_string)
            .collect()
    };
    let origin_tables = tables(
        plan.tasks
            .origin
            .check
            .command
            .as_deref()
            .unwrap_or_default(),
    );
    let held_out_tables = tables(
        plan.tasks
            .held_out
            .check
            .command
            .as_deref()
            .unwrap_or_default(),
    );
    let next_tables = tables(plan.tasks.next.check.command.as_deref().unwrap_or_default());
    let next_expected = expectations(plan.tasks.next.check.command.as_deref().unwrap_or_default());
    for (task, set) in [
        ("origin", &origin_tables),
        ("held_out", &held_out_tables),
        ("next", &next_tables),
    ] {
        assert!(!set.is_empty(), "{task} grades at least one table");
    }
    assert!(
        !next_expected.is_empty(),
        "the next stage asserts a functional report, not a bare import"
    );
    for (other, set) in [("origin", &origin_tables), ("held_out", &held_out_tables)] {
        let shared: Vec<&String> = next_tables.intersection(set).collect();
        assert!(
            shared.is_empty(),
            "the next stage reuses a {other} table, so it does not test a new input: {shared:?}"
        );
    }
    // The origin prompt is the brief the editors read. It must not carry a held-out or next input
    // or expectation: either would hand the answer to the held-out and transfer measurements.
    let origin_prompt = &plan.tasks.origin.prompt;
    for (task, set) in [
        ("held_out", &held_out_tables),
        ("next", &next_tables),
        ("next", &next_expected),
    ] {
        for value in set {
            assert!(
                !origin_prompt.contains(value.as_str()),
                "the origin prompt quotes a {task} input or expectation: {value:?}"
            );
        }
    }

    // The next prompt asks for the published contract, never for a new helper: the origin prompt
    // must not hint that a function is going to be added, and the interface has to be one both
    // sides already provide.
    let next_prompt = plan.tasks.next.prompt.clone();
    assert!(
        next_prompt.contains("`report.render`"),
        "the next prompt names the shared contract: {next_prompt}"
    );
    for snippet in next_prompt.split('`').skip(1).step_by(2) {
        let Some((head, rest)) = snippet.split_once('(') else {
            continue;
        };
        let name = head.trim();
        if name.is_empty() || name.contains('.') || !rest.ends_with(')') {
            continue;
        }
        assert!(
            untouched.contains(name),
            "the next prompt asks for `{name}`, which the untouched fixture does not define"
        );
    }

    // The fixture keeps a red suite with two independent failing test modules, so closing it needs
    // both the money parser and the renderer — a single-file answer is not enough.
    let money_tests =
        std::fs::read_to_string(fixture.join("test_money.py")).expect("test_money.py exists");
    let report_tests =
        std::fs::read_to_string(fixture.join("test_report.py")).expect("test_report.py exists");
    let readme = std::fs::read_to_string(fixture.join("README.md")).expect("README.md exists");
    for tests in [&money_tests, &report_tests] {
        assert!(
            tests.contains("unittest.TestCase"),
            "both test modules carry real test cases"
        );
    }
    // The defect the task is about: the money parser goes through `float`, so 0.29 cents is 28.
    assert!(
        module.contains("float(") && module.contains("CENTS_PER_UNIT"),
        "report.py still parses amounts through float, which is the money-side defect"
    );
    // A comment in the code must not name the defect; the README is the spec, not a bug report.
    for body in [&module, &money_tests, &report_tests] {
        let lowered = body.to_lowercase();
        for word in ["bug", "defect", "broken", "wrong", "fixme", "todo"] {
            assert!(
                !lowered.contains(word),
                "the fixture must not name a defect: {word}"
            );
        }
    }
    // The spec is the contract: it has to state the rules the visible suite does not cover.
    for rule in ["sorted by name", "two spaces", "two digits", "summed"] {
        assert!(
            readme.to_lowercase().contains(rule),
            "the README states the rule: {rule}"
        );
    }
    assert!(
        !module.contains("sorted("),
        "the untouched renderer must not already sort the names"
    );
}
