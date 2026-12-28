//! The router pass: which skills does this request need, and why.

use serde::Deserialize;

use crate::agent::Model;
use crate::assemble::Skill;
use crate::skills::index;

pub const ROUTER_SYSTEM: &str = "\
You route a request to the skills that should be loaded for it.

You get a request and a list of skills, one per line, as `name: when it applies`.
Pick the skills that genuinely apply to this request, most relevant first, at most {max}.
A request that no skill covers gets an empty list — that is a normal answer, not a failure.

Answer with JSON only, no prose and no code fence:
[{\"name\": \"<skill name>\", \"reason\": \"<one short line, why this skill>\"}]
Use only names from the list.";

/// One skill the router chose, with the reason it gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub name: String,
    pub reason: String,
}

/// The router's answer, including what it asked for and did not get.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub picks: Vec<Pick>,
    /// Names the router asked for that are not in the tree.
    pub unknown: Vec<String>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.picks.is_empty()
    }

    pub fn names(&self) -> Vec<String> {
        self.picks.iter().map(|pick| pick.name.clone()).collect()
    }
}

#[derive(Debug, Deserialize)]
struct RawPick {
    name: String,
    #[serde(default)]
    reason: String,
}

/// Match the request against the skills' own trigger words, with no request to the model.
///
/// A skill declares its triggers in the frontmatter (`triggers: cargo, clippy, тесты`), so this is
/// the tree's judgement, not a guess about prose. A single winner with strictly more hits than the
/// runner-up is taken; anything less goes to the model — the router exists to guarantee that skills
/// fire, and a tie is not a guarantee.
pub fn local(skills: &[Skill], message: &str) -> Option<Selection> {
    let message = message.to_lowercase();
    let mut scored: Vec<(usize, &Skill, Vec<String>)> = Vec::new();
    for skill in skills {
        let hits: Vec<String> = skill
            .triggers
            .iter()
            .filter(|trigger| message.contains(trigger.as_str()))
            .cloned()
            .collect();
        if !hits.is_empty() {
            scored.push((hits.len(), skill, hits));
        }
    }
    scored.sort_by_key(|(hits, _, _)| std::cmp::Reverse(*hits));
    let (best, skill, hits) = scored.first()?;
    if scored.len() > 1 && scored[1].0 == *best {
        return None;
    }
    Some(Selection {
        picks: vec![Pick {
            name: skill.name.clone(),
            reason: format!("совпало по триггерам: {}", hits.join(", ")),
        }],
        unknown: Vec::new(),
    })
}

/// Ask the model which skills apply. The call itself can fail; the answer being unusable is a
/// separate, quieter failure handled by [`parse`].
pub fn select(
    model: &dyn Model,
    skills: &[Skill],
    message: &str,
    max: usize,
) -> Result<Selection, String> {
    if skills.is_empty() {
        return Ok(Selection::default());
    }
    let system = ROUTER_SYSTEM.replace("{max}", &max.to_string());
    let user = format!("Request:\n{message}\n\nSkills:\n{}", index(skills));
    let raw = model.complete(&system, &user)?;
    Ok(parse(&raw, skills, max))
}

/// Turn whatever the model said into a selection: fenced or bare JSON, unknown names dropped,
/// duplicates collapsed, and never more than `max` picks.
pub fn parse(raw: &str, skills: &[Skill], max: usize) -> Selection {
    let Some(items) = extract_array(raw) else {
        return Selection::default();
    };
    let mut selection = Selection::default();
    for item in items {
        if selection.picks.len() >= max {
            break;
        }
        let name = item.name.trim();
        if name.is_empty() {
            continue;
        }
        let known = skills.iter().any(|skill| skill.name == name);
        if !known {
            if !selection.unknown.iter().any(|seen| seen == name) {
                selection.unknown.push(name.to_string());
            }
            continue;
        }
        if selection.picks.iter().any(|pick| pick.name == name) {
            continue;
        }
        selection.picks.push(Pick {
            name: name.to_string(),
            reason: item.reason.trim().to_string(),
        });
    }
    selection
}

/// Pull a JSON array out of the answer, tolerating a code fence and surrounding prose.
fn extract_array(raw: &str) -> Option<Vec<RawPick>> {
    let start = raw.find('[')?;
    let end = raw.rfind(']')?;
    if end <= start {
        return None;
    }
    let slice = &raw[start..=end];
    if let Ok(items) = serde_json::from_str::<Vec<RawPick>>(slice) {
        return Some(items);
    }
    // Names arriving as bare strings are still usable: they carry no reason, but the pick is real.
    let loose: Vec<String> = serde_json::from_str(slice).ok()?;
    Some(
        loose
            .into_iter()
            .map(|name| RawPick {
                name,
                reason: String::new(),
            })
            .collect(),
    )
}

/// One line per decision, for the person reading the run.
pub fn describe(selection: &Selection) -> String {
    if selection.picks.is_empty() {
        return "router → no skills apply".to_string();
    }
    let mut out = String::new();
    for pick in &selection.picks {
        if pick.reason.is_empty() {
            out.push_str(&format!("router → {}\n", pick.name));
        } else {
            out.push_str(&format!("router → {}: {}\n", pick.name, pick.reason));
        }
    }
    if !selection.unknown.is_empty() {
        out.push_str(&format!(
            "router → ignored unknown skill(s): {}\n",
            selection.unknown.join(", ")
        ));
    }
    out.trim_end().to_string()
}
