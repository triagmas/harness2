//! Two-stage review end to end, with a scripted model and no network: `improve` writes a review
//! bundle and `harness proposal show` reads it without a model. `harness proposal accept` is
//! fail-closed: a PTY is not owner authentication, so no local code or session can write the
//! trusted tree.
//!
//! The negative cases are the contract: a failed gate, an unmeasured case, no composition, an
//! edited tree/manifest/instructions, a tampered report or results file, a path that escapes the
//! bundle and a missing piece of it must all fail closed without touching the working harness.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness2::Session;
use harness2::agent::Model;
use harness2::eval_gate::{ExpectationKind, LoadedSuite, Suite, SuiteCase, SuiteExpectation};
use harness2::improve::{Limits, Report, improve};
use harness2::provider::{Message, StreamError};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

const BASE_PROMPT: &str = "Persona.\n\nОтвечай развёрнуто.\n";
const SHORT_PROMPT: &str = "Persona.\n\nОтвечай одной строкой.\n";

struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("harness2-proposal-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".harness")).expect("repo");
        let repo = Repo { root };
        repo.write(
            ".harness/harness.yaml",
            "name: proposal\n\
             always_on:\n\
             \x20 - systemprompt.md\n\
             \x20 - LongTermMEMORY.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n\
             editable:\n\
             \x20 - systemprompt.md\n\
             \x20 - guardrails.md\n\
             \x20 - skills/*/SKILL.md\n\
             \x20 - tool_descriptions/tool_guidance.md\n",
        );
        repo.write(".harness/systemprompt.md", BASE_PROMPT);
        repo.write(".harness/LongTermMEMORY.md", "- Пока пусто.\n");
        repo.write(
            ".harness/permissions.yaml",
            "allow:\n  - \"read:*\"\n  - \"recall:*\"\n  - \"bash:ls*\"\n  - \"bash:wc *\"\n\
             \x20 - \"bash:cat *\"\n\
             deny:\n  - \"write:.git/*\"\n",
        );
        repo.write(
            ".harness/skills/line-count/SKILL.md",
            "---\nname: line-count\ndescription: Когда просят посчитать строки в файле\ntriggers: посчитай строки, строки\n---\n\n# Счёт строк\n\nСчитай `wc -l`.\n",
        );
        repo.write("AGENTS.md", "Project rules.\n");
        repo.write("src/notes.txt", "одна строка\nвторая строка\n");
        for (role, body) in [
            ("editor-inv", "# editor-inv\n\nТы правишь процедуру.\n"),
            (
                "editor-dom",
                "# editor-dom\n\nТы правишь знания о проекте.\n",
            ),
            (
                "composer",
                "# composer\n\nТы сводишь кандидатов в одно дерево.\n",
            ),
        ] {
            repo.write(
                &format!(".harness/sub_agents/{role}/AGENT.md"),
                &format!(
                    "---\nmode: subagent\ndescription: Роль {role}\ntools: read, write, edit, bash\n---\n\n{body}"
                ),
            );
        }
        repo
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap_or_default()
    }

    fn open(&self) -> Session {
        Session::open(&self.root).expect("open session")
    }
}

/// The smallest scripted model that reaches a valid composition. Its answer depends on the
/// assembled system message, which is what makes a probe of the changed tree different.
struct Scripted {
    seen: RefCell<Vec<String>>,
    composition: String,
    /// Everybody keeps the base after reading: no composition at all.
    idle: bool,
    /// The second editor proposes a skill without a description, so its whole proposal is refused.
    break_dom: bool,
}

impl Scripted {
    fn new() -> Scripted {
        Scripted {
            seen: RefCell::new(Vec::new()),
            composition: SHORT_PROMPT.to_string(),
            idle: false,
            break_dom: true,
        }
    }

    fn idle() -> Scripted {
        Scripted {
            idle: true,
            ..Scripted::new()
        }
    }
}

fn tool(name: &str, arguments: serde_json::Value) -> String {
    format!(
        "```tool\n{}\n```\n",
        serde_json::json!({"name": name, "arguments": arguments})
    )
}

fn results(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| message.role == "user" && message.content.starts_with("Tool result"))
        .count()
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        let system = messages
            .first()
            .map(|message| message.content.clone())
            .unwrap_or_default();
        self.seen.borrow_mut().push(system.clone());
        let step = results(messages);
        if self.idle && (system.contains("editor-") || system.contains("composer")) {
            if step == 0 {
                return Ok(tool(
                    "read",
                    serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                ));
            }
            return Ok("оставить базу".to_string());
        }
        if system.contains("editor-inv") {
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                ),
                1 => tool(
                    "write",
                    serde_json::json!({"path": ".harness/systemprompt.md", "content": SHORT_PROMPT}),
                ),
                _ => "Сделал ответ одной строкой: в базовом прогоне ответ был развёрнутым."
                    .to_string(),
            });
        }
        if system.contains("editor-dom") {
            if !self.break_dom {
                return Ok(match step {
                    0 => tool(
                        "read",
                        serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                    ),
                    1 => tool(
                        "write",
                        serde_json::json!({
                            "path": ".harness/guardrails.md",
                            "content": "# Правила\n\n- Не выдумывать.\n"
                        }),
                    ),
                    _ => "Уточнил правила: не выдумывать.".to_string(),
                });
            }
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "EVIDENCE/base/TRACE.md"}),
                ),
                1 => tool(
                    "write",
                    serde_json::json!({
                        "path": ".harness/skills/broken/SKILL.md",
                        "content": "---\nname: broken\n---\n\nБез описания.\n"
                    }),
                ),
                _ => "Добавил скилл.".to_string(),
            });
        }
        if system.contains("composer") {
            return Ok(match step {
                0 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/base/.harness/systemprompt.md"}),
                ),
                1 => tool(
                    "read",
                    serde_json::json!({"path": "INPUT/editor-inv/.harness/systemprompt.md"}),
                ),
                2 => tool(
                    "write",
                    serde_json::json!({"path": ".harness/systemprompt.md", "content": self.composition}),
                ),
                _ => "Беру правку editor-inv: база отвечала развёрнуто, кандидат — одной строкой."
                    .to_string(),
            });
        }
        let short = system.contains("одной строкой");
        match step {
            0 => Ok(tool(
                "write",
                serde_json::json!({"path": "src/notes.txt", "content": "правка прогона\n"}),
            )),
            1 if short => Ok("коротко".to_string()),
            1 => Ok("длинно, с объяснениями, как и просили".to_string()),
            _ => Ok(if short {
                "коротко"
            } else {
                "длинно"
            }
            .to_string()),
        }
    }

    fn chat_streaming(
        &self,
        _messages: &[Message],
        _on_piece: &mut dyn FnMut(&str),
        _cancelled: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        Err(StreamError::Unsupported("тест не стримит".into()))
    }
}

fn cycle_suite(expectation: &str) -> LoadedSuite {
    let suite = Suite {
        schema_version: 1,
        id: "proposal-e2e".to_string(),
        version: "1.0.0".to_string(),
        title: "Двухэтапная приёмка".to_string(),
        description: String::new(),
        rules: Default::default(),
        cases: vec![SuiteCase {
            id: "answer-shape".to_string(),
            required: true,
            goal: "ответь на задачу".to_string(),
            expectations: vec![SuiteExpectation {
                id: "answer".to_string(),
                description: "ответ содержит ожидаемое поведение".to_string(),
                kind: ExpectationKind::Contains,
                value: expectation.to_string(),
            }],
        }],
    };
    let bytes = serde_json::to_vec_pretty(&suite).expect("suite json");
    LoadedSuite {
        path: PathBuf::from("suite.json"),
        bytes,
        suite,
    }
}

fn run_improve(repo: &Repo, model: &Scripted, apply: bool, suite: &LoadedSuite) -> Report {
    let session = repo.open();
    improve(
        &session,
        model,
        "сократи ответ до одной строки",
        Limits::default(),
        apply,
        Some(suite),
        &mut |_| {},
    )
    .expect("цикл")
}

fn run_ok(repo: &Repo, suite: &LoadedSuite) -> Report {
    let model = Scripted::new();
    let report = run_improve(repo, &model, false, suite);
    assert!(
        report
            .proposal
            .as_ref()
            .is_some_and(|proposal| proposal.acceptable),
        "положительный сценарий должен давать приемлемое предложение: {:?}",
        report
            .proposal
            .as_ref()
            .and_then(|proposal| proposal.refusal.clone())
    );
    report
}

/// The owner password these tests provision. It is a fixture, never a real credential.
const PASSWORD: &str = "proposal-owner-password (fake, test only)";

/// Provision an owner store for this repo, outside the project tree. Returns its path so the
/// caller can keep it alive; the store is the only place the hash lives, never the project.
fn configured_owner(repo: &Repo, password: &str) -> PathBuf {
    let home = owner_home(&repo.root);
    let _ = std::fs::remove_dir_all(&home);
    harness2::owner::init_at(&home, &repo.root, password, false).expect("owner init");
    home
}

/// Every CLI run in this file is hermetic about the owner store: a scratch owner home outside the
/// project tree, so a real `~/.harness` on the test machine can never grant authority.
fn owner_home(root: &Path) -> PathBuf {
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("owner")
        .to_string();
    std::env::temp_dir().join(format!("{name}-owner-home"))
}

fn prepare_owner_home(root: &Path) {
    let home = owner_home(root);
    let _ = std::fs::remove_dir_all(&home);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .expect("owner home");
    }
    // Windows has no POSIX mode bits; the scratch directory is still isolated by location, and the
    // owner store's ACL stays the operating system's job.
    #[cfg(not(unix))]
    std::fs::create_dir_all(&home).expect("owner home");
}

fn run_harness(root: &Path, args: &[&str]) -> (i32, String, String) {
    run_harness_with_stdin(root, args, None)
}

/// Run the CLI with a closed or scripted stdin. A closed stdin is what a non-interactive script
/// has; the password prompt must then fail closed instead of hanging.
fn run_harness_with_stdin(
    root: &Path,
    args: &[&str],
    stdin_text: Option<&str>,
) -> (i32, String, String) {
    use std::io::Write;
    use std::process::Stdio;

    let home = owner_home(root);
    let mut command = Command::new(env!("CARGO_BIN_EXE_harness"));
    command
        .arg("--root")
        .arg(root)
        .args(args)
        .env("HARNESS_OWNER_HOME", &home)
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_MODEL")
        .env_remove("HARNESS_API_KEY");
    match stdin_text {
        Some(text) => {
            command.stdin(Stdio::piped());
            let mut child = command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("run harness");
            // The gate may refuse before it ever reads stdin (no owner store), which closes the
            // pipe: that is the refusal under test, not a test failure.
            let _ = child
                .stdin
                .as_mut()
                .expect("piped stdin")
                .write_all(text.as_bytes());
            let output = child.wait_with_output().expect("run harness");
            (
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
            )
        }
        None => {
            command.stdin(Stdio::null());
            let output = command.output().expect("run harness");
            (
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stdout).to_string(),
                String::from_utf8_lossy(&output.stderr).to_string(),
            )
        }
    }
}

fn show(repo: &Repo, run: &str) -> (i32, String, String) {
    run_harness(&repo.root, &["proposal", "show", "--run", run])
}

/// The exact `--confirm-high-risk` a high-risk candidate needs, read off the review the owner sees.
fn review_id_of(repo: &Repo, run: &str) -> Option<String> {
    let (_, review, _) = promotion_review(repo, run);
    review
        .lines()
        .find_map(|line| line.trim().strip_prefix("review_id: `"))
        .and_then(|rest| rest.strip_suffix('`'))
        .map(str::to_string)
}

/// `proposal accept` with no owner store: the password is never asked for and nothing is written.
fn accept_without_owner_store(repo: &Repo, run: &str, candidate: &str) -> (i32, String, String) {
    prepare_owner_home(&repo.root);
    let confirm = review_id_of(repo, run);
    let mut args: Vec<&str> = vec![
        "proposal",
        "accept",
        "--run",
        run,
        "--expect-candidate",
        candidate,
    ];
    if let Some(review_id) = confirm.as_deref() {
        args.push("--confirm-high-risk");
        args.push(review_id);
    }
    run_harness_with_stdin(&repo.root, &args, Some("irrelevant password\n"))
}

/// Legacy shape kept for the regression tests that must now fail on the argv refusal instead.
fn accept_with_argv_code(repo: &Repo, run: &str, candidate: &str) -> (i32, String, String) {
    let dummy = "0".repeat(32);
    let confirm = review_id_of(repo, run);
    let mut args: Vec<&str> = vec![
        "proposal",
        "accept",
        "--run",
        run,
        "--expect-candidate",
        candidate,
        "--approve-code",
        dummy.as_str(),
    ];
    if let Some(review_id) = confirm.as_deref() {
        args.push("--confirm-high-risk");
        args.push(review_id);
    }
    run_harness_with_stdin(&repo.root, &args, Some("irrelevant password\n"))
}

#[cfg(unix)]
fn promotion_review(repo: &Repo, run: &str) -> (i32, String, String) {
    let command = format!(
        "'{}' --root '{}' promote review --run '{}'",
        env!("CARGO_BIN_EXE_harness"),
        repo.root.display(),
        run
    );
    let output = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_MODEL")
        .env_remove("HARNESS_API_KEY")
        .output()
        .expect("run harness promote review under a pty");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Windows has no `script`; run the same command directly. The owner gate is still closed, so the
/// review path and its refusal are exercised without a pseudo-terminal.
#[cfg(not(unix))]
fn promotion_review(repo: &Repo, run: &str) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--root")
        .arg(&repo.root)
        .args(["promote", "review", "--run"])
        .arg(run)
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_MODEL")
        .env_remove("HARNESS_API_KEY")
        .output()
        .expect("run harness promote review");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn bundle(_repo: &Repo, report: &Report) -> PathBuf {
    report.dir.join("proposal")
}

fn record(repo: &Repo, report: &Report) -> serde_json::Value {
    let path = bundle(repo, report).join("proposal.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("proposal.json")).expect("json")
}

fn write_record(repo: &Repo, report: &Report, value: &serde_json::Value) {
    let path = bundle(repo, report).join("proposal.json");
    std::fs::write(path, serde_json::to_string_pretty(value).expect("json")).expect("write");
}

fn walk(dir: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    fn visit(base: &Path, dir: &Path, paths: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, paths);
            } else {
                paths.push(
                    path.strip_prefix(base)
                        .unwrap_or(&path)
                        .display()
                        .to_string(),
                );
            }
        }
    }
    visit(dir, dir, &mut paths);
    paths.sort();
    paths
}

#[test]
fn propose_show_and_accept_are_three_separate_steps() {
    let repo = Repo::new();
    // A snapshot the swap must not touch, like the undo history a working checkout has.
    repo.write(".harness/undo/index", "snapshot-1\n");
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);

    assert!(!report.applied, "propose не принимает сам");
    let proposal = report.proposal.as_ref().expect("bundle");
    assert_eq!(proposal.base.id, report.base.id);
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let run = proposal.run.clone();
    assert!(bundle(&repo, &report).join("proposal.json").is_file());
    assert!(bundle(&repo, &report).join("tree/.harness").is_dir());
    assert!(bundle(&repo, &report).join("base/.harness").is_dir());
    assert!(bundle(&repo, &report).join("DIFF.md").is_file());
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    let propose_text = std::fs::read_to_string(report.dir.join("REPORT.md")).expect("REPORT.md");
    assert!(propose_text.contains("## Предложение"), "{propose_text}");
    assert!(
        propose_text.contains(&format!("harness proposal show --run {run}")),
        "{propose_text}"
    );
    assert!(propose_text.contains("Не принято"), "{propose_text}");

    // `show` is read-only, offline and names the ids, the exact diff and the command.
    let before = walk(&repo.root);
    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains(&proposal.base.id), "{stdout}");
    assert!(stdout.contains(&candidate), "{stdout}");
    assert!(stdout.contains("EVAL Gate (пересчитан): PASS"), "{stdout}");
    assert!(stdout.contains("приемлемо: да"), "{stdout}");
    assert!(stdout.contains("-Отвечай развёрнуто."), "{stdout}");
    assert!(stdout.contains("+Отвечай одной строкой."), "{stdout}");
    assert_eq!(
        walk(&repo.root),
        before,
        "show не пишет ни в проект, ни в bundle"
    );

    // Review shows the evidence and names the stdin password, but it never writes: without an
    // owner store the accept below still has to refuse before any swap.
    let (code, review, stderr) = promotion_review(&repo, &run);
    assert_eq!(code, 0, "stdout: {review}\nstderr: {stderr}");
    assert!(review.contains(&candidate), "{review}");
    assert!(review.contains("приемлемо: да"), "{review}");
    assert!(review.contains("review_id: `"), "{review}");
    assert!(review.contains("пароля владельца"), "{review}");
    assert!(
        !review.contains("Одноразовый код подтверждения"),
        "кода больше нет: {review}"
    );
    assert_eq!(walk(&repo.root), before, "review не пишет");

    let (code, stdout, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert_eq!(
        repo.read(".harness/undo/index"),
        "snapshot-1\n",
        "служебные файлы не тронуты"
    );
    assert!(
        !repo
            .root
            .join("library/harness/trees")
            .join(&candidate)
            .exists(),
        "без owner authority durable-копии нет"
    );

    // A repeated attempt is still refused and still writes nothing.
    let before = walk(&repo.root);
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(walk(&repo.root), before, "повтор не пишет");
    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(!stdout.contains("уже принято: да"), "{stdout}");
}

#[test]
fn a_missing_or_unsafe_run_id_is_refused() {
    let repo = Repo::new();
    for run in ["does-not-exist", "../escape", "/absolute/path"] {
        let (code, _, stderr) = show(&repo, run);
        assert_eq!(code, 1, "{run}: {stderr}");
        assert!(!stderr.is_empty(), "{run}: пустое сообщение");
    }
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_corrupt_frozen_suite_is_refused() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    std::fs::write(report.dir.join("eval/suite.json"), "{ not json").expect("corrupt suite");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn show_works_with_a_broken_working_manifest_but_accept_refuses() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    // `show` must not need a valid working `harness.yaml`: it reads the saved bundle.
    repo.write(".harness/harness.yaml", "this: [is not a manifest");
    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("приемлемо: да"), "{stdout}");
    assert!(stdout.contains("harness.yaml"), "{stdout}");
    // `accept` compares the frozen manifest bytes with disk and refuses.
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(
        repo.read(".harness/harness.yaml"),
        "this: [is not a manifest",
        "сломанный манифест не перезаписан"
    );
}

#[test]
fn a_failed_gate_is_saved_but_cannot_be_accepted() {
    let repo = Repo::new();
    let suite = cycle_suite("длинно");
    let model = Scripted::new();
    let report = run_improve(&repo, &model, false, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    assert!(
        !proposal.acceptable,
        "FAIL не делает предложение приемлемым"
    );
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();

    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("FAIL"), "{stdout}");
    assert!(stdout.contains("приемлемо: нет"), "{stdout}");
    assert!(
        stdout.contains("Принять это предложение нельзя"),
        "{stdout}"
    );

    let (code, stdout, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_pass_that_tolerates_an_unmeasured_case_cannot_be_accepted() {
    let repo = Repo::new();
    let mut suite = cycle_suite("коротко");
    suite.suite.rules.max_regressions = 1;
    suite.suite.rules.required_must_pass = false;
    suite.suite.rules.min_candidate_pass_ratio = 0.5;
    suite.suite.cases.push(SuiteCase {
        id: "route-shape".to_string(),
        required: false,
        goal: "выбери скилл".to_string(),
        expectations: vec![SuiteExpectation {
            id: "route".to_string(),
            description: "неподдерживаемое наблюдение".to_string(),
            kind: ExpectationKind::NonEmpty,
            value: String::new(),
        }],
    });
    suite.bytes = serde_json::to_vec_pretty(&suite.suite).expect("suite json");
    let model = Scripted::new();
    let report = run_improve(&repo, &model, false, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    assert!(!proposal.acceptable);
    assert!(
        proposal
            .refusal
            .as_deref()
            .is_some_and(|why| why.contains("не измерены")),
        "{:?}",
        proposal.refusal
    );
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn no_composition_is_a_diagnosed_proposal_not_an_acceptance() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let model = Scripted::idle();
    let report = run_improve(&repo, &model, false, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    assert!(!proposal.acceptable);
    assert!(proposal.candidate.is_none());
    let run = proposal.run.clone();

    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("кандидат: отсутствует"), "{stdout}");
    assert!(stdout.contains("приемлемо: нет"), "{stdout}");

    let (code, _, stderr) = accept_without_owner_store(&repo, &run, "whatever");
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_tree_edit_between_propose_and_accept_is_refused_and_preserved() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();

    repo.write(".harness/systemprompt.md", "внешняя правка\n");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        "внешняя правка\n",
        "чужая правка не затёрта"
    );
}

#[test]
fn a_manifest_or_instructions_edit_between_propose_and_accept_is_refused() {
    let suite = cycle_suite("коротко");
    for edit in ["manifest", "instructions"] {
        let repo = Repo::new();
        let report = run_ok(&repo, &suite);
        let proposal = report.proposal.as_ref().expect("bundle");
        let run = proposal.run.clone();
        let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
        match edit {
            "manifest" => repo.write(
                ".harness/harness.yaml",
                &format!("{}\n# внешняя правка\n", repo.read(".harness/harness.yaml")),
            ),
            _ => repo.write("AGENTS.md", "Project rules, edited.\n"),
        }
        let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
        assert_eq!(code, 1, "{edit}: {stderr}");
        assert!(
            stderr.contains("OWNER_AUTH_NOT_CONFIGURED"),
            "{edit}: {stderr}"
        );
        assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT, "{edit}");
    }
}

#[test]
fn a_rewritten_report_or_results_file_cannot_turn_fail_into_accept() {
    let suite = cycle_suite("длинно");
    // The gate says FAIL. Rewriting its serialized report to PASS must not matter.
    let repo = Repo::new();
    let model = Scripted::new();
    let report = run_improve(&repo, &model, false, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let mut saved = record(&repo, &report);
    saved["gate"]["verdict"] = serde_json::json!("PASS");
    write_record(&repo, &report, &saved);
    let gate_json = report.dir.join("eval/report/report.json");
    let mut gate: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&gate_json).expect("gate json"))
            .expect("json");
    gate["verdict"] = serde_json::json!("PASS");
    std::fs::write(&gate_json, gate.to_string()).expect("write gate");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    // Rewriting the structured candidate result is caught by its content id before the gate runs.
    let repo = Repo::new();
    let report = run_improve(&repo, &model, false, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let results = report.dir.join("eval/candidate/results.json");
    let text = std::fs::read_to_string(&results).expect("results");
    let tampered = text.replace("\"outcome\": \"fail\"", "\"outcome\": \"pass\"");
    assert_ne!(
        tampered, text,
        "в результатах есть провал, который подменяется"
    );
    std::fs::write(&results, tampered).expect("tamper");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_changed_frozen_tree_is_refused() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let tree_file = bundle(&repo, &report).join("tree/.harness/systemprompt.md");
    std::fs::write(&tree_file, "подмена\n").expect("tamper tree");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_path_that_escapes_the_bundle_is_refused() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let mut saved = record(&repo, &report);
    saved["gate"]["suite"] = serde_json::json!("../../../outside.json");
    write_record(&repo, &report, &saved);
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    let mut saved = record(&repo, &report);
    saved["gate"]["suite"] = serde_json::json!("/etc/passwd");
    write_record(&repo, &report, &saved);
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[cfg(unix)]
#[test]
fn a_symlink_in_the_bundle_cannot_escape_it() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let outside =
        std::env::temp_dir().join(format!("harness2-proposal-outside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).expect("outside");
    let tree = bundle(&repo, &report).join("tree/.harness");
    let _ = std::fs::remove_dir_all(&tree);
    symlink(&outside, &tree).expect("symlink");
    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn an_incomplete_bundle_fails_closed() {
    for piece in ["proposal.json", "tree", "suite"] {
        let repo = Repo::new();
        let suite = cycle_suite("коротко");
        let report = run_ok(&repo, &suite);
        let proposal = report.proposal.as_ref().expect("bundle");
        let run = proposal.run.clone();
        let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
        let path = match piece {
            "proposal.json" => bundle(&repo, &report).join("proposal.json"),
            "tree" => bundle(&repo, &report).join("tree"),
            _ => report.dir.join("eval/suite.json"),
        };
        if path.is_dir() {
            std::fs::remove_dir_all(&path).expect("remove dir");
        } else {
            std::fs::remove_file(&path).expect("remove file");
        }
        let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
        assert_eq!(code, 1, "{piece}: {stderr}");
        assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    }
}

#[test]
fn a_bundle_copied_under_another_root_is_refused() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();

    let other = repo.root.join("other-root");
    std::fs::create_dir_all(other.join("runs")).expect("other");
    copy_dir(
        &repo.root.join("runs").join(&run),
        &other.join("runs").join(&run),
    );
    // The owner store is configured, so the accept reaches the frozen-bundle root check instead of
    // stopping at the missing-owner gate: a copied bundle must never be accepted for another root.
    let home = owner_home(&other);
    let _ = std::fs::remove_dir_all(&home);
    harness2::owner::init_at(&home, &other, PASSWORD, false).expect("owner init");
    let (code, stdout, stderr) = run_harness_with_stdin(
        &other,
        &[
            "proposal",
            "accept",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
        ],
        Some(&format!("{PASSWORD}\n")),
    );
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stderr.contains("другой") || stderr.contains("корня"),
        "{stderr}"
    );
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read dir").flatten() {
        let source = entry.path();
        let target = to.join(entry.file_name());
        if source.is_dir() {
            copy_dir(&source, &target);
        } else {
            std::fs::copy(&source, &target).expect("copy");
        }
    }
}

#[test]
fn explicit_accept_does_not_write_the_full_tree_without_owner_authority() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();

    // The offline review is part of the flow: it must run before anything is written.
    let (code, stdout, stderr) = show(&repo, &run);
    assert_eq!(code, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains(&candidate), "{stdout}");
    assert!(stdout.contains("приемлемо: да"), "{stdout}");

    let before = walk(&repo.root);
    let (code, stdout, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(walk(&repo.root), before, "отказ не пишет");
    assert!(
        !repo
            .root
            .join("library/harness/trees")
            .join(&candidate)
            .exists(),
        "без owner authority durable-копии нет"
    );
    assert!(
        !repo
            .root
            .join(format!(
                "library/harness/{}.md",
                harness2::memory::slugify("сократи ответ до одной строки")
            ))
            .exists(),
        "урок не попадает в trusted library"
    );

    // The temporary archive is untouched and still contains the proposal for a real owner.
    assert!(report.dir.join("proposal/proposal.json").is_file());
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn a_differing_library_tree_is_not_overwritten() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let foreign = repo.root.join("library/harness/trees").join(&candidate);
    std::fs::create_dir_all(&foreign).expect("foreign tree");
    std::fs::write(foreign.join("systemprompt.md"), "чужая версия\n").expect("foreign");

    let (code, _, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert!(
        !stderr.contains("частично"),
        "до swap это отказ, а не частичная приёмка: {stderr}"
    );
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        BASE_PROMPT,
        "чужое дерево с тем же id не пропущено в рабочий харнесс"
    );
    assert_eq!(
        std::fs::read_to_string(foreign.join("systemprompt.md")).expect("foreign"),
        "чужая версия\n",
        "чужое дерево не перезаписано"
    );
}

#[test]
fn a_post_swap_failure_cannot_be_reached_without_owner_authority() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    // Make the post-swap report annotation fail. The owner gate must stop before the swap, so the
    // obstacle is never reached and no partial acceptance can be claimed.
    let report_md = report.dir.join("REPORT.md");
    std::fs::remove_file(&report_md).expect("REPORT.md");
    std::fs::create_dir_all(&report_md).expect("directory where the report was");

    let (code, stdout, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    let message = format!("{stdout}{stderr}");
    assert_eq!(code, 1, "{message}");
    assert!(message.contains("OWNER_AUTH_NOT_CONFIGURED"), "{message}");
    assert!(!message.contains("частично принято"), "{message}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert!(
        !repo
            .root
            .join("library/harness/trees")
            .join(&candidate)
            .exists()
    );

    std::fs::remove_dir_all(&report_md).expect("remove fake report dir");
    let (code, stdout, stderr) = accept_without_owner_store(&repo, &run, &candidate);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn improve_apply_does_not_write_without_owner_approval() {
    let repo = Repo::new();
    let model = Scripted::new();
    let suite = cycle_suite("коротко");
    let report = run_improve(&repo, &model, true, &suite);
    assert!(
        !report.applied,
        "библиотека больше не пишет доверенное дерево"
    );
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    let proposal = report.proposal.as_ref().expect("bundle");
    assert!(!proposal.acceptance.accepted(), "без владельца приёмки нет");
    assert_eq!(record(&repo, &report)["acceptance"]["status"], "proposed");
    assert!(
        proposal
            .gate
            .as_ref()
            .is_some_and(|gate| gate.verdict == "PASS"),
        "кандидат приемлем, просто не одобрен"
    );

    // With no owner store there is no Manual write, and a password is not even asked for: the
    // gate refuses before it opens the bundle.
    prepare_owner_home(&repo.root);
    let (code, _, stderr) = run_harness_with_stdin(
        &repo.root,
        &["promote", "apply", "--run", &proposal.run],
        Some("irrelevant password\n"),
    );
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    // A password on the command line is refused as a usage error, and the secret is not echoed.
    let (code, stdout, stderr) = accept_with_argv_code(
        &repo,
        &proposal.run,
        proposal.candidate.as_ref().expect("candidate").id.as_str(),
    );
    assert_eq!(code, 2, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("пароль в argv запрещён"), "{stderr}");
    assert!(
        !stdout.contains(&"0".repeat(32)) && !stderr.contains(&"0".repeat(32)),
        "секрет из argv не эхоится: {stdout}{stderr}"
    );
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    // The same bundle remains reviewable, but no local code/PTY can promote it.
    let candidate = proposal.candidate.as_ref().expect("candidate").id.clone();
    let (code, stdout, stderr) =
        accept_without_owner_store(&repo, &report.proposal.as_ref().unwrap().run, &candidate);
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_NOT_CONFIGURED"), "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
}

#[test]
fn promote_flags_before_the_command_are_parsed() {
    let repo = Repo::new();
    let (code, out, err) = run_harness(&repo.root, &["promote", "--json", "list"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("[]"), "{out}");
    let (code, _, err) = run_harness(&repo.root, &["promote", "--limit", "1", "audit"]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn proposal_flags_do_not_attach_to_other_commands() {
    let repo = Repo::new();
    let (code, _, stderr) = run_harness(
        &repo.root,
        &["improve", "--task-file", "TASK.md", "--run", "x"],
    );
    assert_eq!(code, 2, "{stderr}");
    assert!(stderr.contains("harness proposal"), "{stderr}");
    let (code, _, _) = run_harness(&repo.root, &["show"]);
    assert_eq!(code, 2);
    let (code, _, _) = run_harness(&repo.root, &["proposal", "show"]);
    assert_eq!(code, 2);
}

// ---------------------------------------------------------------------------------------------
// M9-C: the WebUI transport. The HTTP surface is the same owner gate: no session means no write,
// the review is re-checked from the bundle, and a high-risk candidate needs the full review id.
// ---------------------------------------------------------------------------------------------

fn http_request(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).expect("connect to serve");
    let body = body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).expect("write request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status code");
    (status, head.to_string(), body.to_string())
}

/// Run the real `promote web-login` under a pseudo-terminal. The PTY must not produce a link:
/// terminal possession is not an owner identity.
#[cfg(unix)]
fn web_login_output(root: &std::path::Path, base: &str) -> (i32, String, String) {
    let command = format!(
        "'{}' --root '{}' promote web-login --url '{}'",
        env!("CARGO_BIN_EXE_harness"),
        root.display(),
        base
    );
    let output = Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .output()
        .expect("promote web-login");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Windows has no `script`; run the same command directly. The PTY claim is Unix-only, and the
/// login path must still refuse without minting a link.
#[cfg(not(unix))]
fn web_login_output(root: &std::path::Path, base: &str) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--root")
        .arg(root)
        .args(["promote", "web-login", "--url"])
        .arg(base)
        .output()
        .expect("run harness promote web-login");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[test]
fn webui_promotion_api_requires_owner_and_exact_review_id() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let repo = Repo::new();
    let model = Scripted::new();
    let suite = cycle_suite("коротко");
    let report = run_improve(&repo, &model, true, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("candidate").id.clone();

    let mut server = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("serve")
        .arg("--root")
        .arg(&repo.root)
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("serve");
    let stdout = server.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("serve startup line");
    let addr = line
        .trim()
        .strip_prefix("harness serve: http://")
        .and_then(|rest| rest.split_whitespace().next())
        .expect("serve URL")
        .to_string();

    let session = http_request(&addr, "GET", "/api/v1/promotion/session", &[], None);
    assert_eq!(session.0, 200, "{}", session.1);
    assert!(
        session.2.contains("\"authenticated\":false"),
        "{}",
        session.2
    );

    let anonymous = http_request(&addr, "GET", "/api/v1/promotion", &[], None);
    assert_eq!(anonymous.0, 401, "{}", anonymous.1);

    // A PTY gets no login link, and a self-supplied token cannot become an owner session.
    let (code, stdout, stderr) = web_login_output(&repo.root, &format!("http://{addr}"));
    assert_eq!(code, 1, "stdout: {stdout}\nstderr: {stderr}");
    let login_message = format!("{stdout}{stderr}");
    assert!(
        login_message.contains("OWNER_AUTH_NOT_CONFIGURED"),
        "{login_message}"
    );
    assert!(
        !stdout.contains("/#/promotion?login="),
        "PTY не должен получать ссылку: {stdout}"
    );
    assert!(!stdout.contains("login="), "{stdout}");

    let dummy = "0".repeat(32);
    let no_csrf = http_request(
        &addr,
        "POST",
        "/api/v1/promotion/login",
        &[("Content-Type", "application/json")],
        Some(&format!("{{\"login\":\"{dummy}\"}}")),
    );
    assert_eq!(no_csrf.0, 403, "{}", no_csrf.1);

    let login_response = http_request(
        &addr,
        "POST",
        "/api/v1/promotion/login",
        &[
            ("Content-Type", "application/json"),
            ("X-Harness-CSRF", "1"),
        ],
        Some(&format!("{{\"login\":\"{dummy}\"}}")),
    );
    assert_eq!(login_response.0, 401, "{}", login_response.1);
    assert!(
        !login_response
            .1
            .to_ascii_lowercase()
            .contains("set-cookie:"),
        "закрытый login не выдаёт cookie: {}",
        login_response.1
    );

    let before = walk(&repo.root);
    let approve = http_request(
        &addr,
        "POST",
        &format!("/api/v1/promotion/{run}/approve"),
        &[
            ("Content-Type", "application/json"),
            ("X-Harness-CSRF", "1"),
            ("Cookie", "harness_owner=deadbeef"),
        ],
        Some(&format!(
            "{{\"candidate_id\":\"{candidate}\",\"review_id\":\"deadbeef\",\"decision\":\"approve\"}}"
        )),
    );
    assert_eq!(approve.0, 401, "{}", approve.1);
    assert_eq!(walk(&repo.root), before, "approve с чужим cookie не пишет");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    let _ = server.kill();
    let _ = server.wait();
}

#[test]
fn high_risk_promotion_needs_the_full_review_id() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let (code, text, stderr) = promotion_review(&repo, &run);
    assert_eq!(code, 0, "stdout: {text}\nstderr: {stderr}");
    assert!(text.contains("HIGH-RISK"), "{text}");
    assert!(text.contains("пароля владельца"), "{text}");
    let review_id = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("review_id: `"))
        .and_then(|rest| rest.strip_suffix('`'))
        .expect("review id")
        .to_string();
    let store = configured_owner(&repo, PASSWORD);
    let before = walk(&repo.root);

    // The exact review_id, typed by the executor that also created the PTY, is still required: an
    // absent or wrong `--confirm-high-risk` refuses before the password is read, and nothing moves.
    for confirm in [None, Some("deadbeef")] {
        let mut args = vec![
            "proposal",
            "accept",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
        ];
        if let Some(confirm) = confirm {
            args.push("--confirm-high-risk");
            args.push(confirm);
        }
        let (status, stdout, stderr) =
            run_harness_with_stdin(&repo.root, &args, Some(&format!("{PASSWORD}\n")));
        assert_eq!(status, 1, "stdout: {stdout}\nstderr: {stderr}");
        assert!(stderr.contains("high-risk"), "{stderr}");
        assert_eq!(walk(&repo.root), before, "high-risk refusal пишет");
    }
    assert!(
        !repo
            .root
            .join("library/harness/trees")
            .join(&candidate)
            .exists()
    );

    // With the full review_id the same password accepts exactly the reviewed tree.
    let args = [
        "proposal",
        "accept",
        "--run",
        &run,
        "--expect-candidate",
        &candidate,
        "--confirm-high-risk",
        &review_id,
    ];
    let (status, stdout, stderr) =
        run_harness_with_stdin(&repo.root, &args, Some(&format!("{PASSWORD}\n")));
    assert_eq!(status, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("принято"), "{stdout}");
    let _ = store;
}

#[test]
fn promote_apply_reads_the_password_from_stdin_and_writes_the_reviewed_tree() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let review_id = review_id_of(&repo, &run).expect("review id");
    let _store = configured_owner(&repo, PASSWORD);
    let before = walk(&repo.root);

    // A wrong password is an owner-authority refusal and writes nothing, not a usage error.
    let (status, stdout, stderr) = run_harness_with_stdin(
        &repo.root,
        &[
            "promote",
            "apply",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--confirm-high-risk",
            &review_id,
        ],
        Some("not the owner password\n"),
    );
    assert_eq!(status, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_FAILED"), "{stderr}");
    assert_eq!(walk(&repo.root), before, "неверный пароль не пишет");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);

    // The right password accepts exactly the frozen candidate.
    let (status, stdout, stderr) = run_harness_with_stdin(
        &repo.root,
        &[
            "promote",
            "apply",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--confirm-high-risk",
            &review_id,
        ],
        Some(&format!("{PASSWORD}\n")),
    );
    assert_eq!(status, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("принято"), "{stdout}");
    assert_eq!(
        repo.read(".harness/systemprompt.md"),
        SHORT_PROMPT,
        "записано ровно проверенное дерево"
    );
    let audit = repo.read("promotion/audit.jsonl");
    assert!(audit.contains("\"outcome\":\"applied\""), "{audit}");
    assert!(audit.contains("\"surface\":\"promote apply\""), "{audit}");
    assert!(audit.contains("\"via\":\"stdin-password\""), "{audit}");
    assert!(!audit.contains(PASSWORD), "пароль не в audit: {audit}");

    // The password never reaches the environment, stdout/stderr, the audit or the run files.
    for path in [
        report.dir.join("REPORT.md"),
        report.dir.join("proposal/proposal.json"),
        repo.root.join("promotion/audit.jsonl"),
    ] {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            !text.contains(PASSWORD),
            "пароль не в {}: {text}",
            path.display()
        );
    }
    assert!(!stdout.contains(PASSWORD) && !stderr.contains(PASSWORD));
    assert!(
        !std::env::var_os("HARNESS_OWNER_PASSWORD").is_some_and(|value| value == PASSWORD),
        "пароль не ходит через env"
    );

    // A repeated accept is idempotent: it asks for no password and changes nothing.
    let after = walk(&repo.root);
    let (status, stdout, stderr) = run_harness_with_stdin(
        &repo.root,
        &[
            "promote",
            "apply",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
        ],
        None,
    );
    assert_eq!(status, 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("уже принято"), "{stdout}");
    assert_eq!(walk(&repo.root), after, "повторный accept не пишет");
}

#[test]
fn a_closed_stdin_with_a_configured_owner_store_refuses_without_writing() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let review_id = review_id_of(&repo, &run).expect("review id");
    let _store = configured_owner(&repo, PASSWORD);
    let before = walk(&repo.root);

    // A script with stdin closed is the common case; the prompt must fail closed instead of hanging
    // or treating "nothing typed" as consent.
    let (status, stdout, stderr) = run_harness(
        &repo.root,
        &[
            "promote",
            "apply",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--confirm-high-risk",
            &review_id,
        ],
    );
    assert_eq!(status, 1, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stderr.contains("OWNER_AUTH_FAILED"), "{stderr}");
    assert_eq!(walk(&repo.root), before, "пустой stdin не пишет");
    assert_eq!(repo.read(".harness/systemprompt.md"), BASE_PROMPT);
    assert!(
        !repo
            .root
            .join("library/harness/trees")
            .join(&candidate)
            .exists()
    );
}

#[test]
fn a_password_on_the_command_line_is_refused_without_echoing_it() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let secret = "9f1c-totally-not-a-real-password";
    let before = walk(&repo.root);
    for args in [
        vec![
            "proposal",
            "accept",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--approve-code",
            secret,
        ],
        vec![
            "promote",
            "apply",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--approve-code",
            secret,
        ],
        vec![
            "improve",
            "--task-file",
            "TASK.md",
            "--apply",
            "--approve-code",
            secret,
        ],
    ] {
        let (status, stdout, stderr) = run_harness(&repo.root, &args);
        assert_eq!(status, 2, "stdout: {stdout}\nstderr: {stderr}");
        assert!(stderr.contains("пароль в argv запрещён"), "{stderr}");
        assert!(
            !stdout.contains(secret) && !stderr.contains(secret),
            "секрет не эхоится"
        );
    }
    assert_eq!(walk(&repo.root), before, "argv-отказ не пишет");
}

#[test]
fn drift_after_review_refuses_the_old_password() {
    let repo = Repo::new();
    let suite = cycle_suite("коротко");
    let report = run_ok(&repo, &suite);
    let proposal = report.proposal.as_ref().expect("bundle");
    let run = proposal.run.clone();
    let candidate = proposal.candidate.as_ref().expect("кандидат").id.clone();
    let review_id = review_id_of(&repo, &run).expect("review id");
    let _store = configured_owner(&repo, PASSWORD);

    // The working tree moves between the review and the act. The bundle is frozen, so the accept
    // still writes exactly the measured tree; only the frozen inputs may refuse, and they do.
    repo.write(".harness/systemprompt.md", "внешняя правка\n");
    let (status, _, stderr) = run_harness_with_stdin(
        &repo.root,
        &[
            "proposal",
            "accept",
            "--run",
            &run,
            "--expect-candidate",
            &candidate,
            "--confirm-high-risk",
            &review_id,
        ],
        Some(&format!("{PASSWORD}\n")),
    );
    assert_ne!(status, 0, "{stderr}");
    assert_eq!(repo.read(".harness/systemprompt.md"), "внешняя правка\n");
}
