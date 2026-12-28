//! M9-D: one measurable self-improvement pilot.
//!
//! A pilot is a frozen plan: a disposable project, an origin task, a held-out task and a next task,
//! plus explicit budgets. The origin task runs the existing recursion (`improve`, editors, composer,
//! probes). The held-out task is measured only after the candidate is composed, so it cannot guide
//! the edit. The next task runs on a fresh copy of the same frozen project, which is the only way a
//! result can claim transfer instead of restating the origin run.
//!
//! Everything is evidence under `runs/<id>/pilot/`: the exact plan bytes, the frozen workspace,
//! base and candidate trees, every probe transcript, every check, metrics and a hashed artifact
//! list. `pilot.json` is written last. `verify` recomputes the hashes; `report` is read-only.
//!
//! M9-E makes the origin stage sequential: a plan may ask for `k` candidates, each in its own
//! frozen session built from the same base tree and manifest bytes. The first candidate whose own
//! origin check passes, in iteration order, is selected; held-out and next still measure only that
//! one. There is no parallel mode, and `k=1` publishes the same document it published before.
//!
//! Offline mode uses a deterministic scripted model. It proves the mechanism (red → green, the
//! held-out input is withheld, the next task is independent, the trusted tree is untouched, a
//! regression fails the gate), not that a real model improves itself. Real mode is refused unless
//! the owner wrote an approval file outside the workspace and the existing live-pilot guard is set;
//! without that the answer is `REAL_PILOT=WAITING_OWNER_AUTH` and no request is made.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::Model;
use crate::cycle_budget::{self, CycleBudget, CycleReport};
use crate::improve::{self, Limits, Version};
use crate::manifest::{HARNESS_DIR, MANIFEST_FILE as HARNESS_MANIFEST};
use crate::permissions;
use crate::provider::{self, Message, Provider, StreamError, Usage};
use crate::runs;
use crate::session::Session;
use crate::tree::{self, Tree};

/// Directory under a run that holds the pilot evidence.
pub const PILOT_DIR: &str = "pilot";
/// The published manifest. Written last, after every artifact it lists.
pub const MANIFEST_FILE: &str = "pilot.json";
/// Tamper-evident sidecar for the manifest itself.
pub const MANIFEST_DIGEST: &str = "pilot.sha256";
pub const SCHEMA_VERSION: u32 = 1;
pub const PLAN_KIND: &str = "harness2.pilot-plan";
pub const MANIFEST_KIND: &str = "harness2.pilot";
pub const NEXT_MANIFEST_FILE: &str = "next-task.json";
/// The owner supplies this path. The file must live outside the workspace.
pub const APPROVAL_ENV: &str = "HARNESS_PILOT_APPROVAL";
pub const DEFAULT_RESULT_PATH: &str = "result.txt";
/// M9-E: how many sequential origin candidates a plan may ask for.
pub const MAX_K: u32 = 4;
/// The only side `pilot probe` measures: the frozen base of the plan's workspace.
pub const PROBE_BASE_SIDE: &str = "base";
/// M9-E: the only multi-k mode implemented here. It is not a plan field.
pub const MULTI_K_MODE: &str = "sequential";
pub const MULTI_K_SELECTION_RULE: &str =
    "first candidate whose origin check passes, in iteration order";
pub const MAX_PLAN_BYTES: u64 = 256 * 1024;
pub const MAX_PROMPT_CHARS: usize = 100_000;
pub const MAX_COMMAND_CHARS: usize = 2_000;
/// How many development commands a plan may name, and how long each may be.
pub const MAX_DEV_COMMANDS: usize = 4;
pub const MAX_DEV_COMMAND_CHARS: usize = 200;
pub const MAX_CAPTURE_BYTES: usize = 32 * 1024;
pub const MAX_ARTIFACTS: usize = 20_000;
pub const MAX_TASK_SECONDS: u64 = 3_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Offline,
    Real,
}

impl Mode {
    pub fn parse(value: &str) -> Result<Mode, Failure> {
        match value.trim().to_ascii_lowercase().as_str() {
            "offline" | "stub" => Ok(Mode::Offline),
            "real" | "real-llm" => Ok(Mode::Real),
            other => Err(Failure::usage(format!(
                "--mode: expected `offline` or `real`, got `{other}`"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Offline => "offline",
            Mode::Real => "real",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Usage,
    Refused,
    WaitingOwnerAuth,
    Internal,
}

impl FailureKind {
    pub fn exit_code(self) -> u8 {
        match self {
            FailureKind::Usage => 2,
            FailureKind::Refused | FailureKind::Internal => 1,
            FailureKind::WaitingOwnerAuth => 4,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

impl Failure {
    pub fn usage(message: impl Into<String>) -> Failure {
        Failure {
            kind: FailureKind::Usage,
            message: message.into(),
        }
    }

    pub fn refused(message: impl Into<String>) -> Failure {
        Failure {
            kind: FailureKind::Refused,
            message: message.into(),
        }
    }

    pub fn waiting(message: impl Into<String>) -> Failure {
        Failure {
            kind: FailureKind::WaitingOwnerAuth,
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Failure {
        Failure {
            kind: FailureKind::Internal,
            message: message.into(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        self.kind.exit_code()
    }
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub schema_version: u32,
    pub kind: String,
    pub id: String,
    /// M9-E: sequential origin candidates. Absent means 1, which is the only shape old plans and
    /// old evidence have. There is no parallel mode: `deny_unknown_fields` refuses any other field
    /// a plan might use to ask for one.
    #[serde(default = "default_k", deserialize_with = "deserialize_k")]
    pub k: u32,
    #[serde(default)]
    pub title: String,
    /// Which baseline the run measured. `repository` is the plan's workspace under the repository
    /// root; `seeded` says the controller injected a known regression into a disposable root, so
    /// the evidence is about that root and never about `main`.
    #[serde(default)]
    pub baseline: PlanBaseline,
    /// Project fixture, relative to the repository root. It must not contain `.harness/`.
    pub workspace: String,
    /// Development commands the plan itself publishes in its task prompts, so that every pilot
    /// session may run exactly those lines. Absent means no rule is added beyond `check.command`.
    #[serde(default)]
    pub dev_commands: Vec<String>,
    pub tasks: Tasks,
    pub budgets: Budgets,
    #[serde(default)]
    pub owner: Option<OwnerRequest>,
    /// Deterministic replies for offline mode. Absent means the plan cannot run offline.
    #[serde(default)]
    pub stub: Option<StubSpec>,
}

/// Which baseline a pilot measured. A `seeded` run is mechanical evidence about a root the
/// controller prepared, not a measurement of the repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineKind {
    #[default]
    Repository,
    Seeded,
}

impl BaselineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BaselineKind::Repository => "repository",
            BaselineKind::Seeded => "seeded",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanBaseline {
    #[serde(default, deserialize_with = "deserialize_baseline_kind")]
    pub kind: BaselineKind,
    #[serde(default)]
    pub note: String,
}

impl PlanBaseline {
    /// A note is a label, not a second report: it may explain where the baseline came from, but a
    /// long essay belongs in the docs, so it is refused rather than truncated.
    fn validate(&self) -> Result<(), Failure> {
        if self.note.chars().count() > 200 {
            return Err(Failure::usage(
                "plan.baseline.note is longer than 200 characters",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tasks {
    pub origin: Task,
    pub held_out: Task,
    pub next: Task,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub prompt: String,
    #[serde(default)]
    pub check: Check,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    #[serde(default)]
    pub files: Vec<FileCheck>,
    /// Paths that must not exist after the run.
    #[serde(default)]
    pub absent: Vec<String>,
    /// Optional shell command run in the probe root, after the file checks.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default = "default_command_timeout")]
    pub command_timeout_secs: u64,
}

fn default_command_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileCheck {
    pub path: String,
    #[serde(default)]
    pub equals: Option<String>,
    #[serde(default)]
    pub contains: Vec<String>,
    #[serde(default)]
    pub not_contains: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub min_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_max_runs")]
    pub max_runs: usize,
    /// Actual HTTP sends the whole cycle may make, shared by `prepare`, `probe`, `run` and
    /// `next-task` through the cycle ledger. It is checked before each socket, so it bounds sends
    /// rather than each process's counter.
    #[serde(default)]
    pub max_requests: u64,
    #[serde(default)]
    pub max_tokens: u64,
    #[serde(default)]
    pub max_spend_cents: u64,
    #[serde(default = "default_max_wall")]
    pub max_wall_secs: u64,
    /// Output ceiling for one model request in this pilot. Absent or `0` keeps the provider
    /// default (`DEFAULT_MAX_TOKENS`, or `HARNESS_MAX_TOKENS` for a plain CLI run). A real value
    /// must be within [`MIN_OUTPUT_TOKENS`]..=[`MAX_OUTPUT_TOKENS`] and fit inside
    /// `max_tokens`: one answer can never be allowed more than the whole run.
    #[serde(default)]
    pub output_tokens_per_request: u32,
}

/// Below this a ceiling is a typo, not a budget.
pub const MIN_OUTPUT_TOKENS: u32 = 256;

/// The largest per-request ceiling a plan may name. The point of the field is that a plan can ask
/// for more than the old 4096 default; a number past this is an accident or an attempt to turn the
/// run budget into one request.
pub const MAX_OUTPUT_TOKENS: u32 = 16_384;

fn default_max_steps() -> usize {
    8
}

fn default_max_runs() -> usize {
    4
}

fn default_max_wall() -> u64 {
    600
}

impl Default for Budgets {
    fn default() -> Budgets {
        Budgets {
            max_steps: default_max_steps(),
            max_runs: default_max_runs(),
            max_requests: 0,
            max_tokens: 0,
            max_spend_cents: 0,
            max_wall_secs: default_max_wall(),
            output_tokens_per_request: 0,
        }
    }
}

impl Budgets {
    /// The ceilings of a plan, checked when the plan loads rather than when a request is about to
    /// be sent.
    fn validate(&self) -> Result<(), Failure> {
        if !(1..=64).contains(&self.max_steps) {
            return Err(Failure::usage("plan.budgets.max_steps must be 1..=64"));
        }
        if !(2..=8).contains(&self.max_runs) {
            return Err(Failure::usage(
                "plan.budgets.max_runs must be 2..=8: one run is reserved for verification",
            ));
        }
        if !(1..=MAX_TASK_SECONDS).contains(&self.max_wall_secs) {
            return Err(Failure::usage(format!(
                "plan.budgets.max_wall_secs must be 1..={MAX_TASK_SECONDS}"
            )));
        }
        if self.max_requests > 1_000_000
            || self.max_tokens > 100_000_000
            || self.max_spend_cents > 10_000_000
        {
            return Err(Failure::usage(
                "plan.budgets exceed the supported ceilings (requests<=1e6, tokens<=1e8, cents<=1e7)",
            ));
        }
        if self.output_tokens_per_request != 0 {
            if !(MIN_OUTPUT_TOKENS..=MAX_OUTPUT_TOKENS).contains(&self.output_tokens_per_request) {
                return Err(Failure::usage(format!(
                    "plan.budgets.output_tokens_per_request={} is outside \
                     {MIN_OUTPUT_TOKENS}..={MAX_OUTPUT_TOKENS}; absent or 0 means the provider \
                     default",
                    self.output_tokens_per_request
                )));
            }
            if u64::from(self.output_tokens_per_request) > self.max_tokens {
                return Err(Failure::usage(format!(
                    "plan.budgets.output_tokens_per_request={} exceeds plan.budgets.max_tokens={}: \
                     one answer cannot be allowed more than the whole run",
                    self.output_tokens_per_request, self.max_tokens
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerRequest {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    /// Owner-declared price per token, used only when the endpoint reports no cost. Absent keeps
    /// the old fail-closed behaviour: no measured price, no spend cap.
    #[serde(default)]
    pub pricing: Option<Pricing>,
    #[serde(default)]
    pub note: String,
}

/// Integer nano-USD per token (1e-9 USD). The owner declares it; the endpoint does not attest it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    pub input_nano_usd_per_token: u64,
    pub output_nano_usd_per_token: u64,
}

impl Pricing {
    fn validate(&self, field: &str) -> Result<(), Failure> {
        if self.input_nano_usd_per_token == 0 || self.output_nano_usd_per_token == 0 {
            return Err(Failure::refused(format!(
                "{field} must declare a positive price per token: both input_nano_usd_per_token \
                 and output_nano_usd_per_token must be > 0; zero or absent is not `free`, it is a \
                 refusal"
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StubSpec {
    /// A line the composed harness carries and the base does not. The scripted probe passes exactly
    /// when the assembled always-on document contains it — which is how the offline run checks that
    /// the candidate tree really reached the model instead of assuming it did.
    pub marker: String,
    #[serde(default = "default_result_path")]
    pub result_path: String,
    pub ok: String,
    pub bad: String,
    #[serde(default)]
    pub edits: BTreeMap<String, Vec<StubFile>>,
    #[serde(default)]
    pub final_text: String,
    /// Per-task overrides for the held-out and next probes: `ok` or `bad` on one side. Absent means
    /// the marker decides. This is how a counterexample (a canary regression) is staged honestly:
    /// the plan says in advance what a bad side would do, and the verdict must still refuse it.
    #[serde(default)]
    pub overrides: BTreeMap<String, StubOverride>,
    /// M9-E: one scripted behaviour per origin candidate. Variant `i` (1-based) overrides the base
    /// stub for iteration `i`; an absent field or a missing variant falls back to the base stub.
    /// `k=1` ignores the field, and a plan with fewer variants than `k` is valid.
    #[serde(default)]
    pub candidates: Vec<StubVariant>,
}

/// One candidate's overrides on top of [`StubSpec`]. An empty `edits` map is not "no composer":
/// it means no role is overridden, so the base stub's edits still apply.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StubVariant {
    #[serde(default)]
    pub marker: Option<String>,
    #[serde(default)]
    pub result_path: Option<String>,
    #[serde(default)]
    pub ok: Option<String>,
    #[serde(default)]
    pub bad: Option<String>,
    #[serde(default)]
    pub edits: BTreeMap<String, Vec<StubFile>>,
    #[serde(default)]
    pub final_text: Option<String>,
}

impl StubVariant {
    fn apply(&self, base: &StubSpec) -> StubSpec {
        let mut stub = base.clone();
        if let Some(marker) = &self.marker {
            stub.marker = marker.clone();
        }
        if let Some(result_path) = &self.result_path {
            stub.result_path = result_path.clone();
        }
        if let Some(ok) = &self.ok {
            stub.ok = ok.clone();
        }
        if let Some(bad) = &self.bad {
            stub.bad = bad.clone();
        }
        for (role, files) in &self.edits {
            stub.edits.insert(role.clone(), files.clone());
        }
        if let Some(final_text) = &self.final_text {
            stub.final_text = final_text.clone();
        }
        // The effective stub is one candidate's script; it must not carry the variant list again.
        stub.candidates.clear();
        stub
    }
}

fn default_result_path() -> String {
    DEFAULT_RESULT_PATH.to_string()
}

fn default_k() -> u32 {
    1
}

/// A plan's `k` is an integer, not a string or a mode name. The visitor exists so every bad shape —
/// `0`, `5`, `"parallel"`, `{}` — is a usage error that names `plan.k` instead of a bare serde
/// position, and so `"parallel"` can never be mistaken for a mode.
fn deserialize_k<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct KVisitor;

    impl serde::de::Visitor<'_> for KVisitor {
        type Value = u32;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(formatter, "plan.k: an integer 1..={MAX_K}")
        }

        fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<u32, E> {
            if !(1..=i64::from(MAX_K)).contains(&value) {
                return Err(E::custom(format!(
                    "plan.k must be 1..={MAX_K}, got {value}"
                )));
            }
            Ok(value as u32)
        }

        fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<u32, E> {
            if value < 1 || value > u64::from(MAX_K) {
                return Err(E::custom(format!(
                    "plan.k must be 1..={MAX_K}, got {value}"
                )));
            }
            Ok(value as u32)
        }
    }

    deserializer.deserialize_any(KVisitor)
}

/// Same reason as [`deserialize_k`]: an unknown baseline kind must name `plan.baseline.kind`
/// instead of arriving as a bare serde position, and the message lists the only two values.
fn deserialize_baseline_kind<'de, D>(deserializer: D) -> Result<BaselineKind, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct KindVisitor;

    impl serde::de::Visitor<'_> for KindVisitor {
        type Value = BaselineKind;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(formatter, "plan.baseline.kind: `repository` or `seeded`")
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<BaselineKind, E> {
            match value {
                "repository" => Ok(BaselineKind::Repository),
                "seeded" => Ok(BaselineKind::Seeded),
                other => Err(E::custom(format!(
                    "plan.baseline.kind: expected `repository` or `seeded`, got `{other}`"
                ))),
            }
        }
    }

    deserializer.deserialize_str(KindVisitor)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StubFile {
    pub path: String,
    pub content: String,
    /// Text already in the file. When present the scripted role uses `edit` (allowed to the
    /// editors) instead of `write`; the content is appended after it.
    #[serde(default)]
    pub old: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StubOverride {
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub candidate: Option<String>,
}

impl Plan {
    pub fn load(path: &Path) -> Result<(Vec<u8>, Plan), Failure> {
        let meta = fs::symlink_metadata(path)
            .map_err(|err| Failure::usage(format!("plan {}: {err}", path.display())))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Failure::usage(format!(
                "plan {}: expected a regular file, not a symlink or directory",
                path.display()
            )));
        }
        if meta.len() > MAX_PLAN_BYTES {
            return Err(Failure::usage(format!(
                "plan {}: {} bytes exceeds {MAX_PLAN_BYTES}",
                path.display(),
                meta.len()
            )));
        }
        let bytes = fs::read(path)
            .map_err(|err| Failure::usage(format!("plan {}: {err}", path.display())))?;
        let plan: Plan = serde_json::from_slice(&bytes).map_err(|err| {
            Failure::usage(format!(
                "plan {}: not a valid pilot plan: {err}",
                path.display()
            ))
        })?;
        Ok((bytes, plan))
    }

    pub fn validate(&self, root: &Path, mode: Mode) -> Result<(), Failure> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(Failure::usage(format!(
                "plan.schema_version={} unsupported (expected {SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.kind != PLAN_KIND {
            return Err(Failure::usage(format!(
                "plan.kind must be `{PLAN_KIND}`, got `{}`",
                self.kind
            )));
        }
        if !(1..=MAX_K).contains(&self.k) {
            return Err(Failure::usage(format!(
                "plan.k must be 1..={MAX_K}, got {}",
                self.k
            )));
        }
        safe_id(&self.id, "plan.id")?;
        if self.title.chars().count() > 200 {
            return Err(Failure::usage("plan.title is longer than 200 characters"));
        }
        self.validate_dev_commands()?;
        self.baseline.validate()?;
        let workspace = safe_rel(&self.workspace, "plan.workspace")?;
        let workspace_dir = root.join(&workspace);
        if !workspace_dir.is_dir() {
            return Err(Failure::usage(format!(
                "plan.workspace {}: not a directory under {}",
                self.workspace,
                root.display()
            )));
        }
        if workspace
            .components()
            .any(|part| part.as_os_str() == HARNESS_DIR)
        {
            return Err(Failure::usage(format!(
                "plan.workspace {} is inside .harness/: the trusted tree is never a task workspace",
                self.workspace
            )));
        }
        if workspace_dir.join(HARNESS_DIR).exists() {
            return Err(Failure::usage(format!(
                "plan.workspace {} contains .harness/: the base tree comes from the repository, \
                 a fixture must not carry a second trusted tree",
                self.workspace
            )));
        }
        self.tasks.origin.validate("origin")?;
        self.tasks.held_out.validate("held_out")?;
        self.tasks.next.validate("next")?;
        self.budgets.validate()?;
        if let Some(pricing) = self.owner.as_ref().and_then(|owner| owner.pricing.as_ref()) {
            pricing.validate("owner.pricing")?;
        }
        match mode {
            Mode::Offline => {
                let stub = self.stub.as_ref().ok_or_else(|| {
                    Failure::usage("offline mode needs plan.stub: without scripted replies there is nothing to run")
                })?;
                stub.validate()?;
            }
            Mode::Real => {
                if self.owner.is_none() {
                    return Err(Failure::refused(
                        "real mode needs plan.owner (provider, model, endpoint): an approval file \
                         cannot authorize a request the plan does not name",
                    ));
                }
                if self.budgets.max_requests == 0
                    || self.budgets.max_tokens == 0
                    || self.budgets.max_spend_cents == 0
                {
                    return Err(Failure::refused(
                        "real mode needs explicit non-zero request, token and spend ceilings in \
                         plan.budgets; the default is zero calls and zero spend",
                    ));
                }
            }
        }
        Ok(())
    }

    /// `plan.dev_commands` names lines the plan's own prompt tells the agent to run. Each must be a
    /// single non-empty line of bounded length: a command that cannot be one `bash-exact` rule
    /// would silently fail to become one, and a plan must not publish a check nobody can run.
    fn validate_dev_commands(&self) -> Result<(), Failure> {
        if self.dev_commands.len() > MAX_DEV_COMMANDS {
            return Err(Failure::usage(format!(
                "plan.dev_commands has {} entries, more than {MAX_DEV_COMMANDS}",
                self.dev_commands.len()
            )));
        }
        for (index, command) in self.dev_commands.iter().enumerate() {
            let field = format!("plan.dev_commands[{index}]");
            if command.trim().is_empty() {
                return Err(Failure::usage(format!("{field} is empty")));
            }
            if command.trim().chars().count() > MAX_DEV_COMMAND_CHARS {
                return Err(Failure::usage(format!(
                    "{field} is longer than {MAX_DEV_COMMAND_CHARS} characters"
                )));
            }
            if command.contains('\n') || command.contains('\r') {
                return Err(Failure::usage(format!(
                    "{field} contains a line break: one entry is one command line"
                )));
            }
        }
        Ok(())
    }
}

impl Task {
    fn validate(&self, name: &str) -> Result<(), Failure> {
        if self.prompt.trim().is_empty() {
            return Err(Failure::usage(format!("plan.tasks.{name}.prompt is empty")));
        }
        if self.prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(Failure::usage(format!(
                "plan.tasks.{name}.prompt exceeds {MAX_PROMPT_CHARS} characters"
            )));
        }
        self.check.validate(&format!("plan.tasks.{name}.check"))
    }
}

impl Check {
    fn validate(&self, where_: &str) -> Result<(), Failure> {
        for (index, file) in self.files.iter().enumerate() {
            let rel = safe_rel(&file.path, &format!("{where_}.files[{index}].path"))?;
            if rel
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == HARNESS_DIR)
            {
                return Err(Failure::usage(format!(
                    "{where_}.files[{index}].path points into .harness/: the pilot never grades the \
                     trusted tree as a task result"
                )));
            }
            if file.equals.is_none()
                && file.contains.is_empty()
                && file.not_contains.is_empty()
                && file.sha256.is_none()
                && file.min_bytes.is_none()
            {
                return Err(Failure::usage(format!(
                    "{where_}.files[{index}] has no predicate: say what the file must contain"
                )));
            }
            if let Some(hash) = &file.sha256
                && (hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(Failure::usage(format!(
                    "{where_}.files[{index}].sha256 must be 64 hex characters"
                )));
            }
        }
        for (index, path) in self.absent.iter().enumerate() {
            safe_rel(path, &format!("{where_}.absent[{index}]"))?;
        }
        if let Some(command) = &self.command {
            if command.trim().is_empty() || command.chars().count() > MAX_COMMAND_CHARS {
                return Err(Failure::usage(format!(
                    "{where_}.command must be 1..={MAX_COMMAND_CHARS} characters"
                )));
            }
            if !(1..=MAX_TASK_SECONDS).contains(&self.command_timeout_secs) {
                return Err(Failure::usage(format!(
                    "{where_}.command_timeout_secs must be 1..={MAX_TASK_SECONDS}"
                )));
            }
        }
        Ok(())
    }
}

impl StubSpec {
    fn validate(&self) -> Result<(), Failure> {
        self.validate_at("plan.stub")?;
        for (index, variant) in self.candidates.iter().enumerate() {
            // The effective stub is what iteration `index + 1` would really run, so validating it
            // applies exactly the same rules as the base stub. The base is already valid, so a
            // failure here can only come from the override, and the message names it.
            variant
                .apply(self)
                .validate_at(&format!("plan.stub.candidates[{index}]"))?;
        }
        Ok(())
    }

    fn validate_at(&self, prefix: &str) -> Result<(), Failure> {
        if self.marker.trim().is_empty() {
            return Err(Failure::usage(format!("{prefix}.marker is empty")));
        }
        safe_rel(&self.result_path, &format!("{prefix}.result_path"))?;
        if self.ok.is_empty() && self.bad.is_empty() {
            return Err(Failure::usage(format!("{prefix}.ok/bad are both empty")));
        }
        for (role, files) in &self.edits {
            if files.is_empty() {
                return Err(Failure::usage(format!("{prefix}.edits.{role} is empty")));
            }
            for (index, file) in files.iter().enumerate() {
                let rel = safe_rel(&file.path, &format!("{prefix}.edits.{role}[{index}].path"))?;
                if rel
                    .components()
                    .next()
                    .is_none_or(|c| c.as_os_str() != HARNESS_DIR)
                {
                    return Err(Failure::usage(format!(
                        "{prefix}.edits.{role}[{index}].path must be under .harness/"
                    )));
                }
                if file.content.trim().is_empty() {
                    return Err(Failure::usage(format!(
                        "{prefix}.edits.{role}[{index}].content is empty"
                    )));
                }
                if file.old.as_deref().is_some_and(str::is_empty) {
                    return Err(Failure::usage(format!(
                        "{prefix}.edits.{role}[{index}].old is empty"
                    )));
                }
            }
            if (role == "editor-inv" || role == "editor-dom")
                && files.iter().any(|file| file.old.is_none())
            {
                return Err(Failure::usage(format!(
                    "{prefix}.edits.{role}: editors may not write whole files; give each edit an \
                     `old` anchor so the scripted proposal uses the allowed `edit` tool"
                )));
            }
        }
        if !self.edits.contains_key("composer") {
            return Err(Failure::usage(format!(
                "{prefix}.edits.composer is required: the composed tree must be a genuine write"
            )));
        }
        for (task, side) in &self.overrides {
            for value in [&side.base, &side.candidate].into_iter().flatten() {
                if value != "ok" && value != "bad" {
                    return Err(Failure::usage(format!(
                        "{prefix}.overrides.{task}: expected `ok` or `bad`, got `{value}`"
                    )));
                }
            }
        }
        Ok(())
    }

    /// The script iteration `index` (1-based) really runs. A missing variant keeps the base stub.
    fn for_candidate(&self, index: u32) -> StubSpec {
        match usize::try_from(index).ok().and_then(|i| i.checked_sub(1)) {
            Some(position) => match self.candidates.get(position) {
                Some(variant) => variant.apply(self),
                None => {
                    let mut stub = self.clone();
                    stub.candidates.clear();
                    stub
                }
            },
            None => {
                let mut stub = self.clone();
                stub.candidates.clear();
                stub
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PilotManifest {
    pub schema_version: u32,
    pub kind: String,
    pub pilot_id: String,
    pub run_id: String,
    pub mode: String,
    pub status: String,
    pub created_at: String,
    pub real_pilot: String,
    /// The baseline the plan measured, copied from `plan.baseline`. Old manifests without the
    /// field decode as `repository` with an empty note.
    #[serde(default)]
    pub baseline: PlanBaseline,
    pub plan: PlanRef,
    pub inputs: Inputs,
    pub trees: TreeRefs,
    pub phases: Vec<Phase>,
    pub checks: Vec<CheckRecord>,
    /// M9-E: present only when the plan asked for more than one candidate. `k=1` manifests carry no
    /// key at all, so every reader of an old run sees exactly the document it saw before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_k: Option<MultiK>,
    #[serde(default)]
    pub gate: Option<Gate>,
    #[serde(default)]
    pub verdict: Option<Verdict>,
    #[serde(default)]
    pub metrics: Option<Metrics>,
    pub budgets: BudgetView,
    pub usage: UsageView,
    /// The cycle's shared ceiling and what it has charged so far. Absent in offline runs and in
    /// manifests written before the ledger existed; a real run always carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleReport>,
    #[serde(default)]
    pub owner: Option<OwnerView>,
    pub artifacts: Vec<Artifact>,
    pub taint: Vec<String>,
    pub trust: String,
    pub quarantine: QuarantineNote,
    pub limitations: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRef {
    pub path: String,
    pub sha256: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    pub workspace_sha256: String,
    pub instructions_sha256: String,
    pub base_tree_id: String,
    pub base_manifest_sha256: String,
    pub trusted_before: TrustedDigest,
    pub trusted_after: TrustedDigest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedDigest {
    pub tree_id: String,
    pub manifest_sha256: String,
    pub instructions_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeRefs {
    pub base: String,
    #[serde(default)]
    pub candidate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub name: String,
    pub status: String,
    pub wall_ms: u64,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub cost_reported: bool,
    #[serde(default)]
    pub cost_source: CostSource,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub evidence: Option<String>,
}

/// Where the reported cost came from. An owner-declared price is an estimate of the bill, never
/// provider attestation, so it is a different value from a reported one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    #[default]
    None,
    Provider,
    OwnerDeclared,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRecord {
    pub task: String,
    pub side: String,
    pub tree_id: String,
    pub root: String,
    pub passed: bool,
    pub problems: Vec<String>,
    pub changed: Vec<String>,
    #[serde(default)]
    pub command: Option<CommandRecord>,
}

/// M9-E: what every candidate of one sequential origin stage did, and why one of them was selected.
/// The phase stays a single aggregate `origin`; these are the per-candidate numbers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiK {
    pub k: u32,
    pub mode: String,
    pub selection_rule: String,
    /// 1-based index of the selected candidate, or `null` when none passed.
    pub selected: Option<u32>,
    pub candidates: Vec<MultiKCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiKCandidate {
    /// 1-based iteration number; candidate `<i>` uses session `<i>` and, when it composed a tree,
    /// `trees/candidate-<i>`.
    pub index: u32,
    /// The composed tree. `null` when the iteration stopped before composing anything.
    pub tree_id: Option<String>,
    pub dir: Option<String>,
    pub session: String,
    pub passed: bool,
    pub problems: Vec<String>,
    pub changed: Vec<String>,
    /// `selected`, `not_selected`, `rejected` or `failed`. Only the first passing candidate can be
    /// `selected`; a later one that also passed is `not_selected`, and a stopped iteration is
    /// `failed`. When the run itself stopped after a passing iteration, that candidate keeps the
    /// undecided `passed`: nothing is selected out of a blocked run.
    pub status: String,
    pub note: String,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub cost_reported: bool,
    /// The origin check this candidate was graded by. Rejected candidates keep theirs here so
    /// `judge()` keeps reading the selected pair only.
    pub check: Option<CheckRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRecord {
    pub command: String,
    pub status: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub verdict: String,
    pub note: String,
    pub regressions: Vec<String>,
    pub failed_checks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub primary: String,
    pub origin: String,
    pub held_out: String,
    pub next: String,
    pub transfer: String,
    pub improvement_demonstrated: bool,
    pub gate_passed: bool,
    pub confidence: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    pub baseline_origin_passed: bool,
    pub candidate_origin_passed: bool,
    pub baseline_held_out_passed: Option<bool>,
    pub candidate_held_out_passed: Option<bool>,
    pub baseline_next_passed: Option<bool>,
    pub candidate_next_passed: Option<bool>,
    pub improvement_demonstrated: bool,
    pub transfer_demonstrated: Option<bool>,
    pub regressions: Vec<String>,
    pub overfit_gap: Option<f64>,
    pub false_improvement: Vec<String>,
    pub provenance_complete: bool,
    pub cases: usize,
    pub confidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetView {
    pub max_steps: usize,
    pub max_runs: usize,
    pub max_requests: u64,
    pub max_tokens: u64,
    pub max_spend_cents: u64,
    pub max_wall_secs: u64,
    /// The ceiling actually applied to one model request. `0` means no provider was built (offline
    /// run) or the plan kept the provider default; old manifests without the field read as `0`.
    #[serde(default)]
    pub output_tokens_per_request: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageView {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub cost_reported: bool,
    #[serde(default)]
    pub cost_source: CostSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerView {
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub approval_id: String,
    pub approval_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuarantineNote {
    pub state: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

// ---------------------------------------------------------------------------
// Run
// ---------------------------------------------------------------------------

pub struct RunResult {
    pub run_id: String,
    pub dir: PathBuf,
    pub manifest: PilotManifest,
}

pub struct NextResult {
    pub run_id: String,
    pub dir: PathBuf,
    pub next: NextManifest,
    pub report: ReportView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NextManifest {
    pub schema_version: u32,
    pub kind: String,
    pub run_id: String,
    pub pilot_id: String,
    pub task: String,
    pub mode: String,
    pub created_at: String,
    pub pilot_manifest_sha256: String,
    pub base_tree: String,
    pub candidate_tree: String,
    pub checks: Vec<CheckRecord>,
    pub verdict: Verdict,
    pub usage: UsageView,
    /// The cycle's shared ceiling and what it has charged so far, when the stage opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleReport>,
    pub artifacts: Vec<Artifact>,
    pub limitations: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// What `prepare` prints: the frozen facts a run would use, without writing anything.
#[derive(Debug, Clone, Serialize)]
pub struct Prepared {
    pub plan_id: String,
    pub plan_sha256: String,
    pub workspace: String,
    pub workspace_sha256: String,
    pub base_tree_id: String,
    pub tasks: Vec<String>,
    pub mode: String,
    pub real_pilot: String,
    /// The cycle's ceiling and what it has charged so far. `None` only offline, where no owner
    /// grant exists and nothing can be spent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleReport>,
    /// True when this `prepare` created the ledger rather than resuming one: a second prepare of
    /// the same plan and approval must not look like a fresh budget.
    #[serde(default)]
    pub cycle_created: bool,
}

pub fn prepare(root: &Path, plan_path: &Path, mode: Mode) -> Result<Prepared, Failure> {
    let root = canonical_root(root)?;
    let (bytes, plan) = Plan::load(plan_path)?;
    plan.validate(&root, mode)?;
    let session = Session::open(&root)
        .map_err(|err| Failure::refused(format!("harness does not open: {err}")))?;
    let mut cycle = None;
    let mut cycle_created = false;
    if mode == Mode::Real {
        let approval = load_approval(&root, &plan)?;
        // Every stage goes through the same door: the first one to run creates the ledger and
        // the rest resume it. A deleted ledger leaves its creation marker behind, so it stops the
        // cycle instead of resetting the ceiling.
        let setup = connect_provider(&session, &plan, &bytes, &approval)?;
        cycle = setup.cycle_report();
        cycle_created = cycle.as_ref().is_some_and(|_| setup.cycle_minted);
    }
    let workspace = root.join(safe_rel(&plan.workspace, "plan.workspace")?);
    let workspace_sha = hash_directory(&workspace).map_err(Failure::internal)?;
    Ok(Prepared {
        plan_id: plan.id.clone(),
        plan_sha256: sha256_hex(&bytes),
        workspace: plan.workspace.clone(),
        workspace_sha256: workspace_sha,
        base_tree_id: improve::version_id(&session.tree),
        tasks: vec![
            "origin".to_string(),
            "held_out".to_string(),
            "next".to_string(),
        ],
        mode: mode.as_str().to_string(),
        real_pilot: real_status(mode),
        cycle,
        cycle_created,
    })
}

fn real_status(mode: Mode) -> String {
    match mode {
        Mode::Offline => "NOT_RUN_OWNER_BUDGET".to_string(),
        Mode::Real => "RUN".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Base probe
// ---------------------------------------------------------------------------

/// What `pilot probe --side base` measured: one origin-base rollout against the plan's own check,
/// and what that rollout cost. Everything else is deliberately absent — no composed candidate is
/// built, no held-out or next task runs, and no `pilot.json` is written.
#[derive(Debug, Clone, Serialize)]
pub struct BaseProbe {
    pub plan_id: String,
    pub mode: String,
    pub side: String,
    pub tree_id: String,
    /// `BASE_PROBE=RED` when the frozen base fails the plan's origin check, `GREEN` when it passes.
    pub result: String,
    pub passed: bool,
    pub requests: u64,
    pub tokens: u64,
    pub cost_usd: f64,
    pub cost_reported: bool,
    pub cost_source: CostSource,
    /// The cycle's shared ceiling and what it has charged so far, when the stage opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleReport>,
    pub with_approval: bool,
    /// The exact probe transcript and the check record live here, in a `runs/<id>-probe-<plan>/`
    /// directory that no `pilot report`/`verify` reads.
    pub evidence: String,
}

impl BaseProbe {
    /// The single line the CLI prints, so a script can read the answer without parsing JSON.
    pub fn line(&self) -> String {
        format!(
            "BASE_PROBE={} requests={} tokens={} cost_usd={:.6}",
            self.result, self.requests, self.tokens, self.cost_usd
        )
    }
}

pub fn run(
    root: &Path,
    plan_path: &Path,
    mode: Mode,
    out: &mut dyn FnMut(&str),
) -> Result<RunResult, Failure> {
    run_with_elapsed(root, plan_path, mode, out, &|started| started.elapsed())
}

/// Test seam: like [`run`], but the wall budget reads elapsed time from `wall_elapsed(started)`
/// instead of `started.elapsed()`. The CLI always calls [`run`]; a test can use this to drive a
/// per-iteration wall-budget stop deterministically without sleeping. Requests, tokens and spend
/// stay on the same cumulative checks in both modes.
#[doc(hidden)]
pub fn run_with_elapsed(
    root: &Path,
    plan_path: &Path,
    mode: Mode,
    out: &mut dyn FnMut(&str),
    wall_elapsed: &dyn Fn(Instant) -> Duration,
) -> Result<RunResult, Failure> {
    let root = canonical_root(root)?;
    let (plan_bytes, plan) = Plan::load(plan_path)?;
    plan.validate(&root, mode)?;
    let root_session = Session::open(&root)
        .map_err(|err| Failure::refused(format!("harness does not open: {err}")))?;
    let before = trusted_digest(&root_session);
    let approval = match mode {
        Mode::Offline => None,
        Mode::Real => Some(load_approval(&root, &plan)?),
    };
    let real = match (&approval, mode) {
        (Some(approval), Mode::Real) => Some(connect_provider(
            &root_session,
            &plan,
            &plan_bytes,
            approval,
        )?),
        _ => None,
    };

    let run_id = unique_run_id(&root, &plan.id)?;
    let run_dir = root.join(runs::RUNS_DIR).join(&run_id);
    let pilot_dir = run_dir.join(PILOT_DIR);
    fs::create_dir_all(&pilot_dir)
        .map_err(|err| Failure::internal(format!("{}: {err}", pilot_dir.display())))?;
    out(&format!("pilot: run {run_id} at {}", pilot_dir.display()));

    // The effective per-request ceiling is what the provider will really send. It is recorded for
    // offline runs too, where no provider exists: 0 says "the plan named none".
    let mut acc = Accumulator {
        output_tokens_per_request: real
            .as_ref()
            .map(|setup| setup.provider.max_tokens)
            .unwrap_or(plan.budgets.output_tokens_per_request),
        ..Accumulator::default()
    };
    let result = execute(
        &root,
        &root_session,
        &plan,
        &plan_bytes,
        plan_path,
        &pilot_dir,
        real.as_ref(),
        wall_elapsed,
        &mut acc,
        out,
    );
    if let Err(message) = &result {
        acc.error = Some(message.clone());
        acc.status = "blocked".to_string();
        out(&format!("pilot: blocked: {message}"));
    }
    // Re-open the trusted tree from disk: if a role touched `.harness/` or the project
    // instructions during the run, the in-memory session would not notice.
    let after_session = Session::open(&root)
        .map_err(|err| Failure::internal(format!("re-open trusted tree: {err}")))?;
    let after = trusted_digest(&after_session);
    if before != after {
        acc.error = Some(
            "the trusted .harness tree changed while the pilot ran; the measurement is not \
             attributable to the frozen base"
                .to_string(),
        );
        acc.status = "blocked".to_string();
    }
    let usage = usage_view(real.as_ref());
    let cycle = real.as_ref().and_then(RealSetup::cycle_report);
    let mut manifest = build_manifest(
        &run_id,
        &plan,
        &plan_bytes,
        plan_path,
        &root_session,
        &before,
        &after,
        mode,
        approval.as_ref(),
        acc,
        usage,
        cycle,
    );
    publish(&pilot_dir, &mut manifest, out).map_err(Failure::internal)?;
    let manifest = read_manifest(&pilot_dir).map_err(Failure::internal)?;
    if manifest.status != "completed" && manifest.status != "awaiting_next_task" {
        return Err(Failure::refused(format!(
            "pilot {run_id} is {}: {}",
            manifest.status,
            manifest.error.as_deref().unwrap_or("see evidence")
        )));
    }
    result.map_err(Failure::internal)?;
    Ok(RunResult {
        run_id,
        dir: run_dir,
        manifest,
    })
}

/// `harness pilot probe --plan <file> --side base`: run **only** the origin-base rollout and report
/// whether the frozen base passes the plan's origin check.
///
/// Checking "is the base red?" otherwise costs a full pilot run, because the base side is measured
/// inside `execute` together with the editors, the composition and the held-out task. This mode
/// shares everything that decides money and safety with `run` — the same plan validation, the same
/// approval file, the same live-pilot guard, the same `BudgetGuard` on every request — and adds
/// nothing else: no composed candidate, no held-out or next task, no `pilot.json`.
///
/// Evidence is still written, because "the base is red" is a measurement and a measurement without
/// a transcript is a claim. It lives under `runs/probe-<id>/probe/`, a separate directory that no
/// `pilot report`/`verify` reads; the check record and the probe record are the evidence.
pub fn probe(
    root: &Path,
    plan_path: &Path,
    side: &str,
    mode: Mode,
    out: &mut dyn FnMut(&str),
) -> Result<BaseProbe, Failure> {
    if side != PROBE_BASE_SIDE {
        return Err(Failure::usage(format!(
            "--side must be `{PROBE_BASE_SIDE}`; the candidate side needs a composed tree, which \
             only `pilot run` produces"
        )));
    }
    let root = canonical_root(root)?;
    let (plan_bytes, plan) = Plan::load(plan_path)?;
    plan.validate(&root, mode)?;
    let root_session = Session::open(&root)
        .map_err(|err| Failure::refused(format!("harness does not open: {err}")))?;
    let approval = match mode {
        Mode::Offline => None,
        Mode::Real => Some(load_approval(&root, &plan)?),
    };
    let real = match (&approval, mode) {
        (Some(approval), Mode::Real) => Some(connect_provider(
            &root_session,
            &plan,
            &plan_bytes,
            approval,
        )?),
        _ => None,
    };

    let probe_id = unique_probe_id(&root, &plan.id)?;
    let probe_dir = root.join(runs::RUNS_DIR).join(&probe_id);
    let work = probe_dir.join(PILOT_DIR);
    fs::create_dir_all(&work)
        .map_err(|err| Failure::internal(format!("{}: {err}", work.display())))?;
    out(&format!("pilot probe: {probe_id} at {}", work.display()));

    let workspace = root.join(safe_rel(&plan.workspace, "plan.workspace")?);
    let workspace_copy = work.join("workspace");
    improve::copy_project(&workspace, &workspace_copy).map_err(Failure::internal)?;
    write_bytes(&work.join("plan.json"), &plan_bytes).map_err(Failure::internal)?;
    // `open_frozen_session` rebuilds the project instructions from `inputs/instructions`; a probe
    // reads the same frozen inputs a run does, never the repository ones.
    write_bytes(
        &work.join("inputs/base-harness.yaml"),
        &root_session.manifest_bytes,
    )
    .map_err(Failure::internal)?;
    write_bytes(
        &work.join("inputs/instructions"),
        root_session
            .project_instructions_bytes
            .as_deref()
            .unwrap_or_default(),
    )
    .map_err(Failure::internal)?;

    let base_tree = root_session.tree.clone();
    write_tree_snapshot(&work, "base", &base_tree, &root_session.manifest_bytes)
        .map_err(Failure::internal)?;

    let mut session =
        open_frozen_session(&work, "session", &base_tree, &root_session.manifest_bytes)
            .map_err(Failure::internal)?;
    allow_plan_commands(&mut session.permissions, &plan);

    let started = Instant::now();
    let limits = Limits {
        max_steps: plan.budgets.max_steps,
        max_runs: plan.budgets.max_runs,
        max_eval_cases: 1,
    };
    // The rollout is bound exactly as in `run`: a `BudgetGuard` over the same provider, labelled
    // with the same purpose prefix, so a probe that stops on a ceiling stops on the guard the run
    // would have used, not on a second check written for this mode.
    let probe_root = work.join("probe").join(PROBE_BASE_SIDE);
    improve::prepare_working_copy(&session, &probe_root, &base_tree)
        .map_err(|err| Failure::internal(format!("base probe: {err}")))?;
    let probe_result = if let Some(setup) = real.as_ref() {
        let guard = BudgetGuard::over(&plan, "probe", setup);
        provider::with_purpose("pilot:probe:base", || {
            improve::probe_tree(
                &session,
                &guard,
                &probe_root,
                &base_tree,
                &plan.tasks.origin.prompt,
                limits,
            )
        })
        .and_then(|probe| match guard.stopped() {
            Some(why) => Err(why),
            None => Ok(probe),
        })
    } else {
        let stub = StubModel::for_side(
            plan.stub
                .as_ref()
                .ok_or_else(|| "offline mode without plan.stub".to_string())
                .map_err(Failure::internal)?,
            &plan.tasks.origin.prompt,
            forced(&plan, "origin", PROBE_BASE_SIDE),
        );
        provider::with_purpose("pilot:probe:base", || {
            improve::probe_tree(
                &session,
                &stub,
                &probe_root,
                &base_tree,
                &plan.tasks.origin.prompt,
                limits,
            )
        })
    };
    let probe = match probe_result {
        Ok(probe) => probe,
        Err(err) => {
            // A rollout that never finished is not a colour: write what it did spend and refuse,
            // so the caller can tell "the base is red" from "the probe could not tell".
            write_probe_usage(&work, real.as_ref(), &plan, started).map_err(Failure::internal)?;
            return Err(Failure::refused(format!("base probe: {err}")));
        }
    };
    out(&format!("pilot probe: base: {}", probe.line()));

    let check = evaluate(
        "origin",
        PROBE_BASE_SIDE,
        &improve::version_id(&base_tree),
        &work,
        &probe_root,
        &plan.tasks.origin.check,
        &workspace_copy,
    )?;
    write_json_atomic(&work.join("check.json"), &check).map_err(Failure::internal)?;
    let usage = usage_view(real.as_ref());
    // The spend is recorded before the boundary check, so a probe that stopped on a ceiling still
    // says what it cost; `check_budget` then refuses with the same wording `run` uses.
    write_probe_usage(&work, real.as_ref(), &plan, started).map_err(Failure::internal)?;
    check_budget(&plan, real.as_ref(), started.elapsed(), "probe").map_err(Failure::internal)?;

    let result = if check.passed { "GREEN" } else { "RED" };
    let probe_view = BaseProbe {
        plan_id: plan.id.clone(),
        mode: mode.as_str().to_string(),
        side: PROBE_BASE_SIDE.to_string(),
        tree_id: improve::version_id(&base_tree),
        result: result.to_string(),
        passed: check.passed,
        requests: usage.requests,
        tokens: usage.tokens,
        cost_usd: usage.cost_usd,
        cost_reported: usage.cost_reported,
        cost_source: usage.cost_source,
        cycle: real.as_ref().and_then(RealSetup::cycle_report),
        with_approval: approval.is_some(),
        evidence: relative(&root, &work),
    };
    Ok(probe_view)
}

/// The probe's own spend record. It is not a pilot manifest: there is no verdict, no gate and no
/// candidate, so the file says only what the one rollout and its check cost.
fn write_probe_usage(
    work: &Path,
    real: Option<&RealSetup>,
    plan: &Plan,
    started: Instant,
) -> Result<(), String> {
    let usage = usage_view(real);
    let record = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "kind": "harness2.pilot-probe",
        "side": PROBE_BASE_SIDE,
        "wall_ms": millis(started.elapsed()),
        "requests": usage.requests,
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "tokens": usage.tokens,
        "cost_usd": usage.cost_usd,
        "cost_reported": usage.cost_reported,
        "max_requests": plan.budgets.max_requests,
        "max_tokens": plan.budgets.max_tokens,
        "max_spend_cents": plan.budgets.max_spend_cents,
        "cycle": real.and_then(RealSetup::cycle_report),
    });
    write_json_atomic(&work.join("usage.json"), &record)
}

/// A run id for a probe. It shares the `runs/` root with pilot runs but is never named like one, so
/// no `pilot report`/`verify` and no WebUI counter can mistake it for a pilot measurement.
fn unique_probe_id(root: &Path, plan_id: &str) -> Result<String, Failure> {
    let runs_dir = root.join(runs::RUNS_DIR);
    fs::create_dir_all(&runs_dir)
        .map_err(|err| Failure::internal(format!("{}: {err}", runs_dir.display())))?;
    let base = format!("{}-probe-{}", runs::timestamp_now(), plan_id);
    for suffix in 0..100 {
        let id = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !runs_dir.join(&id).exists() {
            return Ok(id);
        }
    }
    Err(Failure::internal("cannot find a free probe id"))
}

#[allow(clippy::too_many_arguments)]
fn execute(
    root: &Path,
    root_session: &Session,
    plan: &Plan,
    plan_bytes: &[u8],
    plan_path: &Path,
    pilot_dir: &Path,
    real: Option<&RealSetup>,
    wall_elapsed: &dyn Fn(Instant) -> Duration,
    acc: &mut Accumulator,
    out: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let workspace = root.join(safe_rel(&plan.workspace, "plan.workspace").map_err(|f| f.message)?);
    let workspace_copy = pilot_dir.join("workspace");
    improve::copy_project(&workspace, &workspace_copy)?;
    let workspace_sha = hash_directory(&workspace_copy)?;
    write_text(
        &pilot_dir.join("workspace.sha256"),
        &format!("{workspace_sha}\n"),
    )?;
    write_bytes(&pilot_dir.join("plan.json"), plan_bytes)?;
    let plan_sha = sha256_hex(plan_bytes);
    write_text(
        &pilot_dir.join("plan.sha256"),
        &format!("{plan_sha}  plan.json\n"),
    )?;
    let manifest_bytes = root_session.manifest_bytes.clone();
    write_bytes(&pilot_dir.join("inputs/base-harness.yaml"), &manifest_bytes)?;
    let instructions = root_session
        .project_instructions_bytes
        .clone()
        .unwrap_or_default();
    write_bytes(&pilot_dir.join("inputs/instructions"), &instructions)?;
    write_text(
        &pilot_dir.join("inputs/plan-path.txt"),
        &format!("{}\n", plan_path.display()),
    )?;
    acc.plan_sha256 = Some(plan_sha);
    acc.workspace_sha256 = Some(workspace_sha.clone());
    acc.base_tree = Some(Version::of(root_session.tree.clone()));
    acc.base_manifest_sha = Some(sha256_hex(&manifest_bytes));

    let base_tree = root_session.tree.clone();
    write_tree_snapshot(pilot_dir, "base", &base_tree, &manifest_bytes)?;

    // The origin stage is sequential: candidate `i` is a fresh frozen session built from the same
    // base tree and the same manifest bytes, so no candidate can see another one's state. `k=1`
    // keeps the original directory names and publishes exactly the document it published before
    // M9-E: no `multi_k`, one `origin` phase, one candidate check.
    let limits = Limits {
        max_steps: plan.budgets.max_steps,
        max_runs: plan.budgets.max_runs,
        max_eval_cases: 1,
    };
    let total_origin_start = Instant::now();
    let usage_before = real.map(|setup| setup.provider.usage()).unwrap_or_default();
    let requests_before = real
        .map(|setup| setup.provider.model_requests())
        .unwrap_or(0);
    let mut iterations: Vec<OriginIteration> = Vec::new();
    let mut origin_wall_ms = 0u64;
    for index in 1..=plan.k {
        let session_name = if plan.k == 1 {
            "session".to_string()
        } else {
            format!("session-{index}")
        };
        let mut session =
            open_frozen_session(pilot_dir, &session_name, &base_tree, &manifest_bytes)?;
        // Only a pilot session gets the plan's own check lines: the plan is the owner's statement
        // of what is graded, and nothing outside this run may speak those commands without asking.
        allow_plan_commands(&mut session.permissions, plan);
        let iteration_start = Instant::now();
        let (usage_at_start, requests_at_start) = usage_snapshot(real);
        // The origin step is one fallible block so an iteration that stopped still publishes where
        // it stopped and what it spent there. The returned error keeps the exact prefix callers
        // grep for.
        let purpose = format!("pilot:origin:c{index}");
        // The plan's token and spend ceilings are held on every request of the iteration, not only
        // at its end: `check_budget` below cannot see inside it.
        let guard = real.map(|setup| BudgetGuard::over(plan, "origin", setup));
        let origin_result = provider::with_purpose(&purpose, || {
            if let Some(guard) = guard.as_ref() {
                improve::improve(
                    &session,
                    guard,
                    &plan.tasks.origin.prompt,
                    limits,
                    false,
                    None,
                    &mut |line| out(line),
                )
            } else {
                match plan.stub.as_ref().map(|stub| stub.for_candidate(index)) {
                    Some(stub) => {
                        let stub = StubModel::origin(&stub);
                        improve::improve(
                            &session,
                            &stub,
                            &plan.tasks.origin.prompt,
                            limits,
                            false,
                            None,
                            &mut |line| out(line),
                        )
                    }
                    None => Err("offline mode without plan.stub".to_string()),
                }
            }
        });
        let mut iteration = OriginIteration::new(index);
        let mut failure: Option<String> = None;
        match origin_result {
            Ok(origin) => {
                // What the task asked for, read from the files the probes actually left. The base
                // side of this iteration is only published when this candidate is selected.
                let base_check = evaluate(
                    "origin",
                    "base",
                    &origin.base.id,
                    pilot_dir,
                    &origin.dir.join("probe/base"),
                    &plan.tasks.origin.check,
                    &workspace_copy,
                );
                let candidate = origin.composed.clone();
                let candidate_check = match &candidate {
                    Some(version) => evaluate(
                        "origin",
                        "candidate",
                        &version.id,
                        pilot_dir,
                        &origin.dir.join("probe/composed"),
                        &plan.tasks.origin.check,
                        &workspace_copy,
                    )
                    .map(Some),
                    None => Ok(None),
                };
                match (base_check, candidate_check) {
                    (Ok(base), Ok(candidate_check)) => {
                        if plan.k > 1
                            && let Some(version) = &candidate
                        {
                            // Every composed candidate keeps its own frozen tree, selected or not.
                            write_tree_snapshot(
                                pilot_dir,
                                &format!("candidate-{index}"),
                                &version.tree,
                                &manifest_bytes,
                            )?;
                        }
                        iteration.base_check = Some(base);
                        iteration.candidate = candidate;
                        iteration.candidate_check = candidate_check;
                    }
                    (Err(err), _) | (_, Err(err)) => failure = Some(err.message),
                }
                iteration.report = Some(origin);
            }
            Err(err) => failure = Some(err),
        }
        let (usage_at_end, requests_at_end) = usage_snapshot(real);
        let (cost_usd, cost_reported, _) = phase_cost(
            &usage_at_end,
            &usage_at_start,
            usage_at_end.cost_reported || usage_at_start.cost_reported,
            real.and_then(|setup| setup.pricing),
        );
        iteration.requests = requests_at_end.saturating_sub(requests_at_start);
        iteration.tokens = tokens(&usage_at_end).saturating_sub(tokens(&usage_at_start));
        iteration.cost_usd = cost_usd;
        iteration.cost_reported = cost_reported;
        // A probe that failed on the budget was written into the report as a note, because
        // `improve` keeps going with the remaining candidates. The guard knows the run is over, and
        // the phase boundary is what publishes the stop with its own spend.
        if failure.is_none()
            && let Some(stopped) = guard.as_ref().and_then(BudgetGuard::stopped)
        {
            failure = Some(stopped);
        }
        // The wall budget is per iteration: the requests/tokens/spend ceilings stay cumulative
        // against the plan, so the whole origin stage may take up to `k * max_wall_secs`.
        if failure.is_none()
            && let Err(err) = check_budget(plan, real, wall_elapsed(iteration_start), "origin")
        {
            failure = Some(err);
        }
        iteration.wall_ms = millis(iteration_start.elapsed());
        origin_wall_ms += iteration.wall_ms;
        iteration.failed = failure.is_some();
        iterations.push(iteration);
        if let Some(err) = failure {
            let iteration = iterations.last().expect("just pushed");
            if plan.k > 1 {
                acc.multi_k = Some(multi_k_view(plan.k, &iterations, true));
            } else {
                // One candidate has no `multi_k` view to carry its numbers. A stop after the
                // checks therefore keeps them — and the frozen tree — exactly as before M9-E, so
                // the blocked evidence of a single-candidate run stays readable.
                if let Some(version) = &iteration.candidate {
                    write_tree_snapshot(pilot_dir, "candidate", &version.tree, &manifest_bytes)?;
                }
                if let Some(check) = iteration.base_check.clone() {
                    acc.checks.push(check);
                }
                if let Some(check) = iteration.candidate_check.clone() {
                    acc.checks.push(check);
                }
                acc.candidate_tree = iteration.candidate.clone();
            }
            let (usage_now, requests_now) = usage_snapshot(real);
            let note = format!("origin c{index}: {err}");
            acc.phases.push(failed_phase(
                "origin",
                total_origin_start,
                &usage_before,
                u64::from(requests_before),
                &usage_now,
                requests_now,
                real.and_then(|setup| setup.pricing),
                &note,
            ));
            out(&format!("pilot: {note}"));
            // `k=1` keeps the pre-M9-E error string: an existing caller greps for it, and nothing
            // about a single candidate needs a number in the prefix.
            return Err(if plan.k == 1 {
                format!("origin iteration: {err}")
            } else {
                format!("origin iteration c{index}: {err}")
            });
        }
        // The published selection rule is "first candidate whose origin check passes, in iteration
        // order": once this iteration composed a candidate that passed, no later candidate can be
        // selected. Stop before the next index opens a session, so a candidate that never ran
        // leaves no session directory, no tree snapshot and no check.
        let just_passed = iterations.last().is_some_and(|iteration| {
            iteration
                .candidate_check
                .as_ref()
                .is_some_and(|check| check.passed)
        });
        if just_passed {
            break;
        }
    }

    let mut multi = if plan.k > 1 {
        Some(multi_k_view(plan.k, &iterations, false))
    } else {
        None
    };
    let selected = multi.as_ref().and_then(|view| view.selected);
    let selected_iteration =
        selected.and_then(|index| iterations.iter().find(|it| it.index == index));
    let mut candidate = None;
    match selected_iteration {
        Some(iteration) => {
            if let Some(version) = &iteration.candidate {
                write_tree_snapshot(pilot_dir, "candidate", &version.tree, &manifest_bytes)?;
                if let Some(check) = iteration.base_check.clone() {
                    acc.checks.push(check);
                }
                if let Some(check) = iteration.candidate_check.clone() {
                    acc.checks.push(check);
                }
                candidate = Some(version.clone());
                acc.candidate_tree = Some(version.clone());
            }
        }
        // `k=1` never reaches the selection view: its one iteration is the candidate when it
        // composed, exactly as before.
        None if plan.k == 1 => {
            let iteration = &iterations[0];
            if let Some(check) = iteration.base_check.clone() {
                acc.checks.push(check);
            }
            if let Some(version) = &iteration.candidate {
                write_tree_snapshot(pilot_dir, "candidate", &version.tree, &manifest_bytes)?;
                if let Some(check) = iteration.candidate_check.clone() {
                    acc.checks.push(check);
                }
                candidate = Some(version.clone());
                acc.candidate_tree = Some(version.clone());
            }
        }
        None => {
            // No candidate passed, so `checks` keeps the baseline once and no candidate side —
            // the same shape the report already reads as NO_CANDIDATE.
            if let Some(check) = iterations[0].base_check.clone() {
                acc.checks.push(check);
            }
        }
    }
    let origin_usage = real.map(|setup| setup.provider.usage()).unwrap_or_default();
    let origin_requests = real
        .map(|setup| setup.provider.model_requests())
        .unwrap_or(0);
    let (origin_cost, origin_cost_reported, origin_cost_source) = phase_cost(
        &origin_usage,
        &usage_before,
        origin_usage.cost_reported || usage_before.cost_reported,
        real.and_then(|setup| setup.pricing),
    );
    let (status, note, evidence) = origin_phase_view(pilot_dir, plan, &iterations, selected);
    acc.phases.push(Phase {
        name: "origin".to_string(),
        status: status.to_string(),
        wall_ms: origin_wall_ms,
        requests: (origin_requests - requests_before) as u64,
        tokens: tokens(&origin_usage) - tokens(&usage_before),
        cost_usd: origin_cost,
        cost_reported: origin_cost_reported,
        cost_source: origin_cost_source,
        note,
        evidence,
    });
    if plan.k == 1 {
        if let Some(report) = iterations[0].report.as_ref() {
            out(&format!("pilot: origin decision: {}", report.decision));
        }
    } else if let Some(index) = selected {
        out(&format!(
            "pilot: origin: candidate {index}/{} selected (first passing, iteration order)",
            plan.k
        ));
    } else {
        out(&format!(
            "pilot: origin: no candidate passed its origin check (k={})",
            plan.k
        ));
    }
    acc.multi_k = multi.take();

    // Held-out: a fresh session from the frozen workspace, so the origin run cannot leak state
    // into it. The prompt was never handed to an editor or the composer.
    let mut held_out_session =
        open_frozen_session(pilot_dir, "held_out/session", &base_tree, &manifest_bytes)?;
    allow_plan_commands(&mut held_out_session.permissions, plan);
    let held_out_start = Instant::now();
    // The baseline half of the held-out measurement is always the same frozen tree, so either the
    // selected iteration's report or the first completed one names it.
    let held_out_base = iterations
        .iter()
        .find(|iteration| Some(iteration.index) == selected)
        .or_else(|| iterations.first())
        .and_then(|iteration| iteration.report.as_ref())
        .map(|report| report.base.clone())
        .unwrap_or_else(|| Version::of(base_tree.clone()));
    // Same reason as the origin step: a held-out side that stopped names the side and its spend
    // instead of vanishing with the error. The error string is unchanged for the caller.
    let held_out_result = (|| -> Result<(), String> {
        for (side, tree) in [
            ("base", Some(held_out_base.clone())),
            ("candidate", candidate.clone()),
        ] {
            let Some(tree) = tree else { continue };
            let probe_root = pilot_dir.join("held_out").join(side);
            improve::prepare_working_copy(&held_out_session, &probe_root, &tree.tree)
                .map_err(|err| format!("held-out {side}: {err}"))?;
            let purpose = format!("pilot:held-out:{side}");
            let probe = if let Some(setup) = real {
                let guard = BudgetGuard::over(plan, "held-out", setup);
                provider::with_purpose(&purpose, || {
                    improve::probe_tree(
                        &held_out_session,
                        &guard,
                        &probe_root,
                        &tree.tree,
                        &plan.tasks.held_out.prompt,
                        limits,
                    )
                })
                // A probe that returned "failed on the budget" would be a note in a finished
                // report; the guard's own refusal is the stop, and it names the phase.
                .and_then(|probe| match guard.stopped() {
                    Some(why) => Err(why),
                    None => Ok(probe),
                })
            } else {
                let stub = StubModel::for_side(
                    plan.stub
                        .as_ref()
                        .ok_or_else(|| "offline mode without plan.stub".to_string())?,
                    &plan.tasks.held_out.prompt,
                    forced(plan, "held_out", side),
                );
                provider::with_purpose(&purpose, || {
                    improve::probe_tree(
                        &held_out_session,
                        &stub,
                        &probe_root,
                        &tree.tree,
                        &plan.tasks.held_out.prompt,
                        limits,
                    )
                })
            }
            .map_err(|err| format!("held-out {side}: {err}"))?;
            out(&format!("pilot: held-out {side}: {}", probe.line()));
            acc.checks.push(
                evaluate(
                    "held_out",
                    side,
                    &tree.id,
                    pilot_dir,
                    &probe_root,
                    &plan.tasks.held_out.check,
                    &workspace_copy,
                )
                .map_err(|failure| format!("held-out {side}: {}", failure.message))?,
            );
        }
        Ok(())
    })();
    if let Err(err) = held_out_result {
        let usage_after = real.map(|setup| setup.provider.usage()).unwrap_or_default();
        let requests_after = u64::from(
            real.map(|setup| setup.provider.model_requests())
                .unwrap_or(0),
        );
        acc.phases.push(failed_phase(
            "held_out",
            held_out_start,
            &origin_usage,
            u64::from(origin_requests),
            &usage_after,
            requests_after,
            real.and_then(|setup| setup.pricing),
            &err,
        ));
        return Err(err);
    }
    let held_out_usage = real.map(|setup| setup.provider.usage()).unwrap_or_default();
    let held_out_requests = real
        .map(|setup| setup.provider.model_requests())
        .unwrap_or(0);
    let (held_out_cost, held_out_cost_reported, held_out_cost_source) = phase_cost(
        &held_out_usage,
        &origin_usage,
        held_out_usage.cost_reported,
        real.and_then(|setup| setup.pricing),
    );
    acc.phases.push(Phase {
        name: "held_out".to_string(),
        status: "measured".to_string(),
        wall_ms: millis(held_out_start.elapsed()),
        requests: u64::from(held_out_requests.saturating_sub(origin_requests)),
        tokens: tokens(&held_out_usage).saturating_sub(tokens(&origin_usage)),
        cost_usd: held_out_cost,
        cost_reported: held_out_cost_reported,
        cost_source: held_out_cost_source,
        note: "the held-out task was measured only after the candidate was frozen".to_string(),
        evidence: Some(relative(pilot_dir, &pilot_dir.join("held_out"))),
    });
    check_budget(plan, real, wall_elapsed(held_out_start), "held-out")?;

    // The next task is deliberately not run here. `next-task` runs it from the frozen workspace
    // and appends its own immutable manifest, so transfer is a separate, dated measurement.
    acc.status = "awaiting_next_task".to_string();
    let _ = held_out_session;
    Ok(())
}

/// One sequential origin iteration: what the recursion produced, what the plan's check said about
/// it, and what the iteration cost. `failed` marks an iteration that stopped; its partial evidence
/// is still published in the multi-k view.
struct OriginIteration {
    index: u32,
    report: Option<improve::Report>,
    base_check: Option<CheckRecord>,
    candidate: Option<Version>,
    candidate_check: Option<CheckRecord>,
    failed: bool,
    wall_ms: u64,
    requests: u64,
    tokens: u64,
    cost_usd: f64,
    cost_reported: bool,
}

impl OriginIteration {
    fn new(index: u32) -> OriginIteration {
        OriginIteration {
            index,
            report: None,
            base_check: None,
            candidate: None,
            candidate_check: None,
            failed: false,
            wall_ms: 0,
            requests: 0,
            tokens: 0,
            cost_usd: 0.0,
            cost_reported: false,
        }
    }
}

fn usage_snapshot(real: Option<&RealSetup>) -> (Usage, u64) {
    match real {
        Some(setup) => (
            setup.provider.usage(),
            u64::from(setup.provider.model_requests()),
        ),
        None => (Usage::default(), 0),
    }
}

/// The first candidate, in iteration order, whose own origin check passed. A candidate whose check
/// passed but whose iteration failed the wall budget is not eligible: the boundary is the check the
/// plan declared, and a stopped iteration never finished it.
fn select_first_passing(candidates: &[MultiKCandidate]) -> Option<u32> {
    candidates
        .iter()
        .find(|candidate| candidate.passed && candidate.status != "failed")
        .map(|candidate| candidate.index)
}

/// The per-candidate numbers of one sequential origin stage. `stopped` means the run ended during
/// an iteration, so no candidate was frozen and nothing is selected.
fn multi_k_view(k: u32, iterations: &[OriginIteration], stopped: bool) -> MultiK {
    let mut candidates: Vec<MultiKCandidate> = iterations
        .iter()
        .map(|iteration| {
            let passed = iteration
                .candidate_check
                .as_ref()
                .is_some_and(|check| check.passed);
            let mut candidate = MultiKCandidate {
                index: iteration.index,
                tree_id: iteration
                    .candidate
                    .as_ref()
                    .map(|version| version.id.clone()),
                dir: iteration
                    .candidate
                    .as_ref()
                    .map(|_| format!("trees/candidate-{}", iteration.index)),
                session: format!("session-{}", iteration.index),
                passed,
                problems: iteration
                    .candidate_check
                    .as_ref()
                    .map(|check| check.problems.clone())
                    .unwrap_or_default(),
                changed: iteration
                    .candidate_check
                    .as_ref()
                    .map(|check| check.changed.clone())
                    .unwrap_or_default(),
                status: String::new(),
                note: String::new(),
                requests: iteration.requests,
                tokens: iteration.tokens,
                cost_usd: iteration.cost_usd,
                cost_reported: iteration.cost_reported,
                check: iteration.candidate_check.clone(),
            };
            if iteration.failed {
                candidate.status = "failed".to_string();
                candidate.note = format!(
                    "origin c{}: the iteration stopped; see the origin phase and this candidate's \
                     partial evidence",
                    iteration.index
                );
            } else if iteration.candidate.is_none() {
                // A completed iteration without a composition has no check to fail. Saying
                // "rejected" here would claim a measurement that never ran.
                candidate.status = "no_candidate".to_string();
                candidate.note = format!(
                    "origin c{}: no candidate was composed, so the origin check was not run",
                    iteration.index
                );
            } else if passed {
                candidate.status = "passed".to_string();
                candidate.note = format!("origin c{}: the origin check passed", iteration.index);
            } else {
                candidate.status = "rejected".to_string();
                candidate.note = format!(
                    "origin c{}: rejected, the origin check failed",
                    iteration.index
                );
            }
            candidate
        })
        .collect();
    let selected = if stopped {
        None
    } else {
        select_first_passing(&candidates)
    };
    for candidate in &mut candidates {
        if Some(candidate.index) == selected {
            candidate.status = "selected".to_string();
            candidate.note = format!(
                "origin c{}: selected (first passing candidate, in iteration order)",
                candidate.index
            );
        } else if !stopped && candidate.status == "passed" {
            candidate.status = "not_selected".to_string();
            candidate.note = format!(
                "origin c{}: the origin check passed, but an earlier candidate was selected first",
                candidate.index
            );
        }
    }
    MultiK {
        k,
        mode: MULTI_K_MODE.to_string(),
        selection_rule: MULTI_K_SELECTION_RULE.to_string(),
        selected,
        candidates,
    }
}

/// The single aggregate `origin` phase: one name, one cumulative spend, and — for `k>1` — a note
/// that says which candidate it is about. `k=1` keeps the exact note and evidence it had before.
fn origin_phase_view(
    pilot_dir: &Path,
    plan: &Plan,
    iterations: &[OriginIteration],
    selected: Option<u32>,
) -> (&'static str, String, Option<String>) {
    let evidence_of = |iteration: &OriginIteration| {
        iteration
            .report
            .as_ref()
            .map(|report| relative(pilot_dir, &report.dir))
    };
    if plan.k == 1 {
        let iteration = &iterations[0];
        let status = if iteration.candidate.is_some() {
            "composed"
        } else {
            "no_candidate"
        };
        let note = iteration
            .report
            .as_ref()
            .map(|report| report.decision.clone())
            .unwrap_or_default();
        return (status, note, evidence_of(iteration));
    }
    match selected {
        Some(index) => {
            let position = (index.saturating_sub(1) as usize).min(iterations.len() - 1);
            let iteration = &iterations[position];
            let decision = iteration
                .report
                .as_ref()
                .map(|report| report.decision.clone())
                .unwrap_or_default();
            (
                "composed",
                format!("origin c{index}/{} selected: {decision}", plan.k),
                evidence_of(iteration),
            )
        }
        None => (
            "no_candidate",
            format!("no candidate passed its origin check (k={})", plan.k),
            None,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_manifest(
    run_id: &str,
    plan: &Plan,
    plan_bytes: &[u8],
    plan_path: &Path,
    root_session: &Session,
    before: &TrustedDigest,
    after: &TrustedDigest,
    mode: Mode,
    approval: Option<&Approval>,
    acc: Accumulator,
    usage: UsageView,
    cycle: Option<CycleReport>,
) -> PilotManifest {
    let base_tree_id = acc
        .base_tree
        .as_ref()
        .map(|v| v.id.clone())
        .unwrap_or_else(|| improve::version_id(&root_session.tree));
    let candidate = acc.candidate_tree.as_ref().map(|v| v.id.clone());
    let (gate, verdict, metrics) = judge(
        &acc.checks,
        candidate.is_some(),
        None,
        acc.status == "awaiting_next_task",
    );
    let mut limitations = vec![
        if plan.k == 1 {
            "n=1 per task and one rollout per side: this is a mechanism check, not a statistical \
             result"
                .to_string()
        } else {
            format!(
                "up to k={} sequential candidates per origin task and one rollout per side: this \
                 is a mechanism check, not a statistical result; sequential stops at the first \
                 candidate whose origin check passes, in iteration order, so later candidates may \
                 never run",
                plan.k
            )
        },
        "the pilot never promotes: quarantine of a pilot bundle is not implemented here, so no \
         provisional record is written and no trusted file is touched"
            .to_string(),
    ];
    if plan.k > 1 {
        limitations.push(format!(
            "sequential only: candidates run one after another from the same frozen base and never \
             share state, and the loop stops at the first candidate whose origin check passes, so \
             only the attempted candidates are listed; there is no parallel mode. max_wall_secs={} \
             applies to each origin iteration, so the whole origin stage may take up to {} * {} = \
             {} seconds of wall time, while requests, tokens and spend stay cumulative against the \
             plan",
            plan.budgets.max_wall_secs,
            plan.k,
            plan.budgets.max_wall_secs,
            u64::from(plan.k) * plan.budgets.max_wall_secs
        ));
    }
    if mode == Mode::Offline {
        limitations.push(
            "offline/stub run: the scripted model proves the pipeline, not that a real LLM improves \
             the harness"
                .to_string(),
        );
    }
    if acc.status == "awaiting_next_task" {
        limitations.push(
            "next-task has not run yet: TRANSFER=NOT_MEASURED and the primary verdict is \
             INCONCLUSIVE until `harness pilot next-task --run <id>` appends its evidence"
                .to_string(),
        );
    }
    if usage.cost_source == CostSource::OwnerDeclared
        && let Some(pricing) = approval.and_then(|approval| approval.pricing)
    {
        limitations.push(format!(
            "spend is computed from the owner-declared price ({} / {} nano-USD per token); the \
             endpoint reported no cost, so this is an estimate of the bill, not provider \
             attestation.",
            pricing.input_nano_usd_per_token, pricing.output_nano_usd_per_token
        ));
    }
    if let Some(error) = &acc.error {
        limitations.push(format!("run stopped: {error}"));
    }
    if cycle.is_some() {
        limitations.push(
            "the cycle ceiling is a client-side boundary: before each send it reserves the \
             serialized request body's bytes as an input-token bound plus one full answer at the \
             frozen ceiling and the owner-declared tariff. It assumes the endpoint's tokenizer \
             yields at most one token per input byte of that body; a request that reports more \
             input tokens than its bound is recorded as an overrun and stops the cycle. It says \
             nothing about the endpoint's real price or about requests sent outside this client"
                .to_string(),
        );
        limitations.push(
            "the cycle also counts actual sends against plan.budgets.max_requests before each \
             socket, shared by prepare/probe/run/next-task. Inside a cycle one exchange makes at \
             most one send: no retry, no redirect, no stream-to-plain fallback and no continuation \
             after an empty finish_reason=length. That is a client-side count of this process's \
             sends, not provider attestation"
                .to_string(),
        );
    }
    PilotManifest {
        schema_version: SCHEMA_VERSION,
        kind: MANIFEST_KIND.to_string(),
        pilot_id: plan.id.clone(),
        run_id: run_id.to_string(),
        mode: mode.as_str().to_string(),
        status: acc.status.clone(),
        created_at: runs::rfc3339_now(),
        real_pilot: real_status(mode),
        baseline: plan.baseline.clone(),
        plan: PlanRef {
            path: plan_path.display().to_string(),
            sha256: sha256_hex(plan_bytes),
            id: plan.id.clone(),
        },
        inputs: Inputs {
            workspace_sha256: acc.workspace_sha256.unwrap_or_default(),
            instructions_sha256: root_session
                .project_instructions_bytes
                .as_deref()
                .map(sha256_hex)
                .unwrap_or_else(|| sha256_hex(b"")),
            base_tree_id,
            base_manifest_sha256: acc.base_manifest_sha.unwrap_or_default(),
            trusted_before: before.clone(),
            trusted_after: after.clone(),
        },
        trees: TreeRefs {
            base: acc
                .base_tree
                .as_ref()
                .map(|v| v.id.clone())
                .unwrap_or_default(),
            candidate,
        },
        phases: acc.phases,
        checks: acc.checks,
        multi_k: acc.multi_k,
        gate,
        verdict,
        metrics,
        budgets: BudgetView {
            max_steps: plan.budgets.max_steps,
            max_runs: plan.budgets.max_runs,
            max_requests: plan.budgets.max_requests,
            max_tokens: plan.budgets.max_tokens,
            max_spend_cents: plan.budgets.max_spend_cents,
            max_wall_secs: plan.budgets.max_wall_secs,
            output_tokens_per_request: acc.output_tokens_per_request,
        },
        usage,
        cycle,
        owner: approval.map(|approval| OwnerView {
            provider: approval.provider.clone(),
            model: approval.model.clone(),
            endpoint: approval.endpoint.clone(),
            approval_id: approval.approval_id.clone(),
            approval_sha256: Approval::sha256(approval),
        }),
        artifacts: Vec::new(),
        taint: vec!["unverified".to_string(), "provisional".to_string()],
        trust: "provisional".to_string(),
        quarantine: QuarantineNote {
            state: "not_saved".to_string(),
            reason: "M9-B quarantine accepts M9-A experiment publications only; a pilot bundle \
                     importer is not part of M9-D R01, so the evidence stays under runs/<id>/pilot \
                     and no unverified record enters quarantine/"
                .to_string(),
        },
        limitations,
        error: acc.error,
    }
}

struct Accumulator {
    status: String,
    phases: Vec<Phase>,
    checks: Vec<CheckRecord>,
    multi_k: Option<MultiK>,
    base_tree: Option<Version>,
    candidate_tree: Option<Version>,
    base_manifest_sha: Option<String>,
    workspace_sha256: Option<String>,
    plan_sha256: Option<String>,
    output_tokens_per_request: u32,
    error: Option<String>,
}

impl Default for Accumulator {
    fn default() -> Accumulator {
        Accumulator {
            status: "running".to_string(),
            phases: Vec::new(),
            checks: Vec::new(),
            multi_k: None,
            base_tree: None,
            candidate_tree: None,
            base_manifest_sha: None,
            workspace_sha256: None,
            plan_sha256: None,
            output_tokens_per_request: 0,
            error: None,
        }
    }
}

fn judge(
    checks: &[CheckRecord],
    has_candidate: bool,
    next: Option<(bool, bool)>,
    awaiting_next: bool,
) -> (Option<Gate>, Option<Verdict>, Option<Metrics>) {
    let find = |task: &str, side: &str| {
        checks
            .iter()
            .find(|check| check.task == task && check.side == side)
            .map(|check| check.passed)
    };
    let origin_base = find("origin", "base");
    let origin_candidate = find("origin", "candidate");
    let candidate_was_checked = origin_candidate.is_some();
    let origin_candidate = origin_candidate.unwrap_or(false);
    let held_base = find("held_out", "base");
    let held_candidate = find("held_out", "candidate");
    let Some(origin_base) = origin_base else {
        return (None, None, None);
    };
    let mut regressions = Vec::new();
    if let (Some(base), Some(candidate)) = (held_base, held_candidate)
        && base
        && !candidate
    {
        regressions.push("held_out: baseline passed, candidate did not".to_string());
    }
    if let Some((base, candidate)) = next
        && base
        && !candidate
    {
        regressions.push("next: baseline passed, candidate did not".to_string());
    }
    let failed_checks: Vec<String> = checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| format!("{}:{}", check.task, check.side))
        .collect();
    let gate_pass = has_candidate && origin_candidate && regressions.is_empty();
    let improvement = has_candidate
        && !origin_base
        && origin_candidate
        && held_base == Some(false)
        && held_candidate == Some(true)
        && next.is_none_or(|(base, candidate)| !base && candidate);
    let transfer = next.map(|(base, candidate)| !base && candidate);
    let primary = if !has_candidate {
        "NO_CANDIDATE"
    } else if !regressions.is_empty() {
        "REGRESSION"
    } else if improvement && transfer == Some(true) {
        "IMPROVEMENT_DEMONSTRATED"
    } else if improvement && transfer.is_none() {
        if awaiting_next {
            "INCONCLUSIVE"
        } else {
            "NO_TRANSFER_EVIDENCE"
        }
    } else if improvement {
        "NO_TRANSFER_EVIDENCE"
    } else if origin_candidate && origin_base {
        "INCONCLUSIVE"
    } else {
        "NO_IMPROVEMENT"
    };
    let mut false_improvement = Vec::new();
    if gate_pass && !improvement {
        false_improvement.push(
            "gate PASS without a measured improvement: PASS checks the candidate, it does not \
             prove the candidate is better"
                .to_string(),
        );
    }
    if origin_candidate && held_candidate == Some(false) {
        false_improvement.push(
            "candidate passed the origin task but failed the held-out task: overfitting signal"
                .to_string(),
        );
    }
    let overfit_gap = match (held_candidate, origin_candidate) {
        (Some(held), _) => Some((u8::from(origin_candidate) as f64) - (u8::from(held) as f64)),
        (None, _) => None,
    };
    let confidence =
        "low: one case per task, one rollout per side; no significance claim".to_string();
    let notes = vec![
        "task success is read from files and a command, never from the model's own verdict text"
            .to_string(),
        "gate PASS and improvement demonstrated are different facts".to_string(),
    ];
    let gate = Gate {
        verdict: if gate_pass { "PASS" } else { "FAIL" }.to_string(),
        note: if gate_pass && !improvement {
            "candidate passes the origin checks and no regression was measured, but the baseline \
             also passed or the held-out evidence is absent: this is not an improvement proof"
                .to_string()
        } else if gate_pass {
            "candidate passes the origin checks and no measured regression".to_string()
        } else {
            "candidate is missing, failed the origin checks, or a regression was measured"
                .to_string()
        },
        regressions: regressions.clone(),
        failed_checks,
    };
    let verdict = Verdict {
        primary: primary.to_string(),
        // No candidate side in `checks` means the origin check never ran. `side_status` would read
        // the absent side as a failed one and claim a RED candidate that was never measured.
        origin: if candidate_was_checked {
            side_status(origin_base, origin_candidate)
        } else {
            "NO_CANDIDATE".to_string()
        },
        held_out: match (held_base, held_candidate) {
            (Some(base), Some(candidate)) => side_status(base, candidate),
            _ => "NOT_MEASURED".to_string(),
        },
        next: match next {
            Some((base, candidate)) => side_status(base, candidate),
            None => "NOT_MEASURED".to_string(),
        },
        transfer: match transfer {
            Some(true) => "TRANSFER_DEMONSTRATED".to_string(),
            Some(false) => "NO_TRANSFER_EVIDENCE".to_string(),
            None => "NOT_MEASURED".to_string(),
        },
        improvement_demonstrated: improvement,
        gate_passed: gate_pass,
        confidence: confidence.clone(),
        notes,
    };
    let metrics = Metrics {
        baseline_origin_passed: origin_base,
        candidate_origin_passed: origin_candidate,
        baseline_held_out_passed: held_base,
        candidate_held_out_passed: held_candidate,
        baseline_next_passed: next.map(|(base, _)| base),
        candidate_next_passed: next.map(|(_, candidate)| candidate),
        improvement_demonstrated: improvement,
        transfer_demonstrated: transfer,
        regressions,
        overfit_gap,
        false_improvement,
        provenance_complete: false,
        cases: 1,
        confidence,
    };
    (Some(gate), Some(verdict), Some(metrics))
}

fn side_status(baseline: bool, candidate: bool) -> String {
    match (baseline, candidate) {
        (false, true) => "RED_TO_GREEN".to_string(),
        (true, true) => "GREEN_TO_GREEN".to_string(),
        (false, false) => "RED_TO_RED".to_string(),
        (true, false) => "GREEN_TO_RED".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Next task
// ---------------------------------------------------------------------------

pub fn next_task(
    root: &Path,
    run_id: &str,
    mode: Mode,
    out: &mut dyn FnMut(&str),
) -> Result<NextResult, Failure> {
    let root = canonical_root(root)?;
    let run_dir = run_dir(&root, run_id)?;
    let pilot_dir = run_dir.join(PILOT_DIR);
    let manifest = read_manifest(&pilot_dir).map_err(Failure::internal)?;
    verify_run(&root, run_id)?;
    if manifest.mode != mode.as_str() {
        return Err(Failure::refused(format!(
            "run {run_id} was made in {} mode; next-task must use the same mode",
            manifest.mode
        )));
    }
    let (plan_bytes, plan) = Plan::load(&pilot_dir.join("plan.json"))?;
    if sha256_hex(&plan_bytes) != manifest.plan.sha256 {
        return Err(Failure::refused(
            "frozen plan bytes do not match pilot.json; refusing to run on changed inputs",
        ));
    }
    plan.validate(&root, mode)?;
    let candidate_id =
        manifest.trees.candidate.clone().ok_or_else(|| {
            Failure::refused("pilot has no candidate tree: there is nothing to test")
        })?;
    let base_tree = load_tree_snapshot(&pilot_dir, "base").map_err(Failure::internal)?;
    let candidate_tree = load_tree_snapshot(&pilot_dir, "candidate").map_err(Failure::internal)?;
    if improve::version_id(&base_tree) != manifest.trees.base
        || improve::version_id(&candidate_tree) != candidate_id
    {
        return Err(Failure::refused(
            "tree snapshots do not reproduce the ids pilot.json recorded",
        ));
    }
    if !manifest.status.starts_with("completed") && manifest.status != "awaiting_next_task" {
        return Err(Failure::refused(format!(
            "run {run_id} is {}: next-task needs a completed origin and held-out stage",
            manifest.status
        )));
    }
    let approval = match mode {
        Mode::Offline => None,
        Mode::Real => Some(load_approval(&root, &plan)?),
    };
    let workspace_copy = pilot_dir.join("workspace");
    let mut session = open_frozen_session(
        &pilot_dir,
        "next/session",
        &base_tree,
        &manifest_bytes_from_inputs(&pilot_dir).map_err(Failure::internal)?,
    )
    .map_err(Failure::internal)?;
    allow_plan_commands(&mut session.permissions, &plan);
    let real = match (&approval, mode) {
        (Some(approval), Mode::Real) => {
            Some(connect_provider(&session, &plan, &plan_bytes, approval)?)
        }
        _ => None,
    };
    let started = Instant::now();
    let mut checks = Vec::new();
    for (side, tree) in [("base", &base_tree), ("candidate", &candidate_tree)] {
        let probe_root = pilot_dir.join("next").join(side);
        if probe_root.exists() {
            // A second next-task would otherwise mix two measurements under one name. Keep the
            // first one; a new measurement belongs to a new pilot run.
            return Err(Failure::refused(format!(
                "next-task evidence already exists at {}; a pilot measures the next task once",
                probe_root.display()
            )));
        }
        improve::prepare_working_copy(&session, &probe_root, tree)
            .map_err(|err| Failure::internal(format!("next {side}: {err}")))?;
        let purpose = format!("pilot:next:{side}");
        let probe = if let Some(setup) = real.as_ref() {
            let guard = BudgetGuard::over(&plan, "next", setup);
            provider::with_purpose(&purpose, || {
                improve::probe_tree(
                    &session,
                    &guard,
                    &probe_root,
                    tree,
                    &plan.tasks.next.prompt,
                    Limits {
                        max_steps: plan.budgets.max_steps,
                        max_runs: plan.budgets.max_runs,
                        max_eval_cases: 1,
                    },
                )
            })
            .and_then(|probe| match guard.stopped() {
                Some(why) => Err(why),
                None => Ok(probe),
            })
        } else {
            let stub = StubModel::for_side(
                plan.stub
                    .as_ref()
                    .ok_or_else(|| Failure::refused("offline mode without plan.stub"))?,
                &plan.tasks.next.prompt,
                forced(&plan, "next", side),
            );
            provider::with_purpose(&purpose, || {
                improve::probe_tree(
                    &session,
                    &stub,
                    &probe_root,
                    tree,
                    &plan.tasks.next.prompt,
                    Limits {
                        max_steps: plan.budgets.max_steps,
                        max_runs: plan.budgets.max_runs,
                        max_eval_cases: 1,
                    },
                )
            })
        }
        .map_err(|err| Failure::internal(format!("next {side}: {err}")))?;
        out(&format!("pilot: next {side}: {}", probe.line()));
        checks.push(
            evaluate(
                "next",
                side,
                &improve::version_id(tree),
                &pilot_dir,
                &probe_root,
                &plan.tasks.next.check,
                &workspace_copy,
            )
            .map_err(|failure| Failure::internal(failure.message))?,
        );
    }
    check_budget(&plan, real.as_ref(), started.elapsed(), "next").map_err(Failure::internal)?;
    let usage = usage_view(real.as_ref());
    let base_ok = checks
        .iter()
        .find(|check| check.side == "base")
        .is_some_and(|check| check.passed);
    let candidate_ok = checks
        .iter()
        .find(|check| check.side == "candidate")
        .is_some_and(|check| check.passed);
    let (_, verdict, _) = judge(&manifest.checks, true, Some((base_ok, candidate_ok)), false);
    let verdict = verdict.ok_or_else(|| Failure::internal("pilot has no origin checks"))?;
    let mut limitations = vec![
        "one next-task measurement per pilot run: a second would change the evidence after the \
         fact"
            .to_string(),
        "n=1: transfer here is a task-level counterexample search, not a benchmark".to_string(),
    ];
    if usage.cost_source == CostSource::OwnerDeclared
        && let Some(pricing) = approval.as_ref().and_then(|approval| approval.pricing)
    {
        limitations.push(format!(
            "spend is computed from the owner-declared price ({} / {} nano-USD per token); the \
             endpoint reported no cost, so this is an estimate of the bill, not provider \
             attestation.",
            pricing.input_nano_usd_per_token, pricing.output_nano_usd_per_token
        ));
    }
    let mut next = NextManifest {
        schema_version: SCHEMA_VERSION,
        kind: "harness2.pilot-next-task".to_string(),
        run_id: run_id.to_string(),
        pilot_id: manifest.pilot_id.clone(),
        task: "next".to_string(),
        mode: mode.as_str().to_string(),
        created_at: runs::rfc3339_now(),
        pilot_manifest_sha256: manifest_digest(&pilot_dir).map_err(Failure::internal)?,
        base_tree: manifest.trees.base.clone(),
        candidate_tree: candidate_id,
        checks,
        verdict: verdict.clone(),
        usage,
        cycle: real.as_ref().and_then(RealSetup::cycle_report),
        artifacts: Vec::new(),
        limitations,
        error: None,
    };
    next.artifacts = collect_subtree(&pilot_dir, "next").map_err(Failure::internal)?;
    write_json_atomic(&pilot_dir.join(NEXT_MANIFEST_FILE), &next).map_err(Failure::internal)?;
    write_text(
        &pilot_dir.join("next.sha256"),
        &format!(
            "{}  {NEXT_MANIFEST_FILE}\n",
            sha256_hex(
                &fs::read(pilot_dir.join(NEXT_MANIFEST_FILE))
                    .map_err(|err| { Failure::internal(format!("next-task.json: {err}")) })?
            )
        ),
    )
    .map_err(Failure::internal)?;
    write_text(
        &pilot_dir.join("NEXT-TASK.md"),
        &render_next(&next, &manifest),
    )
    .map_err(Failure::internal)?;
    out(&format!(
        "pilot: next-task verdict {} / transfer {}",
        next.verdict.primary, next.verdict.transfer
    ));
    let report = report_view(&pilot_dir).map_err(Failure::internal)?;
    Ok(NextResult {
        run_id: run_id.to_string(),
        dir: run_dir,
        next,
        report,
    })
}

// ---------------------------------------------------------------------------
// Report and verify
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ReportView {
    pub schema_version: u32,
    pub kind: String,
    pub run_id: String,
    pub pilot_id: String,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub real_pilot: String,
    /// The baseline recorded in the manifest. Old runs decode as `repository` with no note, so the
    /// text views always carry the line.
    pub baseline: PlanBaseline,
    pub plan_sha256: String,
    pub base_tree: String,
    pub candidate_tree: Option<String>,
    pub origin: String,
    pub held_out: String,
    pub next: String,
    pub primary: String,
    pub transfer: String,
    pub improvement_demonstrated: bool,
    pub gate_passed: bool,
    pub gate: Option<Gate>,
    pub metrics: Option<Metrics>,
    pub checks: Vec<CheckRecord>,
    /// M9-E: the per-candidate view, present only for `k>1` runs; `k=1` reports keep their shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_k: Option<MultiK>,
    pub phases: Vec<Phase>,
    pub usage: UsageView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<CycleReport>,
    pub owner: Option<OwnerView>,
    pub artifacts: usize,
    pub provenance_complete: bool,
    pub taint: Vec<String>,
    pub trust: String,
    pub quarantine: QuarantineNote,
    pub limitations: Vec<String>,
    pub next_task: Option<NextManifest>,
}

/// A stable text rendering for the CLI. The JSON view is the same fields; neither is a source of
/// truth, both are derived from the verified evidence.
/// One line for the cycle ledger, in cents: the number a later stage and a reader can compare.
pub fn cycle_line(cycle: &CycleReport) -> String {
    let nano = |value: &str| value.parse::<u128>().unwrap_or(0);
    format!(
        "{:.4}¢ of {:.4}¢ spent, {:.4}¢ held, {} of {} sends ({} settled, {} unknown, {} \
         refused, {} overrun)",
        nano(&cycle.spent_nano) as f64 / 1e7,
        nano(&cycle.cap_nano) as f64 / 1e7,
        nano(&cycle.held_nano) as f64 / 1e7,
        cycle.requests,
        cycle.max_requests,
        cycle.settled,
        cycle.held_unknown,
        cycle.denied,
        cycle.overruns,
    )
}

pub fn render_report_view(view: &ReportView) -> String {
    let mut text = String::new();
    text.push_str(&format!("# M9-D pilot {}\n\n", view.run_id));
    if !view.title.is_empty() {
        text.push_str(&format!("- {}\n", view.title));
    }
    text.push_str(&format!(
        "- mode: `{}`; status: `{}`; real pilot: `{}`\n",
        view.mode, view.status, view.real_pilot
    ));
    text.push_str(&baseline_line(&view.baseline));
    text.push_str(&format!(
        "- verdict: `{}`; transfer: `{}`; gate: `{}`\n",
        view.primary,
        view.transfer,
        if view.gate_passed { "PASS" } else { "FAIL" }
    ));
    text.push_str(&format!(
        "- origin: {}; held-out: {}; next: {}\n",
        view.origin, view.held_out, view.next
    ));
    text.push_str(&format!(
        "- base tree: `{}`; candidate: `{}`\n",
        view.base_tree,
        view.candidate_tree.as_deref().unwrap_or("none")
    ));
    text.push_str(&format!(
        "- improvement demonstrated: **{}**; provenance complete: **{}**; artifacts: {}\n",
        view.improvement_demonstrated, view.provenance_complete, view.artifacts
    ));
    if let Some(cycle) = &view.cycle {
        text.push_str(&format!("- cycle: {}\n", cycle_line(cycle)));
    }
    if let Some(metrics) = &view.metrics {
        text.push_str(&format!(
            "- cases: {}; overfit gap: {:?}; confidence: {}\n",
            metrics.cases, metrics.overfit_gap, metrics.confidence
        ));
        for counterexample in &metrics.false_improvement {
            text.push_str(&format!("- counterexample: {counterexample}\n"));
        }
        for regression in &metrics.regressions {
            text.push_str(&format!("- regression: {regression}\n"));
        }
    }
    text.push_str("\n## Checks\n\n");
    for check in &view.checks {
        text.push_str(&format!(
            "- {} / {}: {} ({})\n",
            check.task,
            check.side,
            if check.passed { "PASS" } else { "FAIL" },
            check.root
        ));
        for problem in &check.problems {
            text.push_str(&format!("  - {problem}\n"));
        }
    }
    if let Some(multi) = &view.multi_k {
        text.push('\n');
        text.push_str(&render_multi_k(multi));
    }
    text.push_str("\n## Cost\n\n");
    text.push_str(&format!(
        "- requests: {}; tokens: {} (prompt {}, completion {}); cost: ${:.5}{}\n",
        view.usage.requests,
        view.usage.tokens,
        view.usage.prompt_tokens,
        view.usage.completion_tokens,
        view.usage.cost_usd,
        match view.usage.cost_source {
            CostSource::Provider => "",
            CostSource::OwnerDeclared => " (owner-declared estimate, not reported)",
            CostSource::None if view.usage.cost_reported => "",
            CostSource::None => " (not reported)",
        }
    ));
    text.push_str(&format!(
        "- quarantine: `{}` — {}\n",
        view.quarantine.state, view.quarantine.reason
    ));
    text.push_str(&format!(
        "- trust: `{}`; taint: {}\n",
        view.trust,
        view.taint.join(", ")
    ));
    text.push_str("\n## Limitations\n\n");
    for limitation in &view.limitations {
        text.push_str(&format!("- {limitation}\n"));
    }
    text
}

/// One line for both text views, so `report` and `REPORT.md` can never disagree about the
/// baseline. An empty note keeps the kind only.
fn baseline_line(baseline: &PlanBaseline) -> String {
    if baseline.note.is_empty() {
        format!("- baseline: `{}`\n", baseline.kind.as_str())
    } else {
        format!(
            "- baseline: `{}` — {}\n",
            baseline.kind.as_str(),
            baseline.note
        )
    }
}

/// M9-E: one text rendering shared by `report` and `REPORT.md`, so both show the same
/// per-candidate facts. Only `k>1` runs have one.
fn render_multi_k(multi: &MultiK) -> String {
    let mut text = String::new();
    text.push_str("## Multi-k\n\n");
    text.push_str(&format!(
        "- k: {}; mode: `{}`; selected: {}; rule: {}\n\n",
        multi.k,
        multi.mode,
        multi
            .selected
            .map(|index| format!("c{index}"))
            .unwrap_or_else(|| "none".to_string()),
        multi.selection_rule
    ));
    for candidate in &multi.candidates {
        text.push_str(&format!(
            "- c{}: {}; session `{}`; tree `{}`; requests {}; tokens {}; cost ${:.5}{}\n",
            candidate.index,
            candidate.status,
            candidate.session,
            candidate.tree_id.as_deref().unwrap_or("none"),
            candidate.requests,
            candidate.tokens,
            candidate.cost_usd,
            if candidate.cost_reported {
                ""
            } else {
                " (not reported)"
            }
        ));
        text.push_str(&format!("  - {}\n", candidate.note));
        for problem in &candidate.problems {
            text.push_str(&format!("  - problem: {problem}\n"));
        }
    }
    text.push('\n');
    text
}

pub fn report(root: &Path, run_id: &str) -> Result<ReportView, Failure> {
    let root = canonical_root(root)?;
    verify_run(&root, run_id)?;
    let pilot_dir = run_dir(&root, run_id)?.join(PILOT_DIR);
    report_view(&pilot_dir).map_err(Failure::internal)
}

fn report_view(pilot_dir: &Path) -> Result<ReportView, String> {
    let manifest = read_manifest(pilot_dir)?;
    let next: Option<NextManifest> = match fs::read(pilot_dir.join(NEXT_MANIFEST_FILE)) {
        Ok(bytes) => Some(
            serde_json::from_slice(&bytes).map_err(|err| format!("{NEXT_MANIFEST_FILE}: {err}"))?,
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(format!("{NEXT_MANIFEST_FILE}: {err}")),
    };
    let next_values = next.as_ref().and_then(|next| {
        let base = next.checks.iter().find(|c| c.side == "base")?.passed;
        let candidate = next.checks.iter().find(|c| c.side == "candidate")?.passed;
        Some((base, candidate))
    });
    let verified = verify_run_inner(pilot_dir).is_ok();
    let (gate, verdict, mut metrics) = judge(
        &manifest.checks,
        manifest.trees.candidate.is_some(),
        next_values,
        manifest.status == "awaiting_next_task",
    );
    if let Some(metrics) = metrics.as_mut() {
        metrics.provenance_complete = verified;
    }
    let verdict = verdict.ok_or_else(|| "pilot has no origin checks".to_string())?;
    let mut checks = manifest.checks.clone();
    if let Some(next) = &next {
        checks.extend(next.checks.clone());
    }
    let mut limitations = manifest.limitations.clone();
    if next.is_none() {
        limitations.push(
            "no next-task evidence: the transfer field is NOT_MEASURED and the primary verdict \
             stays INCONCLUSIVE"
                .to_string(),
        );
    }
    let plan: Plan = serde_json::from_slice(
        &fs::read(pilot_dir.join("plan.json")).map_err(|err| format!("plan.json: {err}"))?,
    )
    .map_err(|err| format!("plan.json: {err}"))?;
    Ok(ReportView {
        schema_version: SCHEMA_VERSION,
        kind: "harness2.pilot-report".to_string(),
        run_id: manifest.run_id.clone(),
        pilot_id: manifest.pilot_id.clone(),
        title: plan.title.clone(),
        mode: manifest.mode.clone(),
        status: if next.is_some() {
            "completed".to_string()
        } else {
            manifest.status.clone()
        },
        real_pilot: manifest.real_pilot.clone(),
        baseline: manifest.baseline.clone(),
        plan_sha256: manifest.plan.sha256.clone(),
        base_tree: manifest.trees.base.clone(),
        candidate_tree: manifest.trees.candidate.clone(),
        origin: verdict.origin.clone(),
        held_out: verdict.held_out.clone(),
        next: verdict.next.clone(),
        primary: verdict.primary.clone(),
        transfer: verdict.transfer.clone(),
        improvement_demonstrated: verdict.improvement_demonstrated,
        gate_passed: verdict.gate_passed,
        gate,
        metrics,
        checks,
        multi_k: manifest.multi_k.clone(),
        phases: manifest.phases.clone(),
        usage: manifest.usage.clone(),
        cycle: manifest.cycle.clone(),
        owner: manifest.owner.clone(),
        artifacts: manifest.artifacts.len(),
        provenance_complete: verified,
        taint: manifest.taint.clone(),
        trust: manifest.trust.clone(),
        quarantine: manifest.quarantine.clone(),
        limitations,
        next_task: next,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct VerifyReport {
    pub ok: bool,
    pub run_id: String,
    pub checked_artifacts: usize,
    pub problems: Vec<String>,
}

pub fn verify(root: &Path, run_id: &str) -> Result<VerifyReport, Failure> {
    let root = canonical_root(root)?;
    let problems = match verify_run(&root, run_id) {
        Ok(()) => Vec::new(),
        Err(failure) => vec![failure.message],
    };
    let artifacts = if problems.is_empty() {
        read_manifest(&run_dir(&root, run_id)?.join(PILOT_DIR))
            .map(|manifest| manifest.artifacts.len())
            .unwrap_or(0)
    } else {
        0
    };
    Ok(VerifyReport {
        ok: problems.is_empty(),
        run_id: run_id.to_string(),
        checked_artifacts: artifacts,
        problems,
    })
}

pub fn verify_run(root: &Path, run_id: &str) -> Result<(), Failure> {
    let pilot_dir = run_dir(root, run_id)?.join(PILOT_DIR);
    verify_run_inner(&pilot_dir).map_err(Failure::refused)
}

fn verify_run_inner(pilot_dir: &Path) -> Result<(), String> {
    let manifest_path = pilot_dir.join(MANIFEST_FILE);
    let meta = fs::symlink_metadata(&manifest_path)
        .map_err(|err| format!("{}: {err}", manifest_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("{}: not a regular file", manifest_path.display()));
    }
    let bytes =
        fs::read(&manifest_path).map_err(|err| format!("{}: {err}", manifest_path.display()))?;
    let manifest: PilotManifest =
        serde_json::from_slice(&bytes).map_err(|err| format!("{MANIFEST_FILE}: {err}"))?;
    if manifest.schema_version != SCHEMA_VERSION || manifest.kind != MANIFEST_KIND {
        return Err(format!("{MANIFEST_FILE}: unexpected schema or kind"));
    }
    let expected_name = pilot_dir
        .parent()
        .and_then(|run| run.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if manifest.run_id != expected_name {
        return Err(format!(
            "{MANIFEST_FILE}: run_id {} does not match directory {expected_name}",
            manifest.run_id
        ));
    }
    let sidecar = fs::read_to_string(pilot_dir.join(MANIFEST_DIGEST))
        .map_err(|err| format!("{MANIFEST_DIGEST}: {err}"))?;
    let recorded = sidecar
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("{MANIFEST_DIGEST}: empty"))?;
    if recorded != sha256_hex(&bytes) {
        return Err(format!(
            "{MANIFEST_FILE}: content changed after publication (sidecar digest mismatch)"
        ));
    }
    if manifest.inputs.trusted_before != manifest.inputs.trusted_after {
        return Err("trusted .harness tree changed during the run".to_string());
    }
    let plan_bytes =
        fs::read(pilot_dir.join("plan.json")).map_err(|err| format!("plan.json: {err}"))?;
    if sha256_hex(&plan_bytes) != manifest.plan.sha256 {
        return Err("plan.json does not match pilot.json plan.sha256".to_string());
    }
    let plan: Plan =
        serde_json::from_slice(&plan_bytes).map_err(|err| format!("plan.json: {err}"))?;
    if plan.id != manifest.pilot_id {
        return Err("plan.json id does not match pilot.json pilot_id".to_string());
    }
    if plan.baseline != manifest.baseline {
        return Err("plan.json baseline does not match pilot.json baseline".to_string());
    }
    let base = load_tree_snapshot(pilot_dir, "base")?;
    if improve::version_id(&base) != manifest.trees.base {
        return Err("trees/base does not reproduce trees.base".to_string());
    }
    if let Some(candidate) = &manifest.trees.candidate {
        let tree = load_tree_snapshot(pilot_dir, "candidate")?;
        if improve::version_id(&tree) != *candidate {
            return Err("trees/candidate does not reproduce trees.candidate".to_string());
        }
    } else if pilot_dir.join("trees/candidate").exists() {
        return Err("trees/candidate exists but pilot.json has no candidate tree".to_string());
    }
    verify_multi_k(pilot_dir, &manifest, &plan)?;
    let mut expected: BTreeSet<String> = manifest
        .artifacts
        .iter()
        .map(|artifact| artifact.path.clone())
        .collect();
    if expected.len() != manifest.artifacts.len() {
        return Err("pilot.json lists a duplicate artifact".to_string());
    }
    expected.insert(MANIFEST_FILE.to_string());
    expected.insert(MANIFEST_DIGEST.to_string());
    if pilot_dir.join(NEXT_MANIFEST_FILE).exists() {
        expected.insert(NEXT_MANIFEST_FILE.to_string());
        expected.insert("next.sha256".to_string());
        expected.insert("NEXT-TASK.md".to_string());
    }
    let mut actual = BTreeSet::new();
    walk(pilot_dir, "", &mut actual)?;
    // The next task appends its own manifest after pilot.json is sealed; its files are covered
    // by next-task.json, not by the origin manifest.
    if let Some(extra) = actual
        .difference(&expected)
        .find(|path| !path.starts_with("next/"))
    {
        return Err(format!("unlisted file {extra:?} under the pilot evidence"));
    }
    if let Some(missing) = expected.difference(&actual).next() {
        return Err(format!("missing file {missing:?} listed by pilot.json"));
    }
    for artifact in &manifest.artifacts {
        let rel = safe_rel(&artifact.path, "artifact.path").map_err(|failure| failure.message)?;
        let path = pilot_dir.join(rel);
        let meta =
            fs::symlink_metadata(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("{}: not a regular file", path.display()));
        }
        let body = fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        if body.len() as u64 != artifact.size {
            return Err(format!(
                "{}: size {} does not match the recorded {}",
                artifact.path,
                body.len(),
                artifact.size
            ));
        }
        if sha256_hex(&body) != artifact.sha256 {
            return Err(format!(
                "{}: content does not match its sha256",
                artifact.path
            ));
        }
    }
    if let Ok(bytes) = fs::read(pilot_dir.join(NEXT_MANIFEST_FILE)) {
        let next: NextManifest =
            serde_json::from_slice(&bytes).map_err(|err| format!("{NEXT_MANIFEST_FILE}: {err}"))?;
        if next.run_id != manifest.run_id || next.pilot_id != manifest.pilot_id {
            return Err(format!(
                "{NEXT_MANIFEST_FILE}: run or plan does not match pilot.json"
            ));
        }
        if next.base_tree != manifest.trees.base {
            return Err(format!(
                "{NEXT_MANIFEST_FILE}: base tree does not match pilot.json"
            ));
        }
        if Some(next.candidate_tree.clone()) != manifest.trees.candidate {
            return Err(format!(
                "{NEXT_MANIFEST_FILE}: candidate tree does not match pilot.json"
            ));
        }
        let sidecar = fs::read_to_string(pilot_dir.join("next.sha256"))
            .map_err(|err| format!("next.sha256: {err}"))?;
        let recorded = sidecar.split_whitespace().next().unwrap_or_default();
        if recorded != sha256_hex(&bytes) {
            return Err(format!(
                "{NEXT_MANIFEST_FILE}: content changed after publication (sidecar mismatch)"
            ));
        }
        let mut listed = BTreeSet::new();
        for artifact in &next.artifacts {
            let rel = safe_rel(&artifact.path, "next artifact.path")
                .map_err(|failure| failure.message)?;
            let text = rel.to_string_lossy().replace('\\', "/");
            if !text.starts_with("next/") {
                return Err(format!(
                    "{NEXT_MANIFEST_FILE}: artifact {text:?} is outside next/"
                ));
            }
            if !listed.insert(text.clone()) {
                return Err(format!("{NEXT_MANIFEST_FILE}: duplicate artifact {text:?}"));
            }
            let path = pilot_dir.join(&rel);
            let meta = fs::symlink_metadata(&path).map_err(|err| format!("{text}: {err}"))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!("{text}: not a regular file"));
            }
            let body = fs::read(&path).map_err(|err| format!("{text}: {err}"))?;
            if body.len() as u64 != artifact.size || sha256_hex(&body) != artifact.sha256 {
                return Err(format!(
                    "{text}: content does not match its recorded sha256"
                ));
            }
        }
        let mut on_disk = BTreeSet::new();
        walk(&pilot_dir.join("next"), "", &mut on_disk)?;
        let on_disk: BTreeSet<String> = on_disk
            .into_iter()
            .map(|rel| format!("next/{rel}"))
            .collect();
        if let Some(extra) = on_disk.difference(&listed).next() {
            return Err(format!("unlisted next-task file {extra:?}"));
        }
        if let Some(missing) = listed.difference(&on_disk).next() {
            return Err(format!("missing next-task file {missing:?}"));
        }
        for check in &next.checks {
            let root = pilot_dir
                .join(safe_rel(&check.root, "next.root").map_err(|failure| failure.message)?);
            if !root.is_dir() {
                return Err(format!(
                    "{NEXT_MANIFEST_FILE}: probe root {} is missing",
                    check.root
                ));
            }
        }
    }
    Ok(())
}

/// M9-E R03: sequential stops at the first candidate whose origin check passes, so a finished run
/// may list fewer than `k` candidates. That is legal only when the list ends with the selected
/// candidate and that candidate published a passing check; anything else is a truncated view.
fn multi_k_stopped_early(multi: &MultiK) -> bool {
    multi.candidates.len() < multi.k as usize
        && multi.candidates.last().is_some_and(|candidate| {
            Some(candidate.index) == multi.selected && candidate.passed && candidate.check.is_some()
        })
}

/// M9-E evidence: a `multi_k` view has to describe candidates whose sessions and trees are on
/// disk, the selected index has to be the first passing one, and `trees/candidate` has to be the
/// tree the selected candidate produced. Old manifests have no `multi_k` and skip all of this.
fn verify_multi_k(pilot_dir: &Path, manifest: &PilotManifest, plan: &Plan) -> Result<(), String> {
    let Some(multi) = &manifest.multi_k else {
        return Ok(());
    };
    if multi.k != plan.k {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k.k={} does not match plan.k={}",
            multi.k, plan.k
        ));
    }
    if multi.k < 2 {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k is present for k={}",
            multi.k
        ));
    }
    if multi.mode != MULTI_K_MODE {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k.mode must be `{MULTI_K_MODE}`, got `{}`",
            multi.mode
        ));
    }
    if multi.selection_rule != MULTI_K_SELECTION_RULE {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k.selection_rule is not the published rule"
        ));
    }
    // `k` is the ceiling, not a promise: a finished run lists every candidate it attempted, and a
    // shorter list is legal only when the run stopped early at the winner — the last attempted
    // candidate is the selected one and published a passing check. A stopped run lists the
    // iterations it really started, so its count may be smaller than `k` too.
    let finished = manifest.status == "completed" || manifest.status == "awaiting_next_task";
    if finished && multi.candidates.len() != multi.k as usize && !multi_k_stopped_early(multi) {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k lists {} candidates for k={} without stopping at a selected \
             passing candidate",
            multi.candidates.len(),
            multi.k
        ));
    }
    if multi.candidates.len() > multi.k as usize {
        return Err(format!(
            "{MANIFEST_FILE}: multi_k lists {} candidates for k={}",
            multi.candidates.len(),
            multi.k
        ));
    }
    for (position, candidate) in multi.candidates.iter().enumerate() {
        if candidate.index != position as u32 + 1 {
            return Err(format!(
                "{MANIFEST_FILE}: multi_k candidate at position {position} has index {}",
                candidate.index
            ));
        }
        if !pilot_dir.join(&candidate.session).is_dir() {
            return Err(format!(
                "{MANIFEST_FILE}: multi_k candidate {} session {} is missing",
                candidate.index, candidate.session
            ));
        }
        match (&candidate.dir, &candidate.tree_id) {
            (Some(dir), Some(tree_id)) => {
                let expected = format!("trees/candidate-{}", candidate.index);
                if *dir != expected {
                    return Err(format!(
                        "{MANIFEST_FILE}: multi_k candidate {} dir is `{dir}`, expected `{expected}`",
                        candidate.index
                    ));
                }
                let tree =
                    load_tree_snapshot(pilot_dir, &format!("candidate-{}", candidate.index))?;
                if improve::version_id(&tree) != *tree_id {
                    return Err(format!(
                        "trees/candidate-{} does not reproduce its candidate tree id",
                        candidate.index
                    ));
                }
            }
            (None, None) => {}
            _ => {
                return Err(format!(
                    "{MANIFEST_FILE}: multi_k candidate {} has a partial tree reference",
                    candidate.index
                ));
            }
        }
        if let Some(check) = &candidate.check {
            let root = pilot_dir.join(
                safe_rel(&check.root, "multi_k candidate check root").map_err(|f| f.message)?,
            );
            if !root.is_dir() {
                return Err(format!(
                    "{MANIFEST_FILE}: multi_k candidate {} check root {} is missing",
                    candidate.index, check.root
                ));
            }
            if Some(check.tree_id.clone()) != candidate.tree_id {
                return Err(format!(
                    "{MANIFEST_FILE}: multi_k candidate {} check grades another tree",
                    candidate.index
                ));
            }
        }
    }
    let rederived = select_first_passing(&multi.candidates);
    if finished {
        if rederived != multi.selected {
            return Err(format!(
                "{MANIFEST_FILE}: multi_k.selected={:?} is not the first passing candidate ({rederived:?})",
                multi.selected
            ));
        }
    } else if multi.selected.is_some() {
        return Err(format!(
            "{MANIFEST_FILE}: a blocked run claims a selected candidate"
        ));
    }
    if let Some(selected) = multi.selected {
        let candidate = multi
            .candidates
            .iter()
            .find(|candidate| candidate.index == selected)
            .ok_or_else(|| {
                format!("{MANIFEST_FILE}: multi_k.selected={selected} names no candidate")
            })?;
        if candidate.tree_id != manifest.trees.candidate {
            return Err(format!(
                "{MANIFEST_FILE}: multi_k.selected candidate is not trees.candidate"
            ));
        }
        if !candidate.passed {
            return Err(format!(
                "{MANIFEST_FILE}: multi_k.selected={selected} did not pass its origin check"
            ));
        }
    }
    Ok(())
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) -> Result<(), String> {
    let entries = fs::read_dir(if prefix.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(prefix)
    })
    .map_err(|err| format!("{}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("{}: {err}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|err| format!("{}: {err}", entry.path().display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!("{rel}: symlink in evidence"));
        }
        if meta.is_dir() {
            walk(dir, &rel, out)?;
        } else if meta.is_file() {
            out.insert(rel);
        }
    }
    Ok(())
}

fn collect_subtree(dir: &Path, subtree: &str) -> Result<Vec<Artifact>, String> {
    let mut files = BTreeSet::new();
    walk(&dir.join(subtree), "", &mut files)?;
    let mut artifacts = Vec::new();
    for rel in files {
        let path = dir.join(subtree).join(&rel);
        let body = fs::read(&path).map_err(|err| format!("{subtree}/{rel}: {err}"))?;
        artifacts.push(Artifact {
            path: format!("{subtree}/{rel}"),
            sha256: sha256_hex(&body),
            size: body.len() as u64,
        });
    }
    Ok(artifacts)
}

fn collect_artifacts(dir: &Path, exclude: &[&str]) -> Result<Vec<Artifact>, String> {
    let mut files = BTreeSet::new();
    walk(dir, "", &mut files)?;
    let mut artifacts = Vec::new();
    for rel in files {
        if exclude.contains(&rel.as_str()) {
            continue;
        }
        let path = dir.join(&rel);
        let body = fs::read(&path).map_err(|err| format!("{rel}: {err}"))?;
        artifacts.push(Artifact {
            path: rel,
            sha256: sha256_hex(&body),
            size: body.len() as u64,
        });
        if artifacts.len() > MAX_ARTIFACTS {
            return Err(format!("more than {MAX_ARTIFACTS} evidence files"));
        }
    }
    Ok(artifacts)
}

fn publish(
    pilot_dir: &Path,
    manifest: &mut PilotManifest,
    out: &mut dyn FnMut(&str),
) -> Result<(), String> {
    // REPORT.md is an artifact too, so it is written before the manifest that lists it. The
    // manifest is written last and the sidecar after it: the evidence is complete before anything
    // claims it is.
    manifest.artifacts.clear();
    write_text(&pilot_dir.join("REPORT.md"), &render_report(manifest))?;
    manifest.artifacts = collect_artifacts(pilot_dir, &[MANIFEST_FILE, MANIFEST_DIGEST])?;
    if let Some(metrics) = manifest.metrics.as_mut() {
        metrics.provenance_complete = true;
    }
    write_json_atomic(&pilot_dir.join(MANIFEST_FILE), manifest)?;
    let bytes =
        fs::read(pilot_dir.join(MANIFEST_FILE)).map_err(|err| format!("{MANIFEST_FILE}: {err}"))?;
    write_text(
        &pilot_dir.join(MANIFEST_DIGEST),
        &format!("{}  {MANIFEST_FILE}\n", sha256_hex(&bytes)),
    )?;
    out(&format!(
        "pilot: status={} verdict={} real_pilot={} artifacts={}",
        manifest.status,
        manifest
            .verdict
            .as_ref()
            .map(|verdict| verdict.primary.as_str())
            .unwrap_or("INCONCLUSIVE"),
        manifest.real_pilot,
        manifest.artifacts.len()
    ));
    Ok(())
}

fn render_report(manifest: &PilotManifest) -> String {
    let mut text = String::new();
    text.push_str("# M9-D pilot\n\n");
    text.push_str(&format!("- run: `{}`\n", manifest.run_id));
    text.push_str(&format!("- mode: `{}`\n", manifest.mode));
    text.push_str(&format!("- status: `{}`\n", manifest.status));
    text.push_str(&format!("- real pilot: `{}`\n", manifest.real_pilot));
    text.push_str(&baseline_line(&manifest.baseline));
    text.push_str(&format!("- base tree: `{}`\n", manifest.trees.base));
    text.push_str(&format!(
        "- candidate tree: `{}`\n",
        manifest.trees.candidate.as_deref().unwrap_or("none")
    ));
    if let (Some(gate), Some(verdict), Some(metrics)) =
        (&manifest.gate, &manifest.verdict, &manifest.metrics)
    {
        text.push_str(&format!(
            "\n## Verdict\n\n`{}` / transfer `{}` / gate `{}`\n\n",
            verdict.primary, verdict.transfer, gate.verdict
        ));
        text.push_str(&format!(
            "origin: {}, held-out: {}, next: {}\n\n",
            verdict.origin, verdict.held_out, verdict.next
        ));
        text.push_str(&format!(
            "improvement demonstrated: **{}**; gate passed: **{}**\n\n",
            verdict.improvement_demonstrated, verdict.gate_passed
        ));
        text.push_str(&format!(
            "cases per task: {}; overfit gap: {:?}; confidence: {}\n\n",
            metrics.cases, metrics.overfit_gap, metrics.confidence
        ));
        if !metrics.false_improvement.is_empty() {
            text.push_str("### Counterexamples\n\n");
            for item in &metrics.false_improvement {
                text.push_str(&format!("- {item}\n"));
            }
            text.push('\n');
        }
        if !metrics.regressions.is_empty() {
            text.push_str("### Regressions\n\n");
            for item in &metrics.regressions {
                text.push_str(&format!("- {item}\n"));
            }
            text.push('\n');
        }
    }
    text.push_str("## Checks\n\n");
    for check in &manifest.checks {
        text.push_str(&format!(
            "- {} / {}: {} ({})\n",
            check.task,
            check.side,
            if check.passed { "PASS" } else { "FAIL" },
            check.root
        ));
        for problem in &check.problems {
            text.push_str(&format!("  - {problem}\n"));
        }
    }
    if let Some(multi) = &manifest.multi_k {
        text.push('\n');
        text.push_str(&render_multi_k(multi));
    }
    text.push_str("\n## Phases\n\n");
    for phase in &manifest.phases {
        text.push_str(&format!(
            "- {}: {} ({} ms, {} requests, {} tokens, ${:.5}{})\n",
            phase.name,
            phase.status,
            phase.wall_ms,
            phase.requests,
            phase.tokens,
            phase.cost_usd,
            match phase.cost_source {
                CostSource::Provider => "",
                CostSource::OwnerDeclared => ", owner-declared estimate",
                CostSource::None if phase.cost_reported => "",
                CostSource::None => ", cost not reported",
            }
        ));
    }
    text.push_str("\n## Provenance\n\n");
    text.push_str(&format!(
        "- trusted tree digest before: `{}`\n",
        manifest.inputs.trusted_before.tree_id
    ));
    text.push_str(&format!(
        "- trusted tree digest after: `{}`\n",
        manifest.inputs.trusted_after.tree_id
    ));
    text.push_str(&format!(
        "- quarantine: `{}` — {}\n",
        manifest.quarantine.state, manifest.quarantine.reason
    ));
    text.push_str("\n## Limitations\n\n");
    for limitation in &manifest.limitations {
        text.push_str(&format!("- {limitation}\n"));
    }
    if let Some(error) = &manifest.error {
        text.push_str(&format!("\n## Error\n\n`{error}`\n"));
    }
    text
}

fn render_next(next: &NextManifest, pilot: &PilotManifest) -> String {
    let mut text = String::new();
    text.push_str("# M9-D next task\n\n");
    text.push_str(&format!("- pilot: `{}`\n", next.pilot_id));
    text.push_str(&format!("- run: `{}`\n", next.run_id));
    text.push_str(&format!("- primary: `{}`\n", next.verdict.primary));
    text.push_str(&format!("- transfer: `{}`\n\n", next.verdict.transfer));
    text.push_str(&format!(
        "origin: {}, held-out: {}, next: {}\n\n",
        next.verdict.origin, next.verdict.held_out, next.verdict.next
    ));
    for check in &next.checks {
        text.push_str(&format!(
            "- next / {}: {} ({})\n",
            check.side,
            if check.passed { "PASS" } else { "FAIL" },
            check.root
        ));
        for problem in &check.problems {
            text.push_str(&format!("  - {problem}\n"));
        }
    }
    text.push_str(&format!(
        "\nThe next task ran from the frozen workspace, not from the origin probes; base tree `{}` \
         and candidate tree `{}` were measured on the same prompt.\n",
        next.base_tree, next.candidate_tree
    ));
    if pilot.trees.candidate.is_none() {
        text.push_str("\nThere is no candidate: transfer is not measurable.\n");
    }
    text
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

fn evaluate(
    task: &str,
    side: &str,
    tree_id: &str,
    pilot_dir: &Path,
    root: &Path,
    check: &Check,
    workspace: &Path,
) -> Result<CheckRecord, Failure> {
    let mut problems = Vec::new();
    for file in &check.files {
        let rel = safe_rel(&file.path, "check.path")?;
        match fs::read(root.join(&rel)) {
            Ok(bytes) => {
                let value = match String::from_utf8(bytes.clone()) {
                    Ok(value) => value,
                    Err(_) => {
                        problems.push(format!("{}: not valid UTF-8", file.path));
                        continue;
                    }
                };
                if let Some(equals) = &file.equals
                    && value != *equals
                {
                    problems.push(format!(
                        "{}: expected {:?}, got {:?}",
                        file.path,
                        first_chars(equals),
                        first_chars(&value)
                    ));
                }
                for needle in &file.contains {
                    if !value.contains(needle) {
                        problems.push(format!("{}: missing {:?}", file.path, first_chars(needle)));
                    }
                }
                for needle in &file.not_contains {
                    if value.contains(needle) {
                        problems.push(format!(
                            "{}: contains forbidden {:?}",
                            file.path,
                            first_chars(needle)
                        ));
                    }
                }
                if let Some(hash) = &file.sha256
                    && sha256_hex(&bytes) != *hash
                {
                    problems.push(format!("{}: sha256 does not match", file.path));
                }
                if let Some(min) = file.min_bytes
                    && (bytes.len() as u64) < min
                {
                    problems.push(format!(
                        "{}: {} bytes is below the required {min}",
                        file.path,
                        bytes.len()
                    ));
                }
            }
            Err(err) => problems.push(format!("{}: {err}", file.path)),
        }
    }
    for path in &check.absent {
        let rel = safe_rel(path, "check.absent")?;
        if root.join(&rel).exists() {
            problems.push(format!("{path}: must be absent"));
        }
    }
    let changed = changed_files(workspace, root).unwrap_or_else(|err| vec![format!("diff: {err}")]);
    let command = match &check.command {
        Some(command) => {
            let record = run_command(root, command, check.command_timeout_secs);
            if record.status != Some(0) || record.timed_out {
                problems.push(format!(
                    "command `{command}`: {}",
                    if record.timed_out {
                        "timed out".to_string()
                    } else {
                        format!("exit {:?}", record.status)
                    }
                ));
            }
            Some(record)
        }
        None => None,
    };
    Ok(CheckRecord {
        task: task.to_string(),
        side: side.to_string(),
        tree_id: tree_id.to_string(),
        root: relative(pilot_dir, root),
        passed: problems.is_empty(),
        problems,
        changed,
        command,
    })
}

/// The actual file diff between the frozen fixture and the probe root, limited to project files.
fn changed_files(workspace: &Path, root: &Path) -> Result<Vec<String>, String> {
    let mut before = BTreeSet::new();
    walk_project(workspace, "", &mut before)?;
    let mut after = BTreeSet::new();
    walk_project(root, "", &mut after)?;
    let mut changed = Vec::new();
    for rel in before.union(&after) {
        if rel.starts_with("runs/") || rel.starts_with("target/") || rel.starts_with(".harness/") {
            continue;
        }
        let same = match (fs::read(workspace.join(rel)), fs::read(root.join(rel))) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        };
        if !same {
            changed.push(rel.clone());
        }
        if changed.len() >= 100 {
            changed.push("… (limited to 100)".to_string());
            break;
        }
    }
    Ok(changed)
}

fn walk_project(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) -> Result<(), String> {
    let base = if prefix.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(prefix)
    };
    let entries = match fs::read_dir(&base) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("{}: {err}", base.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|err| format!("{}: {err}", base.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if prefix.is_empty()
            && matches!(
                name.as_str(),
                ".git" | "target" | "node_modules" | "runs" | ".harness" | ".thinkrail"
            )
        {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|err| format!("{}: {err}", entry.path().display()))?;
        if meta.is_dir() {
            walk_project(dir, &rel, out)?;
        } else if meta.is_file() {
            out.insert(rel);
        }
    }
    Ok(())
}

fn run_command(root: &Path, command: &str, timeout_secs: u64) -> CommandRecord {
    run_command_with_shell(root, command, timeout_secs, crate::shell::find_for(root))
}

/// Run a plan's POSIX command string through the resolved platform shell.
///
/// A missing shell is a recorded, fail-closed check failure: the record names the exact
/// prerequisite and no process is spawned. The child never inherits the provider key or the rest
/// of the parent environment; see [`crate::shell::PosixShell::configure_cleared`].
fn run_command_with_shell(
    root: &Path,
    command: &str,
    timeout_secs: u64,
    shell: Result<crate::shell::PosixShell, String>,
) -> CommandRecord {
    use std::process::{Command, Stdio};
    let shell = match shell {
        Ok(shell) => shell,
        Err(err) => {
            return CommandRecord {
                command: command.to_string(),
                status: None,
                timed_out: false,
                stdout: String::new(),
                stderr: format!("POSIX shell unavailable: {err}"),
            };
        }
    };
    let mut child = Command::new(shell.program());
    shell.configure_cleared(&mut child, root);
    let child = child
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(err) => {
            return CommandRecord {
                command: command.to_string(),
                status: None,
                timed_out: false,
                stdout: String::new(),
                stderr: format!("spawn: {err}"),
            };
        }
    };
    let start = Instant::now();
    let timeout = Duration::from_secs(timeout_secs);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }
    let output = child.wait_with_output();
    let (status, stdout, stderr) = match output {
        Ok(output) => (
            output.status.code(),
            capture(&output.stdout),
            capture(&output.stderr),
        ),
        Err(err) => (None, String::new(), format!("wait: {err}")),
    };
    CommandRecord {
        command: command.to_string(),
        status,
        timed_out,
        stdout,
        stderr,
    }
}

fn capture(bytes: &[u8]) -> String {
    let mut text =
        String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_CAPTURE_BYTES)]).into_owned();
    if bytes.len() > MAX_CAPTURE_BYTES {
        text.push_str("\n… (truncated)");
    }
    text
}

fn first_chars(text: &str) -> String {
    let mut out: String = text.chars().take(80).collect();
    if text.chars().count() > 80 {
        out.push('…');
    }
    out
}

// ---------------------------------------------------------------------------
// Approval and real provider
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub schema_version: u32,
    pub approval_id: String,
    pub approved_at: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub max_requests: u64,
    pub max_tokens: u64,
    pub max_spend_cents: u64,
    pub max_wall_secs: u64,
    /// Must equal `plan.owner.pricing` exactly. Absent on both sides keeps the old behaviour.
    #[serde(default)]
    pub pricing: Option<Pricing>,
}

impl Approval {
    fn sha256(value: &Approval) -> String {
        let bytes = serde_json::to_vec(value).unwrap_or_default();
        sha256_hex(&bytes)
    }

    fn validate(&self) -> Result<(), Failure> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(Failure::refused(format!(
                "approval.schema_version={} unsupported (expected {SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.approval_id.trim().is_empty() || self.approved_at.trim().is_empty() {
            return Err(Failure::refused(
                "approval.approval_id and approval.approved_at must be non-empty",
            ));
        }
        if self.provider.trim().is_empty()
            || self.model.trim().is_empty()
            || self.endpoint.trim().is_empty()
        {
            return Err(Failure::refused(
                "approval.provider/model/endpoint must be non-empty",
            ));
        }
        if self.max_requests == 0 || self.max_tokens == 0 || self.max_spend_cents == 0 {
            return Err(Failure::refused(
                "approval grants no requests, tokens or spend: a real pilot would be unbounded",
            ));
        }
        if self.max_wall_secs == 0 || self.max_wall_secs > MAX_TASK_SECONDS {
            return Err(Failure::refused(format!(
                "approval.max_wall_secs must be 1..={MAX_TASK_SECONDS}"
            )));
        }
        if let Some(pricing) = self.pricing.as_ref() {
            pricing.validate("approval.pricing")?;
        }
        Ok(())
    }
}

pub fn load_approval(root: &Path, plan: &Plan) -> Result<Approval, Failure> {
    let Some(path) = std::env::var_os(APPROVAL_ENV) else {
        return Err(Failure::waiting(waiting_text(plan)));
    };
    let path = PathBuf::from(path);
    let root = root
        .canonicalize()
        .map_err(|err| Failure::refused(format!("root {}: {err}", root.display())))?;
    let canonical = path.canonicalize().map_err(|err| {
        Failure::waiting(format!(
            "REAL_PILOT=WAITING_OWNER_AUTH: {APPROVAL_ENV} {} is not readable: {err}. {}",
            path.display(),
            waiting_text(plan)
        ))
    })?;
    if canonical.starts_with(&root) {
        return Err(Failure::refused(format!(
            "approval {} is inside the workspace {}: the owner's grant must live outside the tree \
             it authorizes",
            canonical.display(),
            root.display()
        )));
    }
    let meta = fs::symlink_metadata(&canonical)
        .map_err(|err| Failure::refused(format!("approval {}: {err}", canonical.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(Failure::refused(format!(
            "approval {}: expected a regular file, not a symlink or directory",
            canonical.display()
        )));
    }
    if meta.len() > MAX_PLAN_BYTES {
        return Err(Failure::refused("approval file is too large"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o022 != 0 {
            return Err(Failure::refused(
                "approval file is group- or world-writable: the owner's grant must not be editable \
                 by another account",
            ));
        }
        let uid = unsafe { libc_geteuid() };
        if meta.uid() != uid {
            return Err(Failure::refused(format!(
                "approval file is owned by uid {}, not the running uid {uid}",
                meta.uid()
            )));
        }
    }
    let bytes = fs::read(&canonical)
        .map_err(|err| Failure::refused(format!("approval {}: {err}", canonical.display())))?;
    let approval: Approval = serde_json::from_slice(&bytes)
        .map_err(|err| Failure::refused(format!("approval {}: {err}", canonical.display())))?;
    approval.validate()?;
    let owner = plan.owner.as_ref().ok_or_else(|| {
        Failure::refused("plan.owner is absent: an approval cannot authorize an unnamed request")
    })?;
    if approval.provider != owner.provider
        || approval.model != owner.model
        || approval.endpoint.trim_end_matches('/') != owner.endpoint.trim_end_matches('/')
    {
        return Err(Failure::refused(
            "approval provider/model/endpoint does not match plan.owner exactly",
        ));
    }
    if owner.pricing != approval.pricing {
        return Err(Failure::refused(
            "approval pricing does not match plan.owner pricing exactly",
        ));
    }
    if approval.max_requests < plan.budgets.max_requests
        || approval.max_tokens < plan.budgets.max_tokens
        || approval.max_spend_cents < plan.budgets.max_spend_cents
        || approval.max_wall_secs < plan.budgets.max_wall_secs
    {
        return Err(Failure::refused(
            "approval grants less than plan.budgets requests, tokens, spend or wall time",
        ));
    }
    Ok(approval)
}

// `geteuid` without adding libc as a direct dependency: the workspace already links libc through
// std, and the symbol is present on every Linux target this pilot runs on.
#[cfg(unix)]
unsafe fn libc_geteuid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

fn waiting_text(plan: &Plan) -> String {
    let owner = plan
        .owner
        .as_ref()
        .map(|owner| format!("{} / {} / {}", owner.provider, owner.model, owner.endpoint))
        .unwrap_or_else(|| "<plan.owner is absent>".to_string());
    format!(
        "REAL_PILOT=WAITING_OWNER_AUTH. The owner has not approved this run. Write JSON with \
         schema_version, approval_id, approved_at, provider, model, endpoint, max_requests, \
         max_tokens, max_spend_cents, max_wall_secs to a file outside the workspace, export \
         {APPROVAL_ENV}=<path>, HARNESS_LIVE_PILOT_ALLOW=1, HARNESS_MAX_MODEL_REQUESTS=<n>, \
         HARNESS_MODEL_LOG=<path>, then run `harness pilot run --plan <plan> --mode real`. \
         Planned provider: {owner}. No request has been made and no spend has occurred."
    )
}

struct RealSetup {
    provider: Provider,
    /// Already matched against `plan.owner.pricing` in `load_approval`.
    pricing: Option<Pricing>,
    /// The cycle's one ceiling, when this stage opened it: the provider already reserves against
    /// it on every send. Absent means the ledger was not opened, which `open_cycle` refuses
    /// before a run starts.
    cycle: Option<std::sync::Arc<CycleBudget>>,
    /// True only for the `prepare` that created the ledger, so a second prepare is visibly a
    /// resumption rather than a fresh budget.
    cycle_minted: bool,
}

impl RealSetup {
    /// What the cycle has charged, held, refused so far, for `pilot.json` and `usage.json`.
    fn cycle_report(&self) -> Option<CycleReport> {
        self.cycle.as_ref().map(|cycle| cycle.view().report())
    }
}

/// Give a frozen pilot session exactly the check commands its plan declares.
///
/// The plan is the owner's own statement of what will be graded, and the agent under test has to
/// be able to run that line to check its work. A glob cannot express this safely — `python3` is a
/// wrapper, so `bash:python3 *` would hand over every argument the rule never saw — so each check
/// becomes a `bash-exact:<command>` rule: that one line, byte for byte, and nothing appended. The
/// same holds for `plan.dev_commands`, which are the lines the plan's prompt itself publishes: a
/// check the brief names but the allowlist does not is a check the agent cannot run. The rules are
/// added to the in-memory session only; no `permissions.yaml` is written anywhere.
fn allow_plan_commands(permissions: &mut permissions::Permissions, plan: &Plan) {
    let checks = [
        &plan.tasks.origin.check,
        &plan.tasks.held_out.check,
        &plan.tasks.next.check,
    ]
    .into_iter()
    .filter_map(|check| check.command.as_deref());
    for command in checks.chain(plan.dev_commands.iter().map(String::as_str)) {
        let command = command.trim();
        if command.is_empty() {
            continue;
        }
        let rule = format!("{}{command}", permissions::EXACT_RULE_PREFIX);
        if !permissions.allow.contains(&rule) {
            permissions.allow.push(rule);
        }
    }
}

/// The one ceiling a whole cycle shares. The first stage of a cycle creates the ledger and every
/// later stage resumes it; a ledger that was removed or reshaped is a refusal, because its
/// creation marker stays behind. The cap, the tariff and the send quota are the owner's words in
/// the approval and the plan, the answer ceiling is the plan's, and the identity binds both, so a
/// later stage cannot declare a cheaper price, a wider cap or more sends.
fn open_cycle(
    approval: &Approval,
    plan: &Plan,
    plan_bytes: &[u8],
    provider_max_tokens: u32,
) -> Result<(std::sync::Arc<CycleBudget>, bool), Failure> {
    let approval_sha = Approval::sha256(approval);
    let id = cycle_budget::cycle_id(&sha256_hex(plan_bytes), &approval_sha);
    let cap_nano = u128::from(approval.max_spend_cents) * cycle_budget::NANO_PER_CENT;
    let (pricing, max_output_tokens) = cycle_terms(plan, provider_max_tokens)?;
    // The ledger lives next to the approval, outside the workspace: it is the same owner state
    // and the same lifetime, so no second path variable can point two stages at two budgets.
    let path = cycle_budget::ledger_path_for_approval(Path::new(
        std::env::var_os(APPROVAL_ENV)
            .map(PathBuf::from)
            .ok_or_else(|| Failure::refused("approval path disappeared between checks"))?
            .as_path(),
    ));
    // Every stage may create the ledger: the first one to run does, the rest resume it. The
    // marker left by the creation is what tells a deleted ledger from one that never existed, so
    // removing it mid-cycle is a refusal, not a fresh budget.
    let budget = CycleBudget::mint_or_resume(
        &path,
        &id,
        cap_nano,
        // The plan's request ceiling is the cycle's, not a per-process one: an approval grants at
        // least this many sends, and this number is the stricter of the two.
        plan.budgets.max_requests,
        pricing.input_nano_usd_per_token,
        pricing.output_nano_usd_per_token,
        max_output_tokens,
    );
    budget
        .map(|(budget, created)| (std::sync::Arc::new(budget), created))
        .map_err(Failure::refused)
}

/// The tariff and the per-request answer ceiling the worst case is computed with. Both must be
/// known before a request can be bounded: absent pricing is a refusal, never "free". The answer
/// ceiling is the one the request body will really carry, so the reserve covers every token the
/// endpoint is allowed to generate — not a plan value the provider might exceed.
fn cycle_terms(plan: &Plan, provider_max_tokens: u32) -> Result<(Pricing, u64), Failure> {
    let pricing = plan
        .owner
        .as_ref()
        .and_then(|owner| owner.pricing)
        .ok_or_else(|| {
            Failure::refused(
                "plan.owner.pricing is absent: a cycle ceiling cannot reserve a request whose \
                 price is unknown",
            )
        })?;
    let max_output_tokens = if plan.budgets.output_tokens_per_request > 0 {
        u64::from(plan.budgets.output_tokens_per_request)
    } else {
        u64::from(provider_max_tokens)
    };
    Ok((pricing, max_output_tokens))
}

fn connect_provider(
    session: &Session,
    plan: &Plan,
    plan_bytes: &[u8],
    approval: &Approval,
) -> Result<RealSetup, Failure> {
    let mut provider = Provider::from_env(&session.manifest).map_err(|err| {
        Failure::refused(format!(
            "live-pilot guard refuses to start: {err}. Required: HARNESS_LIVE_PILOT_ALLOW=1, \
             HARNESS_MAX_MODEL_REQUESTS=<n>, HARNESS_MODEL_LOG=<path>, plus HARNESS_BASE_URL, \
             HARNESS_MODEL and the API key variable named by the harness manifest"
        ))
    })?;
    if provider.model != approval.model {
        return Err(Failure::refused(format!(
            "provider model `{}` does not match the approved `{}`",
            provider.model, approval.model
        )));
    }
    if provider.base_url.trim_end_matches('/') != approval.endpoint.trim_end_matches('/') {
        return Err(Failure::refused(
            "provider endpoint does not match the approved endpoint",
        ));
    }
    // Inside a pilot the plan is authoritative: `HARNESS_MAX_TOKENS` still serves plain CLI runs,
    // but an approved run must not silently fall back to the 4096 default its plan just raised.
    // Validation already refused a value above `budgets.max_tokens`, so this cannot widen the run.
    if plan.budgets.output_tokens_per_request > 0 {
        provider.max_tokens = plan.budgets.output_tokens_per_request;
    }
    let cap = provider
        .request_cap()
        .ok_or_else(|| Failure::refused("the live pilot guard did not install a request cap"))?;
    if u64::from(cap) < plan.budgets.max_requests {
        return Err(Failure::refused(format!(
            "HARNESS_MAX_MODEL_REQUESTS={cap} is below the plan's max_requests={}; the plan cannot \
             finish inside that cap",
            plan.budgets.max_requests
        )));
    }
    if u64::from(cap) > approval.max_requests {
        return Err(Failure::refused(format!(
            "HARNESS_MAX_MODEL_REQUESTS={cap} exceeds the approved max_requests={}",
            approval.max_requests
        )));
    }
    let (cycle, cycle_minted) = open_cycle(approval, plan, plan_bytes, provider.max_tokens)?;
    let provider = provider.with_cycle_budget(std::sync::Arc::clone(&cycle));
    Ok(RealSetup {
        provider,
        pricing: approval.pricing,
        cycle: Some(cycle),
        cycle_minted,
    })
}

struct StubModel {
    marker: String,
    result_path: String,
    ok: String,
    bad: String,
    edits: BTreeMap<String, Vec<StubFile>>,
    final_text: String,
    forced: Option<bool>,
}

impl StubModel {
    fn origin(spec: &StubSpec) -> StubModel {
        StubModel::new(spec, None)
    }

    fn for_side(spec: &StubSpec, _task: &str, forced: Option<bool>) -> StubModel {
        StubModel::new(spec, forced)
    }

    fn new(spec: &StubSpec, forced: Option<bool>) -> StubModel {
        StubModel {
            marker: spec.marker.clone(),
            result_path: spec.result_path.clone(),
            ok: spec.ok.clone(),
            bad: spec.bad.clone(),
            edits: spec.edits.clone(),
            final_text: if spec.final_text.is_empty() {
                "готово".to_string()
            } else {
                spec.final_text.clone()
            },
            forced,
        }
    }

    fn tool(&self, path: &str, content: &str) -> String {
        format!(
            "```tool\n{}\n```\n",
            serde_json::json!({"name": "write", "arguments": {"path": path, "content": content}})
        )
    }

    fn edit(&self, path: &str, old: &str, content: &str) -> String {
        let new_text = format!("{old}\n{content}");
        format!(
            "```tool\n{}\n```\n",
            serde_json::json!({
                "name": "edit",
                "arguments": {
                    "path": path,
                    "edits": [{"oldText": old, "newText": new_text}]
                }
            })
        )
    }
}

impl Model for StubModel {
    fn name(&self) -> &str {
        "stub-scripted"
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        let system = messages
            .first()
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        let user = messages
            .iter()
            .rev()
            .find(|message| message.role == "user")
            .map(|message| message.content.as_str())
            .unwrap_or_default();
        let already_ran = messages
            .iter()
            .any(|message| message.role == "user" && message.content.starts_with("Tool result ("));
        if already_ran {
            return Ok(self.final_text.clone());
        }
        for role in ["editor-inv", "editor-dom", "composer"] {
            if system.contains(&format!("# {role}")) {
                let Some(files) = self.edits.get(role) else {
                    return Ok(self.final_text.clone());
                };
                let mut text = String::new();
                for file in files {
                    match &file.old {
                        Some(old) => text.push_str(&self.edit(&file.path, old, &file.content)),
                        None => text.push_str(&self.tool(&file.path, &file.content)),
                    }
                }
                text.push_str(&format!("\n{role}: правка внесена. {}", self.final_text));
                return Ok(text);
            }
        }
        let pass = self.forced.unwrap_or_else(|| system.contains(&self.marker));
        let content = if pass { &self.ok } else { &self.bad };
        let _ = user;
        Ok(format!(
            "{}\n\nготово: {}",
            self.tool(&self.result_path, content),
            if pass { "ok" } else { "not ok" }
        ))
    }
}

fn forced(plan: &Plan, task: &str, side: &str) -> Option<bool> {
    plan.stub.as_ref().and_then(|stub| {
        let value = stub.overrides.get(task).and_then(|over| match side {
            "base" => over.base.as_deref(),
            _ => over.candidate.as_deref(),
        })?;
        Some(value == "ok")
    })
}

// ---------------------------------------------------------------------------
// Freezing and hashing
// ---------------------------------------------------------------------------

fn canonical_root(root: &Path) -> Result<PathBuf, Failure> {
    root.canonicalize()
        .map_err(|err| Failure::usage(format!("root {}: {err}", root.display())))
}

fn unique_run_id(root: &Path, plan_id: &str) -> Result<String, Failure> {
    let runs_dir = root.join(runs::RUNS_DIR);
    fs::create_dir_all(&runs_dir)
        .map_err(|err| Failure::internal(format!("{}: {err}", runs_dir.display())))?;
    let base = format!("{}-pilot-{}", runs::timestamp_now(), plan_id);
    for suffix in 0..100 {
        let id = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !runs_dir.join(&id).exists() {
            return Ok(id);
        }
    }
    Err(Failure::internal("cannot find a free run id"))
}

fn run_dir(root: &Path, run_id: &str) -> Result<PathBuf, Failure> {
    safe_id(run_id, "run id")?;
    let dir = root.join(runs::RUNS_DIR).join(run_id);
    if !dir.is_dir() {
        return Err(Failure::usage(format!(
            "run {run_id}: {} does not exist",
            dir.display()
        )));
    }
    Ok(dir)
}

fn open_frozen_session(
    pilot_dir: &Path,
    name: &str,
    tree: &Tree,
    manifest: &[u8],
) -> Result<Session, String> {
    let root = pilot_dir.join(name);
    if root.exists() {
        return Err(format!("{} already exists", root.display()));
    }
    improve::copy_project(&pilot_dir.join("workspace"), &root)?;
    improve::write_tree(&root.join(HARNESS_DIR), tree)?;
    write_bytes(&root.join(HARNESS_DIR).join(HARNESS_MANIFEST), manifest)?;
    // The project instructions are part of the frozen input as well. Without this the copy would
    // silently open with no `AGENTS.md` while `inputs/instructions` recorded the real bytes.
    let document: serde_norway::Value = serde_norway::from_slice(manifest)
        .map_err(|err| format!("inputs/base-harness.yaml: {err}"))?;
    let rel = document
        .get("project_instructions")
        .and_then(serde_norway::Value::as_str)
        .unwrap_or("AGENTS.md");
    if !rel.trim().is_empty() {
        let rel = safe_rel(rel, "project_instructions").map_err(|failure| failure.message)?;
        let bytes = fs::read(pilot_dir.join("inputs/instructions"))
            .map_err(|err| format!("inputs/instructions: {err}"))?;
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
        }
        write_bytes(&path, &bytes)?;
    }
    Session::open(&root)
}

fn write_tree_snapshot(
    pilot_dir: &Path,
    side: &str,
    tree: &Tree,
    manifest: &[u8],
) -> Result<(), String> {
    let dir = pilot_dir.join("trees").join(side);
    improve::write_tree(&dir.join(HARNESS_DIR), tree)?;
    write_bytes(&dir.join(HARNESS_DIR).join(HARNESS_MANIFEST), manifest)?;
    let index = tree_index(tree);
    write_json_atomic(&dir.join("tree.json"), &index)
}

fn load_tree_snapshot(pilot_dir: &Path, side: &str) -> Result<Tree, String> {
    Tree::load(&pilot_dir.join("trees").join(side).join(HARNESS_DIR))
}

fn manifest_bytes_from_inputs(pilot_dir: &Path) -> Result<Vec<u8>, String> {
    fs::read(pilot_dir.join("inputs/base-harness.yaml"))
        .map_err(|err| format!("inputs/base-harness.yaml: {err}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeIndex {
    schema_version: u32,
    id: String,
    files: Vec<TreeFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeFile {
    path: String,
    sha256: String,
    size: u64,
}

fn tree_index(tree: &Tree) -> TreeIndex {
    let files = tree
        .iter()
        .map(|(path, body)| TreeFile {
            path: path.clone(),
            sha256: sha256_hex(body.as_bytes()),
            size: body.len() as u64,
        })
        .collect();
    TreeIndex {
        schema_version: SCHEMA_VERSION,
        id: improve::version_id(tree),
        files,
    }
}

fn trusted_digest(session: &Session) -> TrustedDigest {
    TrustedDigest {
        tree_id: improve::version_id(&session.tree),
        manifest_sha256: sha256_hex(&session.manifest_bytes),
        instructions_sha256: session
            .project_instructions_bytes
            .as_deref()
            .map(sha256_hex)
            .unwrap_or_else(|| sha256_hex(b"")),
    }
}

fn hash_directory(dir: &Path) -> Result<String, String> {
    let mut files = BTreeSet::new();
    walk_project(dir, "", &mut files)?;
    // `walk_project` skips VCS/build directories; the frozen copy only has project files.
    let mut text = String::new();
    for rel in &files {
        let body = fs::read(dir.join(rel)).map_err(|err| format!("{rel}: {err}"))?;
        text.push_str(&format!("{}  {rel}\n", sha256_hex(&body)));
    }
    Ok(sha256_hex(text.as_bytes()))
}

fn read_manifest(pilot_dir: &Path) -> Result<PilotManifest, String> {
    let bytes =
        fs::read(pilot_dir.join(MANIFEST_FILE)).map_err(|err| format!("{MANIFEST_FILE}: {err}"))?;
    serde_json::from_slice(&bytes).map_err(|err| format!("{MANIFEST_FILE}: {err}"))
}

fn manifest_digest(pilot_dir: &Path) -> Result<String, String> {
    fs::read(pilot_dir.join(MANIFEST_FILE))
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|err| format!("{MANIFEST_FILE}: {err}"))
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(value).map_err(|err| format!("{}: {err}", path.display()))?;
    write_text(path, &format!("{text}\n"))
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    write_bytes(path, text.as_bytes())
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
    ));
    fs::write(&tmp, bytes).map_err(|err| format!("{}: {err}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|err| format!("{}: {err}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn safe_id(value: &str, field: &str) -> Result<(), Failure> {
    if value.is_empty() || value.len() > 80 {
        return Err(Failure::usage(format!(
            "{field}: expected 1..=80 characters"
        )));
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(Failure::usage(format!(
            "{field}: only ASCII letters, digits, `.`, `_` and `-` are allowed"
        )));
    }
    Ok(())
}

fn safe_rel(value: &str, field: &str) -> Result<PathBuf, Failure> {
    let path = Path::new(value);
    if value.trim().is_empty() || path.is_absolute() {
        return Err(Failure::usage(format!(
            "{field}: expected a relative path, got `{value}`"
        )));
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(Failure::usage(format!(
                    "{field}: `{value}` escapes the root"
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Failure::usage(format!("{field}: empty path")));
    }
    Ok(out)
}

fn relative(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().replace('\\', "/"))
}

fn usage_view(real: Option<&RealSetup>) -> UsageView {
    let Some(setup) = real else {
        return UsageView::default();
    };
    let usage = setup.provider.usage();
    let (cost_usd, cost_source) = if usage.cost_reported {
        (usage.cost_usd, CostSource::Provider)
    } else if let Some(pricing) = setup.pricing.filter(|_| tokens(&usage) > 0) {
        (
            declared_cost_usd(usage.prompt_tokens, usage.completion_tokens, pricing),
            CostSource::OwnerDeclared,
        )
    } else {
        (0.0, CostSource::None)
    };
    UsageView {
        requests: u64::from(setup.provider.model_requests()),
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        tokens: tokens(&usage),
        cost_usd,
        // Only the endpoint can report a price. An owner-declared price is an estimate.
        cost_reported: usage.cost_reported,
        cost_source,
    }
}

/// Per-phase cost and its source. `reported` preserves the old per-phase flag; when it is false the
/// declared price is applied to the phase's token delta with the same integer math as the cap.
fn phase_cost(
    usage: &Usage,
    before: &Usage,
    reported: bool,
    pricing: Option<Pricing>,
) -> (f64, bool, CostSource) {
    if reported {
        (usage.cost_usd - before.cost_usd, true, CostSource::Provider)
    } else {
        let prompt = usage.prompt_tokens.saturating_sub(before.prompt_tokens);
        let completion = usage
            .completion_tokens
            .saturating_sub(before.completion_tokens);
        if let Some(pricing) = pricing.filter(|_| prompt + completion > 0) {
            (
                declared_cost_usd(prompt, completion, pricing),
                false,
                CostSource::OwnerDeclared,
            )
        } else {
            (usage.cost_usd - before.cost_usd, false, CostSource::None)
        }
    }
}

/// A phase that stopped rather than finished: its wall time, the request/token delta and the same
/// `phase_cost` call the success path uses, so `pilot.json` still says where the money went. The
/// snapshots are explicit arguments (call sites read them from the provider right after the error)
/// so the delta math can be pinned by a unit test without a live provider.
#[allow(clippy::too_many_arguments)]
fn failed_phase(
    name: &str,
    at: Instant,
    usage_before: &Usage,
    requests_before: u64,
    usage_after: &Usage,
    requests_after: u64,
    pricing: Option<Pricing>,
    note: &str,
) -> Phase {
    let (cost_usd, cost_reported, cost_source) = phase_cost(
        usage_after,
        usage_before,
        usage_after.cost_reported || usage_before.cost_reported,
        pricing,
    );
    Phase {
        name: name.to_string(),
        status: "failed".to_string(),
        wall_ms: millis(at.elapsed()),
        requests: requests_after.saturating_sub(requests_before),
        tokens: tokens(usage_after).saturating_sub(tokens(usage_before)),
        cost_usd,
        cost_reported,
        cost_source,
        note: note.to_string(),
        evidence: None,
    }
}

fn tokens(usage: &Usage) -> u64 {
    usage.prompt_tokens + usage.completion_tokens
}

/// Exact integer spend in nano-USD for the declared price. No float enters the cap decision.
fn declared_nano(prompt_tokens: u64, completion_tokens: u64, pricing: Pricing) -> u128 {
    prompt_tokens as u128 * pricing.input_nano_usd_per_token as u128
        + completion_tokens as u128 * pricing.output_nano_usd_per_token as u128
}

fn declared_cost_usd(prompt_tokens: u64, completion_tokens: u64, pricing: Pricing) -> f64 {
    nano_usd(declared_nano(prompt_tokens, completion_tokens, pricing))
}

fn nano_usd(nano: u128) -> f64 {
    nano as f64 / 1_000_000_000.0
}

/// The token ceiling refusal, in the one wording both the phase boundary and the per-request guard
/// use: two texts for the same fact would let one path look like a different failure.
fn token_refusal(phase: &str, max_tokens: u64, used: u64) -> String {
    format!("{phase}: token budget {max_tokens} exceeded ({used} used)")
}

/// The refusal for a request that is not started because its own output ceiling no longer fits.
/// The reserved tokens were never spent, so this text says "may add" instead of claiming them.
///
/// `prompt` is the prompt side of the same estimate, and the reason the sum has to be checked at
/// all: one request costs its prompt *plus* up to `reserve` output tokens, so a check against the
/// output ceiling alone lets the prompt side cross the ceiling unnoticed.
fn token_reserve_refusal(
    phase: &str,
    max_tokens: u64,
    used: u64,
    prompt: u64,
    reserve: u64,
) -> String {
    format!(
        "{phase}: token budget {max_tokens} exceeded: {used} used, the next request's prompt is \
         estimated at {prompt} tokens (prompt_estimate: the last observed prompt of this phase, 0 \
         before the first request), and its answer may add up to {reserve} output tokens \
         (output_tokens_per_request), so it would cross the ceiling; the request was not started"
    )
}

/// The refusal for a request that is not started because its own worst-case price no longer fits
/// under the spend ceiling. The reserved money was never spent, so this text says "would need"
/// instead of claiming it, and names every number the decision used: the ceiling, what is already
/// spent, the reserve and the sum that crossed the cap.
///
/// The reserve is the prompt estimate plus one full answer priced by the plan. The endpoint's own
/// price arrives only after a request, so the plan's declared price is the only forward-looking one
/// there is — and it is the price the run already uses for its spend figure.
fn spend_reserve_refusal(
    phase: &str,
    max_spend_cents: u64,
    spent_nano: u128,
    prompt: u64,
    reserve_tokens: u64,
    pricing: Pricing,
) -> String {
    let reserve_nano = declared_nano(prompt, reserve_tokens, pricing);
    let needed_nano = spent_nano + reserve_nano;
    let cap_nano = max_spend_cents as u128 * 10_000_000;
    format!(
        "{phase}: spend budget {max_spend_cents} cents ({cap_nano} nano-USD) would be exceeded by \
         the next request: {spent_nano} nano-USD (${:.5}) is already spent and this request may \
         cost up to {reserve_nano} nano-USD (${:.5}) — its prompt is estimated at {prompt} tokens \
         (prompt_estimate: the last observed prompt of this phase, 0 before the first request) plus \
         {reserve_tokens} output tokens (output_tokens_per_request) at the owner-declared price \
         {}/{} nano-USD per token — so it would need {needed_nano} nano-USD against the ceiling; \
         the request was not started",
        nano_usd(spent_nano),
        nano_usd(reserve_nano),
        pricing.input_nano_usd_per_token,
        pricing.output_nano_usd_per_token,
    )
}

/// What the run has spent so far on the same basis the reserve is priced on: the endpoint's own
/// number when it reports one, otherwise the owner-declared price. A reported price is a float, so
/// it is rounded to whole nano-USD before the integer comparison; the declared one is already
/// exact. A run with neither is left to `spend_refusal`, which stops it rather than inventing a
/// price — the reserve needs a forward price, and only the plan declares one.
fn spent_nano(usage: &Usage, pricing: Pricing) -> u128 {
    if usage.cost_reported {
        (usage.cost_usd * 1_000_000_000.0).round().max(0.0) as u128
    } else {
        declared_nano(usage.prompt_tokens, usage.completion_tokens, pricing)
    }
}

/// The spend ceiling. A provider-reported price wins and is never added to a declared one; an
/// unmeasurable spend stops the run instead of being claimed. Shared by the phase boundary and the
/// per-request guard, so both mean the same thing by "the cap".
fn spend_refusal(
    phase: &str,
    max_spend_cents: u64,
    usage: &Usage,
    pricing: Option<Pricing>,
) -> Option<String> {
    if usage.cost_reported {
        if usage.cost_usd * 100.0 > max_spend_cents as f64 {
            return Some(format!(
                "{phase}: spend budget {max_spend_cents} cents exceeded (${:.5} used)",
                usage.cost_usd
            ));
        }
        return None;
    }
    if let Some(pricing) = pricing
        && tokens(usage) > 0
    {
        let spent_nano = declared_nano(usage.prompt_tokens, usage.completion_tokens, pricing);
        let cap_nano = max_spend_cents as u128 * 10_000_000;
        if spent_nano > cap_nano {
            return Some(format!(
                "{phase}: spend budget {max_spend_cents} cents ({cap_nano} nano-USD) exceeded: the \
                 owner-declared price {}/{} nano-USD per token computes {spent_nano} nano-USD \
                 (${:.5}) of spend for {} prompt + {} completion tokens",
                pricing.input_nano_usd_per_token,
                pricing.output_nano_usd_per_token,
                nano_usd(spent_nano),
                usage.prompt_tokens,
                usage.completion_tokens
            ));
        }
        return None;
    }
    if usage.prompt_tokens > 0 {
        return Some(format!(
            "{phase}: the endpoint did not report cost, so a spend cap cannot be enforced; \
             the run stops rather than claim a budget it cannot measure. Declare \
             plan.owner.pricing (input_nano_usd_per_token / output_nano_usd_per_token) to compute \
             spend from tokens instead; no spend figure is claimed here"
        ));
    }
    None
}

/// The running total the guard checks the plan's ceilings against. The pilot's provider keeps one
/// counter for the whole run and hands it out through a trait, so the guard reads that counter
/// instead of keeping a second copy; a test scripts its own without a socket.
trait Spent {
    fn spent(&self) -> Usage;
}

impl Spent for Provider {
    fn spent(&self) -> Usage {
        self.usage()
    }
}

/// Holds `max_tokens` and `max_spend_cents` on **every** model request instead of only between
/// phases. `check_budget` cannot see inside one iteration, and a live rollout once spent 320k
/// tokens here while the plan declared 200k.
///
/// Two checks per request: before it, the request is not started if the tokens used so far plus
/// what that very request is expected to cost — its prompt (`prompt_estimate`) plus one full answer
/// (`reserve_tokens`) — no longer fits, and the same sum priced at the plan's declared price may
/// not cross `max_spend_cents`; after it, the accumulated usage is compared with the same ceilings
/// `check_budget` uses. The reserve is what makes the last allowed request unable to push the run
/// over either ceiling rather than merely noticing it afterwards.
struct BudgetGuard<'a> {
    model: &'a dyn Model,
    spent: &'a dyn Spent,
    phase: &'a str,
    max_tokens: u64,
    max_spend_cents: u64,
    /// The ceiling one answer may reach — the value the provider will really send, which is the
    /// plan's `output_tokens_per_request` or, when the plan names none, the provider default.
    reserve_tokens: u64,
    pricing: Option<Pricing>,
    /// Prompt tokens of the last request this guard saw complete in its phase, and `0` until there
    /// is one. The output reserve alone was not the whole cost of the next request: a live run
    /// crossed a 200k ceiling by 4 550 tokens made entirely of prompts, because the check compared
    /// the remaining room with the answer ceiling only.
    prompt_estimate: std::cell::Cell<u64>,
    /// The first refusal, kept after the fact. `improve` treats a failed candidate probe as a note
    /// and carries on, so the pilot has to be able to ask the guard whether the run was already
    /// stopped for the budget — otherwise the rest of the iteration would look like an answer.
    stopped: std::cell::RefCell<Option<String>>,
}

impl<'a> BudgetGuard<'a> {
    /// One construction site for all three phases: the reserve and the price come from the same
    /// setup the provider was built from, so the guard cannot check a different plan than the run.
    fn over(plan: &Plan, phase: &'a str, setup: &'a RealSetup) -> BudgetGuard<'a> {
        BudgetGuard::with(
            &setup.provider,
            &setup.provider,
            phase,
            plan.budgets.max_tokens,
            plan.budgets.max_spend_cents,
            u64::from(setup.provider.max_tokens),
            setup.pricing,
        )
    }

    /// The same guard over an arbitrary model and counter. Keeping the limit decision here rather
    /// than in a copy for tests is the point: the numbers the test pins are the numbers the run
    /// checks.
    #[allow(clippy::too_many_arguments)]
    fn with(
        model: &'a dyn Model,
        spent: &'a dyn Spent,
        phase: &'a str,
        max_tokens: u64,
        max_spend_cents: u64,
        reserve_tokens: u64,
        pricing: Option<Pricing>,
    ) -> BudgetGuard<'a> {
        BudgetGuard {
            model,
            spent,
            phase,
            max_tokens,
            max_spend_cents,
            reserve_tokens,
            pricing,
            // A guard is built per phase and per origin candidate, so this is "this phase".
            prompt_estimate: std::cell::Cell::new(0),
            stopped: std::cell::RefCell::new(None),
        }
    }

    /// The refusal that ended this phase, if the guard refused a request.
    fn stopped(&self) -> Option<String> {
        self.stopped.borrow().clone()
    }

    fn refuse(&self, why: String) -> String {
        let mut slot = self.stopped.borrow_mut();
        if slot.is_none() {
            *slot = Some(why.clone());
        }
        why
    }

    /// The next request's prompt side, from the last one this phase actually saw. The history only
    /// grows within a phase, so the previous prompt is a lower bound, never an invented number;
    /// with no observation yet the module's own `0` applies, exactly as the phase boundary would.
    fn prompt_estimate(&self) -> u64 {
        self.prompt_estimate.get()
    }

    /// Refuse before the socket exists: an overshooting request that already ran is a bill, and a
    /// bill is not a measurement of a budget.
    fn before(&self) -> Result<(), String> {
        let usage = self.spent.spent();
        let used = tokens(&usage);
        if used > self.max_tokens {
            return Err(self.refuse(token_refusal(self.phase, self.max_tokens, used)));
        }
        if let Some(why) = spend_refusal(self.phase, self.max_spend_cents, &usage, self.pricing) {
            return Err(self.refuse(why));
        }
        let prompt = self.prompt_estimate();
        if used + prompt + self.reserve_tokens > self.max_tokens {
            return Err(self.refuse(token_reserve_refusal(
                self.phase,
                self.max_tokens,
                used,
                prompt,
                self.reserve_tokens,
            )));
        }
        // The money side of the same reserve. `spend_refusal` above only sees the bill already
        // carried: a live run at 20.5201 cents against a 20-cent cap paid that request before
        // noticing. Pricing the next request at its prompt estimate plus one full answer keeps the
        // last allowed request from pushing the run over the cap.
        if let Some(pricing) = self.pricing {
            let spent = spent_nano(&usage, pricing);
            let reserve = declared_nano(prompt, self.reserve_tokens, pricing);
            let cap = self.max_spend_cents as u128 * 10_000_000;
            if spent + reserve > cap {
                return Err(self.refuse(spend_reserve_refusal(
                    self.phase,
                    self.max_spend_cents,
                    spent,
                    prompt,
                    self.reserve_tokens,
                    pricing,
                )));
            }
        }
        Ok(())
    }

    /// The answer arrived, so its usage is real: stop here rather than after the next phase.
    fn after(&self) -> Result<(), String> {
        let usage = self.spent.spent();
        let used = tokens(&usage);
        if used > self.max_tokens {
            return Err(self.refuse(token_refusal(self.phase, self.max_tokens, used)));
        }
        if let Some(why) = spend_refusal(self.phase, self.max_spend_cents, &usage, self.pricing) {
            return Err(self.refuse(why));
        }
        // Only now is the prompt of this request a fact. The model reports it when the endpoint
        // does, and the running counter carries the same value the guard's `Spent` already sees.
        if let Some(prompt) = self.model.last_prompt_tokens() {
            self.prompt_estimate.set(prompt);
        }
        Ok(())
    }
}

impl Model for BudgetGuard<'_> {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn chat(&self, messages: &[Message]) -> Result<String, String> {
        self.before()?;
        let answer = self.model.chat(messages)?;
        self.after()?;
        Ok(answer)
    }

    /// Streaming is delegated, not replaced: a guard that only spoke the plain path would trade
    /// the window's live text for a budget it does not need. A refusal is `Failed` and not
    /// `Unsupported`, so the loop reports it instead of asking the same question again.
    fn chat_streaming(
        &self,
        messages: &[Message],
        on_delta: &mut dyn FnMut(&str),
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, StreamError> {
        self.before()
            .map_err(|why| StreamError::Failed(why, false))?;
        let answer = self.model.chat_streaming(messages, on_delta, cancel)?;
        self.after()
            .map_err(|why| StreamError::Failed(why, false))?;
        Ok(answer)
    }

    fn chat_watched(
        &self,
        messages: &[Message],
        cancel: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        self.before()?;
        let answer = self.model.chat_watched(messages, cancel)?;
        self.after()?;
        Ok(answer)
    }

    fn last_prompt_tokens(&self) -> Option<u64> {
        self.model.last_prompt_tokens()
    }

    fn last_finish_reason(&self) -> Option<String> {
        self.model.last_finish_reason()
    }
}

fn check_budget(
    plan: &Plan,
    real: Option<&RealSetup>,
    elapsed: Duration,
    phase: &str,
) -> Result<(), String> {
    if elapsed > Duration::from_secs(plan.budgets.max_wall_secs) {
        return Err(format!(
            "{phase}: wall budget {}s exceeded",
            plan.budgets.max_wall_secs
        ));
    }
    let Some(setup) = real else {
        return Ok(());
    };
    let usage = setup.provider.usage();
    if tokens(&usage) > plan.budgets.max_tokens {
        return Err(token_refusal(
            phase,
            plan.budgets.max_tokens,
            tokens(&usage),
        ));
    }
    // The cycle's send counter, not this process's: the plan's ceiling is one limit for
    // `prepare → probe → run → next-task`, and a later stage has its own fresh provider counter.
    let requests = setup
        .cycle
        .as_ref()
        .map(|cycle| cycle.view().requests)
        .unwrap_or_else(|| u64::from(setup.provider.model_requests()));
    if requests > plan.budgets.max_requests {
        return Err(format!(
            "{phase}: request budget {} exceeded ({requests} sends in this cycle)",
            plan.budgets.max_requests
        ));
    }
    match spend_refusal(phase, plan.budgets.max_spend_cents, &usage, setup.pricing) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

// Keep the imports honest: `tree` and `Read` are used by helpers above through `Tree` and capture.
#[allow(dead_code)]
fn _unused(_: &tree::Tree, _: &mut dyn Read) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plan body with the budget field under test. `None` leaves the field out entirely, which
    /// is what every plan written before this field looks like.
    fn plan_json(output_tokens: Option<u32>, max_tokens: u64) -> String {
        let mut budgets = serde_json::json!({
            "max_steps": 8,
            "max_runs": 2,
            "max_requests": 60,
            "max_tokens": max_tokens,
            "max_spend_cents": 200,
            "max_wall_secs": 600,
        });
        if let Some(value) = output_tokens {
            budgets["output_tokens_per_request"] = serde_json::json!(value);
        }
        serde_json::json!({
            "schema_version": 1,
            "kind": PLAN_KIND,
            "id": "test-plan",
            "workspace": "examples/m9d-pilot/fixture",
            "tasks": {
                "origin": {"prompt": "fix add()"},
                "held_out": {"prompt": "held-out case"},
                "next": {"prompt": "next task"},
            },
            "budgets": budgets,
        })
        .to_string()
    }

    fn plan_with(output_tokens: Option<u32>, max_tokens: u64) -> Plan {
        serde_json::from_str(&plan_json(output_tokens, max_tokens)).expect("plan json")
    }

    #[test]
    fn the_wall_budget_is_exceeded_only_after_the_second_is_over() {
        let plan = plan_with(None, 200_000);
        // Equal elapsed is still inside the budget; one millisecond over refuses with the same
        // wording every phase uses, without depending on a real sleep.
        check_budget(&plan, None, Duration::from_secs(600), "origin")
            .expect("600 s is still inside max_wall_secs=600");
        let error = check_budget(
            &plan,
            None,
            Duration::from_secs(600) + Duration::from_millis(1),
            "origin",
        )
        .expect_err("past the ceiling the wall budget refuses");
        assert_eq!(error, "origin: wall budget 600s exceeded");
    }

    #[test]
    fn an_absent_output_ceiling_means_the_provider_default() {
        let plan = plan_with(None, 200_000);
        assert_eq!(plan.budgets.output_tokens_per_request, 0);
        plan.budgets
            .validate()
            .expect("0 is the default, not a bad value");
    }

    #[test]
    fn an_output_ceiling_of_8192_parses_and_validates() {
        let plan = plan_with(Some(8192), 200_000);
        assert_eq!(plan.budgets.output_tokens_per_request, 8192);
        plan.budgets.validate().expect("8192 fits the run budget");
    }

    #[test]
    fn an_output_ceiling_below_the_floor_is_refused_naming_the_field() {
        for value in [1, 255] {
            let plan = plan_with(Some(value), 200_000);
            let error = plan
                .budgets
                .validate()
                .expect_err("below 256 is a typo")
                .message;
            assert!(
                error.contains("output_tokens_per_request"),
                "ошибка называет поле: {error}"
            );
        }
    }

    #[test]
    fn an_output_ceiling_above_the_supported_maximum_is_refused() {
        let plan = plan_with(Some(20_000), 200_000);
        let error = plan
            .budgets
            .validate()
            .expect_err("above 16384 is not accepted")
            .message;
        assert!(error.contains("output_tokens_per_request"), "{error}");
    }

    #[test]
    fn an_output_ceiling_above_the_run_budget_is_refused() {
        // One answer cannot be allowed more than the whole run: 8192 > 4096.
        let plan = plan_with(Some(8192), 4096);
        let error = plan
            .budgets
            .validate()
            .expect_err("per-request above the run budget is a refusal")
            .message;
        assert!(
            error.contains("output_tokens_per_request") && error.contains("max_tokens"),
            "ошибка называет оба поля: {error}"
        );
    }

    /// A plan that is otherwise valid for real mode, so `Plan::validate` reaches the budget check.
    fn real_plan(output_tokens: Option<u32>, max_tokens: u64) -> Plan {
        let mut value: serde_json::Value =
            serde_json::from_str(&plan_json(output_tokens, max_tokens)).expect("plan json");
        value["workspace"] = serde_json::json!("fixture");
        value["owner"] = serde_json::json!({
            "provider": "test",
            "model": "test",
            "endpoint": "https://example.invalid/v1",
        });
        serde_json::from_value(value).expect("plan")
    }

    fn plan_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("harness-pilot-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("fixture")).expect("workspace");
        root
    }

    #[test]
    fn plan_validation_refuses_an_output_ceiling_above_the_run_budget() {
        let root = plan_root("plan-output-bad");
        let plan = real_plan(Some(8192), 4096);
        let error = plan
            .validate(&root, Mode::Real)
            .expect_err("план с потолком выше max_tokens отклоняется");
        assert!(
            error.message.contains("output_tokens_per_request"),
            "{}",
            error.message
        );
    }

    #[test]
    fn plan_validation_accepts_8192_under_a_large_run_budget() {
        let root = plan_root("plan-output-good");
        real_plan(Some(8192), 200_000)
            .validate(&root, Mode::Real)
            .expect("8192 в пределах max_tokens");
    }

    /// A plan whose three tasks each declare the command the pilot will grade.
    fn plan_with_checks() -> Plan {
        let text = serde_json::json!({
            "schema_version": 1,
            "kind": PLAN_KIND,
            "id": "test-check-plan",
            "workspace": "examples/m9d-pilot/fixture",
            "tasks": {
                "origin": {
                    "prompt": "fix add()",
                    "check": {"command": "python3 -m unittest -q", "command_timeout_secs": 120}
                },
                "held_out": {
                    "prompt": "held-out case",
                    "check": {"command": "python3 -c \"import calc\"", "command_timeout_secs": 120}
                },
                "next": {"prompt": "next task"},
            },
            "budgets": {
                "max_steps": 8,
                "max_runs": 2,
                "max_requests": 60,
                "max_tokens": 200_000,
                "max_spend_cents": 200,
                "max_wall_secs": 600,
            },
        })
        .to_string();
        serde_json::from_str(&text).expect("plan json")
    }

    #[test]
    fn a_pilot_session_may_run_exactly_the_check_commands_its_plan_declares() {
        let plan = plan_with_checks();
        let mut permissions = permissions::Permissions::default();
        allow_plan_commands(&mut permissions, &plan);

        assert_eq!(
            permissions.decide("bash", "python3 -m unittest -q"),
            permissions::Verdict::Allow,
            "плановая проверка должна запускаться: {:?}",
            permissions.allow
        );
        assert_eq!(
            permissions.decide("bash", "  python3 -c \"import calc\"  "),
            permissions::Verdict::Allow,
            "окружающие пробелы не делают строку другой"
        );
        // A task without `check.command` contributes no rule.
        assert!(
            !permissions
                .allow
                .iter()
                .any(|rule| rule.contains("next task")),
            "{:?}",
            permissions.allow
        );
        // Anything appended is a different line and is not covered by the exact rule.
        for sent in [
            "python3 -m unittest -q; rm -rf /",
            "python3 -m unittest -q && touch x",
            "python3 -m unittest -q | tee out.txt",
        ] {
            assert_ne!(
                permissions.decide("bash", sent),
                permissions::Verdict::Allow,
                "{sent}"
            );
        }
        // Adding the same plan twice does not duplicate rules.
        let before = permissions.allow.len();
        allow_plan_commands(&mut permissions, &plan);
        assert_eq!(permissions.allow.len(), before);
        assert_eq!(before, 2, "две задачи с командой: {:?}", permissions.allow);
    }

    /// The same plan body with `dev_commands` in place of the absent field.
    fn plan_with_dev_commands(commands: serde_json::Value) -> Plan {
        let mut value: serde_json::Value =
            serde_json::from_str(&plan_json(None, 200_000)).expect("plan json");
        value["dev_commands"] = commands;
        serde_json::from_value(value).expect("plan json")
    }

    #[test]
    fn a_plan_without_dev_commands_adds_no_rule() {
        // The old plans must load and behave exactly as before: absence is not an empty list with
        // some other effect, it is no rule at all.
        let plan = plan_with(None, 200_000);
        assert!(plan.dev_commands.is_empty());
        plan.validate_dev_commands().expect("absent field is valid");
        let mut permissions = permissions::Permissions::default();
        allow_plan_commands(&mut permissions, &plan);
        assert!(permissions.allow.is_empty(), "{:?}", permissions.allow);
    }

    #[test]
    fn a_pilot_session_may_run_exactly_the_dev_commands_its_plan_declares() {
        // The W03/W04 failure this field exists for: the brief says `python3 -m unittest -q`, the
        // check is an inline `python3 -c`, and `python3` is a wrapper no glob may allow.
        let plan = plan_with_dev_commands(serde_json::json!([
            "python3 -m unittest -q",
            "  python3 -m unittest discover -q  "
        ]));
        let mut permissions = permissions::Permissions::default();
        allow_plan_commands(&mut permissions, &plan);

        assert_eq!(
            permissions.decide("bash", "python3 -m unittest -q"),
            permissions::Verdict::Allow,
            "{:?}",
            permissions.allow
        );
        assert_eq!(
            permissions.decide("bash", "python3 -m unittest discover -q"),
            permissions::Verdict::Allow,
            "окружающие пробелы не делают строку другой"
        );
        for sent in [
            "python3 -m unittest -q extra",
            "python3 -m unittest -q && rm -rf /",
            "python3 -m unittest -q | tee out.txt",
            "python3 -m unittest -q > out.txt",
            "python3 -m unittest -q; echo done",
            "python3 -m unittest -q $(touch x)",
            "python3 -m unittest",
        ] {
            assert_ne!(
                permissions.decide("bash", sent),
                permissions::Verdict::Allow,
                "dev-команда разрешает ровно объявленную строку: {sent}"
            );
        }
        // `deny` still wins, and the rule is exact rather than a glob.
        let denied = permissions::Permissions {
            deny: vec!["bash:python3 -m unittest *".into()],
            ..permissions.clone()
        };
        assert_eq!(
            denied.decide("bash", "python3 -m unittest -q"),
            permissions::Verdict::Deny
        );
        assert!(
            !permissions
                .allow
                .iter()
                .any(|rule| rule.contains('*') && rule.starts_with(permissions::EXACT_RULE_PREFIX)),
            "exact-правило не содержит глобов: {:?}",
            permissions.allow
        );
        // The same line in both `check.command` and `dev_commands` is one rule, not two.
        let mut both = plan_with_checks();
        both.dev_commands = vec!["python3 -m unittest -q".to_string()];
        let mut permissions = permissions::Permissions::default();
        allow_plan_commands(&mut permissions, &both);
        assert_eq!(permissions.allow.len(), 2, "{:?}", permissions.allow);
        // An editor works under `Permissions::editing`, which clones the session rules and adds
        // `write`/`edit`: the exact rule has to survive that copy, or only the base could run it.
        assert_eq!(
            permissions
                .editing()
                .decide("bash", "python3 -m unittest -q"),
            permissions::Verdict::Allow
        );
    }

    #[test]
    fn dev_commands_validation_refuses_empty_long_and_multi_line_entries() {
        for (label, commands, field) in [
            ("empty", serde_json::json!([""]), "plan.dev_commands[0]"),
            ("blank", serde_json::json!(["   "]), "plan.dev_commands[0]"),
            (
                "five",
                serde_json::json!(["a", "b", "c", "d", "e"]),
                "plan.dev_commands",
            ),
            (
                "201 chars",
                serde_json::json!(["x".repeat(201)]),
                "plan.dev_commands[0]",
            ),
            (
                "line break",
                serde_json::json!(["cargo test\nrm -rf /"]),
                "plan.dev_commands[0]",
            ),
            (
                "carriage return",
                serde_json::json!(["cargo test\r"]),
                "plan.dev_commands[0]",
            ),
        ] {
            let error = plan_with_dev_commands(commands)
                .validate_dev_commands()
                .expect_err(label)
                .message;
            assert!(
                error.contains(field),
                "{label}: ошибка называет поле {field}: {error}"
            );
        }
        // Four entries and 200 characters are the inclusive bounds, and trimming is what counts.
        let plan = plan_with_dev_commands(serde_json::json!([
            format!("  {}  ", "x".repeat(200)),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ]));
        plan.validate_dev_commands().expect("границы включительны");
    }

    #[test]
    fn dev_commands_are_validated_by_plan_validation() {
        // The field must be refused by `Plan::validate`, not only by its own helper: a plan is
        // loaded and validated by `prepare`/`run`/`probe`, and nothing else may accept it.
        let root = plan_root("plan-dev-commands");
        let mut value: serde_json::Value =
            serde_json::from_str(&plan_json(None, 200_000)).expect("plan json");
        value["workspace"] = serde_json::json!("fixture");
        value["owner"] = serde_json::json!({
            "provider": "test",
            "model": "test",
            "endpoint": "https://example.invalid/v1",
        });
        value["dev_commands"] = serde_json::json!(["ok", ""]);
        let plan: Plan = serde_json::from_value(value).expect("plan");
        let error = plan
            .validate(&root, Mode::Real)
            .expect_err("пустая dev-команда — отказ загрузки плана");
        assert!(
            error.message.contains("plan.dev_commands[1]"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_failed_phase_publishes_the_delta_and_keeps_the_note_verbatim() {
        let before = Usage {
            prompt_tokens: 1_000,
            completion_tokens: 200,
            ..Usage::default()
        };
        let after = Usage {
            prompt_tokens: 1_800,
            completion_tokens: 320,
            ..Usage::default()
        };
        let pricing = Pricing {
            input_nano_usd_per_token: 300,
            output_nano_usd_per_token: 1_200,
        };
        let phase = failed_phase(
            "origin",
            Instant::now(),
            &before,
            4,
            &after,
            9,
            Some(pricing),
            "origin iteration: model refused",
        );
        assert_eq!(phase.name, "origin");
        assert_eq!(phase.status, "failed");
        assert_eq!(phase.requests, 5, "9 - 4 requests");
        assert_eq!(phase.tokens, 920, "(1800 + 320) - (1000 + 200)");
        let expected = (800.0 * 300.0 + 120.0 * 1_200.0) / 1e9;
        assert!(
            (phase.cost_usd - expected).abs() < 1e-12,
            "cost {} must equal {expected}",
            phase.cost_usd
        );
        assert!(!phase.cost_reported);
        assert_eq!(phase.cost_source, CostSource::OwnerDeclared);
        assert_eq!(phase.note, "origin iteration: model refused");
        assert!(phase.evidence.is_none());

        // A provider-reported price wins and is the delta of the two reported totals.
        let reported_before = Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            cost_usd: 0.25,
            cost_reported: true,
            ..Usage::default()
        };
        let reported_after = Usage {
            prompt_tokens: 30,
            completion_tokens: 15,
            cost_usd: 0.65,
            cost_reported: true,
            ..Usage::default()
        };
        let phase = failed_phase(
            "held_out",
            Instant::now(),
            &reported_before,
            2,
            &reported_after,
            6,
            None,
            "held-out candidate: boom",
        );
        assert_eq!(phase.requests, 4);
        assert_eq!(phase.tokens, 30);
        assert!(
            (phase.cost_usd - 0.4).abs() < 1e-9,
            "cost {} must be the reported delta",
            phase.cost_usd
        );
        assert!(phase.cost_reported);
        assert_eq!(phase.cost_source, CostSource::Provider);
        assert_eq!(phase.note, "held-out candidate: boom");
    }

    // -----------------------------------------------------------------------
    // M9-E: k, selection rules and stub variants
    // -----------------------------------------------------------------------

    fn plan_with_k(k: serde_json::Value) -> Result<Plan, Failure> {
        let mut value: serde_json::Value =
            serde_json::from_str(&plan_json(None, 200_000)).expect("plan json");
        value["k"] = k;
        Plan::load(&write_temp_plan("k-shape", &value.to_string())).map(|(_, plan)| plan)
    }

    fn write_temp_plan(name: &str, body: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("harness-pilot-plan-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("plan dir");
        let path = dir.join("plan.json");
        std::fs::write(&path, body).expect("plan file");
        path
    }

    #[test]
    fn a_plan_without_k_runs_one_candidate() {
        let (_, plan) =
            Plan::load(&write_temp_plan("k-default", &plan_json(None, 200_000))).expect("plan");
        assert_eq!(plan.k, 1, "отсутствие поля — это k=1");
    }

    #[test]
    fn k_zero_five_and_a_parallel_string_name_the_field_in_a_usage_error() {
        for value in [
            serde_json::json!(0),
            serde_json::json!(5),
            serde_json::json!("parallel"),
            serde_json::json!({}),
        ] {
            let error = plan_with_k(value.clone()).expect_err("неверный k — ошибка использования");
            assert_eq!(error.kind, FailureKind::Usage, "{value}");
            assert!(
                error.message.contains("plan.k"),
                "ошибка называет поле: {}",
                error.message
            );
        }
        for value in 1..=MAX_K {
            let plan = plan_with_k(serde_json::json!(value)).expect("k в диапазоне");
            assert_eq!(plan.k, value);
        }
    }

    #[test]
    fn a_plan_with_k_outside_the_supported_range_is_refused_before_it_runs() {
        let root = plan_root("plan-k-range");
        let mut plan = real_plan(None, 200_000);
        for value in [0, MAX_K + 1] {
            plan.k = value;
            let error = plan
                .validate(&root, Mode::Real)
                .expect_err("диапазон 1..=4")
                .message;
            assert!(error.contains("plan.k"), "{error}");
        }
        plan.k = MAX_K;
        plan.validate(&root, Mode::Real).expect("верхняя граница");
    }

    /// A manifest document with every required field and no optional one. Old runs look like this.
    fn manifest_json() -> serde_json::Value {
        serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "kind": MANIFEST_KIND,
            "pilot_id": "pilot",
            "run_id": "run",
            "mode": "offline",
            "status": "awaiting_next_task",
            "created_at": "2026-01-01T00:00:00Z",
            "real_pilot": "NOT_RUN_OWNER_BUDGET",
            "plan": {"path": "plan.json", "sha256": "0", "id": "pilot"},
            "inputs": {
                "workspace_sha256": "0",
                "instructions_sha256": "0",
                "base_tree_id": "0",
                "base_manifest_sha256": "0",
                "trusted_before": {
                    "tree_id": "0",
                    "manifest_sha256": "0",
                    "instructions_sha256": "0"
                },
                "trusted_after": {
                    "tree_id": "0",
                    "manifest_sha256": "0",
                    "instructions_sha256": "0"
                }
            },
            "trees": {"base": "0", "candidate": null},
            "phases": [],
            "checks": [],
            "budgets": {
                "max_steps": 8,
                "max_runs": 2,
                "max_requests": 1,
                "max_tokens": 1,
                "max_spend_cents": 1,
                "max_wall_secs": 10
            },
            "usage": {
                "requests": 0,
                "prompt_tokens": 0,
                "completion_tokens": 0,
                "tokens": 0,
                "cost_usd": 0.0,
                "cost_reported": false
            },
            "artifacts": [],
            "taint": [],
            "trust": "provisional",
            "quarantine": {"state": "not_saved", "reason": "x"},
            "limitations": []
        })
    }

    fn view_candidate(index: u32, passed: bool, status: &str) -> MultiKCandidate {
        MultiKCandidate {
            index,
            tree_id: None,
            dir: None,
            session: format!("session-{index}"),
            passed,
            problems: Vec::new(),
            changed: Vec::new(),
            status: status.to_string(),
            note: String::new(),
            requests: 0,
            tokens: 0,
            cost_usd: 0.0,
            cost_reported: false,
            check: None,
        }
    }

    #[test]
    fn a_k_one_manifest_has_no_multi_k_key_and_old_manifests_still_parse() {
        let mut manifest: PilotManifest =
            serde_json::from_value(manifest_json()).expect("старый манифест без multi_k");
        assert!(manifest.multi_k.is_none());
        let text = serde_json::to_value(&manifest).expect("serialize");
        assert!(
            text.get("multi_k").is_none(),
            "k=1 не добавляет ключ: {text}"
        );

        manifest.multi_k = Some(MultiK {
            k: 2,
            mode: MULTI_K_MODE.to_string(),
            selection_rule: MULTI_K_SELECTION_RULE.to_string(),
            selected: Some(2),
            candidates: vec![view_candidate(1, false, "rejected")],
        });
        let text = serde_json::to_value(&manifest).expect("serialize");
        assert_eq!(text["multi_k"]["k"], 2);
        assert_eq!(text["multi_k"]["mode"], "sequential");
        assert_eq!(
            text["multi_k"]["selection_rule"],
            "first candidate whose origin check passes, in iteration order"
        );
        assert_eq!(text["multi_k"]["selected"], 2);
        assert_eq!(text["multi_k"]["candidates"][0]["index"], 1);
        assert_eq!(text["multi_k"]["candidates"][0]["status"], "rejected");
        let round: PilotManifest = serde_json::from_value(text).expect("новый манифест читается");
        assert_eq!(round.multi_k.expect("multi_k").selected, Some(2));
    }

    #[test]
    fn selection_takes_the_first_passing_candidate_in_iteration_order() {
        // Only later candidates pass: the first passing one wins, even if the others also pass.
        let candidates = vec![
            view_candidate(1, false, "rejected"),
            view_candidate(2, true, "passed"),
            view_candidate(3, true, "passed"),
        ];
        assert_eq!(select_first_passing(&candidates), Some(2));
        let candidates = vec![
            view_candidate(1, false, "rejected"),
            view_candidate(2, false, "rejected"),
        ];
        assert_eq!(select_first_passing(&candidates), None, "никто не прошёл");
        // A candidate whose check passed but whose iteration stopped is not selectable.
        let candidates = vec![
            view_candidate(1, true, "failed"),
            view_candidate(2, true, "passed"),
        ];
        assert_eq!(select_first_passing(&candidates), Some(2));
    }

    /// M9-E R03: a finished run may list fewer than `k` candidates only when it stopped early at
    /// the selected passing candidate. Every other short list is a truncated view.
    #[test]
    fn a_finished_run_lists_fewer_than_k_only_when_it_stopped_early() {
        let passing = |index: u32, status: &str| {
            let mut candidate = view_candidate(index, true, status);
            candidate.check = Some(check_record("origin", "candidate", true));
            candidate
        };
        let multi = |selected: Option<u32>, candidates: Vec<MultiKCandidate>| MultiK {
            k: 3,
            mode: MULTI_K_MODE.to_string(),
            selection_rule: MULTI_K_SELECTION_RULE.to_string(),
            selected,
            candidates,
        };

        // The legitimate early stop: c1 is both the last and the selected passing candidate.
        assert!(multi_k_stopped_early(&multi(
            Some(1),
            vec![passing(1, "selected")]
        )));

        // The same short list without a selected candidate, with a failed check, or without the
        // published check is not an early stop.
        assert!(!multi_k_stopped_early(&multi(
            None,
            vec![passing(1, "passed")]
        )));
        let mut rejected = view_candidate(1, false, "rejected");
        rejected.check = Some(check_record("origin", "candidate", false));
        assert!(!multi_k_stopped_early(&multi(Some(1), vec![rejected])));
        assert!(!multi_k_stopped_early(&multi(
            Some(1),
            vec![view_candidate(1, true, "selected")]
        )));

        // A short list whose last candidate is not the selected one was truncated, not stopped.
        assert!(!multi_k_stopped_early(&multi(
            Some(1),
            vec![passing(1, "selected"), passing(2, "not_selected")]
        )));

        // A full list is judged by every other invariant, not by this exception.
        assert!(!multi_k_stopped_early(&multi(
            Some(1),
            vec![
                passing(1, "selected"),
                passing(2, "not_selected"),
                passing(3, "not_selected"),
            ]
        )));
    }

    #[test]
    fn a_rejected_candidates_problems_and_changed_files_survive_in_the_view() {
        let composed = Version::of(Tree::default());
        let iterations = vec![OriginIteration {
            index: 1,
            report: None,
            base_check: None,
            candidate: Some(composed.clone()),
            candidate_check: Some(CheckRecord {
                task: "origin".to_string(),
                side: "candidate".to_string(),
                tree_id: composed.id,
                root: "session-1/runs/r1/recursion/probe/composed".to_string(),
                passed: false,
                problems: vec!["result.txt: expected Ok(\"ok\"), got \"bad\"".to_string()],
                changed: vec!["result.txt".to_string()],
                command: None,
            }),
            failed: false,
            wall_ms: 1,
            requests: 0,
            tokens: 0,
            cost_usd: 0.0,
            cost_reported: false,
        }];
        let view = multi_k_view(2, &iterations, false);
        assert_eq!(view.selected, None);
        let candidate = &view.candidates[0];
        assert_eq!(candidate.status, "rejected");
        assert!(!candidate.passed);
        assert_eq!(
            candidate.problems,
            vec!["result.txt: expected Ok(\"ok\"), got \"bad\"".to_string()]
        );
        assert_eq!(candidate.changed, vec!["result.txt".to_string()]);
        assert_eq!(candidate.check.as_ref().expect("check").side, "candidate");
        assert_eq!(
            candidate.note,
            "origin c1: rejected, the origin check failed"
        );
    }

    /// M9-E R02: a completed iteration with no composition has no check to fail. The view says so
    /// and `judge` refuses to read the absent candidate side as RED.
    #[test]
    fn a_completed_iteration_without_a_candidate_is_not_reported_as_rejected() {
        let iterations = vec![OriginIteration {
            index: 1,
            report: None,
            base_check: Some(check_record("origin", "base", true)),
            candidate: None,
            candidate_check: None,
            failed: false,
            wall_ms: 1,
            requests: 0,
            tokens: 0,
            cost_usd: 0.0,
            cost_reported: false,
        }];
        let view = multi_k_view(2, &iterations, false);
        assert_eq!(view.selected, None);
        let candidate = &view.candidates[0];
        assert_eq!(candidate.status, "no_candidate");
        assert!(!candidate.passed);
        assert!(candidate.tree_id.is_none());
        assert!(candidate.dir.is_none());
        assert!(candidate.check.is_none());
        assert!(candidate.problems.is_empty());
        assert!(candidate.changed.is_empty());
        assert_eq!(
            candidate.note,
            "origin c1: no candidate was composed, so the origin check was not run"
        );

        let checks = vec![check_record("origin", "base", true)];
        let (gate, verdict, _) = judge(&checks, false, None, true);
        assert_eq!(gate.expect("gate").verdict, "FAIL");
        let verdict = verdict.expect("verdict");
        assert_eq!(verdict.primary, "NO_CANDIDATE");
        assert_eq!(verdict.origin, "NO_CANDIDATE");
        assert!(!verdict.gate_passed);

        // A composed candidate whose check failed keeps the old RED reading.
        let checks = vec![
            check_record("origin", "base", true),
            check_record("origin", "candidate", false),
        ];
        let (_, verdict, _) = judge(&checks, true, None, false);
        assert_eq!(verdict.expect("verdict").origin, "GREEN_TO_RED");
    }

    fn check_record(task: &str, side: &str, passed: bool) -> CheckRecord {
        CheckRecord {
            task: task.to_string(),
            side: side.to_string(),
            tree_id: "t1".to_string(),
            root: "probe".to_string(),
            passed,
            problems: Vec::new(),
            changed: Vec::new(),
            command: None,
        }
    }

    fn stub_with_candidates() -> StubSpec {
        serde_json::from_value(serde_json::json!({
            "marker": "BASE-MARKER",
            "result_path": "result.txt",
            "ok": "ok",
            "bad": "bad",
            "edits": {
                "composer": [
                    {"path": ".harness/systemprompt.md", "content": "BASE", "old": "OLD"}
                ]
            },
            "candidates": [
                {"marker": "M9E-ABSENT-MARKER-1"},
                {"edits": {}},
                {
                    "edits": {
                        "composer": [
                            {"path": ".harness/systemprompt.md", "content": "V3", "old": "OLD"}
                        ]
                    }
                }
            ]
        }))
        .expect("stub")
    }

    #[test]
    fn stub_variants_override_only_the_named_candidate_and_fall_back_to_the_base() {
        let stub = stub_with_candidates();
        stub.validate().expect("варианты валидны");

        let first = stub.for_candidate(1);
        assert_eq!(first.marker, "M9E-ABSENT-MARKER-1");
        assert_eq!(first.ok, "ok", "непереопределённое поле берётся из базы");
        assert!(
            first.edits.contains_key("composer"),
            "правки базы сохраняются: {:?}",
            first.edits
        );
        assert!(first.candidates.is_empty(), "эффективный stub без списка");

        let second = stub.for_candidate(2);
        assert_eq!(second.marker, "BASE-MARKER");
        assert_eq!(
            second.edits["composer"][0].content, "BASE",
            "пустой `edits` не стирает базу"
        );

        let third = stub.for_candidate(3);
        assert_eq!(third.edits["composer"][0].content, "V3");

        // Fewer variants than k is valid: the rest use the base stub.
        let fourth = stub.for_candidate(4);
        assert_eq!(fourth.marker, "BASE-MARKER");
        assert_eq!(fourth.edits["composer"][0].content, "BASE");
    }

    #[test]
    fn a_stub_variant_is_validated_with_the_same_rules_as_the_base_stub() {
        let mut value: serde_json::Value = serde_json::from_value(serde_json::json!({
            "marker": "BASE-MARKER",
            "result_path": "result.txt",
            "ok": "ok",
            "bad": "bad",
            "edits": {
                "composer": [
                    {"path": ".harness/systemprompt.md", "content": "BASE", "old": "OLD"}
                ]
            }
        }))
        .expect("stub json");
        value["candidates"] = serde_json::json!([
            {"edits": {"editor-inv": [
                {"path": ".harness/systemprompt.md", "content": "whole file"}
            ]}}
        ]);
        let stub: StubSpec = serde_json::from_value(value.clone()).expect("stub");
        let error = stub.validate().expect_err("редактор без old").message;
        assert!(
            error.contains("plan.stub.candidates[0]"),
            "ошибка называет вариант: {error}"
        );

        value["candidates"] = serde_json::json!([
            {"edits": {"composer": [
                {"path": ".harness/systemprompt.md", "content": "   ", "old": "OLD"}
            ]}}
        ]);
        let stub: StubSpec = serde_json::from_value(value.clone()).expect("stub");
        let error = stub.validate().expect_err("пустой content").message;
        assert!(error.contains("candidates[0]"), "{error}");

        // A variant that removes the composer cannot pass validation: the base write is required.
        value["candidates"] = serde_json::json!([{"edits": {"composer": []}}]);
        let stub: StubSpec = serde_json::from_value(value).expect("stub");
        let error = stub.validate().expect_err("композер обязателен").message;
        assert!(error.contains("candidates[0]"), "{error}");
    }

    // -----------------------------------------------------------------------
    // M9-E R04: the baseline label
    // -----------------------------------------------------------------------

    /// A plan body that names the baseline under test. `None` leaves the field out entirely,
    /// which is what every plan written before this field looks like.
    fn plan_with_baseline(baseline: Option<serde_json::Value>) -> serde_json::Value {
        let mut value: serde_json::Value =
            serde_json::from_str(&plan_json(None, 200_000)).expect("plan json");
        if let Some(baseline) = baseline {
            value["baseline"] = baseline;
        }
        value
    }

    #[test]
    fn a_plan_without_a_baseline_loads_as_repository_with_an_empty_note() {
        let (_, plan) = Plan::load(&write_temp_plan(
            "baseline-default",
            &plan_with_baseline(None).to_string(),
        ))
        .expect("план без baseline читается");
        assert_eq!(plan.baseline.kind, BaselineKind::Repository);
        assert!(plan.baseline.note.is_empty());
    }

    #[test]
    fn a_manifest_without_a_baseline_decodes_as_repository_with_an_empty_note() {
        let manifest: PilotManifest =
            serde_json::from_value(manifest_json()).expect("старый манифест без baseline");
        assert_eq!(manifest.baseline, PlanBaseline::default());
        let text = serde_json::to_value(&manifest).expect("serialize");
        assert_eq!(text["baseline"]["kind"], "repository");
        assert_eq!(text["baseline"]["note"], "");
    }

    #[test]
    fn a_seeded_plan_round_trips_its_kind_and_note() {
        let value = plan_with_baseline(Some(serde_json::json!({
            "kind": "seeded",
            "note": "controller-injected regression in a disposable root"
        })));
        let plan: Plan = serde_json::from_value(value).expect("seeded план");
        assert_eq!(plan.baseline.kind, BaselineKind::Seeded);
        assert_eq!(
            plan.baseline.note,
            "controller-injected regression in a disposable root"
        );
        let text = serde_json::to_value(&plan).expect("serialize");
        assert_eq!(text["baseline"]["kind"], "seeded");
        let back: Plan = serde_json::from_value(text).expect("round-trip");
        assert_eq!(back.baseline, plan.baseline);
    }

    #[test]
    fn an_unknown_baseline_kind_is_refused_naming_the_field() {
        for kind in [
            serde_json::json!("main"),
            serde_json::json!("parallel"),
            serde_json::json!(1),
            serde_json::json!({}),
        ] {
            let value = plan_with_baseline(Some(serde_json::json!({"kind": kind})));
            let error = Plan::load(&write_temp_plan("baseline-kind", &value.to_string()))
                .expect_err("неизвестный вид baseline — ошибка использования");
            assert_eq!(error.kind, FailureKind::Usage, "{kind}");
            assert!(
                error.message.contains("plan.baseline.kind"),
                "ошибка называет поле: {}",
                error.message
            );
        }
    }

    #[test]
    fn a_baseline_note_longer_than_200_characters_is_refused_naming_the_field() {
        let root = plan_root("plan-baseline-note");
        let mut plan = real_plan(None, 200_000);
        plan.baseline.kind = BaselineKind::Seeded;
        plan.baseline.note = "x".repeat(201);
        let error = plan
            .validate(&root, Mode::Real)
            .expect_err("заметка длиннее 200 символов отклоняется")
            .message;
        assert!(error.contains("plan.baseline.note"), "{error}");

        // Exactly 200 characters is allowed, and a seeded kind with a non-empty note is legal.
        plan.baseline.note = "x".repeat(200);
        plan.validate(&root, Mode::Real)
            .expect("200 символов — граница включительно");

        // The repository kind with an empty note stays silent.
        let mut silent = real_plan(None, 200_000);
        silent.baseline = PlanBaseline::default();
        silent
            .validate(&root, Mode::Real)
            .expect("repository с пустой заметкой проходит молча");
    }

    /// A minimal sealed directory: `pilot.json`, its sidecar and `plan.json`. Verification must
    /// stop at the baseline mismatch, never reaching the trees.
    fn verify_fixture(
        name: &str,
        plan_baseline: serde_json::Value,
        manifest_baseline: serde_json::Value,
    ) -> String {
        let pilot = std::env::temp_dir()
            .join(format!(
                "harness-pilot-verify-{name}-{}",
                std::process::id()
            ))
            .join("runs")
            .join("run")
            .join(PILOT_DIR);
        let _ = std::fs::remove_dir_all(&pilot);
        std::fs::create_dir_all(&pilot).expect("pilot dir");
        let mut plan = plan_with_baseline(Some(plan_baseline));
        plan["id"] = serde_json::json!("pilot");
        let plan_bytes = serde_json::to_vec(&plan).expect("plan json");
        std::fs::write(pilot.join("plan.json"), &plan_bytes).expect("plan");

        let mut manifest = manifest_json();
        manifest["run_id"] = serde_json::json!("run");
        manifest["baseline"] = manifest_baseline;
        manifest["plan"]["sha256"] = serde_json::json!(sha256_hex(&plan_bytes));
        let manifest_bytes = serde_json::to_vec(&manifest).expect("manifest json");
        std::fs::write(pilot.join(MANIFEST_FILE), &manifest_bytes).expect("manifest");
        std::fs::write(
            pilot.join(MANIFEST_DIGEST),
            format!("{}  {MANIFEST_FILE}\n", sha256_hex(&manifest_bytes)),
        )
        .expect("sidecar");
        verify_run_inner(&pilot).expect_err("verification must fail")
    }

    #[test]
    fn verify_rejects_a_manifest_whose_baseline_differs_from_its_sealed_plan() {
        let error = verify_fixture(
            "mismatch",
            serde_json::json!({"kind": "seeded", "note": "controller-injected regression"}),
            serde_json::json!({"kind": "repository", "note": ""}),
        );
        assert_eq!(
            error, "plan.json baseline does not match pilot.json baseline",
            "проверка обязана назвать расхождение baseline"
        );
    }

    #[test]
    fn verify_accepts_a_matching_baseline_and_stops_at_the_next_check() {
        let error = verify_fixture(
            "match",
            serde_json::json!({"kind": "seeded", "note": "controller-injected regression"}),
            serde_json::json!({"kind": "seeded", "note": "controller-injected regression"}),
        );
        assert!(
            !error.contains("baseline"),
            "совпавший baseline не должен отвергаться: {error}"
        );
        assert!(
            error.replace('\\', "/").contains("trees/base"),
            "проверка идёт дальше к деревьям: {error}"
        );
    }

    #[test]
    fn the_seeded_k2_example_plan_loads_with_a_seeded_baseline() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples/m9d-pilot/plan.commandcode.k2.seeded.json");
        let (_, plan) = Plan::load(&path).expect("seeded example plan loads");
        assert_eq!(plan.id, "m9d-commandcode-k2-seeded-example");
        assert_eq!(plan.k, 2);
        assert_eq!(plan.baseline.kind, BaselineKind::Seeded);
        assert!(!plan.baseline.note.is_empty());
        assert!(plan.baseline.note.chars().count() <= 200);
        plan.baseline.validate().expect("note within the limit");
    }

    #[test]
    fn the_report_markdown_emits_the_baseline_line() {
        let mut repository: PilotManifest =
            serde_json::from_value(manifest_json()).expect("манифест");
        repository.baseline = PlanBaseline::default();
        let report = render_report(&repository);
        assert!(
            report.contains("- baseline: `repository`\n"),
            "REPORT.md показывает baseline: {report}"
        );

        repository.baseline = PlanBaseline {
            kind: BaselineKind::Seeded,
            note: "controller-injected regression".to_string(),
        };
        let report = render_report(&repository);
        assert!(
            report.contains("- baseline: `seeded` — controller-injected regression\n"),
            "REPORT.md показывает seeded и заметку: {report}"
        );
        assert_eq!(
            baseline_line(&PlanBaseline::default()),
            "- baseline: `repository`\n"
        );
    }

    // -----------------------------------------------------------------------
    // R03: the token and spend ceilings hold on every request, not only between phases
    // -----------------------------------------------------------------------

    /// A model that answers on demand and reports what each answer cost. The counter lives with the
    /// answers, the way a real provider keeps one total for the whole run.
    struct Metered {
        /// What every answer adds to the counter, in tokens and USD.
        per_answer: Usage,
        usage: std::cell::RefCell<Usage>,
        /// How many requests actually reached the fake endpoint: a request refused before it
        /// started must not be counted here, and one refused after it ran must be.
        reached: std::cell::Cell<usize>,
    }

    impl Metered {
        fn new(per_answer: Usage) -> Metered {
            Metered {
                per_answer,
                usage: std::cell::RefCell::new(Usage::default()),
                reached: std::cell::Cell::new(0),
            }
        }

        /// A run that already spent part of its budget before the guard took over.
        fn already_spent(mut self, usage: Usage) -> Metered {
            self.usage = std::cell::RefCell::new(usage);
            self
        }
    }

    impl Spent for Metered {
        fn spent(&self) -> Usage {
            *self.usage.borrow()
        }
    }

    impl Model for Metered {
        fn chat(&self, _messages: &[Message]) -> Result<String, String> {
            self.reached.set(self.reached.get() + 1);
            let mut usage = self.usage.borrow_mut();
            usage.prompt_tokens += self.per_answer.prompt_tokens;
            usage.completion_tokens += self.per_answer.completion_tokens;
            usage.cost_usd += self.per_answer.cost_usd;
            usage.cost_reported = usage.cost_reported || self.per_answer.cost_reported;
            usage.last_prompt_tokens = self.per_answer.prompt_tokens;
            Ok("готово".to_string())
        }

        /// The prompt side of the last answer, as a real endpoint reports it: the guard reads this
        /// back after the request, and that is where its estimate of the next one comes from.
        fn last_prompt_tokens(&self) -> Option<u64> {
            (self.reached.get() > 0).then_some(self.per_answer.prompt_tokens)
        }
    }

    fn declared_pricing() -> Pricing {
        Pricing {
            input_nano_usd_per_token: 1_000,
            output_nano_usd_per_token: 1_000,
        }
    }

    /// The live failure in miniature: a plan declaring 200k tokens, an iteration whose answers keep
    /// coming, and no phase boundary in between to notice. The reserve is what stops the run, so the
    /// last request that no longer fits is never sent — and the total stays inside the ceiling.
    #[test]
    fn a_request_that_would_cross_the_token_budget_is_not_started() {
        let model = Metered::new(Usage {
            prompt_tokens: 45_000,
            completion_tokens: 10_000,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            60_000,
            200,
            8_192,
            Some(declared_pricing()),
        );

        guard.chat(&[]).expect("первый ответ влезает в потолок");
        let error = guard
            .chat(&[])
            .expect_err("второй запрос вместе с резервом уже не влезает");
        assert!(
            error.contains("origin: token budget 60000 exceeded"),
            "{error}"
        );
        assert!(
            error.contains("55000 used") && error.contains("8192 output tokens"),
            "отказ называет и потраченное, и резерв: {error}"
        );
        assert!(
            error.contains("not started"),
            "видно, что перелётный запрос не был начат: {error}"
        );
        assert_eq!(
            model.reached.get(),
            1,
            "перелётный запрос не должен дойти до модели: {} вызовов",
            model.reached.get()
        );
        assert_eq!(
            tokens(&model.spent()),
            55_000,
            "суммарные токены не превышают потолок, потому что перелёт не оплачен"
        );
        assert_eq!(
            guard.stopped().as_deref(),
            Some(error.as_str()),
            "отказ запоминается, чтобы фаза не выглядела завершённой"
        );
    }

    /// The R03 defect in miniature: an answer whose *prompt* is the expensive half. Every answer
    /// fits the output reserve, so the old check (`used + 8192`) kept allowing requests, and the
    /// third one pushed the run from 30 000 to 45 000 tokens against a 44 000 ceiling — the prompt
    /// side crossed it. With the prompt estimate in the sum the third request is never started and
    /// the total stays inside.
    #[test]
    fn prompt_tokens_alone_can_cross_the_ceiling_so_the_request_is_not_started() {
        let model = Metered::new(Usage {
            prompt_tokens: 14_000,
            completion_tokens: 1_000,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            44_000,
            10_000,
            8_192,
            Some(declared_pricing()),
        );

        guard.chat(&[]).expect("первый ответ влезает");
        guard.chat(&[]).expect("второй ответ влезает");
        assert_eq!(tokens(&model.spent()), 30_000);
        // The output reserve alone still fits (30 000 + 8 192 <= 44 000); the prompt and the answer
        // together do not (30 000 + 14 000 + 8 192 > 44 000).
        let error = guard
            .chat(&[])
            .expect_err("третий запрос вместе с prompt'ом уже не влезает");
        assert!(
            error.contains("origin: token budget 44000 exceeded"),
            "{error}"
        );
        assert!(
            error.contains("30000 used") && error.contains("estimated at 14000 tokens"),
            "отказ называет и потраченное, и оценку prompt'а: {error}"
        );
        assert!(error.contains("8192 output tokens"), "{error}");
        assert!(error.contains("not started"), "{error}");
        assert_eq!(model.reached.get(), 2, "перелётный запрос не был начат");
        assert!(
            tokens(&model.spent()) <= 44_000,
            "итог не превышает потолок: {}",
            tokens(&model.spent())
        );
    }

    /// Before the first request there is nothing to estimate from, so the prompt side is `0` and the
    /// guard behaves exactly as the output-reserve-only version did: an empty history cannot be
    /// charged for a prompt it has not sent.
    #[test]
    fn the_first_request_has_no_prompt_estimate() {
        let model = Metered::new(Usage {
            prompt_tokens: 5_000,
            completion_tokens: 100,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            8_192,
            10_000,
            8_192,
            Some(declared_pricing()),
        );
        // 0 + 0 + 8 192 <= 8 192: the first request starts.
        guard
            .chat(&[])
            .expect("первый запрос влезает при пустой оценке");
        assert_eq!(guard.prompt_estimate(), 5_000);
        // 5 100 + 5 000 + 8 192 > 8 192: the second one does not.
        let error = guard.chat(&[]).expect_err("второй запрос уже не влезает");
        assert!(error.contains("estimated at 5000 tokens"), "{error}");
        assert_eq!(model.reached.get(), 1);
    }

    /// An answer that alone overshoots the ceiling is refused *after* it ran: the money is already
    /// spent, so the honest report is a stop on the real number, not a silent continuation.
    #[test]
    fn an_answer_that_already_crossed_the_budget_stops_the_next_request() {
        let model = Metered::new(Usage {
            prompt_tokens: 40_000,
            completion_tokens: 10_000,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            30_000,
            200,
            8_192,
            Some(declared_pricing()),
        );
        // The first request fits the reserve check (0 + 8192 <= 30000) and then overshoots.
        let error = guard.chat(&[]).expect_err("ответ на 50k при потолке 30k");
        assert!(
            error.contains("origin: token budget 30000 exceeded (50000 used)"),
            "тот же формат, что у check_budget: {error}"
        );
        assert_eq!(model.reached.get(), 1, "ответ пришёл и был оплачен");
        let error = guard
            .chat(&[])
            .expect_err("после перелёта следующий запрос не идёт");
        assert!(error.contains("token budget 30000 exceeded"), "{error}");
        assert_eq!(model.reached.get(), 1, "перелёт не повторяется");
    }

    /// The same run measured by the two spend rules. A provider-reported price and an
    /// owner-declared one must both stop it, and both must be the same decision `check_budget`
    /// makes — the guard is not allowed to be a second, more lenient, copy.
    #[test]
    fn a_request_that_would_cross_the_spend_budget_is_not_started() {
        // Owner-declared: 20k prompt + 5k completion per answer at 1e6/2e6 nano-USD is $0.03; the
        // cap is one cent, so the first answer crosses it and is refused after it ran. The output
        // reserve is one token on purpose: the money reserve must let this first request start, so
        // that the test still pins `after()` as the safety net rather than the pre-flight check.
        let pricing = Pricing {
            input_nano_usd_per_token: 1_000_000,
            output_nano_usd_per_token: 2_000_000,
        };
        let declared = Metered::new(Usage {
            prompt_tokens: 20_000,
            completion_tokens: 5_000,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &declared,
            &declared,
            "origin",
            10_000_000,
            1,
            1,
            Some(pricing),
        );
        let error = guard.chat(&[]).expect_err("первый ответ уже дороже цента");
        assert!(error.contains("origin: spend budget 1 cents"), "{error}");
        assert!(error.contains("owner-declared price"), "{error}");
        assert_eq!(declared.reached.get(), 1, "запрос был сделан и оплачен");
        let error = guard
            .chat(&[])
            .expect_err("после отказа второй запрос не идёт");
        assert!(error.contains("spend budget"), "{error}");
        assert_eq!(
            declared.reached.get(),
            1,
            "потративший бюджет запрос не повторяется"
        );

        // Provider-reported: the endpoint's own price wins and the declared one is not added. The
        // one-token reserve fits, so the request runs and `after()` is the one that stops it.
        let reported = Metered::new(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            cost_usd: 0.02,
            cost_reported: true,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &reported,
            &reported,
            "held-out",
            10_000_000,
            1,
            1,
            Some(pricing),
        );
        let error = guard.chat(&[]).expect_err("два цента при потолке в один");
        assert!(error.contains("held-out: spend budget 1 cents"), "{error}");
        assert!(
            error.contains("$0.02"),
            "названа цена провайдера, а не объявленная: {error}"
        );
        assert!(
            !error.contains("owner-declared"),
            "объявленная цена не подмешивается к отчёту провайдера: {error}"
        );
    }

    /// The P2 live defect in miniature: a run at 20 cents and the plan's 300/1200 nano-USD price.
    /// The answer costs less than the cap, so the old guard let the *next* request go and only
    /// `after()` noticed the bill. Priced forward — prompt estimate plus one full answer — the
    /// request that would cross 20 cents is never started, and the fake model is never called.
    #[test]
    fn a_request_whose_worst_case_price_crosses_the_spend_cap_is_not_started() {
        let pricing = Pricing {
            input_nano_usd_per_token: 300,
            output_nano_usd_per_token: 1_200,
        };
        // 1 cent = 10 000 000 nano-USD, so the 20-cent cap is 200 000 000 nano-USD. One answer is
        // 4 000 prompt + 100 completion = 1 200 000 + 120 000 = 1 320 000 nano-USD; the reserve is
        // 8 192 output tokens = 9 830 400. The run starts just under the cap: after the first
        // answer it is at 190 920 000 nano-USD, and the next worst case — prompt estimate 4 000 plus
        // the 8 192-token reserve, 11 030 400 — would need 201 950 400, over the cap.
        let model = Metered::new(Usage {
            prompt_tokens: 4_000,
            completion_tokens: 100,
            ..Usage::default()
        })
        .already_spent(Usage {
            // 600 000 * 300 + 8 000 * 1 200 = 180 000 000 + 9 600 000 = 189 600 000 nano-USD.
            prompt_tokens: 600_000,
            completion_tokens: 8_000,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            10_000_000,
            20,
            8_192,
            Some(pricing),
        );
        // First request: prompt estimate 0, so 189 600 000 + 9 830 400 = 199 430 400 <= 200M.
        guard.chat(&[]).expect("первый запрос влезает под потолок");
        assert_eq!(model.reached.get(), 1);
        // Second: 190 920 000 + 1 200 000 + 9 830 400 = 201 950 400 > 200M — refused before it
        // starts, because the answer that would follow could not fit under the cap.
        let error = guard
            .chat(&[])
            .expect_err("следующий запрос худшей стоимостью выходит за 20 центов");
        assert!(error.contains("origin: spend budget 20 cents"), "{error}");
        assert!(
            error.contains("already spent") && error.contains("would need"),
            "отказ объясняет, что превышение было бы, а не состоялось: {error}"
        );
        assert!(
            error.contains("output_tokens_per_request")
                && error.contains("owner-declared price 300/1200"),
            "отказ называет резерв и цену плана: {error}"
        );
        assert!(error.contains("not started"), "{error}");
        assert_eq!(
            model.reached.get(),
            1,
            "перелётный запрос не дошёл до модели: {} вызовов",
            model.reached.get()
        );
        assert!(
            spent_nano(&model.spent(), pricing) <= 200_000_000,
            "расход не перешёл потолок: {}",
            spent_nano(&model.spent(), pricing)
        );

        // The guard does not reset: the same refusal comes again instead of a fresh attempt.
        let again = guard
            .chat(&[])
            .expect_err("guard не сбрасывается после отказа");
        assert_eq!(again, error);
        assert_eq!(model.reached.get(), 1);
    }

    /// The records the numbers the refusal reports: the cap, what is spent, the reserve and the sum
    /// that crossed. A refusal that only said "over budget" would leave the owner guessing.
    #[test]
    fn the_spend_reserve_refusal_names_the_cap_the_spend_and_the_reserve() {
        let pricing = Pricing {
            input_nano_usd_per_token: 300,
            output_nano_usd_per_token: 1_200,
        };
        let model = Metered::new(Usage {
            prompt_tokens: 1_000,
            completion_tokens: 10,
            ..Usage::default()
        })
        .already_spent(Usage {
            prompt_tokens: 50_000,
            completion_tokens: 1_000,
            ..Usage::default()
        });
        // 50 000 * 300 + 1 000 * 1 200 = 16 200 000 nano-USD (1.62 cents) spent.
        let guard = BudgetGuard::with(
            &model,
            &model,
            "held-out",
            10_000_000,
            2,
            8_192,
            Some(pricing),
        );
        let error = guard
            .chat(&[])
            .expect_err("резерв 8 192 не влезает в два цента");
        // 16 200 000 + 0 * 300 (no prompt seen yet) + 8 192 * 1 200 = 16 200 000 + 9 830 400 =
        // 26 030 400 > 20 000 000, so even the first request of the phase is refused.
        assert!(
            error.contains("held-out: spend budget 2 cents (20000000 nano-USD)"),
            "{error}"
        );
        assert!(error.contains("16200000 nano-USD ($0.01620)"), "{error}");
        assert!(error.contains("9830400 nano-USD ($0.00983)"), "{error}");
        assert!(error.contains("26030400 nano-USD"), "{error}");
        assert!(
            error.contains("at 0 tokens"),
            "prompt estimate is named: {error}"
        );
        assert!(error.contains("8192 output tokens"), "{error}");
        assert_eq!(model.reached.get(), 0, "ни одного платного запроса");
    }

    /// A provider-reported price wins over the declared one for the spend side, exactly as it does
    /// in `spend_refusal`; the reserve is still the declared forward price, because that is the
    /// only forward-looking number there is.
    #[test]
    fn the_spend_reserve_uses_the_reported_price_for_what_is_already_spent() {
        let pricing = Pricing {
            input_nano_usd_per_token: 300,
            output_nano_usd_per_token: 1_200,
        };
        let model = Metered::new(Usage {
            prompt_tokens: 100,
            completion_tokens: 10,
            ..Usage::default()
        })
        .already_spent(Usage {
            cost_usd: 0.015,
            cost_reported: true,
            ..Usage::default()
        });
        // Reported: 15 000 000 nano-USD spent; reserve 8 192 * 1 200 = 9 830 400; sum 24 830 400
        // against a 2-cent cap (20 000 000) — refused, and the spend side is the reported number,
        // not a declared-price recount of the (empty) token counters.
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            10_000_000,
            2,
            8_192,
            Some(pricing),
        );
        let error = guard
            .chat(&[])
            .expect_err("15 млн + резерв выходят за 2 цента");
        assert!(error.contains("15000000 nano-USD ($0.01500)"), "{error}");
        assert!(error.contains("24830400 nano-USD"), "{error}");
        assert_eq!(model.reached.get(), 0);
    }

    /// With no reported cost and no declared price the run stops honestly on the first paid
    /// request, exactly as `check_budget` does — the guard may not invent a spend it cannot measure.
    #[test]
    fn an_unmeasurable_spend_stops_the_guard_the_way_it_stops_the_phase() {
        let model = Metered::new(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(&model, &model, "origin", 10_000_000, 100, 8_192, None);
        let error = guard.chat(&[]).expect_err("цену измерить нечем");
        assert!(error.contains("did not report cost"), "{error}");
        assert!(error.contains("plan.owner.pricing"), "{error}");
    }

    /// The reserve is checked before the request: what is left is compared with one full answer, so
    /// a request that would still fit *now* but could not finish inside the ceiling never starts.
    #[test]
    fn the_output_reserve_keeps_the_last_request_inside_the_ceiling() {
        let model = Metered::new(Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            ..Usage::default()
        })
        .already_spent(Usage {
            prompt_tokens: 500,
            completion_tokens: 100,
            cost_reported: true,
            cost_usd: 0.0001,
            ..Usage::default()
        });
        // 600 used, 8_192 reserved, ceiling 8_500: 600 + 8_192 = 8_792 > 8_500, so nothing starts.
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            8_500,
            100,
            8_192,
            Some(declared_pricing()),
        );
        let error = guard.chat(&[]).expect_err("резерв не влезает в остаток");
        assert!(error.contains("token budget 8500 exceeded"), "{error}");
        assert!(
            error.contains("output_tokens_per_request") && error.contains("not started"),
            "отказ объясняет резерв и говорит, что запрос не начат: {error}"
        );
        assert_eq!(model.reached.get(), 0, "ни одного платного запроса");
        assert_eq!(tokens(&model.spent()), 600, "потолок не тронут");
    }

    /// A run that fits is not slowed or refused: the guard only refuses what would overshoot.
    #[test]
    fn a_run_inside_the_budget_passes_through_the_guard_unchanged() {
        let model = Metered::new(Usage {
            prompt_tokens: 100,
            completion_tokens: 20,
            ..Usage::default()
        });
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            10_000,
            100,
            8_192,
            Some(declared_pricing()),
        );
        for _ in 0..3 {
            assert_eq!(guard.chat(&[]).expect("влезает"), "готово");
        }
        assert!(guard.stopped().is_none());
        assert_eq!(model.reached.get(), 3);
    }

    /// The guard and the phase boundary must not drift apart: the same usage yields the same
    /// refusal text from both, which is what lets a caller grep one phrase across the run.
    #[test]
    fn the_guard_and_the_phase_boundary_speak_the_same_refusal() {
        let usage = Usage {
            prompt_tokens: 900,
            completion_tokens: 300,
            ..Usage::default()
        };
        let model = Metered::new(Usage::default()).already_spent(usage);
        let guard = BudgetGuard::with(
            &model,
            &model,
            "origin",
            1_000,
            100,
            8_192,
            Some(declared_pricing()),
        );
        let error = guard.chat(&[]).expect_err("потолок уже превышен");
        assert_eq!(error, token_refusal("origin", 1_000, tokens(&usage)));
        assert_eq!(
            spend_refusal("origin", 100, &usage, Some(declared_pricing())),
            None,
            "1.2k токенов по 1000 nano — это $0.0012, ниже потолка в сто центов"
        );
        let refusal = spend_refusal("origin", 0, &usage, Some(declared_pricing()))
            .expect("потолок в ноль центов превышен объявленной ценой");
        assert!(
            refusal.starts_with("origin: spend budget 0 cents (0 nano-USD) exceeded"),
            "{refusal}"
        );
        assert!(
            refusal.contains("1200000 nano-USD ($0.00120)")
                && refusal.contains("900 prompt + 300 completion"),
            "{refusal}"
        );
    }

    /// W02: the one line a script reads. The colour is the check's verdict, and the spend numbers
    /// are printed in a fixed shape so `BASE_PROBE=RED|GREEN` can be grepped without parsing.
    #[test]
    fn a_base_probe_line_names_the_colour_and_what_it_cost() {
        let mut probe = BaseProbe {
            plan_id: "m9d-hard".to_string(),
            mode: "offline".to_string(),
            side: PROBE_BASE_SIDE.to_string(),
            tree_id: "d25bfbb7dd5d20c9".to_string(),
            result: "RED".to_string(),
            passed: false,
            requests: 4,
            tokens: 1_234,
            cost_usd: 0.001_234_5,
            cost_reported: false,
            cost_source: CostSource::OwnerDeclared,
            cycle: None,
            with_approval: true,
            evidence: "runs/x/pilot".to_string(),
        };
        assert_eq!(
            probe.line(),
            "BASE_PROBE=RED requests=4 tokens=1234 cost_usd=0.001234"
        );
        probe.result = "GREEN".to_string();
        probe.passed = true;
        probe.requests = 0;
        probe.tokens = 0;
        probe.cost_usd = 0.0;
        assert_eq!(
            probe.line(),
            "BASE_PROBE=GREEN requests=0 tokens=0 cost_usd=0.000000"
        );
    }

    fn command_scratch(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "harness2-pilot-command-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("command scratch");
        root
    }

    #[test]
    fn a_command_check_uses_the_platform_shell_and_records_the_exit() {
        let root = command_scratch("exit");
        let ok = run_command(&root, "printf ok", 10);
        assert_eq!(ok.status, Some(0), "{:?}", ok.stderr);
        assert_eq!(ok.stdout, "ok");
        let bad = run_command(&root, "exit 7", 10);
        assert_eq!(bad.status, Some(7), "{:?}", bad.stderr);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_command_check_child_does_not_inherit_parent_or_provider_variables() {
        let root = command_scratch("env");
        assert!(
            std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
            "this test needs one parent variable it can look for"
        );
        let record = run_command(
            &root,
            "printf '%s|%s|%s' \"$CARGO_MANIFEST_DIR\" \"$HARNESS_API_KEY\" \"$PATH\"",
            10,
        );
        assert_eq!(record.status, Some(0), "{:?}", record.stderr);
        let mut parts = record.stdout.split('|');
        assert_eq!(
            parts.next(),
            Some(""),
            "the parent variable must not survive"
        );
        assert_eq!(parts.next(), Some(""), "the provider key must not survive");
        let path = parts.next().expect("PATH was printed");
        assert!(!path.is_empty(), "the bounded PATH is still set");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression for the Git-only PATH defect: a cleared Windows command check must find the
    /// trusted Python 3 installed outside PATH. On the old resolver this command was a silent
    /// `python3: not found` RED; now it executes and returns its real exit code.
    #[cfg(windows)]
    #[test]
    fn a_cleared_command_check_finds_the_trusted_python_toolchain() {
        let shell = crate::shell::find().expect(crate::shell::WINDOWS_PREREQUISITE);
        let python = shell
            .python()
            .unwrap_or_else(|| panic!("{}", crate::shell::PYTHON_PREREQUISITE));
        let root = command_scratch("python");
        // Run it by bare name from the trusted PATH: that is the exact Git-only-PATH defect.
        // `python.command()` is `python`, `python3` or `py -3`, never an absolute path, so a
        // confined bash call has no path token to reject either.
        let command = format!("{} -c \"print(42)\"", python.command());
        let record = run_command(&root, &command, 30);
        assert_eq!(record.status, Some(0), "{command}: {:?}", record.stderr);
        assert!(record.stdout.contains("42"), "{:?}", record.stdout);
        if let Some(cargo) = shell.cargo() {
            let record = run_command(&root, "cargo --version", 30);
            assert_eq!(
                record.status,
                Some(0),
                "cargo from the trusted PATH: {:?}",
                record.stderr
            );
            assert!(
                record.stdout.contains("cargo"),
                "cargo --version output: {:?}",
                record.stdout
            );
            assert!(cargo.is_on_path());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_shell_is_a_fail_closed_record_that_names_the_prerequisite() {
        let record = run_command_with_shell(
            Path::new("."),
            "exit 0",
            10,
            Err(crate::shell::WINDOWS_PREREQUISITE.to_string()),
        );
        assert_eq!(record.status, None);
        assert!(!record.timed_out);
        assert!(
            record.stderr.contains("POSIX shell unavailable"),
            "{}",
            record.stderr
        );
        assert!(
            record.stderr.contains("Git for Windows"),
            "{}",
            record.stderr
        );
    }
}
