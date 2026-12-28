//! The immutable record M9-B writes for one imported candidate.
//!
//! Everything here is data about an untrusted candidate; no field is ever composed into the
//! always-on document or the trusted memory. The record is strict on purpose: an unknown field or
//! a foreign schema version makes the entry `corrupt` instead of silently re-interpreted.

use serde::{Deserialize, Serialize};

use crate::experiment::{Producer, SuiteRefManifest};

/// The schema of `quarantine.json` and `rejection.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// Only the states M9-B can produce. There is deliberately no `promoted`: promotion belongs to a
/// later, owner-controlled step.
pub const TRUST_PROVISIONAL: &str = "provisional";
pub const TAINT_UNVERIFIED: &str = "unverified";

/// The immutable import record. It is never rewritten after publication; `rejection.json` is the
/// only mutable annotation and it never changes this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineManifest {
    pub schema_version: u32,
    pub candidate_id: String,
    pub baseline_id: String,
    pub candidate: CandidateRef,
    pub source: SourceRef,
    pub bundle: Vec<BundleEntry>,
    pub labels: Labels,
    pub lesson: String,
    pub imported_at: String,
    pub expires_at: String,
    pub notes: String,
}

/// The candidate the record names, copied from `trees/candidate/tree.json` after its id matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRef {
    pub tree_id: String,
    pub files: Vec<CandidateFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateFile {
    pub path: String,
    pub sha256: String,
}

/// Where the evidence came from and what M9-A concluded about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub run_id: String,
    pub experiment_manifest_sha256: String,
    pub experiment_status: String,
    /// `PASS` or `none`, the only gates a verified M9-A run can carry.
    pub gate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_report_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<SuiteRefManifest>,
    pub producer: Producer,
}

/// The one trust transition M9-B performs: `verified` evidence becomes `provisional` data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Labels {
    pub taint: Vec<String>,
    pub trust: String,
}

/// One copied file. `path` is relative to the entry directory and is validated before it is used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    pub path: String,
    pub kind: String,
    pub sha256: String,
    pub size: u64,
}

/// The only mutable annotation. It records a decision, not a trust change: the evidence stays,
/// nothing is promoted and nothing is deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rejection {
    pub schema_version: u32,
    pub at: String,
    pub reason: String,
    pub by: String,
}
