//! The command-line half of undo: a list of turns, and a chosen one restored.
//!
//! The mechanism itself is tested inside `undo.rs`; here the question is whether the binary a human
//! types into actually reaches it — the same gap that once hid a streaming method nobody called.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("harness-cli-undo-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch root");
    // The binary validates the tree before it does anything, so the scratch root needs a real one.
    let source = Path::new(env!("CARGO_MANIFEST_DIR"));
    copy_dir(&source.join(".harness"), &root.join(".harness"));
    // The project's own snapshots are not part of a scratch root: this test is about a tree with
    // nothing to undo.
    let _ = std::fs::remove_dir_all(root.join(".harness").join("undo"));
    std::fs::copy(source.join("AGENTS.md"), root.join("AGENTS.md")).expect("AGENTS.md");
    root
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn init_repo(root: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "harness@example.invalid"],
        vec!["config", "user.name", "harness"],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(&args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?}");
    }
}

fn harness(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run harness");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn write(root: &Path, text: &str) {
    std::fs::write(root.join("a.txt"), text).expect("write");
}

fn read(root: &Path) -> String {
    std::fs::read_to_string(root.join("a.txt")).unwrap_or_default()
}

#[test]
fn the_cli_lists_turns_and_undoes_the_chosen_one() {
    if !git_available() {
        eprintln!("skipping: git is not in PATH");
        return;
    }
    let root = scratch("pick");
    init_repo(&root);
    write(&root, "исходное");
    let harness_root = root.join(".harness");

    harness2::undo::take(&root, &harness_root, "первый ход").expect("snapshot");
    write(&root, "после первого");
    harness2::undo::take(&root, &harness_root, "второй ход").expect("snapshot");
    write(&root, "испорчено");

    let (ok, out, err) = harness(&root, &["undo", "--list"]);
    assert!(ok, "{err}");
    assert!(out.contains("1. "), "новейший ход первым: {out}");
    assert!(out.contains("второй ход"), "{out}");
    assert!(out.contains("2. "), "{out}");
    assert!(out.contains("первый ход"), "{out}");

    let (ok, out, err) = harness(&root, &["undo", "2"]);
    assert!(ok, "{err}");
    assert!(out.contains("откат:"), "{out}");
    assert_eq!(
        read(&root),
        "исходное",
        "откат ко второму ходу возвращает состояние перед ним"
    );

    let (ok, out, _) = harness(&root, &["undo", "--list"]);
    assert!(ok);
    assert!(
        !out.contains("первый ход") && !out.contains("второй ход"),
        "использованная точка и всё новее уходят из списка: {out}"
    );
}

#[test]
fn undo_works_even_when_the_harness_is_broken() {
    if !git_available() {
        eprintln!("skipping: git is not in PATH");
        return;
    }
    // The way out of a broken tree cannot require a working tree. A turn that leaves a skill
    // without a description or an over-budget document must still be undoable, so `undo` runs
    // before the tree is loaded and validated.
    let root = scratch("broken");
    init_repo(&root);
    write(&root, "исходное");
    let harness_root = root.join(".harness");
    harness2::undo::take(&root, &harness_root, "ход до поломки").expect("snapshot");
    write(&root, "испорчено");

    std::fs::write(harness_root.join("harness.yaml"), "это: [не yaml\n")
        .expect("break the manifest");

    let (ok, out, err) = harness(&root, &["undo"]);
    assert!(ok, "откат при сломанном харнессе: {err}");
    assert!(out.contains("откат:"), "{out}");
    assert_eq!(read(&root), "исходное");
}

#[test]
fn a_trigger_word_picks_a_skill_even_with_no_provider_configured() {
    // The local half of routing needs no endpoint, but the CLI used to wrap routing in "do we have
    // a provider" and throw the local match away with it. Found by starting the Windows build with
    // an empty environment: `route` answered "no skills loaded" while the trigger word was right
    // there in the message.
    let root = scratch("no-provider");
    let output = Command::new(env!("CARGO_BIN_EXE_harness"))
        .args(["route", "--message", "прогони clippy и тесты", "--root"])
        .arg(&root)
        .env_remove("HARNESS_BASE_URL")
        .env_remove("HARNESS_API_KEY")
        .env_remove("HARNESS_MODEL")
        .output()
        .expect("run");
    let out = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        out.contains("cargo-checks"),
        "локальное совпадение не должно зависеть от провайдера: {out}"
    );
}

#[test]
fn without_snapshots_the_cli_says_so_instead_of_failing() {
    if !git_available() {
        eprintln!("skipping: git is not in PATH");
        return;
    }
    let root = scratch("empty");
    init_repo(&root);
    let (ok, out, _) = harness(&root, &["undo"]);
    assert!(ok, "откатывать нечего — это не ошибка");
    assert!(out.contains("нечего"), "{out}");
}
