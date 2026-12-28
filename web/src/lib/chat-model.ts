import type { StatusTone } from "@/components/common/status-dot"
import type { ChatItem, Session, ToolName } from "@/mocks/chat"
import { formatTime, relativeDay } from "@/lib/backend"
import type {
  RunDetail,
  RunEvent,
  RunStatus,
  SessionSummary,
} from "@/lib/api"

export const RUN_STATUS_LABEL: Record<RunStatus, string> = {
  running: "выполняется",
  completed: "готово",
  failed: "ошибка",
  cancelled: "отменено",
  unknown: "неизвестно",
}

const TOOL_NAMES: ToolName[] = ["read", "edit", "bash", "write"]

function toolName(raw: string | undefined): ToolName {
  const name = (raw ?? "").toLowerCase()
  if (TOOL_NAMES.includes(name as ToolName)) {
    return name as ToolName
  }
  return "other"
}

export function runStatusTone(status: RunStatus): StatusTone {
  switch (status) {
    case "running":
      return "running"
    case "completed":
      return "done"
    case "failed":
      return "failed"
    case "cancelled":
      return "waiting"
    default:
      return "idle"
  }
}

/**
 * The sidebar is a list of dialogues, not of runs. A pre-D6 run appears as a one-turn legacy
 * dialogue because it is readable, but it is never presented as something that can be continued.
 */
export function sessionsToSidebar(
  sessions: SessionSummary[],
  project: string
): Session[] {
  return sessions.map((session) => ({
    id: session.session_id,
    title:
      session.title ||
      (session.legacy ? "Старый одиночный запуск" : "Новый диалог"),
    preview:
      session.state === "unreadable"
        ? "Состояние диалога повреждено"
        : session.legacy
          ? `Одиночный запуск · ${session.preview}`
          : session.preview || "Пока нет сообщений",
    project,
    updated: formatTime(session.updated_at),
    group: relativeDay(session.created_at),
    status: session.status === "running" ? "active" : "idle",
    runStatus:
      session.status === "idle" || session.status === "unreadable"
        ? undefined
        : session.status,
    legacy: session.legacy,
    unread: session.state === "unreadable",
    items: [],
  }))
}

function toolItem(runId: string, event: RunEvent): ChatItem {
  const payload = event.payload
  const verdict = payload.verdict ?? "allow"
  const ran = payload.ran ?? false
  const status = ran ? "done" : "error"
  const suffix =
    verdict === "deny"
      ? " · запрещено политикой"
      : verdict === "ask"
        ? ran
          ? " · выполнено по разовому разрешению"
          : " · не выполнено"
        : ""
  const detail = ran
    ? verdict === "ask"
      ? `${payload.tool ?? "tool"} · разрешено один раз`
      : `${payload.tool ?? "tool"} · разрешено`
    : `${payload.tool ?? "tool"} · не выполнено`
  return {
    kind: "tool",
    id: `${runId}-tool-${event.seq}`,
    time: formatTime(event.ts),
    tool: toolName(payload.tool),
    summary: `${payload.summary ?? payload.tool ?? "tool"}${suffix}`,
    status,
    duration: "",
    detail,
    output: payload.output ?? undefined,
    verdict,
    live: true,
    open: verdict !== "allow",
  }
}

const PERMISSION_STATE: Record<string, NonNullable<
  Extract<ChatItem, { kind: "permission" }>["state"]
>> = {
  user_allow_once: "allow_once",
  user_denied: "deny",
  timeout: "timeout",
  cancelled: "cancelled",
}

function permissionItem(runId: string, event: RunEvent): ChatItem {
  const payload = event.payload
  const tool = toolName(payload.tool)
  const rawArguments = payload.arguments
  const args =
    rawArguments &&
    typeof rawArguments === "object" &&
    !Array.isArray(rawArguments)
      ? (rawArguments as Record<string, unknown>)
      : undefined
  return {
    kind: "permission",
    id: `${runId}-permission-${payload.request_id ?? event.seq}`,
    time: formatTime(event.ts),
    command: payload.preview ?? payload.summary ?? "",
    // The preview is bounded and may be cut. `arguments` is the exact validated call and is the
    // only safe basis for showing what will run.
    arguments: args,
    previewTruncated: payload.preview_truncated === true,
    reason:
      payload.summary ??
      "Правило не разрешает этот вызов автоматически. Решение относится только к этому вызову.",
    risk: tool === "bash" ? "high" : "medium",
    live: true,
    requestId: payload.request_id,
    runId,
    tool,
    deadline: payload.deadline,
    state: "pending",
  }
}

function resolvedPermission(
  item: Extract<ChatItem, { kind: "permission" }>,
  event: RunEvent
): Extract<ChatItem, { kind: "permission" }> {
  const reason = event.payload.reason ?? ""
  return {
    ...item,
    state: PERMISSION_STATE[reason] ?? "stale",
    busy: false,
  }
}

/**
 * Turns the persisted journal into the same item model the D1 feed already renders. Only fields
 * the API actually recorded are used; no synthetic tool steps are invented.
 */
export function itemsFromRun(detail: RunDetail): ChatItem[] {
  const items: ChatItem[] = []
  const started = formatTime(detail.created_at)
  if (detail.message) {
    items.push({
      kind: "user",
      id: `${detail.run_id}-user`,
      time: started,
      text: detail.message,
    })
  }

  let finalText: string | null = null
  let hasFailureEvent = false
  const permissions = new Map<string, number>()
  for (const event of detail.events) {
    switch (event.type) {
      case "tool.completed":
        items.push(toolItem(detail.run_id, event))
        break
      case "permission.requested": {
        const requestId = event.payload.request_id
        if (!requestId) {
          break
        }
        permissions.set(requestId, items.length)
        items.push(permissionItem(detail.run_id, event))
        break
      }
      case "permission.resolved": {
        const requestId = event.payload.request_id
        const index = requestId ? permissions.get(requestId) : undefined
        if (index !== undefined) {
          const current = items[index]
          if (current && current.kind === "permission") {
            items[index] = resolvedPermission(current, event)
          }
        }
        break
      }
      case "permission.suppressed": {
        // An allow committed by the browser right before cancellation or expiry is journaled as
        // suppressed: it did not run, and the card must say so instead of "разрешено".
        const requestId = event.payload.request_id
        const index = requestId ? permissions.get(requestId) : undefined
        if (index !== undefined) {
          const current = items[index]
          if (current && current.kind === "permission") {
            items[index] = { ...current, state: "suppressed", busy: false }
          }
        }
        break
      }
      case "run.completed":
        finalText = event.payload.final_text ?? null
        break
      case "run.failed":
        hasFailureEvent = true
        items.push({
          kind: "note",
          id: `${detail.run_id}-failed-${event.seq}`,
          time: formatTime(event.ts),
          text: `Запуск завершился ошибкой: ${event.payload.error ?? "причина не записана"}`,
        })
        break
      case "run.cancelled":
        items.push({
          kind: "note",
          id: `${detail.run_id}-cancelled-${event.seq}`,
          time: formatTime(event.ts),
          text: "Запуск отменён. Уже записанные шаги сохранены.",
        })
        break
      default:
        break
    }
  }

  if (detail.status === "completed" && finalText) {
    items.push({
      kind: "assistant",
      id: `${detail.run_id}-assistant`,
      time: formatTime(detail.updated_at),
      text: finalText,
    })
  }

  if (detail.status === "running") {
    items.push({
      kind: "assistant",
      id: `${detail.run_id}-running`,
      time: formatTime(detail.updated_at),
      text: "Модель работает локально; шаги появятся здесь по мере выполнения.",
      streaming: true,
    })
  }

  // The journal may have failed exactly where the terminal event belonged: the status endpoint is
  // still authoritative, and its error is the real diagnostic the human needs to see.
  if (detail.status === "failed" && !hasFailureEvent) {
    items.push({
      kind: "note",
      id: `${detail.run_id}-failed-status`,
      time: formatTime(detail.updated_at),
      text: `Запуск завершился ошибкой: ${
        detail.error ?? "причина не записана"
      }`,
    })
  }

  // A request the journal still shows as pending cannot be answered once its run is over: a
  // restart fails the run, cancellation ends it, and the deadline belongs to the server. The card
  // stays visible as history, without buttons.
  if (detail.status !== "running") {
    for (let index = 0; index < items.length; index += 1) {
      const item = items[index]
      if (item.kind === "permission" && item.state === "pending") {
        items[index] = { ...item, state: "stale", busy: false }
      }
    }
  }

  if (detail.hit_cap) {
    items.push({
      kind: "note",
      id: `${detail.run_id}-cap`,
      time: formatTime(detail.updated_at),
      text: "Достигнут лимит шагов. Запуск остановлен без выдуманного продолжения.",
    })
  }

  return items
}
