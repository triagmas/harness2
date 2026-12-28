//! The harness manifest: what is editable, what is always on, and what it costs.

use std::path::Path;

use serde::Deserialize;

/// The manifest file name, resolved inside the harness root.
/// Where the harness tree lives. Every path the model is told to read starts here, because
/// `read` resolves against the project root, not against the tree.
pub const HARNESS_DIR: &str = ".harness";

pub const MANIFEST_FILE: &str = "harness.yaml";

/// Eight thousand bytes: the number Harness² uses for its Codex surface, for the same reason —
/// the assembled document rides in every request.
pub const DEFAULT_ALWAYS_ON_MAX: usize = 8_000;

/// 32k tokens of history: a comfortable fraction of a modern window, and far more than a
/// single turn needs — folding this late keeps the recent work intact.
pub const DEFAULT_CONTEXT_BUDGET_TOKENS: u64 = 32_000;

/// The last three exchanges are never folded: that is what the model is working on right now.
pub const DEFAULT_CONTEXT_KEEP_RECENT: usize = 6;

/// Three skills per turn: enough for a compound request, few enough that the router has to rank.
pub const DEFAULT_ROUTER_MAX_SKILLS: usize = 3;

/// Where the model lives. Every field is optional so the environment can supply it instead.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProviderConfig {
    pub base_url: Option<String>,
    pub model: Option<String>,
    /// Name of the environment variable that holds the key.
    pub api_key_env: Option<String>,
    /// Some endpoints route by session and refuse requests without it; the harness sends this
    /// header with one id per process when the name is set here.
    pub session_header: Option<String>,
    /// Seconds to wait for one completion. A reasoning model on a loaded endpoint can take a while;
    /// the point is that it is bounded, not that it is short.
    pub timeout_secs: Option<u64>,
    /// Upper bound on one answer, in tokens. Without it a reasoning model may generate for minutes
    /// and the whole step looks like a hung connection.
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub name: String,
    /// Paths composed into the always-on document, in this order.
    pub always_on: Vec<String>,
    #[serde(default = "default_always_on_max")]
    pub always_on_max: usize,
    pub skills_dir: String,
    pub sub_agents_dir: String,
    pub scripts_dir: String,
    /// Path, relative to the repository root, of the author's own instructions file.
    pub project_instructions: String,
    #[serde(default)]
    pub provider: Option<ProviderConfig>,
    #[serde(default = "default_router_max_skills")]
    pub router_max_skills: usize,
    /// History size, in estimated tokens, at which the middle of the conversation is folded.
    /// Zero switches folding off.
    #[serde(default = "default_context_budget")]
    pub context_budget_tokens: u64,
    /// Messages at the end of the history that folding never touches.
    #[serde(default = "default_context_keep_recent")]
    pub context_keep_recent: usize,
    /// Paths an editor role may write, as globs (`skills/*/SKILL.md`). Empty means "no
    /// restriction", which is right for the session and wrong for a candidate: a role that can
    /// rewrite anything is not scoped by its tool list.
    #[serde(default)]
    pub editable: Vec<String>,
}

fn default_always_on_max() -> usize {
    DEFAULT_ALWAYS_ON_MAX
}

fn default_router_max_skills() -> usize {
    DEFAULT_ROUTER_MAX_SKILLS
}

fn default_context_budget() -> u64 {
    DEFAULT_CONTEXT_BUDGET_TOKENS
}

fn default_context_keep_recent() -> usize {
    DEFAULT_CONTEXT_KEEP_RECENT
}

impl Manifest {
    /// The folding policy this manifest describes; `None` when folding is switched off.
    pub fn context_policy(&self) -> Option<crate::context::Policy> {
        if self.context_budget_tokens == 0 {
            return None;
        }
        Some(crate::context::Policy {
            budget_tokens: self.context_budget_tokens,
            keep_recent: self.context_keep_recent,
            ..crate::context::Policy::default()
        })
    }

    /// Read `harness.yaml` from `harness_root`.
    pub fn load(harness_root: &Path) -> Result<Manifest, String> {
        Self::load_with_bytes(harness_root).map(|(_, manifest)| manifest)
    }

    /// Read `harness.yaml` and keep the exact bytes it was parsed from.
    ///
    /// The parsed view is what an iteration validates against; the bytes are what acceptance later
    /// compares with disk. Capturing them together means the comparison cannot silently use a
    /// manifest that was edited between the two reads.
    pub fn load_with_bytes(harness_root: &Path) -> Result<(Vec<u8>, Manifest), String> {
        let path = harness_root.join(MANIFEST_FILE);
        let bytes = std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        let manifest =
            serde_norway::from_str(text).map_err(|err| format!("{}: {err}", path.display()))?;
        Ok((bytes, manifest))
    }
}
