import * as React from "react"
import {
  Copy,
  Ellipsis,
  PanelLeft,
  PanelRight,
  RefreshCw,
  Server,
  WifiOff,
} from "lucide-react"
import { toast } from "sonner"

import { ChatStatus, MessageFeed } from "@/components/chat/message-feed"
import { Composer } from "@/components/chat/composer"
import { ChatDetailsPanel } from "@/components/chat/details-panel"
import { SessionList } from "@/components/chat/session-list"
import { StatusLabel } from "@/components/common/status-dot"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { activeSession, sessions as demoSessions } from "@/mocks/chat"
import { useBackend } from "@/lib/backend"
import { navigateToRun, useRoute, useRunId } from "@/lib/router"
import {
  cancelRun,
  createRun,
  createSession,
  getRun,
  getSession,
  listSessions,
  resolvePermission,
  subscribeRun,
  TERMINAL_EVENTS,
  type PermissionDecision,
  type RunDetail,
  type RunEvent,
  type RunStatus,
  type SessionDetail,
  type SessionSummary,
} from "@/lib/api"
import {
  itemsFromRun,
  sessionsToSidebar,
  RUN_STATUS_LABEL,
  runStatusTone,
} from "@/lib/chat-model"

const demoToast = (description: string) =>
  toast.info("Демо-действие", {
    description: `${description}. Демо-режим не вызывает backend.`,
    duration: 3000,
  })

function DemoBanner({
  demoOverride,
  error,
  onRecheck,
  onUseReal,
}: {
  demoOverride: boolean
  error: string | null
  onRecheck: () => void
  onUseReal: () => void
}) {
  return (
    <div
      className="flex shrink-0 flex-wrap items-center gap-2 border-b border-warning/30 bg-warning/[0.06] px-3 py-1.5 text-[0.75rem] text-warning"
      role="status"
      data-testid="demo-banner"
    >
      <WifiOff className="size-3.5 shrink-0" aria-hidden="true" />
      <span className="min-w-0 flex-1">
        Демо-режим: статические макеты, backend не вызывается.
        {error ? ` API недоступен: ${error}` : ""}
      </span>
      {demoOverride ? (
        <Button size="sm" variant="ghost" onClick={onUseReal}>
          Реальные данные
        </Button>
      ) : (
        <Button size="sm" variant="ghost" onClick={onRecheck}>
          Повторить подключение
        </Button>
      )}
    </div>
  )
}

export function ChatWorkspace() {
  const { live, mode, health, error: backendError, demoOverride, setDemoOverride, recheck } =
    useBackend()
  const route = useRoute()
  const hashId = useRunId()
  // The URL is the single source of truth for the open dialogue: a reload, a back button and a
  // shared link all resolve to the same `#/chat/<session_id>`.
  const selectedId = live ? hashId : null
  const [sessions, setSessions] = React.useState<SessionSummary[]>([])
  const [sessionsError, setSessionsError] = React.useState<string | null>(null)
  const [sessionDetail, setSessionDetail] =
    React.useState<SessionDetail | null>(null)
  const [turns, setTurns] = React.useState<RunDetail[]>([])
  const [detailLoading, setDetailLoading] = React.useState(false)
  // Live view state is scoped to one run. A late GET for a previous selection cannot update the
  // current one: every write either names the selected run or is ignored.
  type LiveRun = {
    runId: string
    sessionId: string
    detail: RunDetail
    events: RunEvent[]
    status: RunStatus
  }
  type StreamState = {
    runId: string
    state: "idle" | "connecting" | "open" | "error"
  }
  const [activeRun, setActiveRun] = React.useState<LiveRun | null>(null)
  const [stream, setStream] = React.useState<StreamState | null>(null)
  const [detailError, setDetailError] = React.useState<{
    runId: string
    message: string
  } | null>(null)
  const [busy, setBusy] = React.useState(false)
  const [resolvingPermission, setResolvingPermission] = React.useState<
    string | null
  >(null)
  const [permissionError, setPermissionError] = React.useState<{
    runId: string
    message: string
  } | null>(null)
  const closeRef = React.useRef<(() => void) | null>(null)
  // Two scopes: the selected dialogue and the run whose stream is attached to it.
  const selectionRef = React.useRef<string | null>(null)
  const runRef = React.useRef<string | null>(null)
  const sessionRequestRef = React.useRef(0)
  const reconcileRef = React.useRef<
    Map<string, { attempts: number; timer: number | null; exhausted: boolean }>
  >(new Map())

  const project = health?.project ?? "harness2"
  const model = health?.model

  const loadSessions = React.useCallback(async () => {
    try {
      const next = await listSessions()
      setSessions(next)
      setSessionsError(null)
    } catch (reason) {
      setSessionsError(
        reason instanceof Error ? reason.message : String(reason)
      )
    }
  }, [])

  React.useEffect(() => {
    if (!live) {
      return
    }
    // Defer the first fetch so the effect only schedules work instead of rendering in place.
    const timer = window.setTimeout(() => void loadSessions(), 0)
    return () => window.clearTimeout(timer)
  }, [live, loadSessions])

  // A hash names the dialogue to open even before the list arrives; falling back to the newest
  // entry there would let a deep link silently show (and then send into) the wrong talk.
  const activeSessionId = live
    ? (selectedId ?? sessions[0]?.session_id ?? null)
    : null
  const activeRunId =
    live &&
    activeRun &&
    activeSessionId &&
    activeRun.sessionId === activeSessionId
      ? activeRun.runId
      : null

  React.useEffect(() => {
    // The URL is authoritative. Only fill in a missing hash for the newest loaded dialogue; a
    // late render while an explicit new hash is being applied must not rewrite it back to the
    // previous selection. Navigation away from chat is left untouched for the same reason.
    if (!live || selectedId || !activeSessionId || route !== "chat") {
      return
    }
    window.history.replaceState(
      null,
      "",
      `#/chat/${encodeURIComponent(activeSessionId)}`
    )
  }, [live, activeSessionId, route, selectedId])

  // Async completions compare against this ref before touching shared side effects (the SSE
  // handle and the stream indicator). Display state is separately scoped by `runId`, so a late
  // response for another run is inert even between the selection change and this effect.
  React.useEffect(() => {
    selectionRef.current = live ? activeSessionId : null
  }, [live, activeSessionId])
  React.useEffect(() => {
    runRef.current = live ? activeRunId : null
  }, [live, activeRunId])

  const applyDetail = React.useCallback((next: RunDetail) => {
    setActiveRun({
      runId: next.run_id,
      sessionId: selectionRef.current ?? "",
      detail: next,
      events: next.events,
      status: next.status,
    })
    // A cancelled/failed run stays visible in its own detail view, but it is not a turn of the
    // dialogue and must not be appended to the feed as one.
    if (next.status === "completed" || next.status === "running") {
      setTurns((previous) => {
        const index = previous.findIndex(
          (turn) => turn.run_id === next.run_id
        )
        if (index === -1) {
          return [...previous, next]
        }
        return previous.map((turn, at) => (at === index ? next : turn))
      })
    }
    setDetailError(null)
  }, [])

  const loadDialogue = React.useCallback(
    async (sessionId: string) => {
      const request = sessionRequestRef.current + 1
      sessionRequestRef.current = request
      setDetailLoading(true)
      try {
        const detail = await getSession(sessionId)
        if (
          request !== sessionRequestRef.current ||
          selectionRef.current !== sessionId
        ) {
          return
        }
        setSessionDetail(detail)
        const runDetails = await Promise.all(
          detail.turns.map((turn) => getRun(turn.run_id))
        )
        if (
          request !== sessionRequestRef.current ||
          selectionRef.current !== sessionId
        ) {
          return
        }
        setTurns(runDetails)
        const running = [...runDetails]
          .reverse()
          .find((run) => run.status === "running")
        const last = runDetails[runDetails.length - 1]
        if (running) {
          applyDetail(running)
        } else if (last) {
          applyDetail(last)
        } else {
          setActiveRun(null)
          setStream(null)
        }
        setDetailError(null)
      } catch (reason) {
        if (
          request === sessionRequestRef.current &&
          selectionRef.current === sessionId
        ) {
          setDetailError({
            runId: sessionId,
            message: reason instanceof Error ? reason.message : String(reason),
          })
        }
      } finally {
        if (request === sessionRequestRef.current) {
          setDetailLoading(false)
        }
      }
    },
    [applyDetail]
  )

  React.useEffect(() => {
    if (!live || !activeSessionId) {
      return
    }
    // Deferred so the effect only schedules the fetch; display derives from the selected id, so a
    // late response for a previous dialogue is already inert.
    const timer = window.setTimeout(
      () => void loadDialogue(activeSessionId),
      0
    )
    return () => window.clearTimeout(timer)
  }, [live, activeSessionId, loadDialogue])

  const refreshRun = React.useCallback(
    async (runId: string) => {
      try {
        const next = await getRun(runId)
        if (runRef.current !== runId) {
          return
        }
        applyDetail(next)
        void loadSessions()
      } catch (reason) {
        if (runRef.current === runId) {
          setDetailError({
            runId,
            message: reason instanceof Error ? reason.message : String(reason),
          })
        }
      }
    },
    [applyDetail, loadSessions]
  )

  /**
   * A terminal event can be missing from the journal (a full disk, a replaced file): the stream
   * then just closes. The detail endpoint is authoritative, so an error or a stream error frame
   * triggers a bounded reconciliation instead of an endless `running` spinner. Four attempts with
   * exponential backoff per failure episode; a successful reconnect starts a new episode. The
   * source is only closed once the detail proves a terminal status — no synthetic terminal event.
   */
  const reconcile = React.useCallback(
    (runId: string) => {
      const existing = reconcileRef.current.get(runId)
      if (existing?.exhausted) {
        return
      }
      if (existing) {
        return
      }
      const entry = { attempts: 0, timer: null as number | null, exhausted: false }
      reconcileRef.current.set(runId, entry)
      const delays = [300, 600, 1200, 2400]
      const finish = () => {
        reconcileRef.current.delete(runId)
      }
      const attempt = async () => {
        entry.timer = null
        entry.attempts += 1
        try {
          const next = await getRun(runId)
          if (runRef.current !== runId) {
            finish()
            return
          }
          applyDetail(next)
          if (next.status === "running") {
            // The run really is alive; the stream may still reconnect on its own.
            finish()
            return
          }
          closeRef.current?.()
          closeRef.current = null
          setStream({ runId, state: "idle" })
          finish()
          void loadSessions()
        } catch (reason) {
          if (entry.attempts >= delays.length) {
            entry.exhausted = true
            if (runRef.current === runId) {
              setStream({ runId, state: "error" })
              setDetailError({
                runId,
                message: reason instanceof Error ? reason.message : String(reason),
              })
            }
            return
          }
          entry.timer = window.setTimeout(
            () => void attempt(),
            delays[entry.attempts - 1]
          )
        }
      }
      void attempt()
    },
    [applyDetail, loadSessions]
  )

  const connect = React.useCallback(
    (runId: string, initial: RunEvent[]) => {
      closeRef.current?.()
      setStream({ runId, state: "connecting" })
      const after = initial.reduce((max, event) => Math.max(max, event.seq), 0)
      closeRef.current = subscribeRun(
        runId,
        after,
        (event) => {
          if (runRef.current !== runId) {
            return
          }
          setActiveRun((previous) => {
            if (!previous || previous.runId !== runId) {
              return previous
            }
            const events = previous.events.some(
              (item) => item.seq === event.seq
            )
              ? previous.events
              : [...previous.events, event]
            const status = TERMINAL_EVENTS.has(event.type)
              ? event.type === "run.completed"
                ? "completed"
                : event.type === "run.failed"
                  ? "failed"
                  : "cancelled"
              : event.type === "run.started"
                ? "running"
                : previous.status
            return { ...previous, events, status }
          })
          if (TERMINAL_EVENTS.has(event.type)) {
            closeRef.current?.()
            closeRef.current = null
            setStream({ runId, state: "idle" })
            void refreshRun(runId)
            // The committed turn is on disk before the terminal event: reload the dialogue so its
            // turn count and title reflect the new history.
            if (event.type === "run.completed" && selectionRef.current) {
              void loadDialogue(selectionRef.current)
            }
          }
        },
        (state) => {
          if (runRef.current !== runId) {
            return
          }
          setStream({ runId, state: state === "open" ? "open" : "error" })
          if (state === "open") {
            // A fresh connection ends the previous failure episode.
            reconcileRef.current.delete(runId)
          } else {
            reconcile(runId)
          }
        },
        () => {
          if (runRef.current === runId) {
            reconcile(runId)
          }
        }
      )
    },
    [reconcile, refreshRun, loadDialogue]
  )

  React.useEffect(() => {
    if (!live || !activeRunId) {
      closeRef.current?.()
      closeRef.current = null
      reconcileRef.current.clear()
      return
    }
    let cancelled = false
    reconcileRef.current.delete(activeRunId)
    getRun(activeRunId)
      .then((next) => {
        if (cancelled || runRef.current !== activeRunId) {
          return
        }
        applyDetail(next)
        if (next.status === "running") {
          connect(activeRunId, next.events)
        }
      })
      .catch((reason: unknown) => {
        if (!cancelled && runRef.current === activeRunId) {
          setDetailError({
            runId: activeRunId,
            message: reason instanceof Error ? reason.message : String(reason),
          })
        }
      })
    return () => {
      cancelled = true
      closeRef.current?.()
      closeRef.current = null
    }
  }, [live, activeRunId, applyDetail, connect])

  React.useEffect(
    () => () => {
      closeRef.current?.()
    },
    []
  )

  const send = async (message: string) => {
    if (busy) {
      return
    }
    setBusy(true)
    setDetailError(null)
    const key =
      typeof crypto !== "undefined" && "randomUUID" in crypto
        ? crypto.randomUUID()
        : `${Date.now()}-${Math.random().toString(36).slice(2)}`
    try {
      const selected = sessions.find(
        (item) => item.session_id === activeSessionId
      )
      // A damaged dialogue fails closed: its old id must never be silently continued from empty
      // memory. A legacy run is readable but has no persisted talk to append to, so sending starts
      // a genuinely new dialogue.
      if (selected && !selected.legacy && selected.state !== "readable") {
        toast.error("Диалог повреждён", {
          description:
            "Сохранённое состояние не читается. Создайте новый диалог кнопкой «+».",
          duration: 6000,
        })
        return
      }
      let sessionId =
        selected && !selected.legacy ? selected.session_id : null
      if (!sessionId) {
        const createdSession = await createSession()
        sessionId = createdSession.session_id
        setSessions((previous) => [createdSession, ...previous])
        selectionRef.current = sessionId
        window.location.hash = `#/chat/${encodeURIComponent(sessionId)}`
      }
      const created = await createRun(message, key, sessionId)
      await loadSessions()
      await loadDialogue(sessionId)
      if (created.session_id && created.session_id !== sessionId) {
        // The server is authoritative about which dialogue accepted the turn.
        selectionRef.current = created.session_id
        window.location.hash = `#/chat/${encodeURIComponent(created.session_id)}`
      }
    } catch (reason) {
      const text = reason instanceof Error ? reason.message : String(reason)
      toast.error("Ход не создан", { description: text, duration: 5000 })
    } finally {
      setBusy(false)
    }
  }

  const newDialogue = async () => {
    if (!live) {
      demoToast("Новый диалог")
      return
    }
    try {
      const created = await createSession()
      setSessions((previous) => [created, ...previous])
      selectionRef.current = created.session_id
      setSessionDetail({ ...created, turns: [] })
      setTurns([])
      setActiveRun(null)
      setDetailError(null)
      window.location.hash = `#/chat/${encodeURIComponent(created.session_id)}`
    } catch (reason) {
      toast.error("Диалог не создан", {
        description:
          reason instanceof Error ? reason.message : String(reason),
      })
    }
  }

  const stop = async () => {
    if (!activeRunId) {
      return
    }
    try {
      await cancelRun(activeRunId)
      toast.info("Останавливаю запуск", {
        description: "Отмена записана; статус придёт по SSE.",
        duration: 2500,
      })
    } catch (reason) {
      toast.error("Не удалось остановить", {
        description: reason instanceof Error ? reason.message : String(reason),
      })
    }
  }

  const resolvePermissionDecision = async (
    requestId: string,
    decision: PermissionDecision
  ) => {
    if (!activeRunId || resolvingPermission) {
      return
    }
    setResolvingPermission(requestId)
    setPermissionError(null)
    try {
      const result = await resolvePermission(activeRunId, requestId, decision)
      if (result.status === "already_resolved") {
        toast.info("Решение уже было принято", {
          description: "Повтор не выполнил инструмент ещё раз.",
          duration: 3000,
        })
      } else {
        toast.success(
          decision === "allow_once"
            ? "Разрешено один раз"
            : "Вызов отклонён",
          {
            description:
              decision === "allow_once"
                ? "Решение относится только к этому вызову."
                : "Инструмент не будет выполнен.",
            duration: 2500,
          }
        )
      }
      await refreshRun(activeRunId)
      void loadSessions()
    } catch (reason) {
      setPermissionError({
        runId: activeRunId,
        message: reason instanceof Error ? reason.message : String(reason),
      })
      // The server is authoritative: an expired, cancelled or already-decided request is shown
      // by the refreshed journal instead of a stale card the human could click again.
      await refreshRun(activeRunId)
    } finally {
      setResolvingPermission(null)
    }
  }

  const copyTranscript = async () => {
    if (!currentDetail) {
      return
    }
    try {
      await navigator.clipboard.writeText(JSON.stringify(currentDetail, null, 2))
      toast.success("JSON запуска скопирован")
    } catch {
      toast.error("Буфер обмена недоступен")
    }
  }

  const [leftOpen, setLeftOpen] = React.useState(
    () => window.matchMedia("(min-width: 768px)").matches
  )
  const [rightOpen, setRightOpen] = React.useState(
    () => window.matchMedia("(min-width: 1440px)").matches
  )

  const demoSession =
    demoSessions.find((item) => item.id === selectedId) ?? activeSession
  const sidebarSessions = live
    ? sessionsToSidebar(sessions, project)
    : demoSessions
  const activeSelectedId = live ? activeSessionId : demoSession.id
  const visibleSession =
    sessionDetail && sessionDetail.session_id === activeSessionId
      ? sessionDetail
      : null
  const visibleTurns = visibleSession ? turns : []
  const currentRun =
    activeRunId && activeRun?.runId === activeRunId ? activeRun : null
  const currentDetail = currentRun?.detail ?? null
  const lastTurn = visibleTurns[visibleTurns.length - 1] ?? null
  const events = currentRun?.events ?? []
  const status =
    currentRun?.status ??
    currentDetail?.status ??
    (visibleSession &&
    visibleSession.status !== "idle" &&
    visibleSession.status !== "unreadable"
      ? visibleSession.status
      : lastTurn?.status) ??
    null
  const streamState =
    stream && stream.runId === activeRunId ? stream.state : "idle"
  const currentDetailError =
    detailError &&
    (detailError.runId === activeRunId ||
      detailError.runId === activeSessionId)
      ? detailError.message
      : null
  // In live mode the feed is every committed turn of this dialogue, then the live attempt. A
  // demo session is never used as a fallback under a real dialogue's title.
  const items = live
    ? [
        ...visibleTurns
          .filter((turn) => turn.run_id !== currentDetail?.run_id)
          .flatMap(itemsFromRun),
        ...(currentDetail
          ? itemsFromRun({
              ...currentDetail,
              events,
              status: status ?? currentDetail.status,
            })
          : []),
      ]
    : demoSession.items
  const pendingPermission = items.some(
    (item) => item.kind === "permission" && item.state === "pending"
  )
  const loadingDetail =
    live && activeSessionId !== null && detailLoading && !currentDetailError
  const waiting = !live && demoSession.items.some((item) => item.kind === "permission")
  const title = live
    ? (visibleSession?.title ??
      currentDetail?.title ??
      (activeSessionId ? "Диалог" : "Новый диалог"))
    : demoSession.title
  const showEmpty =
    live && sessions.length === 0 && !sessionsError && !detailLoading

  return (
    <div className="relative flex h-full min-h-0" data-testid="chat-workspace">
      {leftOpen ? (
        <SessionList
          sessions={sidebarSessions}
          selectedId={activeSelectedId ?? ""}
          onSelect={(id) => {
            selectionRef.current = id
            navigateToRun("chat", id)
          }}
          onCreate={() => void newDialogue()}
          live={live}
          project={project}
        />
      ) : null}

      <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
        {mode === "demo" || demoOverride ? (
          <DemoBanner
            demoOverride={demoOverride}
            error={backendError}
            onRecheck={recheck}
            onUseReal={() => setDemoOverride(false)}
          />
        ) : null}

        <header className="flex h-11 shrink-0 items-center border-b">
          <div className="mx-auto flex h-full w-full max-w-[880px] items-center gap-1.5 px-2.5 2xl:max-w-[1120px]">
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={() => setLeftOpen((value) => !value)}
              aria-label={
                leftOpen ? "Скрыть список сессий" : "Показать список сессий"
              }
              aria-pressed={leftOpen}
              title={leftOpen ? "Скрыть сессии" : "Показать сессии"}
              data-testid="toggle-left-panel"
            >
              <PanelLeft className="size-4" aria-hidden="true" />
            </Button>

            <div className="min-w-0 flex-1">
              <h1 className="truncate text-sm leading-[1.35] font-medium">
                {title}
              </h1>
              <p className="truncate text-[0.75rem] leading-[1.35] text-muted-foreground">
                {live
                  ? `${project} · ${model ?? "модель не настроена"} · API v1 · ${events.length} событий`
                  : `${demoSession.project} · mock · ${demoSession.items.length} событий`}
              </p>
            </div>

            <div className="hidden items-center gap-2 sm:flex">
              {live ? (
                <span data-testid="run-status">
                  {status ? (
                    <StatusLabel
                      tone={pendingPermission ? "waiting" : runStatusTone(status)}
                      pulse={status === "running" || pendingPermission}
                    >
                      {RUN_STATUS_LABEL[status]}
                      {pendingPermission ? " · ждёт подтверждения" : ""}
                      {streamState === "open" && !pendingPermission
                        ? " · SSE"
                        : ""}
                    </StatusLabel>
                  ) : (
                    <StatusLabel tone="idle">нет запуска</StatusLabel>
                  )}
                </span>
              ) : (
                <ChatStatus waiting={waiting} />
              )}
              <span aria-hidden="true" className="h-4 w-px bg-border" />
            </div>

            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label="Действия с сессией"
                    title="Действия сессии"
                  />
                }
              >
                <Ellipsis className="size-4" aria-hidden="true" />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-56">
                <DropdownMenuLabel className="text-[0.75rem] text-muted-foreground">
                  {live ? "Запуск · API v1" : "Сессия · только демо"}
                </DropdownMenuLabel>
                <DropdownMenuSeparator />
                {live ? (
                  <>
                    <DropdownMenuItem onClick={copyTranscript}>
                      <Copy className="size-3.5" aria-hidden="true" />
                      Скопировать JSON запуска
                    </DropdownMenuItem>
                    <DropdownMenuItem onClick={() => void loadSessions()}>
                      <RefreshCw className="size-3.5" aria-hidden="true" />
                      Обновить список
                    </DropdownMenuItem>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem disabled>
                      Переименование и удаление не входят в D2
                    </DropdownMenuItem>
                  </>
                ) : (
                  <>
                    <DropdownMenuItem
                      onClick={() => demoToast("Переименование сессии")}
                    >
                      Переименовать
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onClick={() => demoToast("Экспорт стенограммы в JSON")}
                    >
                      Экспорт стенограммы
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      onClick={() => demoToast("Копирование ссылки на сессию")}
                    >
                      Копировать ссылку
                    </DropdownMenuItem>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem
                      variant="destructive"
                      onClick={() => demoToast("Удаление сессии")}
                    >
                      Удалить сессию
                    </DropdownMenuItem>
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>

            <Button
              variant="ghost"
              size="icon-sm"
              onClick={() => setRightOpen((value) => !value)}
              aria-label={
                rightOpen ? "Скрыть панель деталей" : "Показать панель деталей"
              }
              aria-pressed={rightOpen}
              title={rightOpen ? "Скрыть детали" : "Показать детали"}
              data-testid="toggle-right-panel"
            >
              <PanelRight className="size-4" aria-hidden="true" />
            </Button>
          </div>
        </header>

        {currentDetailError ? (
          <div
            className="flex shrink-0 flex-wrap items-center gap-2 border-b border-destructive/30 bg-destructive/[0.05] px-3 py-1.5 text-[0.75rem] text-destructive"
            role="alert"
          >
            <span className="min-w-0 flex-1">
              {currentDetail ? "Не удалось обновить запуск" : "Не удалось прочитать запуск"}:{" "}
              {currentDetailError}
            </span>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                if (activeRunId) {
                  void refreshRun(activeRunId)
                } else if (activeSessionId) {
                  void loadDialogue(activeSessionId)
                }
              }}
            >
              Повторить
            </Button>
          </div>
        ) : null}

        {sessionsError ? (
          <div
            className="flex shrink-0 flex-wrap items-center gap-2 border-b border-destructive/30 bg-destructive/[0.05] px-3 py-1.5 text-[0.75rem] text-destructive"
            role="alert"
          >
            <span className="min-w-0 flex-1">
              Список диалогов недоступен: {sessionsError}
            </span>
            <Button size="sm" variant="ghost" onClick={() => void loadSessions()}>
              Повторить
            </Button>
          </div>
        ) : null}

        {live && streamState === "error" ? (
          <div
            className="flex shrink-0 flex-wrap items-center gap-2 border-b border-warning/30 bg-warning/[0.06] px-3 py-1.5 text-[0.75rem] text-warning"
            role="status"
            data-testid="stream-lost"
          >
            <span className="min-w-0 flex-1">
              Соединение с журналом потеряно. Переподключаюсь; ожидающий
              запрос останется действителен до истечения срока.
            </span>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                if (activeRunId) {
                  void refreshRun(activeRunId)
                }
              }}
            >
              Проверить
            </Button>
          </div>
        ) : null}

        {permissionError && permissionError.runId === activeRunId ? (
          <div
            className="flex shrink-0 flex-wrap items-center gap-2 border-b border-destructive/30 bg-destructive/[0.05] px-3 py-1.5 text-[0.75rem] text-destructive"
            role="alert"
            data-testid="permission-error"
          >
            <span className="min-w-0 flex-1">
              Не удалось применить решение: {permissionError.message}. Карточка
              обновлена по журналу; если запрос ещё ждёт ответа, попробуйте снова.
            </span>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setPermissionError(null)}
            >
              Скрыть
            </Button>
          </div>
        ) : null}

        {showEmpty ? (
          <div
            className="flex min-h-0 flex-1 items-center justify-center p-6"
            data-testid="empty-runs"
          >
            <div className="max-w-md text-center">
              <Server
                className="mx-auto size-8 text-muted-foreground"
                aria-hidden="true"
              />
              <h2 className="mt-3 text-sm font-medium">
                Пока нет сохранённых диалогов
              </h2>
              <p className="mt-1.5 text-[0.8125rem] leading-[1.55] text-muted-foreground">
                Отправьте сообщение в композере — диалог создастся автоматически.
                Ходы пройдут через реальные permissions, появятся здесь по SSE и
                сохранятся в runs/sessions/.
              </p>
            </div>
          </div>
        ) : loadingDetail ? (
          <div
            className="flex min-h-0 flex-1 items-center justify-center p-6"
            data-testid="detail-loading"
            role="status"
          >
            <div className="text-center">
              <p className="text-sm font-medium">Загружаем запуск…</p>
              <p className="mt-1.5 text-[0.8125rem] leading-[1.55] text-muted-foreground">
                Читаем сохранённый журнал выбранного запуска.
              </p>
            </div>
          </div>
        ) : (
          <MessageFeed
            items={items}
            sessionId={live ? (selectedId ?? "none") : demoSession.id}
            sessionTitle={title}
            live={live}
            onResolvePermission={(requestId, decision) =>
              void resolvePermissionDecision(requestId, decision)
            }
            resolvingPermission={resolvingPermission}
          />
        )}

        <Composer
          live={live}
          model={model}
          busy={busy}
          status={status ?? undefined}
          onSend={(message) => void send(message)}
          onCancel={() => void stop()}
        />
      </section>

      {rightOpen ? (
        <ChatDetailsPanel
          onClose={() => setRightOpen(false)}
          run={live ? currentDetail : null}
          live={live}
          model={model}
          project={project}
        />
      ) : null}
    </div>
  )
}
