//! Catching a broken harness before the first request, not after it.

use std::fmt;

use crate::assemble::parse_frontmatter;
use crate::manifest::Manifest;
use crate::tree::Tree;

/// One thing wrong with the harness: where, and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

fn issue(path: impl Into<String>, message: impl Into<String>) -> Issue {
    Issue {
        path: path.into(),
        message: message.into(),
    }
}

/// Check the whole harness in one pass and report every problem, not just the first.
pub fn validate(tree: &Tree, manifest: &Manifest, assembled: &str) -> Vec<Issue> {
    let mut issues = Vec::new();

    for rel in &manifest.always_on {
        if !tree.contains(rel) {
            issues.push(issue(
                rel.clone(),
                "listed in always_on but missing from the tree",
            ));
        }
    }

    for path in tree.paths() {
        if !path.ends_with("/SKILL.md") {
            continue;
        }
        let dir_name = path.split('/').rev().nth(1).unwrap_or_default().to_string();
        let body = tree.get(path).unwrap_or_default();
        let Some(front) = parse_frontmatter(body) else {
            issues.push(issue(
                path.clone(),
                "frontmatter is missing or unreadable (needs name and description)",
            ));
            continue;
        };
        match front.get("name") {
            None => issues.push(issue(path.clone(), "frontmatter has no name")),
            Some(name) if name != &dir_name => issues.push(issue(
                path.clone(),
                format!("frontmatter name {name:?} does not match directory {dir_name:?}"),
            )),
            Some(_) => {}
        }
        match front.get("description") {
            None => issues.push(issue(
                path.clone(),
                "frontmatter has no description — the trigger line cannot be built",
            )),
            Some(text) if text.trim().is_empty() => issues.push(issue(
                path.clone(),
                "description is empty — the skill would never be triggered",
            )),
            Some(_) => {}
        }
    }

    for issue in missing_scripts(tree, manifest) {
        issues.push(issue);
    }

    for issue in bad_roles(tree, manifest) {
        issues.push(issue);
    }

    if assembled.len() > manifest.always_on_max {
        issues.push(issue(
            "AGENTS.md",
            format!(
                "assembled always-on is {} bytes, over the {} byte budget — cut something",
                assembled.len(),
                manifest.always_on_max
            ),
        ));
    }

    issues
}

/// A role is a file, so it can be wrong in ways the compiler never sees: no mode, no description,
/// or an allowlist naming a tool that does not exist — the last one silently makes the role
/// unable to do its job, which is worse than failing loudly at startup.
fn bad_roles(tree: &Tree, manifest: &Manifest) -> Vec<Issue> {
    let prefix = format!("{}/", manifest.sub_agents_dir);
    let mut issues = Vec::new();

    for path in tree.paths() {
        if !path.starts_with(&prefix) || !path.ends_with("/AGENT.md") {
            continue;
        }
        let body = tree.get(path).unwrap_or_default();
        let Some(front) = parse_frontmatter(body) else {
            issues.push(issue(
                path.clone(),
                "frontmatter is missing or unreadable (needs mode, description and tools)",
            ));
            continue;
        };
        match front.get("mode").map(|mode| mode.trim()) {
            Some("subagent") => {}
            Some(other) => issues.push(issue(
                path.clone(),
                format!("mode is {other:?}, expected \"subagent\""),
            )),
            None => issues.push(issue(path.clone(), "frontmatter has no mode: subagent")),
        }
        match front.get("description") {
            None => issues.push(issue(path.clone(), "frontmatter has no description")),
            Some(text) if text.trim().is_empty() => {
                issues.push(issue(path.clone(), "description is empty"))
            }
            Some(_) => {}
        }
        let tools = front.get("tools").map(String::as_str).unwrap_or_default();
        for tool in tools
            .split(',')
            .map(str::trim)
            .filter(|tool| !tool.is_empty())
        {
            if !crate::tools::NAMES.contains(&tool) {
                issues.push(issue(
                    path.clone(),
                    format!(
                        "allowlist names tool {tool:?}, which does not exist (known: {})",
                        crate::tools::NAMES.join(", ")
                    ),
                ));
            }
        }
    }
    issues
}

/// A script named anywhere in the tree has to exist in the tree.
///
/// A skill that invokes a helper it does not ship is the failure this catches: it looks fine until
/// the moment it is triggered, and then it is missing exactly when it is needed.
fn missing_scripts(tree: &Tree, manifest: &Manifest) -> Vec<Issue> {
    let marker = format!("{}/", manifest.scripts_dir);
    let mut issues = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for (path, body) in tree.iter() {
        for (index, _) in body.match_indices(&marker) {
            let tail = &body[index..];
            let name: String = tail
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/'))
                .collect();
            if !(name.ends_with(".rs") || name.ends_with(".py")) {
                continue;
            }
            if seen.iter().any(|known| known == &name) {
                continue;
            }
            seen.push(name.clone());
            let exists = tree.contains(&name)
                || tree
                    .paths()
                    .any(|known| known.ends_with(&format!("/{name}")));
            if !exists {
                issues.push(issue(
                    path.clone(),
                    format!("names {name}, which is not in the tree"),
                ));
            }
        }
    }

    issues
}
