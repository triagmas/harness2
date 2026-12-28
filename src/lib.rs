//! A thin personal agent harness.
//!
//! The harness is a tree of editable files, not a program with settings: [`Tree`] holds the
//! files, [`Manifest`] declares which of them are editable and how expensive they are, and
//! [`assemble`] turns the tree into the one always-on document that reaches the model.
//!
//! Before a request goes out, the router picks the skills that apply and their bodies join the
//! context — the second layer of automatic skill selection, after the trigger lines that are
//! already part of the always-on document. The agent loop then lets the model ask for tools,
//! gated by the permission rules in the harness.

pub mod agent;
pub mod assemble;
pub mod changes;
pub mod context;
pub mod cycle_budget;
pub mod dialogue;
pub mod doctor;
pub mod eval_gate;
pub mod experiment;
pub mod full_auto;
pub mod improve;
pub mod improvement_harness;
pub mod manifest;
pub mod memory;
pub mod owner;
pub mod permissions;
pub mod pilot;
pub mod policy;
pub mod promotion;
pub mod proposal;
pub mod provider;
pub mod quarantine;
pub mod router;
pub mod runs;
pub mod server;
pub mod session;
pub mod shell;
pub mod skills;
pub mod subagents;
pub mod tools;
pub mod tree;
pub mod tui;
pub mod undo;
mod undo_api;
pub mod validate;

pub use agent::{Agent, Approver, Event, Model, Outcome, RefuseAll, StdinApprover, Step};
pub use assemble::{
    Skill, assemble, assemble_with, collect_scripts, collect_skills, strip_comments,
};
pub use context::{Compaction, Policy};
pub use manifest::{Manifest, ProviderConfig};
pub use memory::{Layer, Record};
pub use permissions::{Permissions, Verdict};
pub use provider::{Message, Provider};
pub use router::{Pick, Selection, describe, select};
pub use runs::Run;
pub use session::Session;
pub use skills::{Loaded, load, render};
pub use subagents::Role;
pub use tools::{ToolCall, ToolContext};
pub use tree::{Tree, normalize_rel};
pub use undo::{Report, Snapshot};
pub use validate::{Issue, validate};
