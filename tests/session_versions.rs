//! A session has one harness version at a time, and it is the current one.
//!
//! The tree is read once when the session opens, but a turn can change it: `remember` writes a
//! fact, an accepted candidate replaces a skill. These tests are about the seam — a fact written
//! between turns is in the next context, a broken update is not applied, and the session keeps
//! talking about the harness it actually has.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness2::Session;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("harness2-session-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".harness")).expect("temp repo");
        let repo = Repo { root };
        repo.write(
            ".harness/harness.yaml",
            "name: test\n\
             always_on:\n\
             \x20 - systemprompt.md\n\
             \x20 - LongTermMEMORY.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n",
        );
        repo.write(".harness/systemprompt.md", "Persona.\n");
        repo.write(".harness/LongTermMEMORY.md", "- Пока пусто.\n");
        repo.write("AGENTS.md", "Project rules.\n");
        repo.write(
            ".harness/skills/cargo-checks/SKILL.md",
            "---\nname: cargo-checks\ndescription: когда просят прогнать clippy\ntriggers: clippy\n---\n\n# cargo-checks\n\nПрогоняй clippy.\n",
        );
        repo
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    fn open(&self) -> Session {
        Session::open(&self.root).expect("open session")
    }
}

#[test]
fn a_fact_written_between_turns_is_in_the_next_context() {
    // `remember` writes the file; the session has to re-read it, or the fact exists only on disk.
    let repo = Repo::new();
    let mut session = repo.open();
    assert!(!session.always_on().contains("Тесты запускаем один раз"));

    repo.write(
        ".harness/LongTermMEMORY.md",
        "- Тесты запускаем один раз за ход, повторный прогон — только после правки.\n",
    );
    session.refresh().expect("refresh");

    assert!(
        session.always_on().contains("Тесты запускаем один раз"),
        "факт должен попасть в контекст следующего хода"
    );
}

#[test]
fn an_edited_skill_is_picked_up_by_the_next_turn() {
    let repo = Repo::new();
    let mut session = repo.open();
    let before = session.skills();
    assert_eq!(before.len(), 1);
    assert!(before[0].description.contains("clippy"));

    repo.write(
        ".harness/skills/cargo-checks/SKILL.md",
        "---\nname: cargo-checks\ndescription: когда просят прогнать тесты и clippy\ntriggers: clippy, тесты\n---\n\n# cargo-checks\n\nПрогоняй оба.\n",
    );
    session.refresh().expect("refresh");

    let after = session.skills();
    assert!(
        after[0].description.contains("тесты"),
        "новое описание скилла видно следующему ходу: {:?}",
        after[0]
    );
}

#[test]
fn a_broken_update_keeps_the_last_working_tree_and_says_why() {
    // A session that silently went on with the old tree would be lying about what it read; one
    // that took a broken tree would be broken itself. Neither: keep the working version, say why.
    let repo = Repo::new();
    let mut session = repo.open();
    let working = session.always_on();

    repo.write(
        ".harness/skills/cargo-checks/SKILL.md",
        "---\nname: cargo-checks\ntriggers: clippy\n---\n\n# cargo-checks\n\nБез описания.\n",
    );
    let err = session.refresh().expect_err("поломка должна быть видна");
    assert!(
        err.contains("description"),
        "причина отказа называется: {err}"
    );
    assert_eq!(
        session.always_on(),
        working,
        "прошлая рабочая версия остаётся в силе"
    );
    assert_eq!(session.skills().len(), 1, "скилл не пропал из вида");
}

#[test]
fn the_conversation_and_the_grants_survive_a_refresh() {
    // They belong to the talk, not to the tree: re-reading the harness must not wipe what was
    // already said or what the human already allowed.
    let repo = Repo::new();
    let mut session = repo.open();
    session.conversation.begin("система", "первый запрос");
    session.grants.grant("bash", "cargo test --quiet");

    repo.write(".harness/systemprompt.md", "Другая персона.\n");
    session.refresh().expect("refresh");

    assert_eq!(session.conversation.len(), 2, "история на месте");
    assert!(
        session.always_on().contains("Другая персона"),
        "и новое дерево тоже"
    );
    assert_eq!(
        session.grants.decide("bash", "cargo test --quiet --all"),
        harness2::permissions::Verdict::Allow,
        "сессионное разрешение переживает перечитывание"
    );
}
