//! Loading a chosen skill into the context.

use crate::assemble::{Skill, strip_frontmatter};
use crate::manifest::Manifest;
use crate::tree::Tree;

/// A skill whose body is going into this turn's context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub name: String,
    pub body: String,
    /// Helpers shipped alongside the skill, relative to the harness root.
    pub scripts: Vec<String>,
}

/// Read the bodies of `names` from the tree, in the order given.
///
/// The frontmatter is dropped: the model does not need the routing metadata once the skill has
/// been routed to, and every byte here is paid for in the request.
pub fn load(tree: &Tree, manifest: &Manifest, names: &[String]) -> Vec<Loaded> {
    let mut loaded = Vec::new();
    for name in names {
        let path = format!("{}/{name}/SKILL.md", manifest.skills_dir);
        let Some(text) = tree.get(&path) else {
            continue;
        };
        let script_prefix = format!("{}/{name}/scripts/", manifest.skills_dir);
        let mut scripts: Vec<String> = tree
            .paths()
            .filter(|rel| rel.starts_with(&script_prefix))
            .cloned()
            .collect();
        scripts.sort();
        loaded.push(Loaded {
            name: name.clone(),
            body: strip_frontmatter(text),
            scripts,
        });
    }
    loaded
}

/// The block appended to the assembled context when skills were chosen.
pub fn render(loaded: &[Loaded]) -> String {
    if loaded.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Loaded skills\n");
    for skill in loaded {
        out.push_str(&format!("\n### {}\n\n", skill.name));
        out.push_str(&skill.body);
        out.push('\n');
        if !skill.scripts.is_empty() {
            out.push_str("\nHelpers shipped with this skill:\n");
            for script in &skill.scripts {
                out.push_str(&format!("- `{script}`\n"));
            }
        }
    }
    out.trim_end().to_string()
}

/// The skill index handed to the router: name and the sentence that says when it applies.
pub fn index(skills: &[Skill]) -> String {
    skills
        .iter()
        .map(|skill| format!("- {}: {}", skill.name, skill.description.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}
