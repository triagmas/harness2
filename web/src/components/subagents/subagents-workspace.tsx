import * as React from "react"
import {
  ArrowLeft,
  CheckCircle2,
  CircleAlert,
  CircleSlash,
  FileText,
  Search,
  Terminal,
  Timer,
  Users,
} from "lucide-react"
import { cn } from "cn"

import {
  RunScreenHeader,
  StateCard,
  pluralRu,
  shortRunId,
} from "@/components/common/run-screen"
import { StatusLabel } from "@/components/common/status-dot"
import { SubagentsDemoWorkspace } from "@/components/subagents/subagents-demo"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import type { SubagentRecord, SubagentStep } from "@/lib/api"
import { useBackend } from "@/lib/backend"
import { useRunList, useRunSubagents } from "@/lib/run-data"
import { navigateToRun, useRunId } from "@/lib/router"

const STATUS_LABEL: Record<SubagentRecord["status"], string> = {
  running: "выполняется",
  completed: "готово",
  failed: "ошибка",
  cancelled: "отменено",
  incomplete: "неполный",
  interrupted: "прервано",
}

const STATUS_TONE: Record<
  SubagentRecord["status"],
  "running" | "done" | "failed" | "waiting" | "idle"
> = {
  running: "running",
  completed: "done",
  failed: "failed",
  cancelled: "waiting",
  incomplete: "waiting",
  interrupted: "waiting",
}

const VERDICT_LABEL: Record<string, string> = {
  allow: "разрешено",
  deny: "запрещено",
  ask: "спрошено",
}

function formatDuration(millis: number | null | undefined): string {
  if (millis === null || millis === undefined) {
    return "—"
  }
  if (millis < 1000) {
    return `${millis} мс`
  }
  const seconds = millis / 1000
  if (seconds < 60) {
    return `${seconds.toFixed(seconds < 10 ? 1 : 0)} с`
  }
  const minutes = Math.floor(seconds / 60)
  return `${minutes} мин ${Math.round(seconds % 60)} с`
}

function formatClock(iso: string | null | undefined): string {
  if (!iso) {
    return "—"
  }
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) {
    return iso
  }
  return date.toLocaleTimeString("ru-RU", {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  })
}

function StepRow({ step, index }: { step: SubagentStep; index: number }) {
  const denied = step.verdict === "deny"
  return (
    <li className="rounded-md border bg-card p-2.5" data-testid="subagent-step">
      <div className="flex items-center gap-2">
        <Terminal className="size-3 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate font-mono text-[0.75rem]">
          {index + 1}. {step.summary}
        </span>
        <Badge
          variant="outline"
          className={cn(
            "shrink-0 text-[0.6875rem]",
            denied ? "border-destructive/40 text-destructive" : undefined
          )}
        >
          {VERDICT_LABEL[step.verdict] ?? step.verdict}
        </Badge>
        <span
          className={cn(
            "shrink-0 font-mono text-[0.6875rem]",
            step.ran ? "text-success" : "text-muted-foreground"
          )}
        >
          {step.ran ? "ran" : "не выполнялся"}
        </span>
      </div>
      {step.output ? (
        <pre className="mt-1.5 max-h-40 overflow-auto rounded border bg-muted/40 p-2 font-mono text-[0.6875rem] whitespace-pre-wrap text-muted-foreground">
          {step.output}
        </pre>
      ) : null}
      {step.output_truncated ? (
        <p className="mt-1 text-[0.6875rem] text-warning">
          Вывод шага обрезан лимитом записи; полный текст остался в прогоне.
        </p>
      ) : null}
      {step.arguments !== null && step.arguments !== undefined ? (
        <details className="mt-1.5">
          <summary className="cursor-pointer text-[0.6875rem] text-muted-foreground">
            Аргументы вызова
          </summary>
          <pre className="mt-1 max-h-40 overflow-auto rounded border bg-muted/40 p-2 font-mono text-[0.6875rem] whitespace-pre-wrap">
            {JSON.stringify(step.arguments, null, 2)}
          </pre>
        </details>
      ) : null}
    </li>
  )
}

function RecordDetail({
  record,
  onBack,
}: {
  record: SubagentRecord
  onBack: () => void
}) {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto scrollbar-thin">
      <div className="flex min-h-11 flex-wrap items-center gap-2 border-b px-3 py-2">
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={onBack}
          aria-label="К списку субагентов"
          className="md:hidden"
        >
          <ArrowLeft className="size-3.5" aria-hidden="true" />
        </Button>
        <Users className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <h2 className="text-[0.8125rem] font-semibold">{record.role}</h2>
        {record.description ? (
          <span className="min-w-0 truncate text-[0.75rem] text-muted-foreground">
            {record.description}
          </span>
        ) : null}
        <span className="ml-auto flex shrink-0 items-center gap-2">
          <StatusLabel
            tone={STATUS_TONE[record.status]}
            pulse={record.status === "running"}
          >
            {STATUS_LABEL[record.status]}
          </StatusLabel>
        </span>
      </div>

      <div className="space-y-3 p-3">
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1.5 rounded-md border bg-card p-3 text-[0.75rem] sm:grid-cols-4">
          <div>
            <dt className="text-muted-foreground">Модель</dt>
            <dd className="truncate font-mono" title={record.model}>
              {record.model || "—"}
            </dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Глубина</dt>
            <dd className="tabular-nums">{record.depth}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Начат</dt>
            <dd className="tabular-nums">{formatClock(record.started_at)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Длительность</dt>
            <dd className="tabular-nums">{formatDuration(record.duration_ms)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Шагов</dt>
            <dd className="tabular-nums">{record.step_count}</dd>
          </div>
          <div className="sm:col-span-3">
            <dt className="text-muted-foreground">Инструменты</dt>
            <dd className="font-mono">{record.tools.join(", ") || "—"}</dd>
          </div>
        </dl>

        <section className="rounded-md border bg-card p-3">
          <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
            Задача
          </h3>
          <p className="mt-1.5 text-[0.75rem] leading-[1.55] whitespace-pre-wrap">
            {record.task}
          </p>
        </section>

        {record.error ? (
          <p className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 px-3 py-2 text-[0.75rem] text-destructive">
            <CircleAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
            <span className="font-mono">{record.error}</span>
          </p>
        ) : null}

        <section data-testid="subagent-trace">
          <div className="mb-1.5 flex items-center gap-2">
            <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
              Ход выполнения
            </h3>
            <span className="font-mono text-[0.6875rem] text-muted-foreground">
              {record.steps.length}
              {record.steps_truncated ? "+" : ""}{" "}
              {pluralRu(record.steps.length, "шаг", "шага", "шагов")}
            </span>
          </div>
          {record.steps.length === 0 ? (
            <p className="rounded-md border bg-card p-3 text-[0.75rem] text-muted-foreground">
              {record.status === "running"
                ? "Первый шаг ещё не записан."
                : "Роль не сделала ни одного вызова инструмента: это отчёт без шагов."}
            </p>
          ) : (
            <ol className="space-y-1.5">
              {record.steps.map((step, index) => (
                <StepRow key={`${record.id}-${index}`} step={step} index={index} />
              ))}
            </ol>
          )}
          {record.steps_truncated ? (
            <p className="mt-1.5 text-[0.6875rem] text-warning">
              Запись шагов обрезана лимитом; в прогоне может быть больше.
            </p>
          ) : null}
        </section>

        <section className="rounded-md border bg-card p-3" data-testid="subagent-report">
          <div className="flex items-center gap-2">
            <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
              Отчёт
            </h3>
            <FileText className="size-3 text-muted-foreground" aria-hidden="true" />
            {record.report_truncated ? (
              <Badge variant="outline" className="text-[0.6875rem] text-warning">
                обрезан
              </Badge>
            ) : null}
          </div>
          {record.report ? (
            <pre className="mt-1.5 font-sans text-[0.75rem] leading-[1.55] whitespace-pre-wrap">
              {record.report}
            </pre>
          ) : (
            <p className="mt-1.5 text-[0.75rem] text-muted-foreground">
              {record.status === "running"
                ? "Роль ещё не вернула отчёт."
                : "Отчёт пуст: роль завершилась без текста."}
            </p>
          )}
        </section>

        <div className="flex flex-wrap gap-x-4 gap-y-1 text-[0.6875rem] text-muted-foreground">
          <span className="font-mono">id: {record.id}</span>
          <span className="font-mono">прогон: {shortRunId(record.run_id)}</span>
          {record.deliverable ? (
            <span className="font-mono">deliverable: {record.deliverable}</span>
          ) : null}
          {record.transcript ? (
            <span className="font-mono">transcript: {record.transcript}</span>
          ) : null}
        </div>
        <p className="text-[0.6875rem] text-muted-foreground">
          Запись создана самим вызовом <code className="font-mono">task</code>: роль, шаги,
          отчёт и время взяты из прогона, а не из текста модели.
        </p>
      </div>
    </div>
  )
}

export function SubagentsWorkspace() {
  const { live } = useBackend()
  if (!live) {
    return <SubagentsDemoWorkspace />
  }
  return <RealSubagentsWorkspace />
}

function RealSubagentsWorkspace() {
  const hashRunId = useRunId()
  const { runs, error: runsError, loading: runsLoading, reload: reloadRuns } =
    useRunList(true)
  const runId = hashRunId ?? runs[0]?.run_id ?? null
  const { data, error, loading, reload } = useRunSubagents(runId)
  const running = (runs.find((run) => run.run_id === runId)?.status ?? "unknown") === "running"
  const [query, setQuery] = React.useState("")
  const [selectedId, setSelectedId] = React.useState<string | null>(null)

  const records = data?.records ?? []
  const filtered = records.filter((record) => {
    const needle = query.trim().toLowerCase()
    if (!needle) {
      return true
    }
    return (
      record.role.toLowerCase().includes(needle) ||
      record.description.toLowerCase().includes(needle) ||
      record.task.toLowerCase().includes(needle)
    )
  })
  const active =
    records.find((record) => record.id === selectedId) ?? records[0] ?? null

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="subagents-workspace">
      <RunScreenHeader
        title="Subagents"
        runs={runs}
        runId={runId}
        onRunChange={(next) => {
          setSelectedId(null)
          navigateToRun("subagents", next)
        }}
        onReload={() => {
          reloadRuns()
          reload()
        }}
        refreshing={loading || runsLoading}
      >
        {data && data.state !== "unavailable" ? (
          <span className="hidden text-[0.75rem] text-muted-foreground lg:inline">
            {data.summary.total ?? 0}{" "}
            {pluralRu(data.summary.total ?? 0, "запуск", "запуска", "запусков")} ·{" "}
            {(data.summary.roles ?? []).join(", ") || "ролей нет"}
          </span>
        ) : null}
      </RunScreenHeader>

      {!runId ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            title="Прогонов пока нет"
            testId="subagents-state-no-runs"
            action={
              <Button size="sm" onClick={() => (window.location.hash = "#/chat")}>
                <ArrowLeft className="size-3.5" aria-hidden="true" />
                К чату
              </Button>
            }
          >
            <p>
              Subagents показывает реальные вложенные запуски из журнала прогона. Запустите
              запрос с вызовом <code className="font-mono">task</code> в чате.
            </p>
          </StateCard>
        </div>
      ) : error && !data ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            tone="danger"
            title="Не удалось загрузить субагентов"
            testId="subagents-state-error"
            action={
              <Button size="sm" variant="outline" onClick={reload}>
                Повторить
              </Button>
            }
          >
            <p className="font-mono">{error}</p>
          </StateCard>
        </div>
      ) : data?.state === "unavailable" ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            tone="warning"
            title="Структурных записей нет"
            testId="subagents-state-unavailable"
            action={
              <Button size="sm" variant="outline" onClick={reload}>
                Проверить снова
              </Button>
            }
          >
            <p>{data.reason ?? "Прогон не писал структурированных записей."}</p>
            <p>
              У прогона есть только старый markdown-транскрипт. Показывать его как
              структурированный список означало бы выдать догадку за запись.
            </p>
          </StateCard>
        </div>
      ) : !data && loading ? (
        <div
          className="flex flex-1 items-center justify-center p-6 text-[0.8125rem] text-muted-foreground"
          data-testid="subagents-state-loading"
        >
          Загружаю реальных субагентов…
        </div>
      ) : data ? (
        <div className="flex min-h-0 flex-1">
          <aside
            className="hidden w-[var(--panel-left-w)] shrink-0 flex-col border-r bg-panel md:flex"
            aria-label="Запуски субагентов"
            data-testid="subagent-list"
          >
            <div className="shrink-0 border-b px-2.5 py-2">
              <div className="flex items-center justify-between text-[0.75rem]">
                <span className="font-medium text-muted-foreground">запуски</span>
                <span className="font-mono text-muted-foreground">
                  {shortRunId(data.run_id)}
                </span>
              </div>
              <div className="mt-1 flex flex-wrap gap-x-2 gap-y-0.5 text-[0.6875rem] text-muted-foreground">
                <span>всего {data.summary.total ?? 0}</span>
                {(data.summary.running ?? 0) > 0 ? (
                  <span className="text-primary">
                    активных {data.summary.running}
                  </span>
                ) : null}
                {(data.summary.failed ?? 0) > 0 ? (
                  <span className="text-destructive">
                    ошибок {data.summary.failed}
                  </span>
                ) : null}
                <span>
                  {pluralRu(data.summary.steps ?? 0, "шаг", "шага", "шагов")}{" "}
                  {data.summary.steps ?? 0}
                </span>
                <span>время {formatDuration(data.summary.duration_ms)}</span>
              </div>
            </div>

            <div className="shrink-0 p-2">
              <div className="relative">
                <Search
                  className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground"
                  aria-hidden="true"
                />
                <Input
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  placeholder="Фильтр ролей и задач"
                  aria-label="Фильтр субагентов"
                  className="h-7 rounded-md pl-7 text-[0.8125rem]"
                />
              </div>
            </div>

            <div className="min-h-0 flex-1 scrollbar-thin space-y-0.5 overflow-y-auto px-1.5 pb-2">
              {filtered.length === 0 ? (
                <p className="px-2 py-3 text-[0.75rem] leading-[1.5] text-muted-foreground">
                  {records.length === 0
                    ? running
                      ? "Прогон идёт, но task ещё не вызывался."
                      : "В этом прогоне субагенты не запускались."
                    : "Под фильтр ничего не подходит."}
                </p>
              ) : null}
              {filtered.map((record) => {
                const isActive = record.id === active?.id
                return (
                  <button
                    key={record.id}
                    type="button"
                    onClick={() => setSelectedId(record.id)}
                    aria-current={isActive ? "true" : undefined}
                    data-testid={`subagent-${record.role}`}
                    className={cn(
                      "flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors",
                      isActive ? "bg-accent" : "hover:bg-muted"
                    )}
                  >
                    <span className="mt-0.5 shrink-0">
                      {record.status === "completed" ? (
                        <CheckCircle2 className="size-3.5 text-success" aria-hidden="true" />
                      ) : record.status === "failed" ? (
                        <CircleAlert
                          className="size-3.5 text-destructive"
                          aria-hidden="true"
                        />
                      ) : record.status === "running" ? (
                        <Timer className="size-3.5 animate-pulse text-primary" aria-hidden="true" />
                      ) : (
                        <CircleSlash className="size-3.5 text-warning" aria-hidden="true" />
                      )}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="flex items-baseline gap-1.5">
                        <span className="truncate text-[0.75rem] font-medium">
                          {record.role}
                        </span>
                        <span
                          className={cn(
                            "shrink-0 text-[0.6875rem]",
                            record.status === "failed"
                              ? "text-destructive"
                              : record.status === "running"
                                ? "text-primary"
                                : "text-muted-foreground"
                          )}
                        >
                          {STATUS_LABEL[record.status]}
                        </span>
                      </span>
                      <span className="block truncate text-[0.6875rem] leading-[1.35] text-muted-foreground">
                        {record.description || record.task}
                      </span>
                      <span className="mt-0.5 flex gap-2 font-mono text-[0.6875rem] text-muted-foreground">
                        <span>{formatDuration(record.duration_ms)}</span>
                        <span>
                          {record.step_count}{" "}
                          {pluralRu(record.step_count, "шаг", "шага", "шагов")}
                        </span>
                        <span>{formatClock(record.started_at)}</span>
                      </span>
                    </span>
                  </button>
                )
              })}
            </div>
          </aside>

          <main className="flex min-w-0 flex-1 flex-col" data-testid="subagent-detail">
            {data.state === "partial" ? (
              <p className="border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
                Часть записей не прочиталась: список может быть неполным.
              </p>
            ) : null}
            {data.truncated ? (
              <p className="border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
                Показаны первые {data.summary.shown ?? data.records.length} записей из{" "}
                {data.summary.total ?? data.records.length}. Полный список — в каталоге
                прогона.
              </p>
            ) : null}
            {data.errors.map((message) => (
              <p
                key={message}
                className="border-b border-destructive/40 bg-destructive/5 px-3 py-2 font-mono text-[0.6875rem] text-destructive"
              >
                {message}
              </p>
            ))}
            {active ? (
              <RecordDetail record={active} onBack={() => setSelectedId(null)} />
            ) : (
              <div className="flex flex-1 items-center justify-center p-6">
                <StateCard
                  title={running ? "Пока никого" : "Субагентов нет"}
                  testId="subagents-state-empty"
                >
                  <p>
                    {running
                      ? "Прогон ещё идёт: первый task появится здесь, как только начнётся."
                      : "В этом прогоне не было вызовов task. Экран не подставляет демо-записи."}
                  </p>
                </StateCard>
              </div>
            )}
          </main>
        </div>
      ) : null}

      {runsError ? (
        <p className="border-t px-3 py-1.5 text-[0.6875rem] text-muted-foreground">
          Список прогонов не обновился: {runsError}
        </p>
      ) : null}
    </div>
  )
}
