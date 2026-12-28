/**
 * The only bridge between the WebUI and `harness serve` (API v1).
 *
 * Everything here is same-origin: the Rust server serves this bundle and the API, so no CORS
 * header is needed or wanted. Mutations carry the custom CSRF header the server requires.
 */

export type RunStatus =
  | "running"
  | "completed"
  | "failed"
  | "cancelled"
  | "unknown"

export type ToolVerdict = "allow" | "deny" | "ask"

/** The only two answers D3 accepts for one pending tool call. There is no persistent grant. */
export type PermissionDecision = "allow_once" | "deny"

export type PermissionResolved = {
  status: "resolved" | "already_resolved"
  run_id: string
  request_id: string
  decision: PermissionDecision
  /** The server journals the decision before it answers 200. */
  journal_committed: boolean
}

export type Health = {
  status: string
  api_version: string
  version: string
  project: string
  model: string
  provider: { configured: boolean }
  runs: { active: number; max_concurrent: number }
  webui: { built: boolean }
}

export type RunSummary = {
  run_id: string
  title: string
  preview: string
  status: RunStatus
  created_at: string
  updated_at: string
  step_count: number
  event_count: number
  hit_cap: boolean
  error?: string | null
  /** The dialogue this turn belongs to; absent on a pre-D6 standalone run. */
  session_id?: string | null
  source: "api" | "cli"
}

export type SessionState = "readable" | "unreadable"

export type SessionSummary = {
  session_id: string
  title: string
  preview: string
  status: RunStatus | "idle" | "unreadable"
  created_at: string
  updated_at: string
  turn_count: number
  last_run_id: string | null
  /** A pre-D6 run: readable, but it has no dialogue history to continue. */
  legacy: boolean
  state: SessionState
  error?: string | null
}

export type SessionDetail = SessionSummary & {
  turns: RunSummary[]
}

export type RunEventPayload = {
  message?: string
  text?: string
  tool?: string
  summary?: string
  verdict?: ToolVerdict
  ran?: boolean
  output?: string
  arguments?: unknown
  final_text?: string
  steps?: number
  hit_cap?: boolean
  error?: string
  reason?: string
  request_id?: string
  preview?: string
  preview_truncated?: boolean
  deadline?: string
  timeout_seconds?: number
  decision?: PermissionDecision
  run_id?: string
}

export type RunEvent = {
  id: number
  run_id: string
  type: string
  seq: number
  ts: string
  payload: RunEventPayload
}

export type ChangeSource = "write" | "edit" | "bash" | "unknown"
export type ChangeKind = "added" | "modified" | "deleted" | "renamed" | "created"
export type Attribution = "exact" | "uncertain" | "unattributed"
export type OmittedReason = "sensitive" | "binary" | "too_large" | "unreadable"

export type FileChange = {
  path: string
  old_path?: string | null
  change: ChangeKind
  source: ChangeSource
  attribution: Attribution
  binary: boolean
  redacted: boolean
  sensitive: boolean
  size_before?: number | null
  size_after?: number | null
  lines_added: number
  lines_removed: number
  diff?: string | null
  diff_truncated: boolean
  omitted?: OmittedReason | null
  baseline_match?: boolean | null
  /** How many tracked write/edit calls folded into this card; absent in pre-R01 artifacts. */
  calls?: number
  /** Final-scan verdict; absent while the run is live. Additive R01 field. */
  verification?:
    | "matched"
    | "unverified"
    | "post_tool_modified"
    | "post_tool_deleted"
    | "post_tool_created"
    | null
  notes?: string[]
}

export type UnattributedChange = {
  path: string
  old_path?: string | null
  change: ChangeKind
  reason: "bash_untracked" | "external"
  size_before?: number | null
  size_after?: number | null
  binary: boolean
  sensitive: boolean
}

export type ChangesCoverage = {
  write_edit: "complete" | "partial" | "unavailable"
  bash: "not_used" | "untracked" | "unavailable"
  scan: "complete" | "partial" | "unavailable"
  external:
    | "none_detected"
    | "unknown"
    | "unattributed_bash_or_external"
    | "unattributed_external_excluded"
    | "unavailable"
  /** Additive R01 field: comparison of the expected end state with the final scan. */
  final_scan?: "pending" | "matched" | "partial" | "mismatch" | "unavailable"
}

export type ChangesSummary = {
  files: number
  attributed: number
  unattributed: number
  added: number
  modified: number
  deleted: number
  renamed: number
  binary: number
  redacted: number
  lines_added: number
  lines_removed: number
  truncated: boolean
}

export type RunChanges = {
  schema: "harness.changes.v1"
  run_id: string
  state: "running" | "final" | "interrupted" | "unavailable"
  reason?: string | null
  revision?: number
  updated_at?: string
  baseline?: {
    captured_at: string
    files: number
    complete: boolean
    truncated: boolean
  }
  coverage: ChangesCoverage
  limits?: Record<string, number>
  summary: Partial<ChangesSummary>
  files: FileChange[]
  unattributed: UnattributedChange[]
  notes: string[]
  errors: string[]
  truncated: boolean
  view?: {
    files_total: number
    files_shown: number
    unattributed_total: number
    unattributed_shown: number
    diff_truncated: boolean
    limits: Record<string, number>
  }
}

export type SubagentStep = {
  summary: string
  tool: string
  verdict: "allow" | "deny" | "ask"
  ran: boolean
  output: string
  output_truncated: boolean
  arguments: unknown
}

export type SubagentRecord = {
  schema: "harness.subagent.v1"
  id: string
  run_id: string
  role: string
  description: string
  task: string
  status: "running" | "completed" | "failed" | "cancelled" | "incomplete" | "interrupted"
  depth: number
  model: string
  tools: string[]
  started_at: string
  finished_at: string | null
  duration_ms: number | null
  step_count: number
  steps_truncated?: boolean
  steps: SubagentStep[]
  report: string | null
  report_truncated?: boolean
  error: string | null
  deliverable: string | null
  transcript?: string
}

export type RunSubagents = {
  schema: "harness.subagents.v1"
  run_id: string
  state: "ok" | "empty" | "partial" | "unavailable"
  reason?: string | null
  legacy_markdown?: boolean
  updated_at?: string
  summary: Partial<{
    total: number
    shown: number
    running: number
    completed: number
    failed: number
    cancelled: number
    incomplete: number
    interrupted: number
    steps: number
    duration_ms: number
    roles: string[]
  }>
  records: SubagentRecord[]
  errors: string[]
  notes?: string[]
  truncated: boolean
}

export type RunDetail = RunSummary & {
  message: string
  events: RunEvent[]
  last_seq: number
  /** True when `request.json` never carried a dialogue id (a CLI or pre-D6 run). */
  legacy?: boolean
}

export type RunCreated = {
  run_id: string
  created: boolean
  status: RunStatus
  session_id?: string | null
}

export class ApiError extends Error {
  status: number
  code: string | null

  constructor(message: string, status: number, code: string | null = null) {
    super(message)
    this.name = "ApiError"
    this.status = status
    this.code = code
  }
}

const API = "/api/v1"

async function call<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`${API}${path}`, {
    ...init,
    // The owner session lives in an HttpOnly cookie, so every call is same-origin with credentials.
    credentials: "same-origin",
    headers: {
      Accept: "application/json",
      ...(init?.headers ?? {}),
    },
  })
  if (!response.ok) {
    let detail = `${response.status} ${response.statusText}`
    let code: string | null = null
    try {
      const body = (await response.json()) as {
        error?: string | { code?: string; message?: string }
      }
      if (typeof body.error === "string") {
        detail = body.error
      } else {
        code = body.error?.code ?? null
        if (body.error?.message) {
          detail = body.error.message
        } else if (body.error?.code) {
          detail = body.error.code
        }
      }
    } catch {
      // The status line is enough when the body is not JSON.
    }
    throw new ApiError(detail, response.status, code)
  }
  return (await response.json()) as T
}

export function health(signal?: AbortSignal): Promise<Health> {
  return call<Health>("/health", { signal })
}

export async function listRuns(): Promise<RunSummary[]> {
  const body = await call<{ runs: RunSummary[] }>("/runs")
  return body.runs
}

export function getRun(runId: string): Promise<RunDetail> {
  return call<RunDetail>(`/runs/${encodeURIComponent(runId)}`)
}

export function createRun(
  message: string,
  idempotencyKey: string,
  sessionId?: string
): Promise<RunCreated> {
  return call<RunCreated>("/runs", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": idempotencyKey,
      "X-Harness-CSRF": "1",
    },
    body: JSON.stringify(
      sessionId ? { message, session_id: sessionId } : { message }
    ),
  })
}

export async function listSessions(): Promise<SessionSummary[]> {
  const body = await call<{ sessions: SessionSummary[] }>("/sessions")
  return body.sessions
}

export function createSession(): Promise<SessionSummary> {
  return call<SessionSummary>("/sessions", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Harness-CSRF": "1",
    },
    body: "{}",
  })
}

export function getSession(sessionId: string): Promise<SessionDetail> {
  return call<SessionDetail>(
    `/sessions/${encodeURIComponent(sessionId)}`
  )
}

export function cancelRun(
  runId: string
): Promise<{ status: string }> {
  return call<{ status: string }>(
    `/runs/${encodeURIComponent(runId)}/cancel`,
    {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Harness-CSRF": "1",
      },
      body: "{}",
    }
  )
}

/**
 * One decision for one pending call. The server owns the tool and arguments behind
 * `requestId`; the body names only the answer, so a client cannot substitute a different call.
 */
export function resolvePermission(
  runId: string,
  requestId: string,
  decision: PermissionDecision
): Promise<PermissionResolved> {
  return call<PermissionResolved>(
    `/runs/${encodeURIComponent(runId)}/permissions/${encodeURIComponent(requestId)}/resolve`,
    {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Harness-CSRF": "1",
      },
      body: JSON.stringify({ decision }),
    }
  )
}

export function getRunChanges(runId: string): Promise<RunChanges> {
  return call<RunChanges>(`/runs/${encodeURIComponent(runId)}/changes`)
}

export function getRunSubagents(runId: string): Promise<RunSubagents> {
  return call<RunSubagents>(`/runs/${encodeURIComponent(runId)}/subagents`)
}

export type StreamErrorPayload = {
  error?: string
  recoverable?: boolean
  last_seq?: number
}

const EVENT_TYPES = [
  "run.started",
  "run.note",
  "assistant.delta",
  "tool.completed",
  "permission.requested",
  "permission.resolved",
  "permission.suppressed",
  "run.completed",
  "run.failed",
  "run.cancelled",
  "stream.error",
  "changes.updated",
  "subagent.updated",
] as const

export const TERMINAL_EVENTS = new Set([
  "run.completed",
  "run.failed",
  "run.cancelled",
])

/**
 * Subscribes to the live journal. The browser reconnects with `Last-Event-ID` automatically, and
 * the server replays from the journal, so a reload or a dropped connection never loses a step.
 *
 * `stream.error` is an integrity signal, not a run event: the server refused to replay a journal
 * it cannot prove continuous. It carries no `id:` and no terminal state, so the caller must
 * reconcile with `getRun` instead of treating it as `run.failed`.
 */
export function subscribeRun(
  runId: string,
  after: number,
  onEvent: (event: RunEvent) => void,
  onStateChange?: (state: "open" | "error") => void,
  onStreamError?: (error: StreamErrorPayload) => void
): () => void {
  const source = new EventSource(
    `${API}/runs/${encodeURIComponent(runId)}/events?after=${after}`
  )
  const listeners: Array<[string, (event: MessageEvent) => void]> = []
  for (const type of EVENT_TYPES) {
    const listener = (message: MessageEvent) => {
      try {
        const parsed = JSON.parse(message.data as string) as
          | RunEvent
          | StreamErrorPayload
        if (type === "stream.error") {
          onStreamError?.(parsed as StreamErrorPayload)
          return
        }
        onEvent(parsed as RunEvent)
      } catch {
        // Ignore a frame we cannot parse; the detail endpoint stays authoritative.
      }
    }
    source.addEventListener(type, listener as EventListener)
    listeners.push([type, listener as (event: MessageEvent) => void])
  }
  source.onopen = () => onStateChange?.("open")
  source.onerror = () => onStateChange?.("error")
  return () => {
    for (const [type, listener] of listeners) {
      source.removeEventListener(type, listener as EventListener)
    }
    source.close()
  }
}

/* ------------------------------------------------------------------------------------------------
 * D5: undo. The list is read-only; a restore is a separate command that repeats the snapshot's
 * identity so a list that moved between preview and command fails closed instead of guessing.
 * ---------------------------------------------------------------------------------------------- */

export type UndoMechanism = "git" | "copies"

export type UndoSnapshot = {
  number: number
  snapshot_id: string
  storage_id: string
  mechanism: UndoMechanism
  when: string
  request: string
  valid: boolean
  invalid_reason: string | null
  run_id: string | null
  already_undone: boolean
  undone_at: string | null
  discards: number
}

export type UndoPreviewFile = {
  path: string
  action: "restore" | "remove"
}

export type UndoPreview = {
  restored: number
  removed: number
  /** Digest of the complete composition and the affected paths' current state. */
  preview_token: string
  files: UndoPreviewFile[]
  files_shown: number
  skipped_links: number
  truncated: boolean
  notes: string[]
}

export type UndoList = {
  schema: "harness.undo.v1"
  index_revision: string
  blocked_reason: "undo_in_progress" | "run_active" | "permission_pending" | null
  active_run_id: string | null
  snapshots: UndoSnapshot[]
}

export type UndoDiscards = {
  count: number
  snapshots: Array<{ snapshot_id: string; when: string; request: string }>
}

export type UndoSnapshotDetail = {
  schema: "harness.undo.v1"
  index_revision: string
  blocked_reason: "undo_in_progress" | "run_active" | "permission_pending" | null
  can_restore: boolean
  reason: string | null
  snapshot: UndoSnapshot
  preview: UndoPreview | null
  discards: UndoDiscards
}

export type RunUndoState =
  | "available"
  | "already_undone"
  | "unavailable"
  | "none"
  | "not_started"

export type RunUndo = {
  schema: "harness.undo.v1"
  run_id: string
  state: RunUndoState
  reason: string | null
  can_restore: boolean
  blocked_reason: "undo_in_progress" | "run_active" | "permission_pending" | null
  snapshot: UndoSnapshot | null
  preview: UndoPreview | null
  undo: Record<string, unknown> | null
}

export type UndoRestoreBody = {
  confirm: true
  expected_snapshot_id: string
  expected_storage_id: string
  expected_index_revision: string
  expected_preview_token: string
  expected_run_id?: string | null
}

export type UndoRestored = {
  schema: "harness.undo.v1"
  status: "restored"
  snapshot_id: string
  storage_id: string
  restored: number
  removed: number
  index_revision: string
  undo: Record<string, unknown>
}

export function listUndo(): Promise<UndoList> {
  return call<UndoList>("/undo")
}

export function getUndoSnapshot(snapshotId: string): Promise<UndoSnapshotDetail> {
  return call<UndoSnapshotDetail>(
    `/undo/${encodeURIComponent(snapshotId)}`
  )
}

export function restoreUndo(
  snapshotId: string,
  body: UndoRestoreBody
): Promise<UndoRestored> {
  return call<UndoRestored>(
    `/undo/${encodeURIComponent(snapshotId)}/restore`,
    {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Harness-CSRF": "1",
      },
      body: JSON.stringify(body),
    }
  )
}

export function getRunUndo(runId: string): Promise<RunUndo> {
  return call<RunUndo>(`/runs/${encodeURIComponent(runId)}/undo`)
}

/* ------------------------------------------------------------------------------------------------
 * M9-C: promotion. The trusted tree is written only here, only by an authenticated owner, and only
 * for a candidate that the server re-checked. Reads are GET; login and decisions need the CSRF
 * header. The screen never mints a session and never infers a successful write from a request.
 * ---------------------------------------------------------------------------------------------- */

export type PromotionVerdict = "PASS" | "FAIL" | "INCONCLUSIVE"

export type PromotionGate = {
  verdict: PromotionVerdict
  pass: boolean
  suite_id: string | null
  suite_version: string | null
  suite_sha256: string | null
  baseline_results_sha256: string | null
  candidate_results_sha256: string | null
  report_sha256: string | null
  unmeasured: string[]
  problems: string[]
}

export type PromotionEvidence = {
  kind: string
  path: string
  sha256: string
  bytes: number
}

export type PromotionRisk = { path: string; rule: string }

export type PromotionAcceptance = {
  status: "no" | "accepted" | "partial"
  at?: string | null
  via?: string | null
  problems: string[]
}

export type PromotionCandidate = {
  run: string
  title: string
  task: string
  created_at: string
  candidate_id: string
  baseline_id: string
  review_id: string
  verdict: PromotionVerdict
  acceptable: boolean
  high_risk: PromotionRisk[]
  refusal?: string | null
  acceptance: PromotionAcceptance
}

export type PromotionReview = PromotionCandidate & {
  root: string
  baseline_sha256: string
  candidate_sha256: string
  manifest_sha256: string
  instructions_sha256: string
  diff_sha256: string
  evidence_digest: string
  changes: string[]
  diff: string
  gate: PromotionGate
  evidence: PromotionEvidence[]
  owner: string
}

export type PromotionAuditEntry = {
  id: string
  at: string
  actor: string
  channel: "cli-tty" | "cli-stdin" | "webui"
  run: string
  review_id: string
  candidate_id: string
  baseline_id: string
  outcome:
    "approved" | "rejected" | "applied" | "already" | "partial" | "refused"
  line: string
  reason?: string | null
  high_risk: string[]
  /** The owner act this line records: Manual, Full Auto or WebUI. */
  surface?: string
  /** How the act was proven, e.g. `stdin-password`; never a credential. */
  via?: string | null
}

export type PromotionSession = {
  authenticated: boolean
  owner: string | null
  expires_at?: string | null
}

export type PromotionLoginResult = {
  authenticated: true
  owner: string
  expires_at: string
}

export type PromotionDecision = "approve" | "reject"

export type PromotionDecisionBody = {
  candidate_id: string
  review_id: string
  decision: PromotionDecision
  reason?: string
  /** Required by the server for a high-risk review and exactly equal to `review_id`. */
  confirm_high_risk?: string
}

export type PromotionOutcome = "applied" | "already" | "partial" | "rejected"

export type PromotionDecisionResult = {
  outcome: PromotionOutcome
  line: string
  review_id: string
  candidate_id: string
  audit_id: string
}

export function getPromotionSession(
  signal?: AbortSignal
): Promise<PromotionSession> {
  return call<PromotionSession>("/promotion/session", { signal })
}

/** Exchanges the one-time URL token for the owner's HttpOnly session cookie. */
export function promotionLogin(login: string): Promise<PromotionLoginResult> {
  return call<PromotionLoginResult>("/promotion/login", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Harness-CSRF": "1",
    },
    body: JSON.stringify({ login }),
  })
}

export async function listPromotionCandidates(): Promise<PromotionCandidate[]> {
  const body = await call<{ candidates: PromotionCandidate[] }>("/promotion")
  return body.candidates
}

export async function getPromotionReview(
  run: string
): Promise<PromotionReview> {
  const body = await call<{ review: PromotionReview }>(
    `/promotion/${encodeURIComponent(run)}`
  )
  return body.review
}

export function decidePromotion(
  run: string,
  body: PromotionDecisionBody
): Promise<PromotionDecisionResult> {
  return call<PromotionDecisionResult>(
    `/promotion/${encodeURIComponent(run)}/approve`,
    {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Harness-CSRF": "1",
      },
      body: JSON.stringify(body),
    }
  )
}

export async function listPromotionAudit(): Promise<PromotionAuditEntry[]> {
  const body = await call<{ entries: PromotionAuditEntry[] }>(
    "/promotion/audit"
  )
  return body.entries
}

/* ------------------------------------------------------------------------------------------------
 * M9-D: pilot evidence. Read-only by construction: the client has no apply, promote or approve
 * call. Each report comes from the CLI's own verifier; a damaged bundle is an error, not a row.
 * ---------------------------------------------------------------------------------------------- */

export type PilotCheck = {
  task: "origin" | "held_out" | "next" | string
  side: "base" | "candidate" | string
  tree_id: string
  root: string
  passed: boolean
  problems: string[]
  changed: string[]
  command?: {
    command: string
    status: number | null
    timed_out: boolean
    stdout: string
    stderr: string
  } | null
}

export type PilotPhase = {
  name: string
  status: string
  wall_ms: number
  requests: number
  tokens: number
  cost_usd: number
  cost_reported: boolean
  note: string
  evidence?: string | null
}

export type PilotUsage = {
  requests: number
  prompt_tokens: number
  completion_tokens: number
  tokens: number
  cost_usd: number
  cost_reported: boolean
}

export type PilotGate = {
  verdict: string
  note: string
  regressions: string[]
  failed_checks: string[]
}

export type PilotMetrics = {
  baseline_origin_passed: boolean
  candidate_origin_passed: boolean
  baseline_held_out_passed: boolean | null
  candidate_held_out_passed: boolean | null
  baseline_next_passed: boolean | null
  candidate_next_passed: boolean | null
  improvement_demonstrated: boolean
  transfer_demonstrated: boolean | null
  regressions: string[]
  overfit_gap: number | null
  false_improvement: string[]
  provenance_complete: boolean
  cases: number
  confidence: string
}

export type PilotQuarantine = { state: string; reason: string }

export type PilotNextTask = {
  task: string
  mode: string
  created_at: string
  checks: PilotCheck[]
  verdict: {
    primary: string
    origin: string
    held_out: string
    next: string
    transfer: string
    improvement_demonstrated: boolean
    gate_passed: boolean
    confidence: string
    notes: string[]
  }
  usage: PilotUsage
  limitations: string[]
}

export type PilotReport = {
  schema_version: number
  kind: string
  run_id: string
  pilot_id: string
  title: string
  mode: string
  status: string
  real_pilot: string
  plan_sha256: string
  base_tree: string
  candidate_tree: string | null
  origin: string
  held_out: string
  next: string
  primary: string
  transfer: string
  improvement_demonstrated: boolean
  gate_passed: boolean
  gate: PilotGate | null
  metrics: PilotMetrics | null
  checks: PilotCheck[]
  phases: PilotPhase[]
  usage: PilotUsage
  owner: {
    provider: string
    model: string
    endpoint: string
    approval_id: string
    approval_sha256: string
  } | null
  artifacts: number
  provenance_complete: boolean
  taint: string[]
  trust: string
  quarantine: PilotQuarantine
  limitations: string[]
  next_task: PilotNextTask | null
}

export type PilotVerify = {
  ok: boolean
  run_id: string
  checked_artifacts: number
  problems: string[]
}

export type PilotRunSummary = {
  run_id: string
  status: string
  mode?: string
  real_pilot?: string
  pilot_id?: string
  title?: string
  primary?: string
  transfer?: string
  origin?: string
  held_out?: string
  next?: string
  gate_passed?: boolean
  improvement_demonstrated?: boolean
  requests?: number
  tokens?: number
  cost_usd?: number
  artifacts?: number
  verified?: boolean
  error?: string
}

export async function listPilotRuns(): Promise<PilotRunSummary[]> {
  const body = await call<{ runs: PilotRunSummary[] }>("/pilot/runs")
  return body.runs
}

export async function getPilotRun(
  runId: string
): Promise<{ report: PilotReport; verify: PilotVerify }> {
  return call<{ report: PilotReport; verify: PilotVerify }>(
    `/pilot/runs/${encodeURIComponent(runId)}`
  )
}

/* ------------------------------------------------------------------------------------------------
 * LAB-R01: one read-only Laboratory over real M9-A/B/C/D artifacts. There is deliberately no
 * mutation, approval or promotion function in this client.
 * ---------------------------------------------------------------------------------------------- */

export type LaboratoryCounts = {
  runs: number
  /** Every M9-A manifest on disk, not only the measured page. */
  experiments: number
  /** How many of `experiments` the capped scan actually verified. */
  experiments_measured: number
  verified_experiments: number
  /** Manifests that say `verified` but whose evidence did not verify. */
  self_declared_verified_experiments: number
  inconclusive_experiments: number
  reviews: number
  quarantine: number
  pilot_runs: number
}

export type ImprovementMode = {
  schema_version: number
  mode: "MANUAL" | "FULL_AUTO" | string
  /** `unavailable` until the owner provisions a password; otherwise configured / active / paused
   * / rollback. */
  state: string
  configured: boolean
  policy_version: number | null
  allowed_surfaces: string[]
  limits: {
    promotions_per_task: number
    promotions_per_day: number
    max_concurrent: number
    max_wall_clock_secs: number
    min_free_disk_bytes: number
    max_changed_files: number
    max_changed_bytes: number
  }
  reason: string
  detail: string
}

export type LaboratoryOverview = {
  schema_version: number
  generated_at: string
  counts: LaboratoryCounts
  owner_gate: {
    state: "BLOCKED" | string
    trusted_write: boolean
    reason: string
  }
  /** M9-F read-only contract: Manual by default; Full Auto is the owner's password opt-in. */
  improvement_mode: ImprovementMode
  m9d_real: {
    state: "NOT_RUN" | "CLAIM_UNVERIFIED" | "LOCAL_EVIDENCE_CONSISTENT" | string
    /** Locally consistent bundles, not provider-attested runs. */
    local_evidence_consistent: number
    unverified_claims: number
    /** Compatibility field only; always 0 without provider attestation. */
    real_pilot_runs: number
    provider_verified_runs: number
    provider_attestation: "NOT_SUPPORTED" | string
    note: string
  }
  warnings: string[]
}

export type LaboratoryExperiment = {
  run_id: string
  plan_id: string | null
  title: string
  task: string | null
  created_at: string
  status: string
  verdict: { gate: string; report_sha256?: string | null }
  baseline_id: string
  candidate_id: string
  parent_candidate_id: string | null
  suite: { id: string; version: string; sha256: string } | null
  producer: {
    mode: string
    provider?: string | null
    model?: string | null
    requests: number
    tokens?: number | null
    cost?: number | null
  }
  budget: {
    limits: {
      time_secs: number
      files: number
      requests: number
      disk_bytes: number
      spend_cents: number
    }
    used: {
      time_secs: number
      files: number
      requests: number
      disk_bytes: number
      spend_cents: number
    }
  }
  taint: string[]
  evidence: number
  notes: string
  verified: boolean
  problems: string[]
  source: string
  plan?: {
    id?: string
    task?: string
    fixture?: string
    suite?: string | null
    proposals?: Array<{ zone: string; path: string }>
    probe?: { steps?: Array<{ op: string }> }
    budgets?: Record<string, number>
  } | null
  manifest?: Record<string, unknown> | null
}

export type LaboratoryExperimentList = {
  experiments: LaboratoryExperiment[]
  warnings: string[]
  source: string
  limit: number
  total: number
  measured: number
  truncated: boolean
}

/** The same cap/total shape for every capped Laboratory list. */
export type LaboratoryPage = {
  total: number
  measured: number
  truncated: boolean
  limit: number
}

export type LaboratoryReviews = LaboratoryPage & {
  reviews: PromotionCandidate[]
}

export type LaboratoryQuarantineList = LaboratoryPage & {
  schema_version: number
  entries: LaboratoryQuarantineEntry[]
}

export type LaboratoryQuarantineEntry = {
  candidate_id: string
  state: string
  source_run: string
  imported_at: string
  expires_at: string
  bytes: number
  files: number
  trust: string
  taint: string[]
  problems: string[]
}

export type LaboratoryQuarantineManifest = {
  schema_version: number
  candidate_id: string
  baseline_id: string
  candidate: { tree_id: string; files: Array<{ path: string; sha256: string }> }
  source: {
    run_id: string
    experiment_manifest_sha256: string
    experiment_status: string
    gate: string
    gate_report_sha256?: string | null
    suite?: { id: string; version: string; sha256: string } | null
    producer: { mode: string; requests: number }
  }
  bundle: Array<{ path: string; sha256: string; bytes: number; kind: string }>
  labels: { trust: string; taint: string[] }
  lesson: string
  imported_at: string
  expires_at: string
  notes: string
}

export type LaboratoryQuarantineSnippet = {
  candidate?: string
  path: string
  line: number
  label?: string
  source?: string
  /** Raw untrusted file text. React escapes it on render; never pass it to HTML. */
  text: string
}

export type LaboratoryQuarantineDetail = {
  candidate_id: string
  state: string
  manifest: LaboratoryQuarantineManifest
  preview: LaboratoryQuarantineSnippet[]
  preview_error: string | null
  trusted_write: boolean
}

export async function getLaboratoryOverview(): Promise<LaboratoryOverview> {
  return call<LaboratoryOverview>("/laboratory/overview")
}

export type ImprovementModeChange = {
  status: ImprovementMode
  /** The per-session CSRF value. The bearer token never leaves the server. */
  csrf?: string
}

/**
 * Ask the server to switch the mode. The password is verified inside the `harness` process against
 * the owner hash; a missing hash refuses the call and the UI must not show a success banner.
 */
export async function setImprovementMode(
  mode: "MANUAL" | "FULL_AUTO",
  password: string,
  csrf?: string
): Promise<ImprovementModeChange> {
  return call<ImprovementModeChange>("/improvement/mode", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Harness-CSRF": "1",
    },
    body: JSON.stringify({ mode, password, csrf }),
  })
}

export async function listLaboratoryExperiments(): Promise<LaboratoryExperimentList> {
  return call<LaboratoryExperimentList>("/laboratory/experiments")
}

export async function getLaboratoryExperiment(
  runId: string
): Promise<LaboratoryExperiment> {
  const body = await call<{ experiment: LaboratoryExperiment }>(
    `/laboratory/experiments/${encodeURIComponent(runId)}`
  )
  return body.experiment
}

export async function listLaboratoryReviews(): Promise<LaboratoryReviews> {
  return call<LaboratoryReviews>("/laboratory/reviews")
}

export async function getLaboratoryReview(
  run: string
): Promise<PromotionReview> {
  const body = await call<{ review: PromotionReview }>(
    `/laboratory/reviews/${encodeURIComponent(run)}`
  )
  return body.review
}

export async function listLaboratoryAudit(): Promise<PromotionAuditEntry[]> {
  const body = await call<{ entries: PromotionAuditEntry[] }>("/laboratory/audit")
  return body.entries
}

export async function listLaboratoryQuarantine(): Promise<LaboratoryQuarantineList> {
  return call<LaboratoryQuarantineList>("/laboratory/quarantine")
}

export async function getLaboratoryQuarantine(
  candidate: string,
  query = ""
): Promise<LaboratoryQuarantineDetail> {
  const params = new URLSearchParams()
  if (query) {
    params.set("q", query)
  }
  const suffix = params.size > 0 ? `?${params.toString()}` : ""
  return call<LaboratoryQuarantineDetail>(
    `/laboratory/quarantine/${encodeURIComponent(candidate)}${suffix}`
  )
}
