//! The four ways a harness breaks, each caught before the first request.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use harness2::{Manifest, Tree, assemble, validate};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A throwaway repository root with a `.harness/` tree inside it.
struct Repo {
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("harness2-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(root.join(".harness")).expect("temp repo");
        let repo = Repo { root };
        repo.write(
            ".harness/harness.yaml",
            "name: test\n\
             always_on:\n\
             \x20 - systemprompt.md\n\
             always_on_max: 8000\n\
             skills_dir: skills\n\
             sub_agents_dir: sub_agents\n\
             scripts_dir: scripts\n\
             project_instructions: AGENTS.md\n",
        );
        repo.write(".harness/systemprompt.md", "Persona.\n");
        repo.write("AGENTS.md", "Project rules.\n");
        repo
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    fn check(&self) -> (String, Vec<String>) {
        let harness_root = self.root.join(".harness");
        let manifest = Manifest::load(&harness_root).expect("manifest");
        let tree = Tree::load(&harness_root).expect("tree");
        let project = std::fs::read_to_string(self.root.join("AGENTS.md")).unwrap_or_default();
        let assembled = assemble(&tree, &manifest, &project);
        let issues = validate(&tree, &manifest, &assembled)
            .into_iter()
            .map(|issue| format!("{issue}"))
            .collect();
        (assembled, issues)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn stub_components_assemble_to_just_the_project_instructions() {
    let repo = Repo::new();
    repo.write(".harness/guardrails.md", "<!-- stub -->\n");
    let (assembled, issues) = repo.check();
    assert_eq!(assembled, "Persona.\n\nProject rules.\n");
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn a_skill_becomes_a_trigger_line_and_the_project_stays_last() {
    let repo = Repo::new();
    repo.write(
        ".harness/skills/check/SKILL.md",
        "---\nname: check\ndescription: Checking a build\n---\n\nRun the checks.\n",
    );
    let (assembled, issues) = repo.check();
    assert!(issues.is_empty(), "{issues:?}");
    assert!(
        assembled.contains(
            "- Когда: Checking a build, — прочитай .harness/skills/check/SKILL.md и следуй ему."
        ),
        "{assembled}"
    );
    let skill_at = assembled
        .find("прочитай .harness/skills/check/SKILL.md")
        .expect("skill");
    let project_at = assembled.find("Project rules.").expect("project");
    assert!(skill_at < project_at, "{assembled}");
}

#[test]
fn a_skill_without_a_description_is_rejected() {
    let repo = Repo::new();
    repo.write(
        ".harness/skills/broken/SKILL.md",
        "---\nname: broken\n---\n\nBody.\n",
    );
    let (_, issues) = repo.check();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("skills/broken/SKILL.md"), "{issues:?}");
    assert!(issues[0].contains("description"), "{issues:?}");
}

#[test]
fn a_skill_name_that_does_not_match_its_directory_is_rejected() {
    let repo = Repo::new();
    repo.write(
        ".harness/skills/one/SKILL.md",
        "---\nname: two\ndescription: Something\n---\n\nBody.\n",
    );
    let (_, issues) = repo.check();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("does not match directory"), "{issues:?}");
}

#[test]
fn a_named_script_that_does_not_exist_is_rejected() {
    let repo = Repo::new();
    repo.write(
        ".harness/skills/check/SKILL.md",
        "---\nname: check\ndescription: Checking a build\n---\n\nRun scripts/verify.py first.\n",
    );
    let (_, issues) = repo.check();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("scripts/verify.py"), "{issues:?}");

    repo.write(
        ".harness/scripts/verify.py",
        "\"\"\"Verify the build.\"\"\"\n",
    );
    let (assembled, issues) = repo.check();
    assert!(issues.is_empty(), "{issues:?}");
    assert!(
        assembled.contains("`.harness/scripts/verify.py` — Verify the build."),
        "{assembled}"
    );
}

#[test]
fn every_role_the_goal_promises_is_a_file_that_loads() {
    // The goal doc names three roles. A role that is named in the spec and missing from the tree is
    // worse than one nobody promised: the harness would answer "нет такой роли" at the first task.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let harness_root = root.join(".harness");
    let tree = Tree::load(&harness_root).expect("tree");
    let manifest = Manifest::load(&harness_root).expect("manifest");

    for name in ["reviewer", "brainstormer", "analyst", "composer"] {
        let role = harness2::subagents::load(&tree, &manifest.sub_agents_dir, name)
            .unwrap_or_else(|err| panic!("роль {name}: {err}"));
        assert!(
            !role.description.trim().is_empty(),
            "роль {name} без описания не попадает в индекс"
        );
        assert!(
            !role.body.trim().is_empty(),
            "роль {name} без тела станет системным сообщением из пустоты"
        );
    }
}

#[test]
fn an_always_on_file_over_budget_is_rejected() {
    let repo = Repo::new();
    repo.write(
        ".harness/harness.yaml",
        "name: test\n\
         always_on:\n\
         \x20 - systemprompt.md\n\
         always_on_max: 20\n\
         skills_dir: skills\n\
         sub_agents_dir: sub_agents\n\
         scripts_dir: scripts\n\
         project_instructions: AGENTS.md\n",
    );
    let (_, issues) = repo.check();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("over the 20 byte budget"), "{issues:?}");
}

#[test]
fn assembly_is_deterministic() {
    let repo = Repo::new();
    repo.write(
        ".harness/skills/b-skill/SKILL.md",
        "---\nname: b-skill\ndescription: Second\n---\n",
    );
    repo.write(
        ".harness/skills/a-skill/SKILL.md",
        "---\nname: a-skill\ndescription: First\n---\n",
    );
    let (first, _) = repo.check();
    let (second, _) = repo.check();
    assert_eq!(first, second);
    let a = first.find("a-skill").expect("a");
    let b = first.find("b-skill").expect("b");
    assert!(a < b, "skills are sorted by name:\n{first}");
}

#[test]
fn the_harness_shipped_in_this_repo_is_valid() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let harness_root = root.join(".harness");
    let manifest = Manifest::load(&harness_root).expect("manifest");
    let tree = Tree::load(&harness_root).expect("tree");
    let project = std::fs::read_to_string(root.join("AGENTS.md")).unwrap_or_default();
    let assembled = assemble(&tree, &manifest, &project);
    let issues: Vec<String> = validate(&tree, &manifest, &assembled)
        .into_iter()
        .map(|issue| format!("{issue}"))
        .collect();
    assert!(issues.is_empty(), "{issues:?}");
    assert!(assembled.contains("cargo-checks"), "{assembled}");
}
