//! Turning the tree into the one always-on document that reaches the model.

use std::collections::BTreeMap;

use crate::manifest::Manifest;
use crate::tree::Tree;

/// A skill as assembly sees it: the directory name and the sentence that triggers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Words that pick this skill without asking the model. The description is written for the
    /// model and reads like prose; these are written for the local match and are meant to be blunt.
    pub triggers: Vec<String>,
}

/// A deterministic helper script, with the one line that describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub path: String,
    pub about: String,
}

/// A component made only of HTML comments renders to nothing.
///
/// Anything else is verbatim: emptying is how an always-on file is switched off without being
/// deleted, so partial edits keep their comments and their text.
pub fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => return out.trim().to_string(),
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Parse a leading `---` YAML frontmatter block into its scalar fields.
pub fn strip_frontmatter(text: &str) -> String {
    if parse_frontmatter(text).is_none() {
        return text.trim().to_string();
    }
    let mut lines = text.lines();
    // The opening delimiter was already validated by parse_frontmatter; drop it and everything up
    // to the closing one.
    lines.next();
    let mut body = String::new();
    let mut closed = false;
    for line in lines {
        if !closed {
            if line.trim() == "---" {
                closed = true;
            }
            continue;
        }
        body.push_str(line);
        body.push('\n');
    }
    body.trim().to_string()
}

pub fn parse_frontmatter(text: &str) -> Option<BTreeMap<String, String>> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut block = String::new();
    for line in lines {
        if line.trim() == "---" {
            return serde_norway::from_str(&block).ok();
        }
        block.push_str(line);
        block.push('\n');
    }
    None
}

/// The skill directory name for a `{skills_dir}/<name>/SKILL.md` path.
fn skill_name(rel: &str, prefix: &str) -> Option<String> {
    let rest = rel.strip_prefix(prefix)?;
    let name = rest.strip_suffix("SKILL.md")?;
    let name = name.trim_end_matches('/');
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name.to_string())
}

/// Every skill in the tree, sorted by name.
pub fn collect_skills(tree: &Tree, manifest: &Manifest) -> Vec<Skill> {
    let mut skills = Vec::new();
    for path in tree.paths() {
        let Some(dir_name) = skill_name(path, &format!("{}/", manifest.skills_dir)) else {
            continue;
        };
        let body = tree.get(path).unwrap_or_default();
        let front = parse_frontmatter(body).unwrap_or_default();
        let declared = front.get("name").cloned().unwrap_or_default();
        let name = if declared.is_empty() {
            dir_name
        } else {
            declared
        };
        let description = front.get("description").cloned().unwrap_or_default();
        let triggers = front
            .get("triggers")
            .map(|list| {
                list.split(',')
                    .map(|word| word.trim().to_lowercase())
                    .filter(|word| !word.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        skills.push(Skill {
            name,
            description,
            triggers,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// The pointer line that makes a skill discoverable at all: without it the file is never opened.
pub fn trigger_line(skill: &Skill, manifest: &Manifest) -> String {
    // The line is read by the model in the same breath as the Russian instructions around it, so
    // it is written in the same language. A half-English sentence in an otherwise Russian prompt
    // reads like boilerplate and gets skipped.
    format!(
        "- Когда: {}, — прочитай {}/{}/{}/SKILL.md и следуй ему.",
        skill.description.trim().trim_end_matches('.'),
        crate::manifest::HARNESS_DIR,
        manifest.skills_dir,
        skill.name
    )
}

/// Every script in the tree, with the first line of its documentation.
pub fn collect_scripts(tree: &Tree, manifest: &Manifest) -> Vec<Script> {
    let mut scripts = Vec::new();
    for path in tree.paths() {
        let Some(rest) = path.strip_prefix(&format!("{}/", manifest.scripts_dir)) else {
            continue;
        };
        if rest.contains('/') {
            continue;
        }
        let is_script = rest.ends_with(".rs") || rest.ends_with(".py");
        if !is_script {
            continue;
        }
        let body = tree.get(path).unwrap_or_default();
        scripts.push(Script {
            path: path.clone(),
            about: first_doc_line(body),
        });
    }
    scripts.sort_by(|a, b| a.path.cmp(&b.path));
    scripts
}

fn first_doc_line(body: &str) -> String {
    for line in body.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("//!") {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
        if let Some(rest) = line.strip_prefix('#') {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
        if line.starts_with("\"\"\"") {
            let rest = line.trim_matches('"').trim();
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    "helper script".to_string()
}

/// Compose the always-on document: always-on components, skill pointers, scripts, the skills
/// loaded for this turn, then the author's own instructions last — the project is more specific
/// than the harness, so it wins.
pub fn assemble(tree: &Tree, manifest: &Manifest, project_instructions: &str) -> String {
    assemble_with(tree, manifest, project_instructions, "")
}

/// As [`assemble`], plus a block of skill bodies chosen for this turn.
pub fn assemble_with(
    tree: &Tree,
    manifest: &Manifest,
    project_instructions: &str,
    loaded_skills: &str,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    for rel in &manifest.always_on {
        if let Some(body) = tree.get(rel) {
            let body = strip_comments(body);
            if !body.is_empty() {
                parts.push(body);
            }
        }
    }

    let skills = collect_skills(tree, manifest);
    if !skills.is_empty() {
        let lines: Vec<String> = skills
            .iter()
            .map(|skill| trigger_line(skill, manifest))
            .collect();
        parts.push(lines.join("\n"));
    }

    let scripts = collect_scripts(tree, manifest);
    if !scripts.is_empty() {
        let mut block = String::from("# Helper scripts\n");
        for script in scripts {
            block.push_str(&format!(
                "- `{}/{}` — {}\n",
                crate::manifest::HARNESS_DIR,
                script.path,
                script.about
            ));
        }
        parts.push(block.trim_end().to_string());
    }

    let loaded = loaded_skills.trim();
    if !loaded.is_empty() {
        parts.push(loaded.to_string());
    }

    let project = project_instructions.trim();
    if !project.is_empty() {
        parts.push(project.to_string());
    }

    let mut out = parts.join("\n\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            name: "test".into(),
            always_on: vec!["systemprompt.md".into()],
            always_on_max: 8_000,
            skills_dir: "skills".into(),
            sub_agents_dir: "sub_agents".into(),
            scripts_dir: "scripts".into(),
            project_instructions: "AGENTS.md".into(),
            provider: None,
            router_max_skills: 3,
            context_budget_tokens: crate::manifest::DEFAULT_CONTEXT_BUDGET_TOKENS,
            context_keep_recent: crate::manifest::DEFAULT_CONTEXT_KEEP_RECENT,
            editable: Vec::new(),
        }
    }

    #[test]
    fn a_comment_only_component_renders_to_nothing() {
        assert_eq!(strip_comments("<!-- c1 stub -->\n<!-- more -->\n"), "");
        assert_eq!(strip_comments("<!-- c1 -->\nReal text.\n"), "Real text.");
    }

    #[test]
    fn trigger_line_reads_like_a_sentence() {
        let skill = Skill {
            name: "cargo-checks".into(),
            description: "Проверка Rust-проекта.".into(),
            triggers: Vec::new(),
        };
        assert_eq!(
            trigger_line(&skill, &manifest()),
            "- Когда: Проверка Rust-проекта, — прочитай .harness/skills/cargo-checks/SKILL.md и следуй ему."
        );
    }

    #[test]
    fn assembly_order_is_components_then_skills_then_project() {
        let mut tree = Tree::default();
        tree.insert("systemprompt.md", "Persona.").unwrap();
        tree.insert(
            "skills/check/SKILL.md",
            "---\nname: check\ndescription: Checking things\n---\n\nBody.\n",
        )
        .unwrap();
        let out = assemble(&tree, &manifest(), "Project rules.");
        let persona = out.find("Persona.").unwrap();
        let skill = out.find("- Когда: Checking things").unwrap();
        let project = out.find("Project rules.").unwrap();
        assert!(persona < skill && skill < project, "{out}");
    }
}
