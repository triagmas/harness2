import * as React from "react"
import {
  AlertTriangle,
  CheckCircle2,
  CircleSlash,
  FlaskConical,
  LockKeyhole,
  RefreshCw,
  ShieldCheck,
  XCircle,
} from "lucide-react"
import { cn } from "cn"

import { StateCard } from "@/components/common/run-screen"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card"
import { ScrollArea } from "@/components/ui/scroll-area"
import {
  getPilotRun,
  listPilotRuns,
  type PilotCheck,
  type PilotMetrics,
  type PilotReport,
  type PilotRunSummary,
  type PilotVerify,
} from "@/lib/api"
import { useBackend } from "@/lib/backend"
import { navigateToRun, useRunId } from "@/lib/router"

const VERDICT_TONE: Record<string, string> = {
  IMPROVEMENT_DEMONSTRATED: "border-success/40 text-success",
  TRANSFER_DEMONSTRATED: "border-success/40 text-success",
  PASS: "border-success/40 text-success",
  INCONCLUSIVE: "border-warning/40 text-warning",
  NO_TRANSFER_EVIDENCE: "border-warning/40 text-warning",
  NO_IMPROVEMENT: "border-warning/40 text-warning",
  REGRESSION: "border-destructive/40 text-destructive",
  NO_CANDIDATE: "border-destructive/40 text-destructive",
  FAIL: "border-destructive/40 text-destructive",
  RED_TO_GREEN: "border-success/40 text-success",
  GREEN_TO_GREEN: "border-success/40 text-success",
  GREEN_TO_RED: "border-destructive/40 text-destructive",
  RED_TO_RED: "border-destructive/40 text-destructive",
  NOT_MEASURED: "text-muted-foreground",
}

function tone(value: string | null | undefined): string {
  return (value && VERDICT_TONE[value]) || "text-muted-foreground"
}

function VerdictBadge({ value }: { value: string | null | undefined }) {
  return (
    <Badge
      variant="outline"
      className={cn("font-mono text-[0.625rem]", tone(value))}
    >
      {value ?? "—"}
    </Badge>
  )
}

function cost(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return "—"
  }
  return `$${value.toFixed(4)}`
}

function SideBadge({ check }: { check: PilotCheck }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[0.75rem]">
      {check.passed ? (
        <CheckCircle2 className="size-3.5 text-success" aria-hidden="true" />
      ) : (
        <XCircle className="size-3.5 text-destructive" aria-hidden="true" />
      )}
      <span className="font-mono text-[0.6875rem]">{check.task}</span>
      <span className="text-muted-foreground">/</span>
      <span className="font-mono text-[0.6875rem]">{check.side}</span>
    </span>
  )
}

function Checks({ checks }: { checks: PilotCheck[] }) {
  if (checks.length === 0) {
    return <p className="text-[0.75rem] text-muted-foreground">Проверок нет.</p>
  }
  return (
    <div className="space-y-2" data-testid="pilot-checks">
      {checks.map((check) => (
        <div
          key={`${check.task}:${check.side}:${check.tree_id}`}
          className="rounded-md border bg-card p-2.5"
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <SideBadge check={check} />
            <VerdictBadge value={check.passed ? "PASS" : "FAIL"} />
          </div>
          {check.changed.length > 0 ? (
            <p className="mt-1.5 text-[0.6875rem] text-muted-foreground">
              Изменено:{" "}
              <span className="font-mono">{check.changed.join(", ")}</span>
            </p>
          ) : null}
          {check.problems.length > 0 ? (
            <ul className="mt-1.5 list-disc space-y-0.5 pl-4 text-[0.6875rem] text-destructive">
              {check.problems.map((problem) => (
                <li key={problem}>{problem}</li>
              ))}
            </ul>
          ) : null}
          {check.command ? (
            <details className="mt-1.5 text-[0.6875rem] text-muted-foreground">
              <summary className="cursor-pointer font-mono">
                {check.command.command}
              </summary>
              <pre className="mt-1 max-h-40 overflow-auto rounded bg-muted p-2 whitespace-pre-wrap">
                {check.command.stdout}
                {check.command.stderr}
              </pre>
            </details>
          ) : null}
        </div>
      ))}
    </div>
  )
}

function MetricRow({
  label,
  baseline,
  candidate,
}: {
  label: string
  baseline: boolean | null | undefined
  candidate: boolean | null | undefined
}) {
  const mark = (value: boolean | null | undefined) =>
    value === null || value === undefined ? (
      <span className="text-muted-foreground">не измерено</span>
    ) : value ? (
      <span className="text-success">PASS</span>
    ) : (
      <span className="text-destructive">FAIL</span>
    )
  return (
    <div className="grid grid-cols-[8rem_1fr_1fr] items-center gap-2 border-t py-1.5 text-[0.75rem] first:border-t-0">
      <span className="text-muted-foreground">{label}</span>
      <span>база: {mark(baseline)}</span>
      <span>кандидат: {mark(candidate)}</span>
    </div>
  )
}

function Metrics({ metrics }: { metrics: PilotMetrics | null }) {
  if (!metrics) {
    return <p className="text-[0.75rem] text-muted-foreground">Метрик нет.</p>
  }
  return (
    <div data-testid="pilot-metrics">
      <MetricRow
        label="origin"
        baseline={metrics.baseline_origin_passed}
        candidate={metrics.candidate_origin_passed}
      />
      <MetricRow
        label="held-out"
        baseline={metrics.baseline_held_out_passed}
        candidate={metrics.candidate_held_out_passed}
      />
      <MetricRow
        label="next-task"
        baseline={metrics.baseline_next_passed}
        candidate={metrics.candidate_next_passed}
      />
      <p className="mt-2 text-[0.6875rem] text-muted-foreground">
        {metrics.confidence}; n={metrics.cases}. Overfit gap:{" "}
        {metrics.overfit_gap === null ? "—" : metrics.overfit_gap}
      </p>
      {metrics.regressions.length > 0 ? (
        <p className="mt-1 text-[0.6875rem] text-destructive">
          Регрессии: {metrics.regressions.join("; ")}
        </p>
      ) : null}
      {metrics.false_improvement.length > 0 ? (
        <ul className="mt-1 list-disc space-y-0.5 pl-4 text-[0.6875rem] text-warning">
          {metrics.false_improvement.map((item) => (
            <li key={item}>{item}</li>
          ))}
        </ul>
      ) : null}
    </div>
  )
}

function Detail({ report, verify }: { report: PilotReport; verify: PilotVerify }) {
  const nextTask = report.next_task
  return (
    <div className="space-y-3" data-testid="pilot-detail">
      <Card>
        <CardHeader className="pb-2">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div>
              <CardTitle className="flex items-center gap-2 text-sm">
                <FlaskConical className="size-4" aria-hidden="true" />
                {report.title || report.pilot_id}
              </CardTitle>
              <CardDescription className="mt-1 font-mono text-[0.6875rem]">
                {report.run_id}
              </CardDescription>
            </div>
            <div className="flex flex-wrap gap-1">
              <VerdictBadge value={report.primary} />
              <VerdictBadge value={`TRANSFER=${report.transfer}`} />
              <VerdictBadge value={`GATE=${report.gate_passed ? "PASS" : "FAIL"}`} />
              <VerdictBadge value={`REAL=${report.real_pilot}`} />
            </div>
          </div>
        </CardHeader>
        <CardContent className="space-y-2 text-[0.75rem]">
          <p className="flex items-center gap-1.5 text-muted-foreground">
            <LockKeyhole className="size-3.5" aria-hidden="true" />
            Только чтение: страница не применяет и не продвигает изменения.
          </p>
          <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
            <div>
              <p className="text-[0.6875rem] text-muted-foreground">Режим</p>
              <p className="font-mono text-[0.6875rem]">{report.mode}</p>
            </div>
            <div>
              <p className="text-[0.6875rem] text-muted-foreground">Статус</p>
              <p className="font-mono text-[0.6875rem]">{report.status}</p>
            </div>
            <div>
              <p className="text-[0.6875rem] text-muted-foreground">Дерево базы</p>
              <p className="font-mono text-[0.6875rem]">{report.base_tree}</p>
            </div>
            <div>
              <p className="text-[0.6875rem] text-muted-foreground">Кандидат</p>
              <p className="font-mono text-[0.6875rem]">
                {report.candidate_tree ?? "—"}
              </p>
            </div>
          </div>
          <p
            className={cn(
              "flex items-center gap-1.5",
              verify.ok ? "text-success" : "text-destructive"
            )}
            data-testid="pilot-verify"
          >
            {verify.ok ? (
              <ShieldCheck className="size-3.5" aria-hidden="true" />
            ) : (
              <AlertTriangle className="size-3.5" aria-hidden="true" />
            )}
            {verify.ok
              ? `Доказательства целы: ${verify.checked_artifacts} артефактов, провенанс полный.`
              : `Доказательства повреждены: ${verify.problems.join("; ")}`}
          </p>
          <p className="text-[0.6875rem] text-muted-foreground">
            Карантин: {report.quarantine.state} — {report.quarantine.reason}
          </p>
        </CardContent>
      </Card>

      <div className="grid gap-3 lg:grid-cols-2">
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm">База → кандидат → held-out</CardTitle>
          </CardHeader>
          <CardContent>
            <Metrics metrics={report.metrics} />
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm">Бюджет и стоимость</CardTitle>
          </CardHeader>
          <CardContent className="space-y-1 text-[0.75rem]">
            <div className="flex justify-between">
              <span className="text-muted-foreground">Запросы</span>
              <span className="font-mono">{report.usage.requests}</span>
            </div>
            <div className="flex justify-between">
              <span className="text-muted-foreground">Токены</span>
              <span className="font-mono">{report.usage.tokens}</span>
            </div>
            <div className="flex justify-between">
              <span className="text-muted-foreground">Стоимость</span>
              <span className="font-mono">
                {cost(report.usage.cost_usd)}
                {report.usage.cost_reported ? "" : " (не сообщена)"}
              </span>
            </div>
            {report.owner ? (
              <p className="pt-1 text-[0.6875rem] text-muted-foreground">
                {report.owner.provider} · {report.owner.model}
              </p>
            ) : (
              <p className="pt-1 text-[0.6875rem] text-muted-foreground">
                Владелец не одобрял реальные вызовы.
              </p>
            )}
            {report.phases.length > 0 ? (
              <div className="pt-2">
                {report.phases.map((phase) => (
                  <div
                    key={phase.name}
                    className="flex justify-between border-t py-1 text-[0.6875rem]"
                  >
                    <span className="text-muted-foreground">{phase.name}</span>
                    <span className="font-mono">
                      {phase.requests} req · {phase.tokens} tok ·{" "}
                      {cost(phase.cost_usd)}
                    </span>
                  </div>
                ))}
              </div>
            ) : null}
          </CardContent>
        </Card>
      </div>

      <Card>
        <CardHeader className="pb-2">
          <CardTitle className="text-sm">Следующая задача</CardTitle>
        </CardHeader>
        <CardContent>
          {nextTask === null ? (
            <div
              className="flex items-start gap-2 rounded-md border border-warning/40 bg-warning/5 p-3"
              data-testid="pilot-no-transfer"
            >
              <CircleSlash
                className="mt-0.5 size-4 shrink-0 text-warning"
                aria-hidden="true"
              />
              <div>
                <p className="font-mono text-[0.75rem] font-semibold text-warning">
                  NO_TRANSFER_EVIDENCE
                </p>
                <p className="mt-0.5 text-[0.75rem] text-muted-foreground">
                  Следующая задача ещё не измерена. Улучшение на origin и held-out не
                  доказывает перенос: нужен отдельный прогон{" "}
                  <code className="font-mono">pilot next-task</code>.
                </p>
              </div>
            </div>
          ) : (
            <div className="space-y-2" data-testid="pilot-next">
              <div className="flex flex-wrap items-center gap-2">
                <VerdictBadge value={nextTask.verdict.primary} />
                <VerdictBadge value={nextTask.verdict.transfer} />
                <span className="font-mono text-[0.6875rem] text-muted-foreground">
                  {nextTask.created_at}
                </span>
              </div>
              <Checks checks={nextTask.checks} />
              <p className="text-[0.6875rem] text-muted-foreground">
                {nextTask.limitations.join(" ")}
              </p>
            </div>
          )}
        </CardContent>
      </Card>

      <div className="grid gap-3 lg:grid-cols-2">
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm">Проверки origin и held-out</CardTitle>
          </CardHeader>
          <CardContent>
            <Checks
              checks={report.checks.filter((check) => check.task !== "next")}
            />
          </CardContent>
        </Card>
        <Card>
          <CardHeader className="pb-2">
            <CardTitle className="text-sm">Границы и ограничения</CardTitle>
          </CardHeader>
          <CardContent className="space-y-1.5 text-[0.75rem] text-muted-foreground">
            {report.limitations.map((item) => (
              <p key={item}>{item}</p>
            ))}
            {report.gate ? (
              <p className="pt-1">
                Gate: {report.gate.verdict} — {report.gate.note}
              </p>
            ) : null}
            <p className="font-mono text-[0.6875rem]">
              artifacts: {report.artifacts} · trust: {report.trust}
            </p>
            {report.taint.length > 0 ? (
              <p className="font-mono text-[0.6875rem]">
                taint: {report.taint.join(", ")}
              </p>
            ) : null}
          </CardContent>
        </Card>
      </div>
    </div>
  )
}

function Unavailable({ onRetry }: { onRetry: () => void }) {
  return (
    <StateCard title="Живой backend не подключён" testId="pilot-offline">
      <p>
        Пилот M9-D читает evidence из <code>runs/</code> через локальный{" "}
        <code>harness serve</code>. В демо-режиме страница не подставляет
        вымышленные прогоны.
      </p>
      <Button variant="outline" size="sm" className="mt-2" onClick={onRetry}>
        <RefreshCw className="size-3.5" aria-hidden="true" />
        Проверить снова
      </Button>
    </StateCard>
  )
}

export function PilotWorkspace() {
  const { live, recheck } = useBackend()
  const selected = useRunId()
  const [runs, setRuns] = React.useState<PilotRunSummary[]>([])
  const [detail, setDetail] = React.useState<{
    report: PilotReport
    verify: PilotVerify
  } | null>(null)
  const [loading, setLoading] = React.useState(false)
  const [error, setError] = React.useState<string | null>(null)

  const refresh = React.useCallback(() => {
    if (!live) {
      return
    }
    setLoading(true)
    setError(null)
    listPilotRuns()
      .then(setRuns)
      .catch((reason: unknown) =>
        setError(reason instanceof Error ? reason.message : String(reason))
      )
      .finally(() => setLoading(false))
  }, [live])

  React.useEffect(() => {
    // Start outside the effect body: the lint rule treats a synchronous setState here as a
    // cascading render, and the first paint must not wait for the fetch anyway.
    const timer = window.setTimeout(() => refresh(), 0)
    return () => window.clearTimeout(timer)
  }, [refresh])

  React.useEffect(() => {
    if (!live || !selected) {
      return
    }
    let cancelled = false
    Promise.resolve().then(() => {
      if (!cancelled) {
        setLoading(true)
        setError(null)
      }
    })
    getPilotRun(selected)
      .then((value) => {
        if (!cancelled) {
          setDetail(value)
        }
      })
      .catch((reason: unknown) => {
        if (!cancelled) {
          setError(reason instanceof Error ? reason.message : String(reason))
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoading(false)
        }
      })
    return () => {
      cancelled = true
    }
  }, [live, selected])

  if (!live) {
    return (
      <div className="h-full overflow-auto p-3">
        <Unavailable onRetry={() => recheck()} />
      </div>
    )
  }

  return (
    <div className="flex h-full min-h-0" data-testid="pilot-workspace">
      <aside className="flex w-80 shrink-0 flex-col border-r bg-panel">
        <div className="flex items-center justify-between border-b px-3 py-2">
          <div>
            <h1 className="text-sm font-semibold">Пилот M9-D</h1>
            <p className="text-[0.6875rem] text-muted-foreground">
              read-only evidence
            </p>
          </div>
          <Button
            variant="ghost"
            size="icon"
            aria-label="Обновить список"
            onClick={refresh}
            disabled={loading}
          >
            <RefreshCw
              className={cn("size-4", loading && "animate-spin")}
              aria-hidden="true"
            />
          </Button>
        </div>
        <ScrollArea className="min-h-0 flex-1">
          <div className="space-y-1 p-2" data-testid="pilot-run-list">
            {runs.length === 0 ? (
              <p className="p-2 text-[0.75rem] text-muted-foreground">
                Прогонов пока нет. Запустите{" "}
                <code className="font-mono">harness pilot run</code>.
              </p>
            ) : null}
            {runs.map((run) => (
              <button
                key={run.run_id}
                type="button"
                onClick={() => navigateToRun("pilot", run.run_id)}
                data-testid={`pilot-run-${run.run_id}`}
                className={cn(
                  "w-full rounded-md border p-2 text-left text-[0.75rem] transition-colors hover:bg-muted",
                  selected === run.run_id && "bg-accent"
                )}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-[0.6875rem]">
                    {run.title || run.pilot_id || run.run_id}
                  </span>
                  <VerdictBadge value={run.primary ?? run.status} />
                </div>
                <div className="mt-1 flex flex-wrap gap-1 text-[0.625rem] text-muted-foreground">
                  <span>{run.mode ?? "?"}</span>
                  <span>·</span>
                  <span>{run.real_pilot ?? "?"}</span>
                  {run.verified ? (
                    <>
                      <span>·</span>
                      <span className="text-success">verified</span>
                    </>
                  ) : null}
                </div>
                {run.error ? (
                  <p className="mt-1 text-[0.625rem] text-destructive">
                    {run.error}
                  </p>
                ) : null}
              </button>
            ))}
          </div>
        </ScrollArea>
        <div className="border-t px-3 py-2 text-[0.625rem] text-muted-foreground">
          Нет кнопок apply/promote: доверенное дерево меняет только владелец через
          M9-C.
        </div>
      </aside>

      <section className="min-w-0 flex-1 overflow-auto p-3">
        {error ? (
          <StateCard tone="danger" title="Пилот не прочитан" testId="pilot-error">
            <p>{error}</p>
            {selected ? (
              <p className="mt-1">
                Прогон <code className="font-mono">{selected}</code> не прошёл
                проверку целостности или отсутствует.
              </p>
            ) : null}
          </StateCard>
        ) : null}
        {!error && !selected ? (
          <StateCard title="Выберите прогон" testId="pilot-empty">
            <p>
              Слева — проверенные pilot-прогоны: база → кандидат → held-out →
              next-task, с гейтом, метриками, стоимостью и контрпримерами.
            </p>
          </StateCard>
        ) : null}
        {!error && selected && loading && !detail ? (
          <p className="text-[0.75rem] text-muted-foreground">Читаю evidence…</p>
        ) : null}
        {!error && detail && detail.report.run_id === selected ? (
          <Detail report={detail.report} verify={detail.verify} />
        ) : null}
        {!error &&
        selected &&
        detail &&
        detail.report.run_id === selected &&
        detail.report.next_task === null ? (
          <p className="mt-3 flex items-center gap-1.5 text-[0.6875rem] text-muted-foreground">
            <AlertTriangle className="size-3.5" aria-hidden="true" />
            Улучшение не считается переносом, пока не измерена следующая задача.
          </p>
        ) : null}
      </section>
    </div>
  )
}