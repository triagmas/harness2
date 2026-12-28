#![cfg(unix)]
//! M9-F R06: one end-to-end Full Auto cycle, entirely inside this test process.
//!
//! There is no Promoter binary, no store and no socket. The test owns a temporary project, a
//! temporary owner home (`0700`, `HARNESS_OWNER_HOME`) and an owner password hash. It switches to
//! Full Auto with the password through the same library calls the CLI uses, then checks a
//! confirmed promotion, idempotent re-run, health failure -> byte-identical rollback, and the
//! disk-budget stop. Negative authority cases (missing hash, wrong password) are asserted here too.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use harness2::eval_gate::{
    self, CaseResult, ExpectationKind, LoadedSuite, ObservedExpectation, Outcome, Results,
    RunFacts, Runner, Suite, SuiteCase, SuiteExpectation, SuiteRef,
};
use harness2::improve::{EvalReport, Probe, version_id};
use harness2::policy::Mode;
use harness2::proposal::{self, BundleInputs, InstructionSnapshot};
use harness2::tree::Tree;

const PASSWORD: &str = "e2e-owner-password (fake, test only)";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(label: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    loop {
        let path = std::env::temp_dir().join(format!(
            "harness2-m9f-e2e-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => return Scratch(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => panic!("scratch {}: {err}", path.display()),
        }
    }
}

fn private_dir(path: &Path) {
    std::fs::create_dir_all(path).expect("create dir");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("mode");
}

fn write(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent");
    }
    std::fs::write(path, body).expect("write");
}

fn project(root: &Path) {
    private_dir(&root.join(".harness"));
    write(
        &root.join(".harness/harness.yaml"),
        "name: m9f-e2e\n\
         always_on:\n\
         \x20 - systemprompt.md\n\
         \x20 - LongTermMEMORY.md\n\
         always_on_max: 8000\n\
         skills_dir: skills\n\
         sub_agents_dir: sub_agents\n\
         scripts_dir: scripts\n\
         project_instructions: AGENTS.md\n\
         editable:\n\
         \x20 - LongTermMEMORY.md\n\
         \x20 - skills/*/SKILL.md\n",
    );
    write(&root.join(".harness/systemprompt.md"), "Persona.\n");
    write(&root.join(".harness/guardrails.md"), "Не делай опасного.\n");
    write(&root.join(".harness/LongTermMEMORY.md"), "- один факт\n");
    write(
        &root.join(".harness/skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: demo skill\ntrigger: demo\n---\n\n# Demo\n",
    );
    write(
        &root.join("AGENTS.md"),
        "Instructions for the e2e project.\n",
    );
}

fn tree_id(root: &Path) -> String {
    version_id(&Tree::load(&root.join(".harness")).expect("trusted tree"))
}

struct Health {
    url: String,
    ok: Arc<AtomicBool>,
}

fn health_server() -> Health {
    let listener = TcpListener::bind("127.0.0.1:0").expect("health listener");
    let address = listener.local_addr().expect("health addr");
    let ok = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&ok);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = if flag.load(Ordering::SeqCst) {
                r#"{"status":"ok","api_version":1}"#
            } else {
                r#"{"status":"failed"}"#
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    Health {
        url: format!("http://{address}/api/v1/health"),
        ok,
    }
}

/// One owner home for this test: `0700`, same uid, outside the project tree.
fn owner_home(project: &Scratch, password: &str) -> (Scratch, PathBuf) {
    let home = scratch("owner-home");
    private_dir(&home.0);
    harness2::owner::init_at(&home.0, &project.0, password, false).expect("owner init");
    let path = home.0.clone();
    (home, path)
}

fn settings(health: &str) -> harness2::full_auto::Settings {
    harness2::full_auto::Settings {
        health_url: Some(health.to_string()),
        free_disk_override: None,
    }
}

fn audit_applied(home: &Path) -> usize {
    std::fs::read_to_string(home.join("audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\"action\":\"full-auto.promote\""))
        .filter(|line| line.contains("\"outcome\":\"applied\""))
        .count()
}

/// Freeze one real proposal bundle whose gate passes and whose evidence is complete.
fn create_run(root: &Path, run: &str, memory: &str) -> (String, String) {
    let harness = root.join(".harness");
    let base = Tree::load(&harness).expect("base tree");
    let mut candidate = base.clone();
    candidate
        .insert("LongTermMEMORY.md", memory)
        .expect("candidate path");
    let base_id = version_id(&base);
    let candidate_id = version_id(&candidate);
    let bundle = root.join("runs").join(run).join("recursion");
    std::fs::create_dir_all(&bundle).expect("bundle");

    let evidence = bundle.join("evidence/composed/rollouts");
    std::fs::create_dir_all(&evidence).expect("evidence");
    write(&evidence.join("1.md"), "## Ответ\n\nok\n");
    write(&evidence.join("1.done"), "done\n");

    let suite = Suite {
        schema_version: 1,
        id: "m9f-e2e".to_string(),
        version: "1.0.0".to_string(),
        title: "e2e".to_string(),
        description: String::new(),
        rules: Default::default(),
        cases: vec![SuiteCase {
            id: "case-1".to_string(),
            required: true,
            goal: "the answer is ok".to_string(),
            expectations: vec![SuiteExpectation {
                id: "e1".to_string(),
                description: "equals ok".to_string(),
                kind: ExpectationKind::Equals,
                value: "ok".to_string(),
            }],
        }],
    };
    let suite_path = bundle.join("eval/suite.json");
    let bytes = serde_json::to_vec_pretty(&suite).expect("suite json");
    write(
        &suite_path,
        &String::from_utf8(bytes.clone()).expect("suite utf8"),
    );
    let loaded = LoadedSuite {
        path: suite_path.clone(),
        bytes,
        suite: suite.clone(),
    };

    let results = |harness: &str| Results {
        schema_version: 1,
        suite: SuiteRef {
            id: suite.id.clone(),
            version: suite.version.clone(),
        },
        runner: Some(Runner {
            name: "e2e".to_string(),
            version: "1".to_string(),
            harness: harness.to_string(),
        }),
        cases: vec![CaseResult {
            id: "case-1".to_string(),
            spec: suite.cases[0].clone(),
            outcome: Outcome::Pass,
            run: RunFacts {
                steps: 2,
                ..RunFacts::default()
            },
            expectations: vec![ObservedExpectation {
                id: "e1".to_string(),
                observed: "ok".to_string(),
            }],
            evidence: vec!["evidence.txt".to_string()],
            reason: String::new(),
        }],
    };
    write(&bundle.join("eval/evidence.txt"), "observed: ok\n");
    let baseline_results = bundle.join("eval/baseline.json");
    let candidate_results = bundle.join("eval/candidate.json");
    write(
        &baseline_results,
        &serde_json::to_string_pretty(&results(&base_id)).expect("baseline json"),
    );
    write(
        &candidate_results,
        &serde_json::to_string_pretty(&results(&candidate_id)).expect("candidate json"),
    );
    let report = eval_gate::run(&suite_path, &baseline_results, &candidate_results);
    assert_eq!(
        report.verdict.as_str(),
        "PASS",
        "the e2e fixture suite must pass: {:?}",
        report.problems
    );
    let report_json = bundle.join("eval/report.json");
    let report_md = bundle.join("eval/report.md");
    write(
        &report_json,
        &serde_json::to_string_pretty(&report).expect("report json"),
    );
    write(&report_md, "# gate: PASS\n");

    let eval = EvalReport {
        suite_id: suite.id.clone(),
        suite_version: suite.version.clone(),
        suite_content_id: loaded.content_id(),
        baseline_tree: base_id.clone(),
        candidate_tree: candidate_id.clone(),
        suite_path,
        baseline_results,
        candidate_results,
        report_json,
        report_md,
        cases: 1,
        model_runs: 1,
        gate: report,
    };
    write(&bundle.join("task.md"), "e2e full auto task\n");
    let manifest = std::fs::read(harness.join("harness.yaml")).expect("manifest");
    let instructions = std::fs::read(root.join("AGENTS.md")).expect("instructions");
    let probe = Probe {
        name: "composed".to_string(),
        steps: 1,
        answer: "ok".to_string(),
        evidence: Some(bundle.join("evidence/composed")),
        ..Probe::default()
    };
    let record = proposal::write(BundleInputs {
        bundle_root: &bundle,
        root,
        run,
        task_text: "e2e full auto task",
        base_tree: &base,
        candidate_tree: Some(&candidate),
        probe: Some(&probe),
        eval: Some(&eval),
        manifest_bytes: &manifest,
        instructions: Some(InstructionSnapshot {
            path: "AGENTS.md",
            bytes: Some(&instructions),
        }),
        instructions_error: None,
        lesson: "the e2e fixture was measured",
        acceptable: true,
        refusal: None,
    })
    .expect("proposal write");
    assert_eq!(
        record.candidate.as_ref().expect("candidate").id,
        candidate_id
    );
    write(
        &bundle.join("REPORT.md"),
        "# e2e\n\nНе принято: рабочее дерево не менялось.\n",
    );
    (run.to_string(), candidate_id)
}

#[test]
fn an_unconfigured_owner_home_refuses_full_auto_and_promotion() {
    let root = scratch("no-owner");
    project(&root.0);
    let home = scratch("owner-home");
    private_dir(&home.0);

    // No hash: Full Auto cannot be entered, and the mode stays Manual.
    let refused = harness2::owner::set_mode_in(&home.0, &root.0, Mode::FullAuto, Some(PASSWORD))
        .expect_err("no owner hash");
    assert_eq!(refused.code, "OWNER_AUTH_NOT_CONFIGURED");
    let status = harness2::full_auto::status_in(&home.0, &root.0);
    assert_eq!(status.mode, Mode::Manual);
    assert!(!status.configured);

    // No hash also means a promotion attempt fails before any bundle is read.
    let refused = harness2::full_auto::promote_in(
        &home.0,
        &harness2::full_auto::Settings::default(),
        &root.0,
        "run-1",
        None,
    )
    .expect_err("no owner hash");
    assert_eq!(refused.code, "OWNER_AUTH_NOT_CONFIGURED");
    assert!(!home.0.join("undo").exists(), "nothing was staged");
}

#[test]
fn a_wrong_password_does_not_enter_full_auto() {
    let root = scratch("wrong-password");
    project(&root.0);
    let (_home, home) = owner_home(&root, PASSWORD);

    let refused = harness2::owner::set_mode_in(&home, &root.0, Mode::FullAuto, Some("wrong"))
        .expect_err("wrong password");
    assert_eq!(refused.code, "OWNER_AUTH_FAILED");
    let status = harness2::full_auto::status_in(&home, &root.0);
    assert_eq!(status.mode, Mode::Manual);
    assert!(status.configured);
    assert_eq!(status.state, "configured");

    // Returning to Manual never needs a credential, so a stuck mode is always stoppable.
    let status = harness2::owner::set_mode_in(&home, &root.0, Mode::Manual, None).expect("manual");
    assert_eq!(status.mode, Mode::Manual);

    // The hash file is private: a second read sees 0600 and only the PHC string.
    let phc = std::fs::read_to_string(home.join("owner.argon2")).expect("hash");
    assert!(phc.starts_with("$argon2id$"), "{phc}");
    assert!(
        !phc.contains(PASSWORD),
        "the password is never stored: {phc}"
    );
    let mode = std::fs::metadata(home.join("owner.argon2"))
        .expect("mode")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "owner.argon2 is 0600");
}

#[test]
fn full_auto_promotes_idempotently_rolls_back_and_stops_on_disk_budget() {
    let root = scratch("project");
    project(&root.0);
    let (_home, home) = owner_home(&root, PASSWORD);

    let status = harness2::owner::set_mode_in(&home, &root.0, Mode::FullAuto, Some(PASSWORD))
        .expect("full auto");
    assert_eq!(status.mode, Mode::FullAuto);
    assert_eq!(status.state, "active");
    assert!(status.configured);

    let health = health_server();
    let settings = settings(&health.url);

    let (run1, candidate1) = create_run(&root.0, "run-1", "- два факта\n");
    let outcome = harness2::full_auto::promote_in(&home, &settings, &root.0, &run1, None)
        .expect("first promotion");
    assert_eq!(outcome.outcome, "applied", "{}", outcome.line);
    assert_eq!(tree_id(&root.0), candidate1);
    assert_eq!(
        std::fs::read_to_string(root.0.join(".harness/LongTermMEMORY.md")).expect("memory"),
        "- два факта\n"
    );
    assert_eq!(audit_applied(&home), 1);
    // The audit names the owner act, never the password.
    let audit = std::fs::read_to_string(home.join("audit.jsonl")).expect("audit");
    assert!(audit.contains("full-auto.promote"), "{audit}");
    assert!(!audit.contains(PASSWORD), "{audit}");

    // A repeated confirmation is idempotent: the tree does not move and no second applied line
    // is written.
    let again =
        harness2::full_auto::promote_in(&home, &settings, &root.0, &run1, None).expect("repeat");
    assert_eq!(again.outcome, "already");
    assert_eq!(again.code, "PROMOTION_ALREADY");
    assert_eq!(tree_id(&root.0), candidate1);
    assert_eq!(audit_applied(&home), 1);

    // A second apply of the same review is refused once the tree already matches: nothing moves.
    let before_failure = tree_id(&root.0);
    let (run2, _) = create_run(&root.0, "run-2", "- три факта\n");
    health.ok.store(false, Ordering::SeqCst);
    let rolled =
        harness2::full_auto::promote_in(&home, &settings, &root.0, &run2, None).expect("rollback");
    assert_eq!(rolled.outcome, "rollback");
    assert_eq!(rolled.code, "HEALTH_CHECK_FAILED", "{}", rolled.line);
    assert_eq!(tree_id(&root.0), before_failure);
    assert_eq!(
        std::fs::read_to_string(root.0.join(".harness/LongTermMEMORY.md")).expect("memory"),
        "- два факта\n"
    );
    let failed_snapshot = std::fs::read_dir(home.join("undo"))
        .expect("undo")
        .flatten()
        .any(|entry| entry.path().join("failed-harness").is_dir());
    assert!(failed_snapshot, "rollback kept the failed tree as evidence");
    assert_eq!(
        harness2::full_auto::status_in(&home, &root.0).state,
        "rollback"
    );

    // Health restored: a new candidate applies again and the state leaves rollback.
    health.ok.store(true, Ordering::SeqCst);
    let (run3, candidate3) = create_run(&root.0, "run-3", "- четыре факта\n");
    let recovered =
        harness2::full_auto::promote_in(&home, &settings, &root.0, &run3, None).expect("recovered");
    assert_eq!(recovered.outcome, "applied", "{}", recovered.line);
    assert_eq!(tree_id(&root.0), candidate3);
    assert_eq!(
        harness2::full_auto::status_in(&home, &root.0).state,
        "active"
    );

    // Disk budget: a process with no free space refuses before staging. The tree stays at the last
    // confirmed candidate and the refusal is stable.
    let no_disk = harness2::full_auto::Settings {
        health_url: Some(health.url.clone()),
        free_disk_override: Some(0),
    };
    let before_disk = tree_id(&root.0);
    let (run4, _) = create_run(&root.0, "run-4", "- пять фактов\n");
    let refused = harness2::full_auto::promote_in(&home, &no_disk, &root.0, &run4, None)
        .expect_err("disk budget");
    assert_eq!(refused.code, "DISK_BUDGET_EXCEEDED", "{}", refused.message);
    assert_eq!(tree_id(&root.0), before_disk);
}
