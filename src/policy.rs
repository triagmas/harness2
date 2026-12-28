//! M9-F: the Manual / Full Auto policy contract.
//!
//! The policy document, the owner password hash and the audit journal live in the owner home
//! (`~/.harness`, see [`crate::owner`]). Full Auto is opted in by the owner password inside the
//! `harness` process; this module only models the policy and evaluates one frozen candidate
//! against it. Manual stays the default.
//!
//! See `docs/m9f-inprocess-promotion-r01.md` for the model and its limits.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::experiment::sha256_hex;
use crate::permissions::glob_matches;
use crate::tree::normalize_rel;

/// Schema version of the owner policy document. A newer document is refused, never guessed at.
pub const POLICY_SCHEMA_VERSION: u32 = 1;

/// No owner password hash is provisioned, so no owner authority exists in this process.
pub const OWNER_AUTH_NOT_CONFIGURED: &str = "OWNER_AUTH_NOT_CONFIGURED";

/// The surfaces a lab revision may name without an owner-written policy. They are exactly the
/// manifest's `editable` entries; widening the list requires the owner's policy, not a model edit.
pub const DEFAULT_SURFACES: [&str; 5] = [
    "systemprompt.md",
    "guardrails.md",
    "tool_descriptions/tool_guidance.md",
    "skills/*/SKILL.md",
    "LongTermMEMORY.md",
];

/// The hard ceiling of surfaces Full Auto may ever name. The owner policy may choose a subset of
/// these, but it cannot reach the Rust core, the project instructions, the manifest or the control
/// plane. This list is data, not something the model or the policy file can extend.
pub const FULL_AUTO_CEILING: [&str; 9] = [
    "systemprompt.md",
    "guardrails.md",
    "tool_descriptions/*",
    "skills/*/SKILL.md",
    "LongTermMEMORY.md",
    "sub_agents/*/AGENT.md",
    "scripts/*",
    "plugins/*",
    "hooks/*",
];

/// Improvement mode. Manual is the default; Full Auto is the owner's password opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mode {
    #[default]
    Manual,
    FullAuto,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Manual => "MANUAL",
            Mode::FullAuto => "FULL_AUTO",
        }
    }

    /// Strict command-line parsing. `serde` accepts only the canonical upper-case form.
    pub fn parse(value: &str) -> Option<Mode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Mode::Manual),
            "full-auto" | "full_auto" | "fullauto" => Some(Mode::FullAuto),
            _ => None,
        }
    }
}

/// How much one Full Auto cycle may spend. The owner policy may narrow these values, never widen
/// them past the hard ceilings below.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// One bounded improvement opportunity per completed user task.
    pub promotions_per_task: u32,
    pub promotions_per_day: u32,
    pub max_concurrent: u32,
    pub max_wall_clock_secs: u64,
    pub min_free_disk_bytes: u64,
    pub max_changed_files: usize,
    pub max_changed_bytes: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            promotions_per_task: 1,
            promotions_per_day: 4,
            max_concurrent: 1,
            max_wall_clock_secs: 900,
            min_free_disk_bytes: 512 * 1024 * 1024,
            max_changed_files: 32,
            max_changed_bytes: 256 * 1024,
        }
    }
}

impl Limits {
    fn validate(&self) -> Result<(), String> {
        if self.promotions_per_task != 1 {
            return Err("limits.promotions_per_task must be exactly 1".to_string());
        }
        if !(1..=8).contains(&self.promotions_per_day) {
            return Err("limits.promotions_per_day must be 1..=8".to_string());
        }
        if !(1..=4).contains(&self.max_concurrent) {
            return Err("limits.max_concurrent must be 1..=4".to_string());
        }
        if !(60..=3600).contains(&self.max_wall_clock_secs) {
            return Err("limits.max_wall_clock_secs must be 60..=3600".to_string());
        }
        if self.min_free_disk_bytes > 16 * 1024 * 1024 * 1024 {
            return Err("limits.min_free_disk_bytes is above the 16 GiB ceiling".to_string());
        }
        if !(1..=64).contains(&self.max_changed_files) {
            return Err("limits.max_changed_files must be 1..=64".to_string());
        }
        if !(1..=1024 * 1024).contains(&self.max_changed_bytes) {
            return Err("limits.max_changed_bytes must be 1..=1048576".to_string());
        }
        Ok(())
    }
}

/// The owner-written policy. It is read only from the owner home (`~/.harness`), and only after
/// that directory passed its mode/uid/symlink checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPolicy {
    pub schema_version: u32,
    pub policy_version: u64,
    pub mode: Mode,
    #[serde(default)]
    pub paused: bool,
    pub allowed_surfaces: Vec<String>,
    pub limits: Limits,
    #[serde(default)]
    pub allow_high_risk: bool,
    pub decided_at: String,
    pub decided_by: String,
}

impl OwnerPolicy {
    /// The view shown while no owner password is provisioned: Manual, declared lab surfaces.
    pub fn lab_default() -> OwnerPolicy {
        OwnerPolicy {
            schema_version: POLICY_SCHEMA_VERSION,
            policy_version: 1,
            mode: Mode::Manual,
            paused: false,
            allowed_surfaces: DEFAULT_SURFACES.iter().map(|s| s.to_string()).collect(),
            limits: Limits::default(),
            allow_high_risk: false,
            decided_at: "2026-11-23".to_string(),
            decided_by: "owner".to_string(),
        }
    }

    /// Check the document itself. A policy that cannot be checked is not partially trusted.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != POLICY_SCHEMA_VERSION {
            return Err(format!(
                "policy schema_version {} != {POLICY_SCHEMA_VERSION}",
                self.schema_version
            ));
        }
        if self.policy_version == 0 {
            return Err("policy_version must be >= 1".to_string());
        }
        if self.decided_at.trim().is_empty() || self.decided_by.trim().is_empty() {
            return Err("decided_at and decided_by must not be empty".to_string());
        }
        if self.allowed_surfaces.is_empty() {
            return Err("allowed_surfaces must not be empty".to_string());
        }
        if self.allowed_surfaces.len() > 32 {
            return Err("allowed_surfaces has more than 32 entries".to_string());
        }
        for surface in &self.allowed_surfaces {
            if surface.trim() != surface {
                return Err(format!("surface {surface:?} has surrounding whitespace"));
            }
            if surface == "*" || surface == "**" || surface.contains("**") {
                return Err(format!("surface {surface:?} would match the whole tree"));
            }
            let normalized = normalize_rel(surface)
                .map_err(|err| format!("surface {surface:?} is not inside the harness: {err}"))?;
            if control_plane(&normalized) {
                return Err(format!("surface {surface:?} is a control-plane path"));
            }
            // The policy pattern itself must sit under a declared Full Auto surface. Matching in
            // this direction refuses both `src/lib.rs` and a widened pattern such as `skills/*`.
            if !FULL_AUTO_CEILING
                .iter()
                .any(|ceiling| glob_matches(ceiling, &normalized))
            {
                return Err(format!(
                    "surface {surface:?} is outside the Full Auto ceiling"
                ));
            }
        }
        self.limits.validate()
    }

    /// Whether the policy declares one changed path. The policy narrows; the manifest still
    /// decides what an editor could touch.
    pub fn authorizes(&self, path: &str) -> bool {
        let Ok(normalized) = normalize_rel(path) else {
            return false;
        };
        if control_plane(&normalized) {
            return false;
        }
        self.allowed_surfaces
            .iter()
            .any(|surface| glob_matches(surface, &normalized))
    }

    /// A content id for the document, so an approval or audit entry names one exact policy.
    pub fn digest(&self) -> String {
        match serde_json::to_vec(self) {
            Ok(bytes) => sha256_hex(&bytes),
            Err(_) => sha256_hex(b"unserializable-policy"),
        }
    }
}

/// Why a candidate may not be promoted automatically. Every refusal is stable and testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The authoritative mode is Manual: per-candidate owner approval is required.
    Manual,
    /// The owner paused Full Auto; no new promotion may start.
    Paused,
    /// A changed path is outside the declared surfaces.
    SurfaceNotAllowed(String),
    /// A changed path is absolute, traverses or cannot be normalized inside the harness.
    UnsafePath(String),
    /// A changed path is part of the immutable trust boundary.
    ControlPlanePath(String),
    /// The policy does not allow high-risk harness surfaces.
    HighRiskNotAllowed(String),
    /// Nothing changed: there is no candidate.
    EmptyChange,
    /// More changed files than the policy allows.
    TooManyFiles(usize),
    /// A larger diff than the policy allows.
    ChangeTooLarge(u64),
    /// The EVAL Gate did not pass.
    GateNotPass,
    /// A PASS that did not measure every case is not a PASS.
    Unmeasured(String),
    /// A timed-out, interrupted or partial run is not a completed verification.
    RunNotComplete,
    /// The trusted tree or its inputs changed after the freeze.
    StaleBaseline,
    /// The per-day promotion budget is spent.
    PromotionLimit(u32),
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::Manual => "MODE_MANUAL",
            Refusal::Paused => "POLICY_PAUSED",
            Refusal::SurfaceNotAllowed(_) => "SURFACE_NOT_ALLOWED",
            Refusal::UnsafePath(_) => "UNSAFE_PATH",
            Refusal::ControlPlanePath(_) => "CONTROL_PLANE_PATH",
            Refusal::HighRiskNotAllowed(_) => "HIGH_RISK_NOT_ALLOWED",
            Refusal::EmptyChange => "EMPTY_CHANGE",
            Refusal::TooManyFiles(_) => "TOO_MANY_FILES",
            Refusal::ChangeTooLarge(_) => "CHANGE_TOO_LARGE",
            Refusal::GateNotPass => "GATE_NOT_PASS",
            Refusal::Unmeasured(_) => "UNMEASURED",
            Refusal::RunNotComplete => "RUN_NOT_COMPLETE",
            Refusal::StaleBaseline => "STALE_BASELINE",
            Refusal::PromotionLimit(_) => "PROMOTION_LIMIT",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Refusal::Manual => {
                "режим MANUAL: автоматическое продвижение запрещено; нужно решение владельца"
                    .to_string()
            }
            Refusal::Paused => {
                "Full Auto приостановлен владельцем: новые продвижения не начинаются".to_string()
            }
            Refusal::SurfaceNotAllowed(path) => {
                format!("`{path}` не входит в разрешённые owner-policy поверхности")
            }
            Refusal::UnsafePath(path) => {
                format!("`{path}` не является безопасным относительным путём харнесса")
            }
            Refusal::ControlPlanePath(path) => {
                format!("`{path}` — неизменяемая граница доверия, автоматически не меняется")
            }
            Refusal::HighRiskNotAllowed(path) => {
                format!("`{path}` — high-risk поверхность, а owner-policy её не разрешает")
            }
            Refusal::EmptyChange => "изменений нет — продвигать нечего".to_string(),
            Refusal::TooManyFiles(count) => {
                format!("изменено {count} файлов — больше лимита owner-policy")
            }
            Refusal::ChangeTooLarge(bytes) => {
                format!("diff {bytes} байт — больше лимита owner-policy")
            }
            Refusal::GateNotPass => {
                "EVAL Gate не PASS — автоматическое продвижение запрещено".to_string()
            }
            Refusal::Unmeasured(case) => {
                format!("кейс `{case}` не измерен: PASS без покрытия не считается PASS")
            }
            Refusal::RunNotComplete => {
                "прогон прерван, не завершён или частичен — это не доказательство".to_string()
            }
            Refusal::StaleBaseline => {
                "baseline или входы изменились после заморозки — кандидат устарел".to_string()
            }
            Refusal::PromotionLimit(limit) => {
                format!("дневной лимит автоматических продвижений исчерпан ({limit})")
            }
        }
    }
}

/// The facts a policy decision is made from. They are computed by the caller from the frozen
/// review; the policy never trusts the candidate's own claims.
#[derive(Debug, Clone)]
pub struct CandidateFacts<'a> {
    pub changed_paths: &'a [String],
    pub changed_bytes: u64,
    pub high_risk: &'a [String],
    pub gate_pass: bool,
    pub unmeasured: &'a [String],
    pub completed: bool,
    pub baseline_current: bool,
    pub promotions_today: u32,
}

/// The policy's answer for one exact review, bound to its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization {
    pub review_id: String,
    pub policy_version: u64,
    pub policy_digest: String,
}

/// Evaluate one frozen candidate against the owner policy. This is a pure decision; it does not
/// write anything and cannot mint owner authority.
pub fn admit(
    policy: &OwnerPolicy,
    review_id: &str,
    facts: &CandidateFacts<'_>,
) -> Result<Authorization, Refusal> {
    if policy.mode == Mode::Manual {
        return Err(Refusal::Manual);
    }
    if policy.paused {
        return Err(Refusal::Paused);
    }
    if !facts.completed {
        return Err(Refusal::RunNotComplete);
    }
    if !facts.baseline_current {
        return Err(Refusal::StaleBaseline);
    }
    if !facts.gate_pass {
        return Err(Refusal::GateNotPass);
    }
    if let Some(case) = facts.unmeasured.first() {
        return Err(Refusal::Unmeasured(case.clone()));
    }
    if facts.changed_paths.is_empty() {
        return Err(Refusal::EmptyChange);
    }
    if facts.changed_paths.len() > policy.limits.max_changed_files {
        return Err(Refusal::TooManyFiles(facts.changed_paths.len()));
    }
    if facts.changed_bytes > policy.limits.max_changed_bytes {
        return Err(Refusal::ChangeTooLarge(facts.changed_bytes));
    }
    if facts.promotions_today >= policy.limits.promotions_per_day {
        return Err(Refusal::PromotionLimit(policy.limits.promotions_per_day));
    }
    for path in facts.changed_paths {
        let normalized = normalize_rel(path).map_err(|_| Refusal::UnsafePath(path.clone()))?;
        if control_plane(&normalized) {
            return Err(Refusal::ControlPlanePath(path.clone()));
        }
        if !policy.authorizes(&normalized) {
            return Err(Refusal::SurfaceNotAllowed(path.clone()));
        }
    }
    if !policy.allow_high_risk
        && let Some(path) = facts.high_risk.first()
    {
        return Err(Refusal::HighRiskNotAllowed(path.clone()));
    }
    Ok(Authorization {
        review_id: review_id.to_string(),
        policy_version: policy.policy_version,
        policy_digest: policy.digest(),
    })
}

/// The sanitized mode view. It carries no secrets, no store paths and no owner credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub schema_version: u32,
    pub mode: Mode,
    /// `unavailable` until the owner provisions a password hash, then `configured`, `active`,
    /// `paused` or `rollback`.
    pub state: String,
    /// True only when the owner home holds a valid hash and policy. A policy file alone is not
    /// authority: the password has to exist as well.
    pub configured: bool,
    pub policy_version: Option<u64>,
    pub allowed_surfaces: Vec<String>,
    pub limits: Limits,
    /// Stable machine reason for the current state.
    pub reason: String,
    /// One human sentence. It is deliberately vague about the store: the worker reads status but
    /// must not learn a path it could try to replace.
    pub detail: String,
}

impl Status {
    /// A sanitized view of a store that is missing or unsafe. It never names a path.
    pub fn unavailable(code: &str, detail: impl Into<String>) -> Status {
        let policy = OwnerPolicy::lab_default();
        let mut status = Status::from_policy(&policy);
        status.state = "unavailable".to_string();
        status.configured = false;
        status.policy_version = None;
        status.reason = code.to_string();
        status.detail = detail.into();
        status
    }

    /// The declared policy with no live authority yet: `configured` is set by the owner store.
    pub fn from_policy(policy: &OwnerPolicy) -> Status {
        Status {
            schema_version: POLICY_SCHEMA_VERSION,
            mode: policy.mode,
            state: "configured".to_string(),
            configured: false,
            policy_version: Some(policy.policy_version),
            allowed_surfaces: policy.allowed_surfaces.clone(),
            limits: policy.limits.clone(),
            reason: OWNER_AUTH_NOT_CONFIGURED.to_string(),
            detail: "Manual по умолчанию: Full Auto включается паролем владельца в процессе \
                     harness"
                .to_string(),
        }
    }
}

/// Read the current mode without any owner capability. The executor may call this; it changes
/// nothing and exposes only the sanitized contract. The in-process owner store answers it.
pub fn status(root: &Path) -> Status {
    crate::owner::status(root)
}

/// The immutable trust boundary: no owner policy can make these automatically editable.
fn control_plane(path: &str) -> bool {
    let path = path.trim_start_matches("./");
    path == "harness.yaml"
        || path == "permissions.yaml"
        || path.starts_with("promotion/")
        || path.starts_with("undo/")
        || path.starts_with("secrets/")
        || path.starts_with(".git/")
        || path.ends_with(".pem")
        || path.ends_with(".key")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(mode: Mode) -> OwnerPolicy {
        let mut policy = OwnerPolicy::lab_default();
        policy.mode = mode;
        policy
    }

    fn facts<'a>(
        paths: &'a [String],
        high_risk: &'a [String],
        unmeasured: &'a [String],
    ) -> CandidateFacts<'a> {
        CandidateFacts {
            changed_paths: paths,
            changed_bytes: 128,
            high_risk,
            gate_pass: true,
            unmeasured,
            completed: true,
            baseline_current: true,
            promotions_today: 0,
        }
    }

    fn paths(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn manual_is_the_default_mode() {
        assert_eq!(Mode::default(), Mode::Manual);
        let status = status(Path::new("."));
        assert_eq!(status.mode, Mode::Manual);
        assert_eq!(status.state, "unavailable");
        assert!(!status.configured);
        assert_eq!(status.reason, OWNER_AUTH_NOT_CONFIGURED);
        assert_eq!(status.allowed_surfaces, DEFAULT_SURFACES.to_vec());
    }

    #[test]
    fn the_policy_format_is_strict_and_versioned() {
        let text = serde_json::to_string(&policy(Mode::FullAuto)).expect("json");
        let parsed: OwnerPolicy = serde_json::from_str(&text).expect("roundtrip");
        assert_eq!(parsed, policy(Mode::FullAuto));

        let mut unknown = serde_json::to_value(policy(Mode::Manual)).expect("json");
        unknown["owner"] = serde_json::json!(true);
        assert!(serde_json::from_value::<OwnerPolicy>(unknown).is_err());

        let mut lower = serde_json::to_value(policy(Mode::Manual)).expect("json");
        lower["mode"] = serde_json::json!("manual");
        assert!(serde_json::from_value::<OwnerPolicy>(lower).is_err());

        let mut newer = policy(Mode::Manual);
        newer.schema_version = POLICY_SCHEMA_VERSION + 1;
        assert!(newer.validate().is_err());

        let mut zero = policy(Mode::Manual);
        zero.policy_version = 0;
        assert!(zero.validate().is_err());
    }

    #[test]
    fn surfaces_are_narrow_relative_and_never_control_plane() {
        for bad in [
            "*",
            "**/*",
            "/etc/passwd",
            "../src/lib.rs",
            "C:/x",
            "harness.yaml",
            "promotion/audit.jsonl",
            "undo/1",
            "secrets/token",
            ".git/config",
            "keys/owner.pem",
            // Inside the project but outside the harness-owned Full Auto ceiling.
            "src/lib.rs",
            "Cargo.toml",
            "AGENTS.md",
            "skills/*",
            "skills/*/*.md",
            "plugins/../../src/lib.rs",
        ] {
            let mut candidate = policy(Mode::FullAuto);
            candidate.allowed_surfaces = vec![bad.to_string()];
            assert!(
                candidate.validate().is_err(),
                "{bad} must not be a declared surface"
            );
        }
        let mut empty = policy(Mode::FullAuto);
        empty.allowed_surfaces = Vec::new();
        assert!(empty.validate().is_err());
    }

    #[test]
    fn the_policy_narrows_the_harness_and_refuses_core_paths() {
        let policy = policy(Mode::FullAuto);
        assert!(policy.authorizes("systemprompt.md"));
        assert!(policy.authorizes("skills/cargo-checks/SKILL.md"));
        assert!(!policy.authorizes("skills/cargo-checks/other.md"));
        assert!(!policy.authorizes("src/lib.rs"));
        assert!(!policy.authorizes("Cargo.toml"));
        assert!(!policy.authorizes("harness.yaml"));
        assert!(!policy.authorizes("permissions.yaml"));
        assert!(!policy.authorizes("../outside"));
    }

    #[test]
    fn manual_policy_refuses_automatic_admission() {
        let changed = paths(&["systemprompt.md"]);
        let refusal = admit(&policy(Mode::Manual), "review", &facts(&changed, &[], &[]))
            .expect_err("manual must not auto-admit");
        assert_eq!(refusal, Refusal::Manual);
        assert_eq!(refusal.code(), "MODE_MANUAL");
    }

    #[test]
    fn full_auto_admits_a_bounded_declared_change() {
        let changed = paths(&["skills/cargo-checks/SKILL.md"]);
        let authorization = admit(
            &policy(Mode::FullAuto),
            "review-1",
            &facts(&changed, &[], &[]),
        )
        .expect("allowed");
        assert_eq!(authorization.review_id, "review-1");
        assert_eq!(authorization.policy_version, 1);
        assert_eq!(authorization.policy_digest.len(), 64);
    }

    #[test]
    fn full_auto_refuses_undeclared_unmeasured_incomplete_and_stale_candidates() {
        let changed = paths(&["src/lib.rs"]);
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &facts(&changed, &[], &[])),
            Err(Refusal::SurfaceNotAllowed("src/lib.rs".to_string()))
        );

        for escaped in ["../outside.md", "/etc/passwd", "C:/x"] {
            let changed = paths(&[escaped]);
            let refusal = admit(&policy(Mode::FullAuto), "r", &facts(&changed, &[], &[]))
                .expect_err("unsafe path");
            assert_eq!(refusal, Refusal::UnsafePath(escaped.to_string()));
            assert_eq!(refusal.code(), "UNSAFE_PATH");
        }

        let changed = paths(&["systemprompt.md"]);
        let unmeasured_values = paths(&["case-1"]);
        assert_eq!(
            admit(
                &policy(Mode::FullAuto),
                "r",
                &facts(&changed, &[], &unmeasured_values)
            ),
            Err(Refusal::Unmeasured("case-1".to_string()))
        );

        let mut broken = facts(&changed, &[], &[]);
        broken.gate_pass = false;
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &broken),
            Err(Refusal::GateNotPass)
        );

        let mut interrupted = facts(&changed, &[], &[]);
        interrupted.completed = false;
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &interrupted),
            Err(Refusal::RunNotComplete)
        );

        let mut stale = facts(&changed, &[], &[]);
        stale.baseline_current = false;
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &stale),
            Err(Refusal::StaleBaseline)
        );
    }

    #[test]
    fn full_auto_refuses_high_risk_control_plane_and_limits() {
        let changed = paths(&["systemprompt.md"]);
        let high_risk = paths(&["systemprompt.md"]);
        assert_eq!(
            admit(
                &policy(Mode::FullAuto),
                "r",
                &facts(&changed, &high_risk, &[])
            ),
            Err(Refusal::HighRiskNotAllowed("systemprompt.md".to_string()))
        );

        let changed = paths(&["permissions.yaml"]);
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &facts(&changed, &[], &[])),
            Err(Refusal::ControlPlanePath("permissions.yaml".to_string()))
        );

        let changed = paths(&["a.md", "b.md"]);
        let mut narrow = policy(Mode::FullAuto);
        narrow.limits.max_changed_files = 1;
        assert_eq!(
            admit(&narrow, "r", &facts(&changed, &[], &[])),
            Err(Refusal::TooManyFiles(2))
        );

        let changed = paths(&["systemprompt.md"]);
        let mut small = policy(Mode::FullAuto);
        small.limits.max_changed_bytes = 64;
        assert_eq!(
            admit(&small, "r", &facts(&changed, &[], &[])),
            Err(Refusal::ChangeTooLarge(128))
        );

        let mut spent = facts(&changed, &[], &[]);
        spent.promotions_today = 4;
        assert_eq!(
            admit(&policy(Mode::FullAuto), "r", &spent),
            Err(Refusal::PromotionLimit(4))
        );

        let mut paused = policy(Mode::FullAuto);
        paused.paused = true;
        assert_eq!(
            admit(&paused, "r", &facts(&changed, &[], &[])),
            Err(Refusal::Paused)
        );
    }

    #[test]
    fn a_policy_digest_binds_the_document() {
        let left = policy(Mode::FullAuto);
        let mut right = left.clone();
        right.limits.promotions_per_day = 2;
        assert_ne!(left.digest(), right.digest());
    }

    #[test]
    fn an_unconfigured_owner_store_reports_manual_and_writes_nothing() {
        // `HARNESS_OWNER_HOME` is unset in the test process only when the suite does not set it;
        // the sanitized status must never become Full Auto without the owner password.
        let status =
            Status::unavailable(OWNER_AUTH_NOT_CONFIGURED, "owner password hash отсутствует");
        assert_eq!(status.mode, Mode::Manual);
        assert!(!status.configured);
        assert_eq!(status.state, "unavailable");
        assert_eq!(status.reason, OWNER_AUTH_NOT_CONFIGURED);
        assert_eq!(status.allowed_surfaces.len(), DEFAULT_SURFACES.len());
        assert_eq!(status.limits, Limits::default());
    }

    #[test]
    fn a_declared_policy_is_not_live_authority_without_the_store() {
        let policy = policy(Mode::FullAuto);
        let status = Status::from_policy(&policy);
        // The document names Full Auto; the status still says no owner authority is configured.
        assert_eq!(status.mode, Mode::FullAuto);
        assert!(!status.configured);
        assert_eq!(status.reason, OWNER_AUTH_NOT_CONFIGURED);
        assert_eq!(status.policy_version, Some(policy.policy_version));
    }
}
