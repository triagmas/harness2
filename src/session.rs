//! One open repository: the tree, the manifest, the project instructions and the permission rules,
//! loaded and checked once so the CLI and the TUI share the same view.

use std::path::PathBuf;

use crate::agent::{Conversation, Model};
use crate::assemble::{Skill, assemble, assemble_with, collect_skills};
use crate::manifest::Manifest;
use crate::permissions::Permissions;
use crate::router::{self, Selection};
use crate::skills::{self, Loaded};
use crate::tree::Tree;
use crate::validate::validate;

pub struct Session {
    pub root: PathBuf,
    pub harness_root: PathBuf,
    pub tree: Tree,
    pub manifest: Manifest,
    /// Exact bytes of `.harness/harness.yaml` this session parsed. Acceptance compares them with
    /// disk, so a concurrent edit of the configuration is detected even though `Tree` excludes it.
    pub manifest_bytes: Vec<u8>,
    pub project_instructions: String,
    /// The instructions file as read at open, or `None` if it did not exist. It takes part in
    /// candidate validation, so a change during the iteration is a stale input too.
    pub project_instructions_bytes: Option<Vec<u8>>,
    pub permissions: Permissions,
    /// The talk so far. It lives with the session, not with a turn: the next request has to see
    /// what the previous one asked and answered, or the window and the model disagree about what
    /// is being discussed.
    pub conversation: Conversation,
    /// Answers the human gave for the rest of the session. A grant is not a rule, so it is not in
    /// the tree — but it is not a turn either: "до конца сессии" has to outlive one request.
    pub grants: Permissions,
}

impl Session {
    /// Load everything and refuse to open a broken harness: validation runs before any request.
    pub fn open(root: impl Into<PathBuf>) -> Result<Session, String> {
        let root = root.into();
        let harness_root = root.join(crate::manifest::HARNESS_DIR);
        let (manifest_bytes, manifest) = Manifest::load_with_bytes(&harness_root)?;
        let tree = Tree::load(&harness_root)?;
        let instructions_path = root.join(&manifest.project_instructions);
        // One read for both the text used in assembly and the bytes acceptance compares later. Two
        // reads could disagree if the file is edited while the session is opening.
        let project_instructions_bytes = std::fs::read(&instructions_path).ok();
        let project_instructions = project_instructions_bytes
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or_default()
            .to_string();

        let plain = assemble(&tree, &manifest, &project_instructions);
        let issues = validate(&tree, &manifest, &plain);
        if !issues.is_empty() {
            let mut text = String::new();
            for issue in &issues {
                text.push_str(&format!("{issue}\n"));
            }
            text.push_str(&format!("\n{} problem(s) in the harness", issues.len()));
            return Err(text);
        }

        let permissions = Permissions::load(&harness_root)?;
        Ok(Session {
            root,
            harness_root,
            tree,
            manifest,
            manifest_bytes,
            project_instructions,
            project_instructions_bytes,
            permissions,
            conversation: Conversation::default(),
            grants: Permissions::default(),
        })
    }

    /// Re-read the tree between turns.
    ///
    /// A turn can change the harness: `remember` writes a fact, an accepted candidate changes a
    /// skill or a rule. A session that keeps the tree it opened with goes on talking about a
    /// harness that no longer exists — and the window shows the change while the model does not.
    ///
    /// A broken update is not applied: the last working version stays in force and the reason is
    /// returned, because a session silently falling back to the old tree would be lying about what
    /// it read. The conversation and the session grants survive either way: they belong to the
    /// talk, not to the tree.
    pub fn refresh(&mut self) -> Result<(), String> {
        let fresh = Session::open(self.root.clone())?;
        self.tree = fresh.tree;
        self.manifest = fresh.manifest;
        self.manifest_bytes = fresh.manifest_bytes;
        self.project_instructions = fresh.project_instructions;
        self.project_instructions_bytes = fresh.project_instructions_bytes;
        self.permissions = fresh.permissions;
        Ok(())
    }

    /// The always-on document, without any skills loaded.
    pub fn always_on(&self) -> String {
        assemble(&self.tree, &self.manifest, &self.project_instructions)
    }

    pub fn skills(&self) -> Vec<Skill> {
        collect_skills(&self.tree, &self.manifest)
    }

    pub fn load_skills(&self, names: &[String]) -> Vec<Loaded> {
        skills::load(&self.tree, &self.manifest, names)
    }

    /// The context for one turn, with the chosen skills in it.
    pub fn context(&self, loaded: &[Loaded]) -> String {
        assemble_with(
            &self.tree,
            &self.manifest,
            &self.project_instructions,
            &skills::render(loaded),
        )
    }

    /// Ask the router which skills this request needs.
    pub fn route(&self, model: &dyn Model, message: &str) -> Result<Selection, String> {
        // A local match costs nothing. On a slow channel it is the difference between one request
        // per turn and two, so it goes first — and anything less than confident goes to the model.
        if let Some(selection) = self.route_local(message) {
            return Ok(selection);
        }
        router::select(
            model,
            &self.skills(),
            message,
            self.manifest.router_max_skills,
        )
    }

    /// The half of routing that needs no endpoint at all. Exposed because a missing provider used
    /// to throw this away too: the CLI wrapped the whole routing step in "do we have a provider",
    /// so a run with no key loaded no skills even when a trigger word already picked one.
    pub fn route_local(&self, message: &str) -> Option<Selection> {
        router::local(&self.skills(), message)
    }
}
