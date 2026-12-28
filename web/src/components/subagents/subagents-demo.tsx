import * as React from "react"
import {
  ArrowLeft,
  Check,
  CircleAlert,
  Copy,
  Info,
  PanelRight,
  Play,
  RotateCcw,
  Search,
  Square,
  Terminal,
  X,
} from "lucide-react"
import { cn } from "cn"

import { DemoAction, DemoNote } from "@/components/common/demo-action"
import { StatusDot, StatusLabel } from "@/components/common/status-dot"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Progress } from "@/components/ui/progress"
import {
  subagentRuns,
  subagentSummary,
  type SubagentRun,
  type SubagentStatus,
} from "@/mocks/subagents"
import { formatNumber } from "@/lib/format"
import { navigate } from "@/lib/router"

const STATUS_LABEL: Record<SubagentStatus, string> = {
  running: "выполняется",
  done: "готово",
  failed: "ошибка",
}

const STATUS_TONE: Record<SubagentStatus, "running" | "done" | "failed"> = {
  running: "running",
  done: "done",
  failed: "failed",
}

const ROLE_TONE: Record<string, string> = {
  reviewer: "border-primary/40 text-primary",
  analyst: "border-warning/40 text-warning",
  brainstormer: "border-success/40 text-success",
}

type Filter = "all" | SubagentStatus

const FILTERS: { id: Filter; label: string }[] = [
  { id: "all", label: "Все" },
  { id: "running", label: "Активные" },
  { id: "done", label: "Завершённые" },
  { id: "failed", label: "Ошибки" },
]

function StepIcon({ kind }: { kind: string }) {
  if (kind === "tool") {
    return <Terminal className="size-3" aria-hidden="true" />
  }
  if (kind === "result") {
    return <Check className="size-3" aria-hidden="true" />
  }
  if (kind === "error") {
    return <CircleAlert className="size-3" aria-hidden="true" />
  }
  return <Info className="size-3" aria-hidden="true" />
}

function RunDetails({
  run,
  onClose,
}: {
  run: SubagentRun
  onClose: () => void
}) {
  return (
    <aside
      className="absolute inset-y-0 right-0 z-30 flex w-[var(--panel-right-w)] shrink-0 flex-col border-l bg-panel min-[1440px]:static min-[1440px]:z-auto"
      aria-label="Параметры субагента"
      data-testid="subagent-details"
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-b px-3">
        <h2 className="text-[0.8125rem] font-semibold">Параметры</h2>
        <Badge variant="outline" className="ml-auto text-[0.75rem]">
          mock
        </Badge>
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={onClose}
          aria-label="Скрыть параметры субагента"
          title="Скрыть"
        >
          <X className="size-3.5" aria-hidden="true" />
        </Button>
      </div>

      <div className="min-h-0 flex-1 scrollbar-thin space-y-2.5 overflow-y-auto p-2.5">
        <section className="rounded-md border bg-card p-3">
          <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
            Запуск
          </h3>
          <dl className="mt-2 space-y-1.5 text-[0.75rem]">
            <div className="flex justify-between gap-2">
              <dt className="text-muted-foreground">Роль</dt>
              <dd className="font-mono text-[0.75rem]">{run.role}</dd>
            </div>
            <div className="flex justify-between gap-2">
              <dt className="text-muted-foreground">Модель</dt>
              <dd className="font-mono text-[0.75rem]">{run.model}</dd>
            </div>
            <div className="flex justify-between gap-2">
              <dt className="text-muted-foreground">Глубина</dt>
              <dd className="tabular-nums">{run.depth}</dd>
            </div>
            <div className="flex justify-between gap-2">
              <dt className="text-muted-foreground">Старт</dt>
              <dd className="font-mono text-[0.75rem] tabular-nums">
                {run.started}
              </dd>
            </div>
            <div className="flex justify-between gap-2">
              <dt className="text-muted-foreground">Длительность</dt>
              <dd className="tabular-nums">{run.duration}</dd>
            </div>
          </dl>
        </section>

        <section className="rounded-md border bg-card p-3">
          <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
            Инструменты
          </h3>
          <div className="mt-2 flex flex-wrap gap-1">
            {run.tools.map((tool) => (
              <span
                key={tool}
                className="rounded border bg-code px-1.5 py-0.5 font-mono text-[0.75rem]"
              >
                {tool}
              </span>
            ))}
          </div>
          <p className="mt-2 border-t pt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
            Изолированный набор инструментов. Файловые изменения вне песочницы
            запрещены контрактом субагента.
          </p>
        </section>

        <section className="rounded-md border bg-card p-3">
          <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
            Расход
          </h3>
          <dl className="mt-2 grid grid-cols-2 gap-2 text-[0.75rem]">
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Вход</dt>
              <dd className="font-medium tabular-nums">
                {formatNumber(run.usage.input)}
              </dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Выход</dt>
              <dd className="font-medium tabular-nums">
                {formatNumber(run.usage.output)}
              </dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Вызовы</dt>
              <dd className="font-medium tabular-nums">
                {run.usage.toolCalls}
              </dd>
            </div>
            <div>
              <dt className="text-[0.75rem] text-muted-foreground">Прогресс</dt>
              <dd className="font-medium tabular-nums">{run.progress}%</dd>
            </div>
          </dl>
        </section>

        <section className="rounded-md border bg-card p-3">
          <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
            Управление
          </h3>
          <div className="mt-2 flex flex-col gap-1.5">
            <DemoAction
              size="sm"
              demo="Остановка субагента и отмена его инструментов"
            >
              Остановить
            </DemoAction>
            <DemoAction
              size="sm"
              variant="outline"
              demo="Повторный запуск роли с той же задачей"
            >
              Запустить снова
            </DemoAction>
          </div>
          <DemoNote className="mt-2">
            Демо: управление не подключено к Rust-ядру, запуски не создаются.
          </DemoNote>
        </section>
      </div>
    </aside>
  )
}

/** The static design fixture. Rendered only when the backend is not live, never beside real data. */
export function SubagentsDemoWorkspace() {
  const [selectedId, setSelectedId] = React.useState(subagentRuns[0].id)
  const [filter, setFilter] = React.useState<Filter>("all")
  const [query, setQuery] = React.useState("")
  const [rightOpen, setRightOpen] = React.useState(
    () => window.matchMedia("(min-width: 1440px)").matches
  )

  const run = subagentRuns.find((item) => item.id === selectedId)!
  const visible = subagentRuns.filter((item) => {
    const matchesFilter = filter === "all" || item.status === filter
    const normalized = query.trim().toLowerCase()
    const matchesQuery =
      !normalized ||
      item.title.toLowerCase().includes(normalized) ||
      item.task.toLowerCase().includes(normalized) ||
      item.role.toLowerCase().includes(normalized)
    return matchesFilter && matchesQuery
  })

  return (
    <div
      className="relative flex h-full min-h-0"
      data-testid="subagents-workspace"
    >
      <aside
        className="hidden w-[var(--panel-left-w)] shrink-0 flex-col border-r bg-panel md:flex"
        aria-label="Запуски субагентов"
        data-testid="subagent-list"
      >
        <div className="flex h-11 shrink-0 items-center justify-between border-b px-2.5">
          <button
            type="button"
            onClick={() => navigate("chat")}
            className="inline-flex items-center gap-1 text-[0.8125rem] font-medium text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="size-3.5" aria-hidden="true" />
            Чат
          </button>
          <span className="text-[0.75rem] text-muted-foreground tabular-nums">
            {subagentSummary.total} запуска
          </span>
        </div>

        <div className="shrink-0 space-y-1.5 border-b p-2">
          <div className="relative">
            <Search
              className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="Поиск по задачам"
              aria-label="Поиск запусков субагентов"
              className="h-7 rounded-md pl-7 text-[0.8125rem]"
            />
          </div>
          <div
            className="grid grid-cols-2 gap-1"
            role="group"
            aria-label="Фильтр по состоянию"
          >
            {FILTERS.map((item) => (
              <button
                key={item.id}
                type="button"
                onClick={() => setFilter(item.id)}
                aria-pressed={filter === item.id}
                className={cn(
                  "h-7 rounded px-1.5 text-[0.75rem] transition-colors",
                  filter === item.id
                    ? "bg-accent text-accent-foreground"
                    : "text-muted-foreground hover:bg-muted hover:text-foreground"
                )}
              >
                {item.label}
              </button>
            ))}
          </div>
        </div>

        <div className="min-h-0 flex-1 scrollbar-thin space-y-1 overflow-y-auto p-1.5">
          {visible.map((item) => {
            const active = item.id === run.id
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => setSelectedId(item.id)}
                aria-current={active ? "true" : undefined}
                data-testid={`subagent-run-${item.id}`}
                className={cn(
                  "w-full rounded-md border px-2 py-1.5 text-left transition-colors",
                  active
                    ? "border-border bg-accent"
                    : "border-transparent hover:bg-muted"
                )}
              >
                <span className="flex items-center gap-1.5">
                  <StatusDot
                    tone={STATUS_TONE[item.status]}
                    pulse={item.status === "running"}
                  />
                  <span className="font-mono text-[0.75rem] text-muted-foreground">
                    {item.role}
                  </span>
                  <span className="ml-auto text-[0.6875rem] text-muted-foreground tabular-nums">
                    {item.duration}
                  </span>
                </span>
                <span className="mt-0.5 block truncate text-[0.75rem] leading-[1.35]">
                  {item.title}
                </span>
                <span className="block truncate text-[0.6875rem] leading-[1.35] text-muted-foreground">
                  {item.task}
                </span>
              </button>
            )
          })}
          {visible.length === 0 ? (
            <p className="px-2 py-6 text-center text-[0.75rem] text-muted-foreground">
              Нет запусков с таким фильтром.
            </p>
          ) : null}
        </div>

        <div className="shrink-0 border-t px-2.5 py-2 text-[0.6875rem] leading-[1.35] text-muted-foreground">
          mock fixtures · web/src/mocks/subagents.ts
        </div>
      </aside>

      <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
        <header className="flex h-11 shrink-0 items-center gap-2 border-b px-3">
          <div className="min-w-0 flex-1">
            <p className="truncate text-[0.8125rem] leading-[1.35] font-medium">
              {run.title}
            </p>
            <p className="flex items-center gap-1.5 text-[0.75rem] leading-[1.35] text-muted-foreground">
              <span className="font-mono">{run.role}</span>
              <span aria-hidden="true">·</span>
              <span>запуск {run.started}</span>
            </p>
          </div>
          <StatusLabel
            tone={STATUS_TONE[run.status]}
            pulse={run.status === "running"}
          >
            {STATUS_LABEL[run.status]}
          </StatusLabel>
          {run.status === "failed" ? (
            <DemoAction
              size="sm"
              variant="outline"
              demo="Повторный запуск субагента после ошибки"
            >
              <RotateCcw className="size-3.5" aria-hidden="true" />
              Повторить
            </DemoAction>
          ) : run.status === "running" ? (
            <DemoAction
              size="sm"
              variant="outline"
              demo="Остановка выполняющегося субагента"
            >
              <Square className="size-3" aria-hidden="true" />
              Остановить
            </DemoAction>
          ) : (
            <DemoAction
              size="sm"
              variant="outline"
              demo="Повторный запуск роли с той же задачей"
            >
              <Play className="size-3.5" aria-hidden="true" />
              Запустить снова
            </DemoAction>
          )}
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => setRightOpen((value) => !value)}
            aria-label={
              rightOpen
                ? "Скрыть параметры субагента"
                : "Показать параметры субагента"
            }
            aria-pressed={rightOpen}
            title={rightOpen ? "Скрыть параметры" : "Показать параметры"}
            data-testid="toggle-subagent-panel"
          >
            <PanelRight className="size-4" aria-hidden="true" />
          </Button>
        </header>

        <div className="min-h-0 flex-1 scrollbar-thin overflow-y-auto">
          <div className="mx-auto w-full max-w-[880px] px-4 py-4 sm:px-5">
            <div className="rounded-md border bg-card p-3">
              <div className="flex flex-wrap items-center gap-2">
                <Badge
                  variant="outline"
                  className={cn("font-mono text-[0.75rem]", ROLE_TONE[run.role])}
                >
                  {run.roleLabel.toLowerCase()}
                </Badge>
                <span className="font-mono text-[0.75rem] text-muted-foreground">
                  {run.id}
                </span>
                <span className="ml-auto text-[0.75rem] text-muted-foreground tabular-nums">
                  {run.progress}% · {run.duration}
                </span>
              </div>
              <Progress
                value={run.progress}
                className="mt-2 h-1.5"
                aria-label="Прогресс субагента"
              />
              <p className="mt-2.5 text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
                Задача
              </p>
              <p className="mt-1 text-[0.8125rem] leading-[1.55]">{run.task}</p>
              <div className="mt-2 flex flex-wrap items-center gap-1.5 border-t pt-2 text-[0.75rem] text-muted-foreground">
                <span>модель {run.model}</span>
                <span aria-hidden="true">·</span>
                <span>глубина {run.depth}</span>
                <span aria-hidden="true">·</span>
                <span>инструменты: {run.tools.join(", ")}</span>
              </div>
            </div>

            {run.error ? (
              <div className="mt-3 flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/[0.06] px-3 py-2 text-[0.75rem] leading-[1.55]">
                <CircleAlert
                  className="mt-0.5 size-3.5 shrink-0 text-destructive"
                  aria-hidden="true"
                />
                <p>
                  <span className="font-medium text-destructive">
                    Запуск остановлен.
                  </span>{" "}
                  {run.error}
                </p>
              </div>
            ) : null}

            <div className="mt-4">
              <h2 className="text-[0.75rem] font-semibold tracking-wide text-muted-foreground uppercase">
                Активность
              </h2>
              <ol className="mt-2 space-y-0" data-testid="subagent-activity">
                {run.steps.map((step, stepIndex) => {
                  const last = stepIndex === run.steps.length - 1
                  return (
                    <li key={step.id} className="flex gap-2.5">
                      <div className="flex w-4 shrink-0 flex-col items-center">
                        <span
                          className={cn(
                            "mt-1 flex size-4 items-center justify-center rounded-full border",
                            step.status === "failed"
                              ? "border-destructive/50 text-destructive"
                              : step.status === "running"
                                ? "border-primary/50 text-primary"
                                : "border-border text-muted-foreground"
                          )}
                        >
                          <StepIcon kind={step.kind} />
                        </span>
                        {!last ? (
                          <span className="w-px flex-1 bg-border" />
                        ) : null}
                      </div>
                      <div
                        className={cn("min-w-0 flex-1 pb-3", last && "pb-0")}
                      >
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-[0.8125rem] font-medium">
                            {step.title}
                          </span>
                          <span className="font-mono text-[0.6875rem] text-muted-foreground tabular-nums">
                            {step.time}
                          </span>
                          {step.status === "running" ? (
                            <StatusLabel tone="running" pulse>
                              выполняется
                            </StatusLabel>
                          ) : null}
                        </div>
                        <p className="mt-0.5 font-mono text-[0.75rem] leading-[1.35] text-muted-foreground">
                          {step.detail}
                        </p>
                      </div>
                    </li>
                  )
                })}
              </ol>
            </div>

            <div className="mt-4 rounded-md border bg-panel p-3">
              <div className="flex items-center gap-2">
                <h2 className="text-[0.75rem] font-semibold tracking-wide text-muted-foreground uppercase">
                  Отчёт
                </h2>
                <span className="text-[0.75rem] text-muted-foreground">
                  {run.status === "done" ? "готов" : "неполный"}
                </span>
                <DemoAction
                  variant="ghost"
                  size="xs"
                  className="ml-auto"
                  demo="Копирование отчёта субагента"
                  aria-label="Скопировать отчёт (демо)"
                  title="Копирование отчёта — демо"
                >
                  <Copy className="size-3" aria-hidden="true" />
                  Копировать
                </DemoAction>
              </div>
              <p className="mt-1.5 text-[0.8125rem] leading-[1.55] text-foreground/90">
                {run.report}
              </p>
              <DemoNote className="mt-2 border-t pt-2">
                Отчёт — фиксированный текст. В реальном продукте его собирает
                роль через Rust-ядро; в D1 вызовов нет.
              </DemoNote>
            </div>

            <p className="mt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
              {
                "Демонстрация состояний: running / done / failed. Действия и копирование не меняют данные."
              }
            </p>
          </div>
        </div>
      </section>

      {rightOpen ? (
        <RunDetails run={run} onClose={() => setRightOpen(false)} />
      ) : null}
    </div>
  )
}
