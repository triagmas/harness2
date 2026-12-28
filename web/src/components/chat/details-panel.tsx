import * as React from "react"
import type { ReactNode } from "react"
import { ArrowUpRight, Undo2, X } from "lucide-react"

import { StatusLabel } from "@/components/common/status-dot"
import { Button } from "@/components/ui/button"
import { Progress } from "@/components/ui/progress"
import { chatDetails } from "@/mocks/chat"
import { formatNumber, percent } from "@/lib/format"
import { navigate, navigateToUndo } from "@/lib/router"
import { RUN_STATUS_LABEL, runStatusTone } from "@/lib/chat-model"
import { getRunUndo, type RunDetail, type RunUndo } from "@/lib/api"

function Card({
  title,
  children,
  aside,
}: {
  title: string
  children: ReactNode
  aside?: React.ReactNode
}) {
  return (
    <section className="rounded-md border bg-card p-3">
      <div className="mb-2 flex items-center justify-between gap-2">
        <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
          {title}
        </h3>
        {aside}
      </div>
      {children}
    </section>
  )
}

function RunUndoCard({
  runId,
  status,
}: {
  runId: string
  status: string
}) {
  const [state, setState] = React.useState<RunUndo | null>(null)
  const [error, setError] = React.useState<string | null>(null)
  const [loading, setLoading] = React.useState(true)
  const [reload, setReload] = React.useState(0)

  React.useEffect(() => {
    let cancelled = false
    // Defer so the effect schedules work instead of setting state in its body.
    const timer = window.setTimeout(() => {
      setLoading(true)
      void getRunUndo(runId)
        .then((next) => {
          if (!cancelled) {
            setState(next)
            setError(null)
          }
        })
        .catch((reason: unknown) => {
          if (!cancelled) {
            setState(null)
            setError(reason instanceof Error ? reason.message : String(reason))
          }
        })
        .finally(() => {
          if (!cancelled) {
            setLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [runId, status, reload])

  const snapshot = state?.snapshot ?? null
  const available = state?.state === "available" && snapshot !== null
  const blocked =
    state?.blocked_reason === "run_active"
      ? "Идёт запуск: откат станет доступен после его завершения."
      : state?.blocked_reason === "permission_pending"
        ? "Ждёт решение по разрешению: откат недоступен."
        : state?.blocked_reason === "undo_in_progress"
          ? "Другой откат уже выполняется."
          : null

  return (
    <Card
      title="Откат"
      aside={
        <button
          type="button"
          onClick={() => setReload((value) => value + 1)}
          className="text-[0.6875rem] text-muted-foreground hover:text-foreground"
          aria-label="Обновить состояние отката"
        >
          обновить
        </button>
      }
    >
      {loading && !state ? (
        <p className="text-[0.75rem] text-muted-foreground">Читаю снимок…</p>
      ) : error ? (
        <p className="text-[0.75rem] text-destructive">
          Состояние отката не прочитано: {error}
        </p>
      ) : state?.state === "already_undone" ? (
        <p className="text-[0.75rem] leading-[1.45]">
          Откат выполнен {state.undo?.undone_at ? String(state.undo.undone_at) : ""}. Восстановлено:{" "}
          {String(state.undo?.restored ?? "—")}, удалено:{" "}
          {String(state.undo?.removed ?? "—")}. Повторно этот снимок не применяется.
        </p>
      ) : available && snapshot ? (
        <>
          <p className="line-clamp-2 text-[0.75rem] leading-[1.45]">
            {snapshot.request || "Без описания запроса"}
          </p>
          <dl className="mt-1.5 space-y-1 text-[0.75rem]">
            <div className="flex items-center justify-between gap-2">
              <dt className="text-muted-foreground">Восстановить</dt>
              <dd className="font-medium tabular-nums">{state.preview?.restored ?? "—"}</dd>
            </div>
            <div className="flex items-center justify-between gap-2">
              <dt className="text-muted-foreground">Удалить</dt>
              <dd className="font-medium tabular-nums">{state.preview?.removed ?? "—"}</dd>
            </div>
          </dl>
          {blocked ? (
            <p className="mt-1.5 text-[0.75rem] text-warning">{blocked}</p>
          ) : null}
          <Button
            size="sm"
            variant="destructive"
            className="mt-2 w-full"
            disabled={!state.can_restore}
            title={blocked ?? "Открыть подтверждение и состав изменений"}
            onClick={() => navigateToUndo(snapshot.snapshot_id)}
            data-testid="run-undo-open"
          >
            <Undo2 className="size-3.5" aria-hidden="true" />
            Откатить
          </Button>
          <p className="mt-1.5 text-[0.6875rem] leading-[1.35] text-muted-foreground">
            Откроется экран отката: предупреждение, состав изменений и подтверждение.
          </p>
        </>
      ) : (
        <p className="text-[0.75rem] leading-[1.45] text-muted-foreground">
          {state?.reason ??
            (state?.state === "unavailable"
              ? "Снимок недоступен: откат не предлагается."
              : "Для этого запуска снимка нет.")}
        </p>
      )}
    </Card>
  )
}

export function ChatDetailsPanel({
  onClose,
  run,
  live = false,
  model,
  project,
}: {
  onClose: () => void
  run?: RunDetail | null
  live?: boolean
  model?: string
  project?: string
}) {
  if (live && !run) {
    return (
      <aside
        className="flex w-[var(--panel-right-w)] shrink-0 flex-col border-l bg-panel max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-30"
        aria-label="Детали запуска"
        data-testid="chat-details"
      >
        <div className="flex h-11 shrink-0 items-center justify-between border-b px-3">
          <h2 className="text-[0.8125rem] font-semibold">Детали запуска</h2>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={onClose}
            aria-label="Скрыть панель деталей"
            title="Скрыть"
          >
            <X className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
        <p className="p-3 text-[0.75rem] leading-[1.45] text-muted-foreground">
          Выберите запуск слева или отправьте сообщение. Панель показывает только
          то, что вернул API.
        </p>
      </aside>
    )
  }

  if (run) {
    return (
      <aside
        className="flex w-[var(--panel-right-w)] shrink-0 flex-col border-l bg-panel max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-30"
        aria-label="Детали запуска"
        data-testid="chat-details"
      >
        <div className="flex h-11 shrink-0 items-center justify-between border-b px-3">
          <h2 className="text-[0.8125rem] font-semibold">Детали запуска</h2>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={onClose}
            aria-label="Скрыть панель деталей"
            title="Скрыть"
          >
            <X className="size-3.5" aria-hidden="true" />
          </Button>
        </div>
        <div className="min-h-0 flex-1 scrollbar-thin space-y-2.5 overflow-y-auto p-2.5">
          <Card title="Запуск" aside={<span className="text-[0.75rem] text-muted-foreground">live</span>}>
            <dl className="space-y-1.5 text-[0.75rem]">
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Статус</dt>
                <dd>
                  <StatusLabel
                    tone={runStatusTone(run.status)}
                    pulse={run.status === "running"}
                  >
                    {RUN_STATUS_LABEL[run.status]}
                  </StatusLabel>
                </dd>
              </div>
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Шагов</dt>
                <dd className="font-medium tabular-nums">{run.step_count}</dd>
              </div>
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Событий</dt>
                <dd className="font-medium tabular-nums">{run.event_count}</dd>
              </div>
              {run.hit_cap ? (
                <div className="flex items-center justify-between gap-2">
                  <dt className="text-muted-foreground">Лимит</dt>
                  <dd className="text-warning">достигнут</dd>
                </div>
              ) : null}
            </dl>
            <p className="mt-2 truncate border-t pt-2 font-mono text-[0.75rem] text-muted-foreground" title={run.run_id}>
              {run.run_id}
            </p>
          </Card>

          <RunUndoCard runId={run.run_id} status={run.status} />

          <Card title="Провайдер">
            <dl className="space-y-1.5 text-[0.75rem]">
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Модель</dt>
                <dd className="truncate font-mono">{model ?? "не сообщена"}</dd>
              </div>
              <div className="flex items-center justify-between gap-2">
                <dt className="text-muted-foreground">Проект</dt>
                <dd className="truncate font-mono">{project ?? "—"}</dd>
              </div>
            </dl>
            <p className="mt-2 border-t pt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
              Ответы приходят только из локально настроенного OpenAI-совместимого
              endpoint. Ключ провайдера в браузер не передаётся.
            </p>
          </Card>

          <Card title="Экраны прогона">
            <p className="text-[0.75rem] leading-[1.45] text-muted-foreground">
              Diff Review читает changes.json, Subagents — записи subagents/*.json
              этого же прогона. Оба экрана открываются по run_id и не подмешивают
              демо.
            </p>
          </Card>

          <Card title="Использование">
            <p className="text-[0.75rem] leading-[1.45] text-muted-foreground">
              Токены и стоимость здесь не собираются. Значения не выдумываются.
            </p>
          </Card>
        </div>
      </aside>
    )
  }

  const { agent, context, usage, changedFiles } = chatDetails
  const contextPercent = percent(context.used, context.limit)
  const totalChanges = changedFiles.reduce(
    (total, file) => total + file.added + file.removed,
    0
  )

  return (
    <aside
      className="flex w-[var(--panel-right-w)] shrink-0 flex-col border-l bg-panel max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-30"
      aria-label="Детали сессии"
      data-testid="chat-details"
    >
      <div className="flex h-11 shrink-0 items-center justify-between border-b px-3">
        <h2 className="text-[0.8125rem] font-semibold">Детали</h2>
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={onClose}
          aria-label="Скрыть панель деталей"
          title="Скрыть"
        >
          <X className="size-3.5" aria-hidden="true" />
        </Button>
      </div>

      <div className="min-h-0 flex-1 scrollbar-thin space-y-2.5 overflow-y-auto p-2.5">
        <Card title="Агент">
          <div className="flex items-center gap-2.5">
            <div className="flex size-8 items-center justify-center rounded-md border bg-background">
              <span className="font-heading text-sm font-semibold text-primary">
                h²
              </span>
            </div>
            <div className="min-w-0">
              <p className="text-[0.8125rem] font-medium">{agent.name}</p>
              <p className="truncate font-mono text-[0.75rem] text-muted-foreground">
                {agent.model}
              </p>
            </div>
          </div>
          <dl className="mt-2.5 space-y-1.5 text-[0.75rem]">
            <div className="flex items-center justify-between gap-2">
              <dt className="text-muted-foreground">Инструменты</dt>
              <dd className="truncate font-mono text-[0.75rem]">{agent.mode}</dd>
            </div>
            <div className="flex items-center justify-between gap-2">
              <dt className="text-muted-foreground">Состояние</dt>
              <dd>
                <StatusLabel tone="waiting">{agent.status}</StatusLabel>
              </dd>
            </div>
          </dl>
        </Card>

        <Card
          title="Контекст"
          aside={
            <span className="text-[0.75rem] text-muted-foreground">mock</span>
          }
        >
          <div className="flex items-baseline justify-between">
            <span className="font-heading text-lg leading-none font-semibold">
              {contextPercent}%
            </span>
            <span className="text-[0.75rem] text-muted-foreground tabular-nums">
              {formatNumber(context.used)} / {formatNumber(context.limit)}
            </span>
          </div>
          <Progress
            value={contextPercent}
            className="mt-2 h-1.5"
            aria-label="Заполнение контекста"
          />
          <ul className="mt-2 space-y-1">
            {context.segments.map((segment) => (
              <li
                key={segment.label}
                className="flex items-center gap-1.5 text-[0.75rem] text-muted-foreground"
              >
                <span
                  aria-hidden="true"
                  className="size-1.5 rounded-full"
                  style={{ backgroundColor: segment.color }}
                />
                <span>{segment.label}</span>
                <span className="ml-auto tabular-nums">
                  {formatNumber(segment.tokens)}
                </span>
              </li>
            ))}
          </ul>
        </Card>

        <Card
          title="Изменённые файлы"
          aside={
            <span className="text-[0.75rem] text-muted-foreground tabular-nums">
              {changedFiles.length} · {totalChanges}
            </span>
          }
        >
          <ul className="space-y-1">
            {changedFiles.map((file) => (
              <li key={file.path}>
                <button
                  type="button"
                  onClick={() => navigate("diff")}
                  className="flex w-full items-center gap-2 rounded px-1 py-1 text-left hover:bg-muted"
                  title="Открыть Diff Review (mock)"
                >
                  <span className="min-w-0 flex-1 truncate font-mono text-[0.75rem]">
                    {file.path}
                  </span>
                  <span className="shrink-0 font-mono text-[0.75rem] tabular-nums">
                    <span className="text-success">+{file.added}</span>{" "}
                    <span className="text-destructive">−{file.removed}</span>
                  </span>
                </button>
              </li>
            ))}
          </ul>
          <button
            type="button"
            onClick={() => navigate("diff")}
            className="mt-1.5 inline-flex items-center gap-1 text-[0.75rem] font-medium text-primary hover:underline"
          >
            Открыть Diff Review
            <ArrowUpRight className="size-3" aria-hidden="true" />
          </button>
        </Card>

        <Card title="Использование">
          <dl className="grid grid-cols-2 gap-x-3 gap-y-2 text-[0.75rem]">
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Вход</dt>
              <dd className="font-medium tabular-nums">
                {formatNumber(usage.input)}
              </dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Выход</dt>
              <dd className="font-medium tabular-nums">
                {formatNumber(usage.output)}
              </dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Время</dt>
              <dd className="font-medium">{usage.duration}</dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Стоимость</dt>
              <dd className="font-medium" title="Mock: реальных вызовов нет">
                {usage.cost}
              </dd>
            </div>
          </dl>
          <p className="mt-2 border-t pt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
            Значения фиксированные. Токены и стоимость появятся из реального
            провайдера только после подключения API.
          </p>
        </Card>
      </div>
    </aside>
  )
}
