//! One money ceiling for a whole W07 pilot cycle, held across processes.
//!
//! A pilot cycle is `prepare → probe --side base → run → next-task`: separate commands, separate
//! processes, each with its own provider and its own `plan.budgets.max_spend_cents`. Nothing
//! bounded their sum. This ledger does. It lives next to the owner's approval file; the first
//! stage to run creates it and every later one resumes it, and each request's forward cost is
//! reserved **before the socket exists** and booked afterwards. The ceiling and the tariff come
//! from the approval, so a later stage cannot declare a cheaper price or a wider cap.
//!
//! Reopening fails closed: an unreadable, reshaped or foreign ledger stops the cycle instead of
//! starting a fresh budget, and the creation marker next to the state turns a deleted ledger into
//! an explicit refusal rather than a silent reset. A request whose outcome produced no reported
//! usage keeps its reservation: an unknown bill may still arrive, so it must not reopen the money.
//!
//! The reserve is one request's own forward cost, priced on **that request**: the caller hands over
//! an upper bound on the tokens of the input it is about to send (the serialized request body, so
//! service messages and every field of the wire format are inside the number) and the ledger adds
//! one full answer at the frozen ceiling. A previous request's reported usage is evidence for the
//! report; it is never the bound of the next request, and it never widens one. The guarantee is client-side
//! over the **owner-declared** tariff: it assumes the endpoint's tokenizer yields at most one token
//! per byte of that input. A request that reports more input tokens than its own bound is a
//! violation the ledger records, and it stops the cycle, because the ceiling can no longer be
//! proven. Real billing still depends on the endpoint's own price and on anything sent outside this
//! client. See `docs/m9d-pilot.md`, section "Cycle ledger".

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::runs;

/// The state file's schema. A file this module did not write is never treated as an empty one.
/// Version 3 adds the cycle-wide actual-send quota (`max_requests`).
pub const CYCLE_SCHEMA_VERSION: u32 = 3;
pub const CYCLE_KIND: &str = "harness2.pilot-cycle";

/// A stable phrase so a caller can tell a cycle stop from an ordinary model failure or from the
/// per-process request cap.
pub const CYCLE_CAP_MARKER: &str = "жёсткий предел расходов цикла";

/// Nano-USD in one cent. Integer math decides whether a request may start.
pub const NANO_PER_CENT: u128 = 10_000_000;

/// How many decisions the state file keeps for evidence. The counters are the authority; the ring
/// is only what a reader can see without the journal.
const HISTORY_LIMIT: usize = 32;

/// The suffix of the state file, appended to the approval path.
pub const LEDGER_SUFFIX: &str = ".cycle.json";
/// The creation marker: its presence without a state file means the ledger was removed.
pub const MARKER_SUFFIX: &str = ".cycle.created";

/// True when `text` is a stop caused by the cycle ceiling rather than by the endpoint.
pub fn is_cycle_cap_stop(text: &str) -> bool {
    text.contains(CYCLE_CAP_MARKER)
}

/// The ledger that belongs to one owner approval: next to it, outside the workspace, and named
/// after it, so every stage of the same approval finds the same file without extra configuration.
pub fn ledger_path_for_approval(approval: &Path) -> PathBuf {
    let mut name = approval.as_os_str().to_os_string();
    name.push(LEDGER_SUFFIX);
    PathBuf::from(name)
}

/// The identity of one cycle: the frozen plan and the owner's grant. A later process holding a
/// different plan or a different approval is a different cycle and may not spend this ceiling.
pub fn cycle_id(plan_sha256: &str, approval_sha256: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{CYCLE_KIND}\0{plan_sha256}\0{approval_sha256}").as_bytes());
    format!("{:x}", hasher.finalize())
}

/// One recorded decision: what was reserved and how it ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CycleEvent {
    pub seq: u64,
    pub at: String,
    /// `reserved` while the request is in flight, then `ok`, `unknown`, `denied` or `overrun`
    /// (`overrun` is a settled request that reported more input tokens than the bound it reserved).
    pub outcome: String,
    #[serde(default)]
    pub purpose: String,
    /// The reservation in nano-USD, as a decimal string: JSON has no exact 128-bit number.
    pub reserved_nano: String,
    /// What the request was finally charged; absent until it settled.
    #[serde(default)]
    pub settled_nano: String,
}

/// One reservation that has not settled yet. Kept apart from the evidence ring so an in-flight
/// request is always findable, however long the ring is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InFlight {
    pub seq: u64,
    pub worst_nano: String,
    /// The input bound this reservation was priced on, in tokens. A settlement that reports more
    /// input tokens than this proves the bound wrong, so the cycle stops instead of pretending the
    /// ceiling still holds.
    #[serde(default)]
    pub input_tokens: String,
    pub purpose: String,
}

/// The state file. Every field is checked on open; a file that does not match the plan and the
/// approval in hand is a refusal, not a starting point.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CycleState {
    pub schema_version: u32,
    pub kind: String,
    pub cycle_id: String,
    pub created_at: String,
    /// Owner-declared ceiling of the whole cycle, in nano-USD, as a decimal string.
    pub cap_nano: String,
    /// How many actual HTTP sends the whole cycle may make. Counted before each socket and shared
    /// by every stage: a per-process counter is three separate limits, not one.
    pub max_requests: u64,
    pub input_nano_usd_per_token: u64,
    pub output_nano_usd_per_token: u64,
    /// The per-request answer ceiling the worst case is computed with.
    pub max_output_tokens: u64,
    pub next_seq: u64,
    pub requests: u64,
    pub settled: u64,
    /// Requests whose outcome was not a reported usage: their reservation is still counted.
    pub held_unknown: u64,
    pub denied: u64,
    /// Requests that reported more input tokens than the bound they reserved. Non-zero means the
    /// client's own upper bound was wrong, so the cycle stopped rather than claim the ceiling.
    pub overruns: u64,
    /// Money definitively charged, and money that is not available (in flight or unknown), as
    /// decimal nano-USD strings.
    pub spent_nano: String,
    pub held_nano: String,
    #[serde(default)]
    pub in_flight: Vec<InFlight>,
    #[serde(default)]
    pub history: Vec<CycleEvent>,
}

/// What one request is allowed to cost before it runs, and the identity needed to settle it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CycleReservation {
    pub seq: u64,
    pub worst_nano: u128,
    /// The input bound this reservation was priced on: a settlement reporting more input tokens
    /// than this proves the bound wrong.
    pub input_tokens: u64,
}

/// What became of the request a reservation was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CycleOutcome {
    /// The endpoint reported tokens. The charge is the larger of the declared price and the
    /// reported one, so a reported price cannot lower the bill under the declared tariff.
    Known {
        prompt_tokens: u64,
        completion_tokens: u64,
        reported_nano: Option<u128>,
    },
    /// No usable usage: the request may still have been billed, so the reservation stays held.
    Unknown,
}

/// The numbers a caller may publish as evidence. Derived, never authoritative.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CycleView {
    pub cycle_id: String,
    pub cap_nano: u128,
    pub max_requests: u64,
    pub spent_nano: u128,
    pub held_nano: u128,
    pub requests: u64,
    pub settled: u64,
    pub held_unknown: u64,
    pub denied: u64,
    /// Requests whose reported input exceeded the bound they reserved. Non-zero means the client
    /// saw its own bound proven wrong, so the enforcement is not a proof for that cycle.
    pub overruns: u64,
}

/// The same numbers in the shape the manifests publish: exact integers as decimal strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CycleReport {
    pub cycle_id: String,
    pub cap_nano: String,
    /// Absent on a bundle written before the cycle-wide send quota existed.
    #[serde(default)]
    pub max_requests: u64,
    pub spent_nano: String,
    pub held_nano: String,
    pub requests: u64,
    pub settled: u64,
    pub held_unknown: u64,
    pub denied: u64,
    /// Absent on a bundle written before the field existed; "no overrun was recorded" is then the
    /// honest reading, and `verify` still checks the rest of the block.
    #[serde(default)]
    pub overruns: u64,
}

impl CycleView {
    pub fn report(&self) -> CycleReport {
        CycleReport {
            cycle_id: self.cycle_id.clone(),
            cap_nano: self.cap_nano.to_string(),
            max_requests: self.max_requests,
            spent_nano: self.spent_nano.to_string(),
            held_nano: self.held_nano.to_string(),
            requests: self.requests,
            settled: self.settled,
            held_unknown: self.held_unknown,
            denied: self.denied,
            overruns: self.overruns,
        }
    }
}

/// The ledger a process holds open. Every decision re-reads the state under the file lock, so two
/// processes racing for the same money cannot both win.
#[derive(Debug)]
pub struct CycleBudget {
    path: PathBuf,
    lock_path: PathBuf,
    cycle_id: String,
    cap_nano: u128,
    max_requests: u64,
    input_nano_usd_per_token: u64,
    output_nano_usd_per_token: u64,
    max_output_tokens: u64,
}

impl CycleBudget {
    /// `prepare`'s door: create the ledger once, then resume the same one on every later prepare.
    /// The marker is what makes a deleted ledger a refusal instead of a silent reset.
    pub fn mint_or_resume(
        path: &Path,
        cycle_id: &str,
        cap_nano: u128,
        max_requests: u64,
        input_nano_usd_per_token: u64,
        output_nano_usd_per_token: u64,
        max_output_tokens: u64,
    ) -> Result<(CycleBudget, bool), String> {
        check_numbers(
            cap_nano,
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
        )?;
        let budget = CycleBudget::new(
            path,
            cycle_id,
            cap_nano,
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
        );
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(format!(
                        "cycle ledger {}: expected a regular file, not a symlink or directory",
                        path.display()
                    ));
                }
                // A ledger that already exists is resumed, never reset: its cap and tariff are the
                // ones the money was first reserved under.
                let state = budget.read_state()?;
                budget.verify_header(&state)?;
                return Ok((budget, false));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cycle ledger {}: {err}", path.display())),
        }
        let marker = budget.marker_path();
        if std::fs::symlink_metadata(&marker).is_ok() {
            return Err(format!(
                "cycle ledger {} is missing while its creation marker {} exists: the state of this \
                 cycle was removed, and a removed ledger must not open a fresh budget. A new cycle \
                 needs a new owner approval",
                path.display(),
                marker.display()
            ));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("cycle ledger {}: {err}", parent.display()))?;
        }
        let state = CycleState {
            schema_version: CYCLE_SCHEMA_VERSION,
            kind: CYCLE_KIND.to_string(),
            cycle_id: cycle_id.to_string(),
            created_at: runs::rfc3339_now(),
            cap_nano: cap_nano.to_string(),
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
            next_seq: 0,
            requests: 0,
            settled: 0,
            held_unknown: 0,
            denied: 0,
            overruns: 0,
            spent_nano: 0.to_string(),
            held_nano: 0.to_string(),
            in_flight: Vec::new(),
            history: Vec::new(),
        };
        budget.with_lock(|| {
            budget.write_state(&state)?;
            budget.write_marker(cycle_id)
        })?;
        Ok((budget, true))
    }

    /// Every later stage's door: the ledger must exist and must be this cycle's. Absent,
    /// unreadable, reshaped or written for another plan or price is a refusal.
    pub fn open(
        path: &Path,
        cycle_id: &str,
        cap_nano: u128,
        max_requests: u64,
        input_nano_usd_per_token: u64,
        output_nano_usd_per_token: u64,
        max_output_tokens: u64,
    ) -> Result<CycleBudget, String> {
        check_numbers(
            cap_nano,
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
        )?;
        let meta = std::fs::symlink_metadata(path).map_err(|err| {
            format!(
                "cycle ledger {} is not readable ({err}): a pilot cycle cannot continue without \
                 its ledger, and a missing ledger is not a fresh budget",
                path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "cycle ledger {}: expected a regular file, not a symlink or directory",
                path.display()
            ));
        }
        let budget = CycleBudget::new(
            path,
            cycle_id,
            cap_nano,
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
        );
        let state = budget.read_state()?;
        budget.verify_header(&state)?;
        Ok(budget)
    }

    fn new(
        path: &Path,
        cycle_id: &str,
        cap_nano: u128,
        max_requests: u64,
        input_nano_usd_per_token: u64,
        output_nano_usd_per_token: u64,
        max_output_tokens: u64,
    ) -> CycleBudget {
        CycleBudget {
            path: path.to_path_buf(),
            lock_path: path.with_extension("cycle.lock"),
            cycle_id: cycle_id.to_string(),
            cap_nano,
            max_requests,
            input_nano_usd_per_token,
            output_nano_usd_per_token,
            max_output_tokens,
        }
    }

    /// Where the state lives. Evidence names it; the CLI never prints its contents.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The owner's ceiling for the whole cycle, in nano-USD.
    pub fn cap_nano(&self) -> u128 {
        self.cap_nano
    }

    /// How many actual HTTP sends the whole cycle may make.
    pub fn max_requests(&self) -> u64 {
        self.max_requests
    }

    /// The frozen per-request answer ceiling. The request body asks for exactly this, so the
    /// output side of the reserve is the output side the endpoint is allowed to generate.
    pub fn max_output_tokens(&self) -> u32 {
        u32::try_from(self.max_output_tokens).unwrap_or(u32::MAX)
    }

    /// The declared price of one request's measured tokens.
    pub fn declared_nano(&self, prompt_tokens: u64, completion_tokens: u64) -> u128 {
        u128::from(prompt_tokens) * u128::from(self.input_nano_usd_per_token)
            + u128::from(completion_tokens) * u128::from(self.output_nano_usd_per_token)
    }

    /// One request's forward cost: its own confirmed input bound plus one full answer at the
    /// declared price. The input side is a bound for **this** request, handed over by the sender,
    /// not a value observed on an earlier one.
    pub fn worst_case_nano(&self, input_tokens: u64) -> u128 {
        u128::from(input_tokens) * u128::from(self.input_nano_usd_per_token)
            + u128::from(self.max_output_tokens) * u128::from(self.output_nano_usd_per_token)
    }

    /// Reserve one actual send of the request that is about to go out, or refuse before any socket
    /// exists. The shared counter is checked first: once the cycle has made `max_requests` sends,
    /// the next one is refused whatever stage the process belongs to, so `probe`, `run` and
    /// `next-task` cannot each spend the plan's whole allowance. `input_tokens` is the sender's own
    /// upper bound for that request's input; an unconfirmed bound (zero) is a refusal, because a
    /// request that cannot be priced cannot be sent. The refusal carries [`CYCLE_CAP_MARKER`], so
    /// the caller stops the iteration instead of treating it as an ordinary model failure.
    pub fn reserve(&self, input_tokens: u64, purpose: &str) -> Result<CycleReservation, String> {
        if input_tokens == 0 {
            return Err(
                "cycle ledger: the request's input bound is zero — a request whose input cannot be \
                 bounded is not sent, because its cost cannot be reserved"
                    .to_string(),
            );
        }
        self.with_lock(|| {
            let mut state = self.read_state()?;
            self.verify_header(&state)?;
            if state.overruns > 0 {
                return Err(format!(
                    "{CYCLE_CAP_MARKER}: this cycle already had a request whose reported input \
                     exceeded the bound it was reserved with ({} overrun(s)); its ceiling is no \
                     longer proven, so the request was not started",
                    state.overruns
                ));
            }
            let worst_nano = self.worst_case_nano(input_tokens);
            if state.requests >= self.max_requests {
                state.denied += 1;
                state.history.push(CycleEvent {
                    seq: state.next_seq,
                    at: runs::rfc3339_now(),
                    outcome: "denied".to_string(),
                    purpose: purpose.to_string(),
                    reserved_nano: worst_nano.to_string(),
                    settled_nano: String::new(),
                });
                trim_history(&mut state.history);
                self.write_state(&state)?;
                return Err(format!(
                    "{CYCLE_CAP_MARKER}: the cycle's send quota is exhausted: {} actual send(s) \
                     already reserved against max_requests={} — the next request was not started",
                    state.requests, self.max_requests
                ));
            }
            let spent = self.parse_nano(&state.spent_nano, "spent_nano")?;
            let held = self.parse_nano(&state.held_nano, "held_nano")?;
            if spent + held + worst_nano > self.cap_nano {
                state.denied += 1;
                state.history.push(CycleEvent {
                    seq: state.next_seq,
                    at: runs::rfc3339_now(),
                    outcome: "denied".to_string(),
                    purpose: purpose.to_string(),
                    reserved_nano: worst_nano.to_string(),
                    settled_nano: String::new(),
                });
                trim_history(&mut state.history);
                self.write_state(&state)?;
                return Err(format!(
                    "{CYCLE_CAP_MARKER}: cycle ceiling {} nano-USD would be exceeded by the next \
                     request: {spent} nano-USD is charged and {held} nano-USD is held (in flight or \
                     settled unknown), while this request's worst case is {worst_nano} nano-USD \
                     (its {input_tokens} input tokens at the declared input price plus {max} \
                     output tokens at the declared output price); the request was not started",
                    self.cap_nano,
                    max = self.max_output_tokens,
                ));
            }
            let seq = state.next_seq;
            state.next_seq += 1;
            state.requests += 1;
            state.held_nano = (held + worst_nano).to_string();
            state.in_flight.push(InFlight {
                seq,
                worst_nano: worst_nano.to_string(),
                input_tokens: input_tokens.to_string(),
                purpose: purpose.to_string(),
            });
            state.history.push(CycleEvent {
                seq,
                at: runs::rfc3339_now(),
                outcome: "reserved".to_string(),
                purpose: purpose.to_string(),
                reserved_nano: worst_nano.to_string(),
                settled_nano: String::new(),
            });
            trim_history(&mut state.history);
            self.write_state(&state)?;
            Ok(CycleReservation {
                seq,
                worst_nano,
                input_tokens,
            })
        })
    }

    /// Book the outcome of a reservation. `Known` replaces the reservation with what the request
    /// cost; `Unknown` keeps the money held, because the provider may have billed a request whose
    /// answer never arrived. Both are idempotent per `seq`.
    pub fn settle(&self, reservation: &CycleReservation, outcome: CycleOutcome) {
        let _ = self.with_lock(|| {
            let mut state = self.read_state()?;
            self.verify_header(&state)?;
            let seq = reservation.seq;
            let Some(index) = state.in_flight.iter().position(|entry| entry.seq == seq) else {
                // Already settled, or evicted: nothing is charged twice.
                return Ok(());
            };
            let held_nano = self.parse_nano(&state.held_nano, "held_nano")?;
            let remaining = held_nano.saturating_sub(reservation.worst_nano);
            let bucket = state.history.iter_mut().find(|event| event.seq == seq);
            match outcome {
                CycleOutcome::Known {
                    prompt_tokens,
                    completion_tokens,
                    reported_nano,
                } => {
                    let declared = self.declared_nano(prompt_tokens, completion_tokens);
                    let charged = declared.max(reported_nano.unwrap_or(0));
                    // A request that reported more input tokens than its own bound proves the
                    // bound wrong. The charge is booked and the fact is recorded; the cycle is
                    // over, because its ceiling can no longer be claimed as proven.
                    let overrun = prompt_tokens > reservation.input_tokens;
                    state.in_flight.remove(index);
                    state.held_nano = remaining.to_string();
                    let spent = self.parse_nano(&state.spent_nano, "spent_nano")?;
                    state.spent_nano = spent.saturating_add(charged).to_string();
                    state.settled += 1;
                    if overrun {
                        state.overruns += 1;
                    }
                    let outcome_name = if overrun { "overrun" } else { "ok" };
                    if let Some(event) = bucket {
                        event.outcome = outcome_name.to_string();
                        event.settled_nano = charged.to_string();
                    } else {
                        state.history.push(CycleEvent {
                            seq,
                            at: runs::rfc3339_now(),
                            outcome: outcome_name.to_string(),
                            purpose: String::new(),
                            reserved_nano: reservation.worst_nano.to_string(),
                            settled_nano: charged.to_string(),
                        });
                        trim_history(&mut state.history);
                    }
                }
                CycleOutcome::Unknown => {
                    state.in_flight.remove(index);
                    // The reservation is deliberately not returned: the bill may still arrive.
                    state.held_unknown += 1;
                    if let Some(event) = bucket {
                        event.outcome = "unknown".to_string();
                    }
                }
            }
            self.write_state(&state)
        });
    }

    /// Charged, held, refused and counted so far — what the manifests publish, so a later stage
    /// can be compared with the ledger without reading a path by hand.
    pub fn view(&self) -> CycleView {
        let state = self.read_state().and_then(|state| {
            self.verify_header(&state)?;
            Ok(state)
        });
        match state {
            Ok(state) => CycleView {
                cycle_id: state.cycle_id,
                cap_nano: self
                    .parse_nano(&state.cap_nano, "cap_nano")
                    .unwrap_or(self.cap_nano),
                max_requests: state.max_requests,
                spent_nano: self
                    .parse_nano(&state.spent_nano, "spent_nano")
                    .unwrap_or(0),
                held_nano: self
                    .parse_nano(&state.held_nano, "held_nano")
                    .unwrap_or(self.cap_nano),
                requests: state.requests,
                settled: state.settled,
                held_unknown: state.held_unknown,
                denied: state.denied,
                overruns: state.overruns,
            },
            // An unreadable ledger is reported as fully held, never as an empty one.
            Err(_) => CycleView {
                cycle_id: self.cycle_id.clone(),
                cap_nano: self.cap_nano,
                max_requests: self.max_requests,
                spent_nano: 0,
                held_nano: self.cap_nano,
                ..CycleView::default()
            },
        }
    }

    fn marker_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(MARKER_SUFFIX);
        PathBuf::from(name)
    }

    fn parse_nano(&self, value: &str, field: &str) -> Result<u128, String> {
        value.parse::<u128>().map_err(|_| {
            format!(
                "cycle ledger {}: {field}={value:?} is not a decimal nano-USD amount — the state \
                 is corrupt and no budget is opened from it",
                self.path.display()
            )
        })
    }

    fn verify_header(&self, state: &CycleState) -> Result<(), String> {
        if state.schema_version != CYCLE_SCHEMA_VERSION {
            return Err(format!(
                "cycle ledger {}: schema_version={} unsupported (expected {CYCLE_SCHEMA_VERSION})",
                self.path.display(),
                state.schema_version
            ));
        }
        if state.kind != CYCLE_KIND {
            return Err(format!(
                "cycle ledger {}: kind `{}` is not `{CYCLE_KIND}`",
                self.path.display(),
                state.kind
            ));
        }
        if state.cycle_id != self.cycle_id {
            return Err(format!(
                "cycle ledger {} belongs to cycle {}, not to the plan and approval in hand: a \
                 different plan or an edited approval is a different cycle and cannot spend this \
                 one's ceiling",
                self.path.display(),
                state.cycle_id
            ));
        }
        let cap = self.parse_nano(&state.cap_nano, "cap_nano")?;
        if cap != self.cap_nano {
            return Err(format!(
                "cycle ledger {}: the recorded ceiling {cap} nano-USD is not the one in hand {} — \
                 the grant cannot be widened or narrowed mid-cycle",
                self.path.display(),
                self.cap_nano
            ));
        }
        if state.max_requests != self.max_requests {
            return Err(format!(
                "cycle ledger {}: the recorded send quota {} is not the one in hand {} — the whole \
                 cycle must keep the quota it started with",
                self.path.display(),
                state.max_requests,
                self.max_requests
            ));
        }
        if state.input_nano_usd_per_token != self.input_nano_usd_per_token
            || state.output_nano_usd_per_token != self.output_nano_usd_per_token
        {
            return Err(format!(
                "cycle ledger {}: the recorded price {}/{} nano-USD per token is not the one in \
                 hand {}/{} — a cycle cannot change its tariff halfway",
                self.path.display(),
                state.input_nano_usd_per_token,
                state.output_nano_usd_per_token,
                self.input_nano_usd_per_token,
                self.output_nano_usd_per_token
            ));
        }
        if state.max_output_tokens != self.max_output_tokens {
            return Err(format!(
                "cycle ledger {}: the recorded answer ceiling {} is not the one in hand {}",
                self.path.display(),
                state.max_output_tokens,
                self.max_output_tokens
            ));
        }
        Ok(())
    }

    fn read_state(&self) -> Result<CycleState, String> {
        let bytes = std::fs::read(&self.path).map_err(|err| {
            format!(
                "cycle ledger {}: {err} — a missing or unreadable ledger is not a fresh budget",
                self.path.display()
            )
        })?;
        serde_json::from_slice(&bytes).map_err(|err| {
            format!(
                "cycle ledger {}: {err} — the state is corrupt and no budget is opened from it",
                self.path.display()
            )
        })
    }

    fn write_state(&self, state: &CycleState) -> Result<(), String> {
        let text = serde_json::to_string_pretty(state)
            .map_err(|err| format!("cycle ledger {}: {err}", self.path.display()))?;
        write_private_file(&self.path, &format!("{text}\n"))
    }

    fn write_marker(&self, cycle_id: &str) -> Result<(), String> {
        let marker = self.marker_path();
        write_private_file(
            &marker,
            &format!(
                "{{\"cycle_id\":\"{cycle_id}\",\"at\":\"{}\"}}\n",
                runs::rfc3339_now()
            ),
        )
    }

    /// Hold the cycle's one lock across a read-modify-write. `File::lock` is exclusive and
    /// process-wide, so a concurrent sender waits here instead of overdrawing the ceiling.
    fn with_lock<T>(&self, body: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock: File = options
            .open(&self.lock_path)
            .map_err(|err| format!("cycle ledger {}: {err}", self.lock_path.display()))?;
        lock.lock().map_err(|err| {
            format!(
                "cycle ledger {}: cannot take the lock ({err}); a money decision needs it",
                self.lock_path.display()
            )
        })?;
        let result = body();
        let _ = lock.unlock();
        result
    }
}

/// A reservation held by an in-flight request. Dropped without an explicit settle it stays held:
/// a request whose outcome nobody saw may still be billed.
#[derive(Debug)]
pub struct CycleReservationHandle<'a> {
    budget: &'a CycleBudget,
    reservation: CycleReservation,
    settled: bool,
}

impl<'a> CycleReservationHandle<'a> {
    pub fn new(budget: &'a CycleBudget, reservation: CycleReservation) -> Self {
        CycleReservationHandle {
            budget,
            reservation,
            settled: false,
        }
    }

    /// The sequence number, for the journal.
    pub fn seq(&self) -> u64 {
        self.reservation.seq
    }

    /// Book a known outcome and stop holding the reservation.
    pub fn settle(&mut self, outcome: CycleOutcome) {
        self.settled = true;
        self.budget.settle(&self.reservation, outcome);
    }
}

impl Drop for CycleReservationHandle<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.budget.settle(&self.reservation, CycleOutcome::Unknown);
        }
    }
}

fn check_numbers(
    cap_nano: u128,
    max_requests: u64,
    input_nano_usd_per_token: u64,
    output_nano_usd_per_token: u64,
    max_output_tokens: u64,
) -> Result<(), String> {
    if cap_nano == 0 {
        return Err(
            "cycle ledger: the cycle ceiling is zero — a cycle that may spend nothing should not \
             be prepared"
                .to_string(),
        );
    }
    if max_requests == 0 {
        return Err(
            "cycle ledger: the cycle's send quota is zero — a cycle that may send nothing should \
             not be prepared"
                .to_string(),
        );
    }
    if input_nano_usd_per_token == 0 || output_nano_usd_per_token == 0 {
        return Err(
            "cycle ledger: the owner-declared price is zero or absent — a reservation needs a \
             forward price, and an unknown tariff must not open a budget"
                .to_string(),
        );
    }
    if max_output_tokens == 0 {
        return Err(
            "cycle ledger: the per-request answer ceiling is unknown — the worst case of a request \
             cannot be bounded without it"
                .to_string(),
        );
    }
    Ok(())
}

/// Mode 0600 and an atomic rename: the ledger is owner state, not a project file.
fn write_private_file(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|err| format!("cycle ledger {}: {err}", tmp.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|err| format!("cycle ledger {}: {err}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|err| format!("cycle ledger {}: {err}", path.display()))
}

fn trim_history(history: &mut Vec<CycleEvent>) {
    if history.len() > HISTORY_LIMIT {
        let excess = history.len() - HISTORY_LIMIT;
        history.drain(..excess);
    }
}

/// The face the CLI prints: one line, no path, no key.
pub fn line(view: &CycleView) -> String {
    format!(
        "cycle {:.4}¢ of {:.4}¢ spent, {:.4}¢ held, {} of {} sends ({} settled, {} unknown, {} \
         refused, {} overrun)",
        view.spent_nano as f64 / 1e7,
        view.cap_nano as f64 / 1e7,
        view.held_nano as f64 / 1e7,
        view.requests,
        view.max_requests,
        view.settled,
        view.held_unknown,
        view.denied,
        view.overruns,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "harness2-cycle-budget-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// One nano per token on both sides and 1 000-token answers: a request whose input bound is
    /// 500 tokens reserves 1 500 nano.
    fn mint(dir: &Path, cap_nano: u128) -> CycleBudget {
        CycleBudget::mint_or_resume(
            &dir.join("approval.json.cycle.json"),
            "cycle-under-test",
            cap_nano,
            1_000_000,
            1,
            1,
            1_000,
        )
        .expect("mint")
        .0
    }

    fn known(prompt_tokens: u64, completion_tokens: u64) -> CycleOutcome {
        CycleOutcome::Known {
            prompt_tokens,
            completion_tokens,
            reported_nano: None,
        }
    }

    #[test]
    fn the_worst_case_is_this_requests_own_input_plus_one_full_answer() {
        let dir = scratch("worst-case");
        let budget = mint(&dir, NANO_PER_CENT * 100);
        assert_eq!(
            budget.worst_case_nano(4_000),
            5_000,
            "a 4 000-token input bound plus one full 1 000-token answer, one nano each"
        );
        // The very first request of a cycle is priced on its own input, not on a "previous" one
        // that does not exist: there is no discount for being first.
        let first = budget.reserve(4_000, "pilot:probe:base").expect("fits");
        assert_eq!(
            first.worst_nano, 5_000,
            "the first request reserves its own input plus a full answer"
        );
    }

    #[test]
    fn an_unbounded_request_is_refused_instead_of_being_priced_as_free() {
        let dir = scratch("unbounded");
        let budget = mint(&dir, NANO_PER_CENT * 100);
        let error = budget
            .reserve(0, "pilot:probe:base")
            .expect_err("an input bound of zero is no bound");
        assert!(error.contains("input bound is zero"), "{error}");
        assert_eq!(budget.view().requests, 0, "nothing was counted as sent");
    }

    #[test]
    fn reservations_accumulate_and_a_second_request_with_a_larger_input_is_refused() {
        let dir = scratch("accumulate");
        // 2 500 nano. The first request bounds its input at 500 tokens and reserves 1 500; a
        // second request whose input grew to 1 000 tokens would need 2 000 more and cannot start.
        let budget = mint(&dir, 2_500);
        let first = budget.reserve(500, "pilot:probe:base").expect("first fits");
        assert_eq!(first.seq, 0);
        budget.settle(&first, known(500, 100));
        let error = budget
            .reserve(1_000, "pilot:probe:base")
            .expect_err("the grown input cannot start");
        assert!(error.contains(CYCLE_CAP_MARKER), "{error}");
        assert!(error.contains("the request was not started"), "{error}");
        assert!(error.contains("1 000 input tokens") || error.contains("1000 input tokens"));
        let view = budget.view();
        assert_eq!(
            view.spent_nano, 600,
            "500 input + 100 output tokens, one nano each"
        );
        assert_eq!(view.held_nano, 0);
        assert_eq!(view.denied, 1);
        assert_eq!(view.requests, 1, "the refused request was never counted");
        assert_eq!(view.settled, 1);

        // A second request that fits on its own smaller input still goes through: the refusal is
        // about this request's bound, not a blanket stop.
        let second = budget.reserve(300, "pilot:probe:base").expect("fits");
        budget.settle(&second, known(300, 100));
        assert_eq!(budget.view().spent_nano, 1_000);
    }

    #[test]
    fn the_shared_send_quota_refuses_the_request_after_the_cycle_limit() {
        let dir = scratch("send-quota");
        let path = dir.join("approval.json.cycle.json");
        let budget = CycleBudget::mint_or_resume(&path, "cycle-a", 100_000, 2, 1, 1, 1_000)
            .expect("mint")
            .0;
        let first = budget.reserve(1, "pilot:probe:base").expect("first send");
        budget.settle(&first, known(1, 1));
        let second = budget.reserve(1, "pilot:run:origin").expect("second send");
        budget.settle(&second, known(1, 1));
        let error = budget
            .reserve(1, "pilot:next-task")
            .expect_err("the third send is over the cycle's quota");
        assert!(error.contains(CYCLE_CAP_MARKER), "{error}");
        assert!(error.contains("send quota is exhausted"), "{error}");
        let view = budget.view();
        assert_eq!(view.requests, 2, "only the two admitted sends were counted");
        assert_eq!(view.max_requests, 2);
        assert_eq!(view.denied, 1);
        // The refusal is persistent: a later stage opening the same ledger sees the same quota.
        let later = CycleBudget::open(&path, "cycle-a", 100_000, 2, 1, 1, 1_000).expect("open");
        assert!(
            later
                .reserve(1, "pilot:next-task")
                .expect_err("the quota is not reset by a new handle")
                .contains("send quota is exhausted")
        );
        assert_eq!(later.view().requests, 2);
    }

    #[test]
    fn a_later_stage_cannot_widen_the_shared_send_quota_mid_cycle() {
        let dir = scratch("send-quota-header");
        let path = dir.join("approval.json.cycle.json");
        CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 2, 1, 1, 1_000).expect("mint");
        let wider = CycleBudget::open(&path, "cycle-a", 20_000, 3, 1, 1, 1_000)
            .expect_err("a wider send quota is refused");
        assert!(wider.contains("recorded send quota"), "{wider}");
    }

    #[test]
    fn a_settled_request_that_reports_more_input_than_its_bound_stops_the_cycle() {
        let dir = scratch("overrun");
        let budget = mint(&dir, NANO_PER_CENT * 100);
        let reservation = budget.reserve(100, "pilot:run:origin").expect("fits");
        // The endpoint says the input was larger than the bound the client reserved on.
        budget.settle(&reservation, known(150, 10));
        let view = budget.view();
        assert_eq!(view.overruns, 1, "{view:?}");
        assert_eq!(
            view.spent_nano, 160,
            "the real number is charged, not the bound"
        );
        let error = budget
            .reserve(100, "pilot:run:origin")
            .expect_err("a proven-wrong bound cannot keep funding requests");
        assert!(error.contains(CYCLE_CAP_MARKER), "{error}");
        assert!(error.contains("overrun"), "{error}");
    }

    #[test]
    fn an_unknown_outcome_keeps_its_reservation_instead_of_reopening_the_money() {
        let dir = scratch("unknown");
        // Exactly one request's bound: 1 000-token answer plus its own 1-token input.
        let budget = mint(&dir, 1_001);
        let reservation = budget.reserve(1, "pilot:run:origin").expect("barely fits");
        // No usage arrived: the request may have been billed, so the reservation stays held.
        budget.settle(&reservation, CycleOutcome::Unknown);
        let view = budget.view();
        assert_eq!(
            view.spent_nano, 0,
            "nothing is claimed that was not measured"
        );
        assert_eq!(
            view.held_nano,
            budget.worst_case_nano(1),
            "the reservation is not returned to the budget"
        );
        assert_eq!(view.held_unknown, 1);
        let error = budget
            .reserve(1, "pilot:run:origin")
            .expect_err("the held money is not reopened");
        assert!(error.contains(CYCLE_CAP_MARKER), "{error}");
    }

    #[test]
    fn a_reported_price_can_only_raise_the_charge_of_a_request() {
        let dir = scratch("reported");
        let budget = mint(&dir, 100_000);
        let reservation = budget.reserve(500, "pilot:run:origin").expect("fits");
        // Declared is 600 nano (500 + 100 tokens at one nano each); the endpoint reports 50 000.
        // The larger one is charged, so a cheap report cannot undercut the declared tariff.
        budget.settle(
            &reservation,
            CycleOutcome::Known {
                prompt_tokens: 500,
                completion_tokens: 100,
                reported_nano: Some(50_000),
            },
        );
        assert_eq!(budget.view().spent_nano, 50_000);
    }

    #[test]
    fn a_settle_is_idempotent_per_reservation() {
        let dir = scratch("idempotent");
        let budget = mint(&dir, 100_000);
        let reservation = budget.reserve(10, "client").expect("fits");
        let outcome = known(10, 5);
        budget.settle(&reservation, outcome);
        budget.settle(&reservation, outcome);
        let view = budget.view();
        assert_eq!(view.spent_nano, 15, "charged exactly once");
        assert_eq!(view.settled, 1);
    }

    #[test]
    fn a_second_process_with_another_plan_or_approval_cannot_spend_this_cycle() {
        let dir = scratch("identity");
        let path = dir.join("approval.json.cycle.json");
        let (created, fresh) =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1, 1, 1_000)
                .expect("mint");
        assert!(fresh);
        let error = CycleBudget::open(&path, "cycle-b", 20_000, 1_000_000, 1, 1, 1_000)
            .expect_err("another cycle is refused");
        assert!(error.contains("belongs to cycle"), "{error}");
        // The same identity resumes: minting sees the existing file and reuses it.
        let (resumed, fresh) =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1, 1, 1_000)
                .expect("resume");
        assert!(!fresh);
        assert_eq!(resumed.cap_nano(), created.cap_nano());
        created.reserve(1_000, "pilot:probe:base").expect("fits");
        let view = CycleBudget::open(&path, "cycle-a", 20_000, 1_000_000, 1, 1, 1_000)
            .expect("open")
            .view();
        assert_eq!(view.held_nano, 2_000, "a resumed cycle keeps its spending");
    }

    #[test]
    fn a_cheaper_price_or_a_different_ceiling_mid_cycle_is_refused() {
        let dir = scratch("header");
        let path = dir.join("approval.json.cycle.json");
        CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 1_000)
            .expect("mint");
        let cheaper = CycleBudget::open(&path, "cycle-a", 20_000, 1_000_000, 1, 1, 1_000)
            .expect_err("a cheaper tariff is refused");
        assert!(cheaper.contains("cannot change its tariff"), "{cheaper}");
        let wider = CycleBudget::open(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 2_000)
            .expect_err("a wider answer ceiling is refused");
        assert!(wider.contains("answer ceiling"), "{wider}");
        let roomier = CycleBudget::open(&path, "cycle-a", 40_000, 1_000_000, 1_000, 1_000, 1_000)
            .expect_err("a wider ceiling is refused");
        assert!(roomier.contains("cannot be widened"), "{roomier}");
    }

    #[test]
    fn missing_corrupt_or_reshaped_state_is_a_refusal_not_a_fresh_budget() {
        let dir = scratch("corrupt");
        let path = dir.join("approval.json.cycle.json");
        // Missing: open refuses and the message says a missing ledger is not a fresh budget.
        let missing = CycleBudget::open(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 1_000)
            .expect_err("a missing ledger is refused");
        assert!(missing.contains("not a fresh budget"), "{missing}");
        // Garbage: open refuses.
        std::fs::write(&path, "not json").expect("write");
        let corrupt = CycleBudget::open(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 1_000)
            .expect_err("a corrupt ledger is refused");
        assert!(corrupt.contains("corrupt"), "{corrupt}");
        let _ = std::fs::remove_file(&path);
        // A deleted ledger whose creation marker remains is a reset attempt, not a first run.
        let (_, fresh) =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 1_000)
                .expect("mint");
        assert!(fresh);
        std::fs::remove_file(&path).expect("delete the state");
        let reset =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 1_000)
                .expect_err("a removed ledger cannot be re-minted");
        assert!(reset.contains("creation marker"), "{reset}");
    }

    #[test]
    fn a_missing_price_or_answer_ceiling_does_not_mint_a_budget() {
        let dir = scratch("noprice");
        let path = dir.join("approval.json.cycle.json");
        let no_price =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 0, 1_000, 8_000)
                .expect_err("absent price is refused");
        assert!(no_price.contains("tariff"), "{no_price}");
        let no_ceiling =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 1_000_000, 1_000, 1_000, 0)
                .expect_err("absent answer ceiling is refused");
        assert!(no_ceiling.contains("answer ceiling"), "{no_ceiling}");
        let zero_cap =
            CycleBudget::mint_or_resume(&path, "cycle-a", 0, 1_000_000, 1_000, 1_000, 8_000)
                .expect_err("a zero ceiling is refused");
        assert!(zero_cap.contains("ceiling is zero"), "{zero_cap}");
        let zero_quota =
            CycleBudget::mint_or_resume(&path, "cycle-a", 20_000, 0, 1_000, 1_000, 8_000)
                .expect_err("a zero send quota is refused");
        assert!(zero_quota.contains("send quota is zero"), "{zero_quota}");
        assert!(!path.exists(), "no file is written by a refused mint");
    }

    #[test]
    fn concurrent_reservations_cannot_overdraw_the_cap() {
        let dir = scratch("concurrent");
        let path = dir.join("approval.json.cycle.json");
        // Every request reserves one full 1 000-nano answer plus its own 1-token input, so a
        // 6 000-nano cap admits exactly five concurrent senders and no more.
        CycleBudget::mint_or_resume(&path, "cycle-a", 6_000, 1_000_000, 1, 1, 1_000).expect("mint");
        let winners = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let path = path.clone();
            let winners = std::sync::Arc::clone(&winners);
            handles.push(std::thread::spawn(move || {
                let budget = CycleBudget::open(&path, "cycle-a", 6_000, 1_000_000, 1, 1, 1_000)
                    .expect("open");
                if budget.reserve(1, "client").is_ok() {
                    winners.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread");
        }
        assert_eq!(
            winners.load(std::sync::atomic::Ordering::SeqCst),
            5,
            "eight racing senders reserve exactly the five that fit"
        );
        let view = CycleBudget::open(&path, "cycle-a", 6_000, 1_000_000, 1, 1, 1_000)
            .expect("open")
            .view();
        assert!(view.held_nano <= 6_000, "{view:?}");
        assert_eq!(view.requests, 5);
    }

    #[test]
    fn a_held_reservation_survives_a_new_handle() {
        let dir = scratch("resume");
        let path = dir.join("approval.json.cycle.json");
        let first = CycleBudget::mint_or_resume(&path, "cycle-a", 100_000, 1_000_000, 1, 1, 1_000)
            .expect("mint")
            .0;
        first.reserve(10, "pilot:run:origin").expect("fits");
        // A later stage opens the same ledger and sees the money held by the earlier one.
        let second =
            CycleBudget::open(&path, "cycle-a", 100_000, 1_000_000, 1, 1, 1_000).expect("open");
        assert_eq!(second.view().held_nano, 1_010);
        assert_eq!(second.view().requests, 1);
    }

    #[test]
    fn an_unreadable_ledger_is_reported_as_fully_held() {
        let dir = scratch("unreadable");
        let path = dir.join("approval.json.cycle.json");
        let budget = CycleBudget::mint_or_resume(&path, "cycle-a", 100_000, 1_000_000, 1, 1, 1_000)
            .expect("mint")
            .0;
        std::fs::remove_file(&path).expect("delete the state");
        let view = budget.view();
        assert_eq!(view.held_nano, view.cap_nano, "{view:?}");
        assert_eq!(view.spent_nano, 0, "{view:?}");
    }
}
