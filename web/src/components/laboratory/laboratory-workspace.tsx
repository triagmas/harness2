import * as React from "react"
import {
  AlertTriangle,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  FlaskConical,
  LockKeyhole,
  RefreshCw,
  ShieldCheck,
  XCircle,
} from "lucide-react"

import { StateCard } from "@/components/common/run-screen"
import { UnifiedDiff } from "@/components/diff/diff-view"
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import {
  ApiError,
  getLaboratoryExperiment,
  getLaboratoryOverview,
  getLaboratoryQuarantine,
  getLaboratoryReview,
  getPilotRun,
  listLaboratoryAudit,
  listLaboratoryExperiments,
  listLaboratoryQuarantine,
  listLaboratoryReviews,
  listPilotRuns,
  setImprovementMode,
  type ImprovementMode,
  type LaboratoryExperiment,
  type LaboratoryOverview,
  type LaboratoryQuarantineDetail,
  type PilotReport,
  type PromotionAuditEntry,
  type PromotionReview,
} from "@/lib/api"
import { useBackend } from "@/lib/backend"
import {
  LABORATORY_TAB_LABELS,
  laboratoryTabs,
  navigateToLaboratory,
  useLaboratorySelection,
  useLaboratoryTab,
  useRoute,
  type LaboratoryTab,
} from "@/lib/router"
import { cn } from "cn"

function errorText(reason: unknown): string {
  if (reason instanceof ApiError) {
    return `HTTP ${reason.status}${reason.code ? ` · ${reason.code}` : ""} · ${reason.message}`
  }
  return reason instanceof Error ? reason.message : String(reason)
}

function formatDate(value: string | null | undefined): string {
  if (!value) {
    return "—"
  }
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) {
    return value
  }
  return date.toLocaleString("ru-RU", {
    day: "2-digit",
    month: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  })
}

function formatBytes(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return "—"
  }
  if (value < 1024) {
    return `${value} B`
  }
  if (value < 1024 * 1024) {
    return `${(value / 1024).toFixed(1)} KiB`
  }
  return `${(value / (1024 * 1024)).toFixed(1)} MiB`
}

function shortHash(value: string | null | undefined): string {
  return value ? `${value.slice(0, 12)}…` : "—"
}

const TONE: Record<string, string> = {
  verified: "border-success/40 text-success",
  promoted: "border-success/40 text-success",
  PASS: "border-success/40 text-success",
  IMPROVEMENT_DEMONSTRATED: "border-success/40 text-success",
  TRANSFER_DEMONSTRATED: "border-success/40 text-success",
  RED_TO_GREEN: "border-success/40 text-success",
  GREEN_TO_GREEN: "border-success/40 text-success",
  provisional: "border-warning/40 text-warning",
  proposed: "border-warning/40 text-warning",
  INCONCLUSIVE: "border-warning/40 text-warning",
  NO_IMPROVEMENT: "border-warning/40 text-warning",
  NO_TRANSFER_EVIDENCE: "border-warning/40 text-warning",
  rejected: "border-destructive/40 text-destructive",
  blocked: "border-destructive/40 text-destructive",
  corrupt: "border-destructive/40 text-destructive",
  FAIL: "border-destructive/40 text-destructive",
  REGRESSION: "border-destructive/40 text-destructive",
}

function StatusBadge({ value }: { value: string | null | undefined }) {
  return (
    <Badge
      variant="outline"
      className={cn("font-mono text-[0.625rem]", TONE[value ?? ""] ?? "text-muted-foreground")}
    >
      {value ?? "—"}
    </Badge>
  )
}

function VerifiedBadge({ verified }: { verified: boolean }) {
  return verified ? (
    <span className="inline-flex items-center gap-1 text-[0.6875rem] text-success">
      <CheckCircle2 className="size-3.5" aria-hidden="true" />
      verified
    </span>
  ) : (
    <span className="inline-flex items-center gap-1 text-[0.6875rem] text-destructive">
      <XCircle className="size-3.5" aria-hidden="true" />
      не verified
    </span>
  )
}

/**
 * The status badge already spells out `verified`; a second badge would only repeat it. A failed
 * verification is never hidden, even when the manifest claims the same status.
 */
function duplicatesVerificationBadge(experiment: {
  status: string
  verified: boolean
}): boolean {
  return experiment.verified && experiment.status.trim().toLowerCase() === "verified"
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-[0.6875rem] text-muted-foreground">{label}</dt>
      <dd className="mt-0.5 text-[0.75rem] break-words">{children}</dd>
    </div>
  )
}

/** A label/value pair laid directly into a two-column `<dl>` grid. */
function PairField({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="min-w-0 text-[0.6875rem] text-muted-foreground">{label}</dt>
      <dd className="min-w-0 text-[0.75rem] break-words">{children}</dd>
    </>
  )
}

function Loading({ label }: { label: string }) {
  return (
    <div className="p-4 text-[0.75rem] text-muted-foreground" data-testid="lab-loading">
      {label}
    </div>
  )
}

function ErrorCard({
  error,
  onRetry,
  testId,
}: {
  error: string
  onRetry: () => void
  testId: string
}) {
  return (
    <StateCard
      tone="danger"
      title="Реальные данные не прочитаны"
      testId={testId}
      action={
        <Button size="sm" variant="outline" onClick={onRetry}>
          <RefreshCw className="size-3.5" aria-hidden="true" />
          Повторить
        </Button>
      }
    >
      <p className="font-mono text-[0.75rem] break-words">{error}</p>
      <p className="mt-1 text-[0.75rem] text-muted-foreground">
        Ошибка не заменяется пустым списком или выдуманным результатом.
      </p>
    </StateCard>
  )
}

function EmptyCard({
  title,
  children,
  testId,
}: {
  title: string
  children: React.ReactNode
  testId: string
}) {
  return (
    <StateCard title={title} testId={testId}>
      <div className="text-[0.75rem] text-muted-foreground">{children}</div>
    </StateCard>
  )
}

function useLoad<T>(load: () => Promise<T>, key: string) {
  const [nonce, setNonce] = React.useState(0)
  const requestKey = `${key}:${nonce}`
  const [state, setState] = React.useState<{
    key: string
    data: T | null
    error: string | null
    loading: boolean
  }>({ key: "", data: null, error: null, loading: true })
  const loader = React.useRef(load)
  React.useEffect(() => {
    loader.current = load
  }, [load])
  const reload = React.useCallback(() => setNonce((value) => value + 1), [])

  React.useEffect(() => {
    let active = true
    loader
      .current()
      .then((data) => {
        if (active) {
          setState({ key: requestKey, data, error: null, loading: false })
        }
      })
      .catch((reason: unknown) => {
        if (active) {
          setState({
            key: requestKey,
            data: null,
            error: errorText(reason),
            loading: false,
          })
        }
      })
    return () => {
      active = false
    }
  }, [requestKey])

  const current = state.key === requestKey
  return {
    data: current ? state.data : null,
    error: current ? state.error : null,
    loading: !current || state.loading,
    reload,
  }
}

function useSelection<T>(
  items: T[],
  selection: string | null,
  id: (item: T) => string
): T | null {
  if (selection) {
    return items.find((item) => id(item) === selection) ?? null
  }
  return items[0] ?? null
}

/**
 * One switch Manual | Full Auto. It changes nothing locally: the password goes to this same server
 * process, which verifies it against the owner hash and answers with the new status. The banner is
 * rendered only after the server confirmed the switch, never optimistically.
 */
function ImprovementModeCard({
  mode,
  onReload,
}: {
  mode: ImprovementMode
  onReload: () => void
}) {
  const [password, setPassword] = React.useState("")
  const [csrf, setCsrf] = React.useState<string | undefined>(undefined)
  const [pending, setPending] = React.useState<"MANUAL" | "FULL_AUTO" | null>(null)
  const [error, setError] = React.useState<string | null>(null)
  const [confirmed, setConfirmed] = React.useState<string | null>(null)

  const available = mode.configured && mode.state !== "unavailable"
  const isFullAuto = mode.mode === "FULL_AUTO"
  const switchMode = async (target: "MANUAL" | "FULL_AUTO") => {
    if (!available || pending) {
      return
    }
    if (target === "FULL_AUTO" && !password) {
      setError("Введите пароль владельца: Full Auto включает только он")
      return
    }
    setPending(target)
    setError(null)
    setConfirmed(null)
    try {
      const result = await setImprovementMode(target, password, csrf)
      if (result.csrf) {
        setCsrf(result.csrf)
      }
      setPassword("")
      setConfirmed(
        `Режим ${result.status.mode === "FULL_AUTO" ? "Full Auto" : "Manual"} подтверждён сервером`
      )
      onReload()
    } catch (reason: unknown) {
      setError(errorText(reason))
    } finally {
      setPending(null)
    }
  }

  return (
    <Card className="border-warning/40" data-testid="improvement-mode">
      <CardHeader className="pb-2">
        <CardTitle className="flex items-center gap-2 text-[0.875rem]">
          <ShieldCheck className="size-4 text-warning" aria-hidden="true" />
          Режим улучшения · {isFullAuto ? "Full Auto" : "Manual"}
        </CardTitle>
        <CardDescription className="text-[0.75rem]">
          Manual — дефолт. Full Auto — opt-in владельца: пароль проверяется внутри процесса
          harness, отдельный демон и установка не нужны.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-1.5 text-[0.75rem]">
        <div className="flex flex-wrap items-center gap-1.5">
          <Button
            size="sm"
            variant={!isFullAuto ? "secondary" : "outline"}
            disabled={!available || pending !== null || !isFullAuto}
            onClick={() => void switchMode("MANUAL")}
            data-testid="mode-manual"
          >
            Manual
          </Button>
          <Button
            size="sm"
            variant={isFullAuto ? "secondary" : "outline"}
            disabled={!available || pending !== null || isFullAuto}
            onClick={() => void switchMode("FULL_AUTO")}
            title={
              available
                ? "Full Auto включает пароль владельца (проверяется внутри процесса harness)"
                : "Full Auto недоступен: сначала `harness mode init` с паролем владельца"
            }
            data-testid="mode-full-auto"
          >
            Full Auto
          </Button>
          <Badge variant="outline" className="border-warning/40 text-[0.625rem] text-warning">
            {pending ? "проверяю…" : mode.state}
          </Badge>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <input
            type="password"
            value={password}
            onChange={(event) => setPassword(event.target.value)}
            autoComplete="current-password"
            placeholder="пароль владельца"
            aria-label="Пароль владельца"
            className="h-8 min-w-0 flex-1 rounded-md border bg-background px-2 font-mono text-[0.6875rem] outline-none focus-visible:ring-2 focus-visible:ring-ring"
            data-testid="mode-password"
          />
        </div>
        {error ? (
          <p className="font-mono text-[0.6875rem] text-destructive" data-testid="mode-error">
            {error}
          </p>
        ) : null}
        {confirmed ? (
          <p className="text-[0.6875rem] text-success" data-testid="mode-confirmed">
            {confirmed}
          </p>
        ) : null}
        <p className="font-mono text-[0.6875rem] text-warning">{mode.reason}</p>
        <p className="text-muted-foreground">{mode.detail}</p>
        <p className="text-muted-foreground">
          Поверхности: {mode.allowed_surfaces.length} объявленных · лимит{" "}
          {mode.limits.promotions_per_day}/день
          {mode.policy_version !== null ? ` · policy v${mode.policy_version}` : ""}
        </p>
      </CardContent>
    </Card>
  )
}

function OverviewTab({ overview }: { overview: ReturnType<typeof useLoad<LaboratoryOverview>> }) {
  if (overview.loading && !overview.data) {
    return <Loading label="Читаю реальные M9-A/B/C/D артефакты…" />
  }
  if (overview.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard
          error={overview.error}
          onRetry={overview.reload}
          testId="lab-overview-error"
        />
      </div>
    )
  }
  if (!overview.data) {
    return null
  }
  const data = overview.data
  const counts = data.counts
  const experimentNote =
    counts.experiments_measured < counts.experiments
      ? `измерено ${counts.experiments_measured} из ${counts.experiments}`
      : "все опубликованные"
  const verifiedNote =
    counts.self_declared_verified_experiments > 0
      ? `подтверждено ${counts.verified_experiments} из ${counts.experiments_measured}; заявлено без evidence: ${counts.self_declared_verified_experiments}`
      : `подтверждено ${counts.verified_experiments} из ${counts.experiments_measured} проверенных`
  const realNote =
    data.m9d_real.state === "LOCAL_EVIDENCE_CONSISTENT"
      ? `локально согласованных заявок: ${data.m9d_real.local_evidence_consistent}; провайдер не подтверждён`
      : data.m9d_real.state === "CLAIM_UNVERIFIED"
        ? `заявок real без проверяемого evidence: ${data.m9d_real.unverified_claims}`
        : "real-mode заявок нет"
  const cards = [
    ["Эксперименты M9-A", counts.experiments, experimentNote],
    ["Verified", counts.verified_experiments, verifiedNote],
    ["INCONCLUSIVE", counts.inconclusive_experiments, "PASS ≠ improvement"],
    ["Кандидаты M9-C", counts.reviews, "read-only review"],
    ["Карантин M9-B", counts.quarantine, "изолированные данные"],
    ["Пилоты M9-D", counts.pilot_runs, "отчёты, не запуски"],
  ] as const

  return (
    <ScrollArea className="h-full">
      <div className="space-y-4 p-3 md:p-4" data-testid="lab-overview">
        <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
          <Card className="border-destructive/40">
            <CardHeader className="pb-2">
              <CardTitle className="flex items-center gap-2 text-[0.875rem]">
                <LockKeyhole className="size-4 text-destructive" aria-hidden="true" />
                Owner gate · BLOCKED
              </CardTitle>
              <CardDescription className="text-[0.75rem]">
                Доверенное дерево не меняется: Manual — режим по умолчанию.
              </CardDescription>
            </CardHeader>
            <CardContent className="space-y-1 text-[0.75rem]">
              <p className="font-mono text-[0.6875rem] text-destructive">
                {data.owner_gate.reason}
              </p>
              <p className="text-muted-foreground">
                Full Auto включается паролем владельца на переключателе режима; отдельной
                программы, сокета и установки на хост нет.
              </p>
            </CardContent>
          </Card>
          <Card className="border-warning/40">
            <CardHeader className="pb-2">
              <CardTitle className="flex items-center gap-2 text-[0.875rem]">
                <FlaskConical className="size-4 text-warning" aria-hidden="true" />
                M9-D evidence · {data.m9d_real.state}
              </CardTitle>
              <CardDescription className="text-[0.75rem]">{data.m9d_real.note}</CardDescription>
            </CardHeader>
            <CardContent className="space-y-0.5 text-[0.75rem] text-muted-foreground">
              <div>
                local evidence consistent:{" "}
                <span className="font-mono">{data.m9d_real.local_evidence_consistent}</span>
              </div>
              <div>
                provider-verified runs:{" "}
                <span className="font-mono">{data.m9d_real.provider_verified_runs}</span>
                {" · "}
                {data.m9d_real.provider_attestation}
              </div>
              <div>{realNote}.</div>
            </CardContent>
          </Card>
          <ImprovementModeCard
            mode={data.improvement_mode}
            onReload={overview.reload}
          />
        </div>

        <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
          {cards.map(([label, value, note]) => (
            <div key={label} className="rounded-md border bg-card p-3">
              <div className="text-[0.6875rem] text-muted-foreground">{label}</div>
              <div className="mt-1 text-2xl font-semibold tabular-nums">{value}</div>
              <div className="text-[0.6875rem] text-muted-foreground">{note}</div>
            </div>
          ))}
        </div>

        <div className="grid gap-3 lg:grid-cols-3">
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">M9-A · эксперименты</CardTitle>
            </CardHeader>
            <CardContent className="text-[0.75rem] text-muted-foreground">
              Манифесты, бюджеты, evidence hashes и проверка целостности. PASS не означает improvement.
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">M9-B/C · карантин и review</CardTitle>
            </CardHeader>
            <CardContent className="text-[0.75rem] text-muted-foreground">
              Изолированные кандидаты и read-only diff/evidence. Мутации и продвижение закрыты.
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">M9-D · pilot evidence</CardTitle>
            </CardHeader>
            <CardContent className="text-[0.75rem] text-muted-foreground">
              Реальные отчёты с held-out/next-task. LAB-R01 не запускает модель и не платит за запросы.
            </CardContent>
          </Card>
        </div>

        {data.warnings.length > 0 ? (
          <div className="rounded-md border border-warning/40 bg-warning/5 p-3">
            <div className="flex items-center gap-2 text-[0.75rem] font-medium text-warning">
              <AlertTriangle className="size-4" aria-hidden="true" />
              Предупреждения чтения
            </div>
            <ul className="mt-1 list-disc space-y-0.5 pl-5 text-[0.6875rem] text-muted-foreground">
              {data.warnings.map((warning) => (
                <li key={warning} className="break-words font-mono">
                  {warning}
                </li>
              ))}
            </ul>
          </div>
        ) : null}
      </div>
    </ScrollArea>
  )
}

function ExperimentsTab({ selection }: { selection: string | null }) {
  const list = useLoad(listLaboratoryExperiments, "experiments")
  const experiments = list.data?.experiments ?? []
  const selected = useSelection(experiments, selection, (item) => item.run_id)
  const detail = useLoad(
    () =>
      selected
        ? getLaboratoryExperiment(selected.run_id)
        : Promise.resolve(null as LaboratoryExperiment | null),
    `experiment:${selected?.run_id ?? "none"}`
  )

  if (list.loading && !list.data) {
    return <Loading label="Читаю эксперименты M9-A…" />
  }
  if (list.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard error={list.error} onRetry={list.reload} testId="lab-experiments-error" />
      </div>
    )
  }
  if (experiments.length === 0) {
    return (
      <div className="p-3 md:p-4">
        <EmptyCard title="Экспериментов M9-A нет" testId="lab-experiments-empty">
          В <code className="font-mono">runs/*/experiment/experiment.json</code> нет опубликованных
          манифестов. Это честное пустое состояние, а не успешный запуск.
        </EmptyCard>
      </div>
    )
  }

  const item = detail.data ?? selected
  return (
    <div className="flex h-full min-h-0 flex-col md:flex-row" data-testid="lab-experiments">
      <aside
        aria-label="Эксперименты"
        className="flex max-h-[42%] w-full shrink-0 flex-col border-b bg-panel md:max-h-none md:w-[20rem] md:border-r md:border-b-0"
      >
        <div className="flex h-9 shrink-0 items-center justify-between border-b px-2.5 text-[0.75rem] text-muted-foreground">
          <span>
            {list.data?.truncated
              ? `Экспериментов: показано ${experiments.length} из ${list.data.total}`
              : `Экспериментов: ${experiments.length}`}
          </span>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={list.reload}
            aria-label="Обновить эксперименты"
          >
            <RefreshCw className={cn("size-3.5", list.loading && "animate-spin")} />
          </Button>
        </div>
        <ScrollArea className="min-h-0 flex-1">
          <div className="space-y-1 p-1.5">
            {experiments.map((experiment) => (
              <button
                key={experiment.run_id}
                type="button"
                onClick={() => navigateToLaboratory("experiments", experiment.run_id)}
                className={cn(
                  "w-full rounded-md border p-2 text-left transition-colors hover:bg-muted",
                  selected?.run_id === experiment.run_id && "bg-accent"
                )}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-[0.6875rem]">
                    {experiment.run_id}
                  </span>
                  <StatusBadge value={experiment.status} />
                </div>
                <div className="mt-1 line-clamp-2 text-[0.6875rem] text-muted-foreground">
                  {experiment.title || "без task"}
                </div>
                <div className="mt-1 flex items-center gap-2">
                  {duplicatesVerificationBadge(experiment) ? null : (
                    <VerifiedBadge verified={experiment.verified} />
                  )}
                  <StatusBadge value={experiment.verdict.gate} />
                </div>
              </button>
            ))}
          </div>
        </ScrollArea>
      </aside>
      <section className="min-h-0 flex-1 overflow-hidden">
        {detail.loading && !detail.data ? (
          <Loading label="Читаю манифест и план…" />
        ) : detail.error ? (
          <div className="p-3 md:p-4">
            <ErrorCard error={detail.error} onRetry={detail.reload} testId="lab-experiment-error" />
          </div>
        ) : !item ? (
          <div className="p-3 md:p-4">
            <EmptyCard title="Эксперимент не найден" testId="lab-experiment-missing">
              Выбранный run отсутствует в текущем списке.
            </EmptyCard>
          </div>
        ) : (
          <ExperimentDetail experiment={item} />
        )}
      </section>
    </div>
  )
}

function ExperimentDetail({ experiment }: { experiment: LaboratoryExperiment }) {
  const plan = experiment.plan
  const budget = experiment.budget
  const used = budget?.used
  const limits = budget?.limits
  return (
    <ScrollArea className="h-full">
      <div className="space-y-4 p-3 md:p-4" data-testid="lab-experiment-detail">
        <div
          className="flex flex-wrap items-start justify-between gap-2"
          data-testid="lab-experiment-header"
        >
          <div className="min-w-0">
            <h2 className="font-mono text-[0.875rem] font-semibold break-all">
              {experiment.run_id}
            </h2>
            <p className="mt-0.5 text-[0.75rem] text-muted-foreground">
              {experiment.title || "task не указан"}
            </p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <StatusBadge value={experiment.status} />
            <StatusBadge value={experiment.verdict.gate} />
            {duplicatesVerificationBadge(experiment) ? null : (
              <VerifiedBadge verified={experiment.verified} />
            )}
          </div>
        </div>

        {experiment.problems.length > 0 ? (
          <div className="rounded-md border border-destructive/40 bg-destructive/5 p-2.5">
            <div className="text-[0.75rem] font-medium text-destructive">Проблемы проверки</div>
            <ul className="mt-1 list-disc space-y-0.5 pl-5 font-mono text-[0.6875rem]">
              {experiment.problems.map((problem) => (
                <li key={problem} className="break-words">
                  {problem}
                </li>
              ))}
            </ul>
          </div>
        ) : null}

        <div className="grid gap-3 sm:grid-cols-2">
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Сравнение</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid grid-cols-[minmax(6.5rem,auto)_minmax(0,1fr)] gap-x-3 gap-y-1.5">
                <PairField label="baseline">
                  <code className="font-mono text-[0.6875rem] break-all">
                    {experiment.baseline_id}
                  </code>
                </PairField>
                <PairField label="candidate">
                  <code className="font-mono text-[0.6875rem] break-all">
                    {experiment.candidate_id}
                  </code>
                </PairField>
                <PairField label="parent candidate">
                  <code className="font-mono text-[0.6875rem] break-all">
                    {experiment.parent_candidate_id ?? "—"}
                  </code>
                </PairField>
                <PairField label="suite">
                  {experiment.suite
                    ? `${experiment.suite.id}@${experiment.suite.version}`
                    : "—"}
                </PairField>
                <PairField label="создан">{formatDate(experiment.created_at)}</PairField>
                <PairField label="evidence-файлов">{experiment.evidence}</PairField>
              </dl>
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Бюджет</CardTitle>
            </CardHeader>
            <CardContent className="space-y-1 text-[0.75rem]">
              <BudgetRow label="время, с" used={used?.time_secs} limit={limits?.time_secs} />
              <BudgetRow label="файлы" used={used?.files} limit={limits?.files} />
              <BudgetRow label="запросы" used={used?.requests} limit={limits?.requests} />
              <BudgetRow
                label="диск"
                used={used?.disk_bytes}
                limit={limits?.disk_bytes}
                format={formatBytes}
              />
              <BudgetRow
                label="spend, cents"
                used={used?.spend_cents}
                limit={limits?.spend_cents}
              />
            </CardContent>
          </Card>
        </div>

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">План и probe</CardTitle>
            <CardDescription className="text-[0.6875rem]">
              Только объявленные операции; exec/shell/network в probe отсутствуют.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-2 text-[0.75rem]">
            <dl className="grid gap-2 sm:grid-cols-2">
              <Field label="plan id">
                <code className="font-mono text-[0.6875rem]">{plan?.id ?? experiment.plan_id ?? "—"}</code>
              </Field>
              <Field label="fixture">
                <code className="font-mono text-[0.6875rem] break-all">{plan?.fixture ?? "—"}</code>
              </Field>
              <Field label="proposals">
                {plan?.proposals?.length
                  ? plan.proposals.map((proposal) => `${proposal.zone}:${proposal.path}`).join(", ")
                  : "—"}
              </Field>
              <Field label="probe steps">{plan?.probe?.steps?.length ?? "—"}</Field>
            </dl>
            {plan?.proposals?.length ? (
              <ul className="space-y-1">
                {plan.proposals.map((proposal) => (
                  <li key={`${proposal.zone}:${proposal.path}`} className="font-mono text-[0.6875rem]">
                    {proposal.zone} · {proposal.path}
                  </li>
                ))}
              </ul>
            ) : null}
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Producer и taint</CardTitle>
          </CardHeader>
          <CardContent className="grid gap-2 sm:grid-cols-2">
            <Field label="mode">{experiment.producer.mode}</Field>
            <Field label="model">{experiment.producer.model ?? "—"}</Field>
            <Field label="requests">{experiment.producer.requests}</Field>
            <Field label="taint">
              {experiment.taint.length ? experiment.taint.join(", ") : "—"}
            </Field>
            <Field label="notes">{experiment.notes || "—"}</Field>
            <Field label="source">
              <code className="font-mono text-[0.6875rem] break-all">{experiment.source}</code>
            </Field>
          </CardContent>
        </Card>
      </div>
    </ScrollArea>
  )
}

function BudgetRow({
  label,
  used,
  limit,
  format = (value) => String(value),
}: {
  label: string
  used: number | null | undefined
  limit: number | null | undefined
  format?: (value: number) => string
}) {
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-muted-foreground">{label}</span>
      <span className="font-mono text-[0.6875rem]">
        {used == null ? "—" : format(used)} / {limit == null ? "—" : format(limit)}
      </span>
    </div>
  )
}

function CandidatesTab({ selection }: { selection: string | null }) {
  const list = useLoad(listLaboratoryReviews, "reviews")
  const candidates = list.data?.reviews ?? []
  const selected = useSelection(candidates, selection, (item) => item.run)
  const detail = useLoad(
    () =>
      selected
        ? getLaboratoryReview(selected.run)
        : Promise.resolve(null as PromotionReview | null),
    `review:${selected?.run ?? "none"}`
  )

  if (list.loading && !list.data) {
    return <Loading label="Читаю кандидатов M9-C…" />
  }
  if (list.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard error={list.error} onRetry={list.reload} testId="lab-candidates-error" />
      </div>
    )
  }
  if (candidates.length === 0) {
    return (
      <div className="p-3 md:p-4">
        <EmptyCard title="Кандидатов M9-C нет" testId="lab-candidates-empty">
          Нет run с готовым review. Продвижение выполняется в Full Auto, который включает владелец
          паролем.
        </EmptyCard>
      </div>
    )
  }

  const review = detail.data
  return (
    <div className="flex h-full min-h-0 flex-col md:flex-row" data-testid="lab-candidates">
      <aside className="flex max-h-[42%] w-full shrink-0 flex-col border-b bg-panel md:max-h-none md:w-[21rem] md:border-r md:border-b-0">
        <div className="flex h-9 shrink-0 items-center justify-between border-b px-2.5 text-[0.75rem] text-muted-foreground">
          <span>
            {list.data?.truncated
              ? `Кандидатов: показано ${candidates.length} из ${list.data.total}`
              : `Кандидатов: ${candidates.length}`}
          </span>
          <Button variant="ghost" size="icon-sm" onClick={list.reload} aria-label="Обновить кандидатов">
            <RefreshCw className={cn("size-3.5", list.loading && "animate-spin")} />
          </Button>
        </div>
        <ScrollArea className="min-h-0 flex-1">
          <div className="space-y-1 p-1.5">
            {candidates.map((candidate) => (
              <button
                key={candidate.run}
                type="button"
                onClick={() => navigateToLaboratory("candidates", candidate.run)}
                className={cn(
                  "w-full rounded-md border p-2 text-left transition-colors hover:bg-muted",
                  selected?.run === candidate.run && "bg-accent"
                )}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-[0.6875rem]">{candidate.run}</span>
                  <StatusBadge value={candidate.verdict} />
                </div>
                <div className="mt-1 line-clamp-2 text-[0.6875rem] text-muted-foreground">
                  {candidate.title || candidate.task || "без task"}
                </div>
                <div className="mt-1 text-[0.625rem] text-muted-foreground">
                  {candidate.acceptance?.status === "accepted" ? "accepted" : "не принят"} ·{" "}
                  {candidate.high_risk.length} high-risk
                </div>
              </button>
            ))}
          </div>
        </ScrollArea>
      </aside>
      <section className="min-h-0 flex-1 overflow-hidden">
        {detail.loading && !review ? (
          <Loading label="Читаю review, diff и evidence…" />
        ) : detail.error ? (
          <div className="p-3 md:p-4">
            <ErrorCard error={detail.error} onRetry={detail.reload} testId="lab-review-error" />
          </div>
        ) : !review ? (
          <div className="p-3 md:p-4">
            <EmptyCard title="Review не найден" testId="lab-review-missing">
              Выбранный кандидат отсутствует в текущем списке.
            </EmptyCard>
          </div>
        ) : (
          <CandidateDetail review={review} />
        )}
      </section>
    </div>
  )
}

function CandidateDetail({ review }: { review: PromotionReview }) {
  return (
    <ScrollArea className="h-full">
      <div className="space-y-4 p-3 md:p-4" data-testid="lab-candidate-detail">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0">
            <h2 className="font-mono text-[0.875rem] font-semibold break-all">{review.run}</h2>
            <p className="mt-0.5 text-[0.75rem] text-muted-foreground">{review.title || review.task}</p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <StatusBadge value={review.verdict} />
            <StatusBadge value={review.acceptance?.status ?? "no"} />
          </div>
        </div>

        <div className="rounded-md border border-destructive/40 bg-destructive/5 p-2.5 text-[0.75rem]">
          <div className="flex items-center gap-2 font-medium text-destructive">
            <LockKeyhole className="size-3.5" aria-hidden="true" />
            Продвижение недоступно
          </div>
          <p className="mt-1 text-muted-foreground">
            Review только для чтения. Ручной approve/reject из Laboratory закрыт
            (OWNER_AUTH_NOT_CONFIGURED); автоматические продвижения выполняет Full Auto в процессе
            harness.
          </p>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Gate</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="space-y-1 text-[0.75rem]">
              <div className="flex items-center justify-between gap-2">
                <span className="text-muted-foreground">verdict</span>
                <StatusBadge value={review.gate?.verdict} />
              </div>
              <Field label="suite">
                {review.gate?.suite_id
                  ? `${review.gate.suite_id}@${review.gate.suite_version ?? "?"}`
                  : "—"}
              </Field>
              <Field label="unmeasured">
                {review.gate?.unmeasured?.length ? review.gate.unmeasured.join(", ") : "—"}
              </Field>
              {review.gate?.problems?.length ? (
                <Field label="problems">
                  <span className="text-destructive">{review.gate.problems.join("; ")}</span>
                </Field>
              ) : null}
              </dl>
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Идентификаторы</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid gap-1.5">
                <Field label="baseline">
                  <code className="font-mono text-[0.6875rem] break-all">{review.baseline_id}</code>
                </Field>
                <Field label="candidate">
                  <code className="font-mono text-[0.6875rem] break-all">{review.candidate_id}</code>
                </Field>
                <Field label="review id">
                  <code className="font-mono text-[0.6875rem] break-all">{review.review_id}</code>
                </Field>
                <Field label="changes">{review.changes?.length ?? 0}</Field>
              </dl>
            </CardContent>
          </Card>
        </div>

        {review.high_risk.length > 0 ? (
          <div className="rounded-md border border-warning/40 bg-warning/5 p-2.5">
            <div className="text-[0.75rem] font-medium text-warning">High-risk пути</div>
            <ul className="mt-1 space-y-0.5 font-mono text-[0.6875rem]">
              {review.high_risk.map((risk) => (
                <li key={`${risk.path}:${risk.rule}`}>
                  {risk.path} · {risk.rule}
                </li>
              ))}
            </ul>
          </div>
        ) : null}

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Diff</CardTitle>
            <CardDescription className="text-[0.6875rem]">
              Unified diff из review; файлы не пересобираются браузером.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <UnifiedDiff diff={review.diff} truncated={false} />
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Evidence</CardTitle>
          </CardHeader>
          <CardContent>
            {review.evidence?.length ? (
              <ul className="space-y-1 text-[0.6875rem]">
                {review.evidence.map((evidence) => (
                  <li key={`${evidence.kind}:${evidence.path}`} className="flex flex-wrap gap-2">
                    <span className="font-mono text-muted-foreground">{evidence.kind}</span>
                    <span className="font-mono break-all">{evidence.path}</span>
                    <span className="text-muted-foreground">{formatBytes(evidence.bytes)}</span>
                    <span className="font-mono text-muted-foreground">{shortHash(evidence.sha256)}</span>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="text-[0.75rem] text-muted-foreground">Evidence не указан.</p>
            )}
          </CardContent>
        </Card>
      </div>
    </ScrollArea>
  )
}

function QuarantineTab({ selection }: { selection: string | null }) {
  const list = useLoad(listLaboratoryQuarantine, "quarantine")
  const entries = list.data?.entries ?? []
  const selected = useSelection(entries, selection, (item) => item.candidate_id)
  const [query, setQuery] = React.useState("")
  const detail = useLoad(
    () =>
      selected
        ? getLaboratoryQuarantine(selected.candidate_id, query)
        : Promise.resolve(null as LaboratoryQuarantineDetail | null),
    `quarantine:${selected?.candidate_id ?? "none"}:${query}`
  )

  if (list.loading && !list.data) {
    return <Loading label="Читаю карантин M9-B…" />
  }
  if (list.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard error={list.error} onRetry={list.reload} testId="lab-quarantine-error" />
      </div>
    )
  }
  if (entries.length === 0) {
    return (
      <div className="p-3 md:p-4">
        <EmptyCard title="Карантин пуст" testId="lab-quarantine-empty">
          Нет записей <code className="font-mono">quarantine/</code>. Импорт, удаление и
          восстановление в Laboratory не выполняются.
        </EmptyCard>
      </div>
    )
  }

  return (
    <div className="flex h-full min-h-0 flex-col md:flex-row" data-testid="lab-quarantine">
      <aside className="flex max-h-[42%] w-full shrink-0 flex-col border-b bg-panel md:max-h-none md:w-[21rem] md:border-r md:border-b-0">
        <div className="flex h-9 shrink-0 items-center justify-between border-b px-2.5 text-[0.75rem] text-muted-foreground">
          <span>
            {list.data?.truncated
              ? `Записей: показано ${entries.length} из ${list.data.total}`
              : `Записей: ${entries.length}`}
          </span>
          <Button variant="ghost" size="icon-sm" onClick={list.reload} aria-label="Обновить карантин">
            <RefreshCw className={cn("size-3.5", list.loading && "animate-spin")} />
          </Button>
        </div>
        <ScrollArea className="min-h-0 flex-1">
          <div className="space-y-1 p-1.5">
            {entries.map((entry) => (
              <button
                key={entry.candidate_id}
                type="button"
                onClick={() => navigateToLaboratory("quarantine", entry.candidate_id)}
                className={cn(
                  "w-full rounded-md border p-2 text-left transition-colors hover:bg-muted",
                  selected?.candidate_id === entry.candidate_id && "bg-accent"
                )}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-[0.6875rem]">{entry.candidate_id}</span>
                  <StatusBadge value={entry.state} />
                </div>
                <div className="mt-1 text-[0.625rem] text-muted-foreground">
                  {entry.files} файлов · {formatBytes(entry.bytes)} · {entry.trust}
                </div>
                {entry.problems.length > 0 ? (
                  <div className="mt-1 text-[0.625rem] text-destructive">
                    проблем: {entry.problems.length}
                  </div>
                ) : null}
              </button>
            ))}
          </div>
        </ScrollArea>
      </aside>
      <section className="min-h-0 flex-1 overflow-hidden">
        {detail.loading && !detail.data ? (
          <Loading label="Читаю запись и preview…" />
        ) : detail.error ? (
          <div className="p-3 md:p-4">
            <ErrorCard error={detail.error} onRetry={detail.reload} testId="lab-quarantine-detail-error" />
          </div>
        ) : !detail.data ? (
          <div className="p-3 md:p-4">
            <EmptyCard title="Запись не найдена" testId="lab-quarantine-missing">
              Выбранная запись отсутствует в текущем списке.
            </EmptyCard>
          </div>
        ) : (
          <QuarantineDetail detail={detail.data} query={query} onQuery={setQuery} onRefresh={detail.reload} />
        )}
      </section>
    </div>
  )
}

function QuarantineDetail({
  detail,
  query,
  onQuery,
  onRefresh,
}: {
  detail: LaboratoryQuarantineDetail
  query: string
  onQuery: (value: string) => void
  onRefresh: () => void
}) {
  const manifest = detail.manifest
  return (
    <ScrollArea className="h-full">
      <div className="space-y-4 p-3 md:p-4" data-testid="lab-quarantine-detail">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0">
            <h2 className="font-mono text-[0.875rem] font-semibold break-all">
              {detail.candidate_id}
            </h2>
            <p className="mt-0.5 text-[0.75rem] text-muted-foreground">
              source run: {manifest.source.run_id}
            </p>
          </div>
          <StatusBadge value={detail.state} />
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Источник</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid gap-1.5">
                <Field label="experiment status">{manifest.source.experiment_status}</Field>
                <Field label="gate">{manifest.source.gate}</Field>
                <Field label="producer">{manifest.source.producer.mode}</Field>
                <Field label="imported">{formatDate(manifest.imported_at)}</Field>
                <Field label="expires">{formatDate(manifest.expires_at)}</Field>
              </dl>
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Изоляция</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid gap-1.5">
                <Field label="trust">{manifest.labels.trust}</Field>
                <Field label="taint">
                  {manifest.labels.taint.length ? manifest.labels.taint.join(", ") : "—"}
                </Field>
                <Field label="baseline">{shortHash(manifest.baseline_id)}</Field>
                <Field label="candidate">{shortHash(manifest.candidate.tree_id)}</Field>
                <Field label="files">{manifest.bundle.length}</Field>
              </dl>
            </CardContent>
          </Card>
        </div>

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Файлы</CardTitle>
          </CardHeader>
          <CardContent>
            <ul className="space-y-1 font-mono text-[0.6875rem]">
              {manifest.bundle.map((file) => (
                <li key={file.path} className="flex flex-wrap gap-2">
                  <span className="break-all">{file.path}</span>
                  <span className="text-muted-foreground">{file.kind}</span>
                  <span className="text-muted-foreground">{formatBytes(file.bytes)}</span>
                  <span className="text-muted-foreground">{shortHash(file.sha256)}</span>
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Quoted preview</CardTitle>
            <CardDescription className="text-[0.6875rem]">
              Текст из preview показывается как данные; он не исполняется и не вставляется как HTML.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-2">
            <div className="flex flex-wrap gap-1.5">
              <input
                value={query}
                onChange={(event) => onQuery(event.target.value)}
                placeholder="поиск по тексту"
                aria-label="Поиск в preview"
                className="h-8 min-w-0 flex-1 rounded-md border bg-background px-2 font-mono text-[0.75rem] outline-none focus-visible:ring-2 focus-visible:ring-ring"
              />
              <Button size="sm" variant="outline" onClick={onRefresh}>
                <RefreshCw className="size-3.5" aria-hidden="true" />
                Preview
              </Button>
            </div>
            {detail.preview_error ? (
              <div className="rounded-md border border-warning/40 bg-warning/5 p-2 text-[0.6875rem]">
                <div className="font-medium text-warning">Preview недоступен</div>
                <p className="mt-0.5 font-mono text-muted-foreground">{detail.preview_error}</p>
              </div>
            ) : detail.preview.length === 0 ? (
              <p className="text-[0.75rem] text-muted-foreground">Совпадений нет.</p>
            ) : (
              <ul className="space-y-1.5">
                {detail.preview.map((snippet, index) => (
                  <li
                    key={`${snippet.path}:${snippet.line}:${index}`}
                    className="rounded border bg-card p-2"
                  >
                    <div className="flex flex-wrap items-center gap-2 font-mono text-[0.625rem] text-muted-foreground">
                      <span className="break-all">
                        {snippet.path}:{snippet.line}
                      </span>
                      {snippet.label ? <span>label={snippet.label}</span> : null}
                    </div>
                    <pre className="mt-1 overflow-x-auto font-mono text-[0.6875rem] whitespace-pre-wrap">
                      {snippet.text}
                    </pre>
                  </li>
                ))}
              </ul>
            )}
          </CardContent>
        </Card>
      </div>
    </ScrollArea>
  )
}

function PilotTab({ selection }: { selection: string | null }) {
  const list = useLoad(listPilotRuns, "pilots")
  const runs = list.data ?? []
  const selected = useSelection(runs, selection, (item) => item.run_id)
  const detail = useLoad(
    () =>
      selected
        ? getPilotRun(selected.run_id)
        : Promise.resolve(null as { report: PilotReport } | null),
    `pilot:${selected?.run_id ?? "none"}`
  )

  if (list.loading && !list.data) {
    return <Loading label="Читаю отчёты M9-D…" />
  }
  if (list.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard error={list.error} onRetry={list.reload} testId="lab-pilot-error" />
      </div>
    )
  }
  if (runs.length === 0) {
    return (
      <div className="p-3 md:p-4">
        <EmptyCard title="Пилотов M9-D нет" testId="lab-pilot-empty">
          Нет <code className="font-mono">runs/*/pilot/pilot.json</code>. LAB-R01 не запускает
          real LLM pilot; пустой список не означает успешный pilot.
        </EmptyCard>
      </div>
    )
  }

  const report = detail.data?.report
  return (
    <div className="flex h-full min-h-0 flex-col md:flex-row" data-testid="lab-pilot">
      <aside className="flex max-h-[42%] w-full shrink-0 flex-col border-b bg-panel md:max-h-none md:w-[21rem] md:border-r md:border-b-0">
        <div className="flex h-9 shrink-0 items-center justify-between border-b px-2.5 text-[0.75rem] text-muted-foreground">
          <span>Отчётов: {runs.length}</span>
          <Button variant="ghost" size="icon-sm" onClick={list.reload} aria-label="Обновить пилоты">
            <RefreshCw className={cn("size-3.5", list.loading && "animate-spin")} />
          </Button>
        </div>
        <ScrollArea className="min-h-0 flex-1">
          <div className="space-y-1 p-1.5">
            {runs.map((run) => (
              <button
                key={run.run_id}
                type="button"
                onClick={() => navigateToLaboratory("pilot", run.run_id)}
                className={cn(
                  "w-full rounded-md border p-2 text-left transition-colors hover:bg-muted",
                  selected?.run_id === run.run_id && "bg-accent"
                )}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-[0.6875rem]">{run.run_id}</span>
                  <StatusBadge value={run.primary ?? run.status} />
                </div>
                <div className="mt-1 line-clamp-2 text-[0.6875rem] text-muted-foreground">
                  {run.title || run.pilot_id || "без title"}
                </div>
                <div className="mt-1 flex flex-wrap gap-1 text-[0.625rem] text-muted-foreground">
                  <span>{run.mode ?? "?"}</span>
                  <span>·</span>
                  <span>{run.real_pilot ?? "?"}</span>
                  {run.verified ? (
                    <span className="text-success">· local evidence</span>
                  ) : null}
                </div>
              </button>
            ))}
          </div>
        </ScrollArea>
      </aside>
      <section className="min-h-0 flex-1 overflow-hidden">
        {detail.loading && !report ? (
          <Loading label="Читаю pilot report…" />
        ) : detail.error ? (
          <div className="p-3 md:p-4">
            <ErrorCard error={detail.error} onRetry={detail.reload} testId="lab-pilot-detail-error" />
          </div>
        ) : !report ? (
          <div className="p-3 md:p-4">
            <EmptyCard title="Отчёт не найден" testId="lab-pilot-missing">
              Выбранный pilot отсутствует в текущем списке.
            </EmptyCard>
          </div>
        ) : (
          <PilotDetail report={report} />
        )}
      </section>
    </div>
  )
}

function PilotDetail({ report }: { report: PilotReport }) {
  return (
    <ScrollArea className="h-full">
      <div className="space-y-4 p-3 md:p-4" data-testid="lab-pilot-detail">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0">
            <h2 className="font-mono text-[0.875rem] font-semibold break-all">{report.run_id}</h2>
            <p className="mt-0.5 text-[0.75rem] text-muted-foreground">{report.title}</p>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            <StatusBadge value={report.primary} />
            <StatusBadge value={report.transfer} />
            <span className="rounded border px-1.5 py-0.5 font-mono text-[0.6875rem]">
              local claim: {report.real_pilot}
            </span>
          </div>
        </div>

        <div className="rounded-md border border-warning/40 bg-warning/5 p-2.5 text-[0.75rem]">
          <div className="font-medium text-warning">Pilot evidence, не запуск</div>
          <p className="mt-1 text-muted-foreground">
            mode: <span className="font-mono">{report.mode}</span> · real_pilot:{" "}
            <span className="font-mono">{report.real_pilot}</span> · provider attestation:{" "}
            <span className="font-mono">NOT_SUPPORTED</span>. Запуск модели из Laboratory
            отсутствует; локальные поля не подтверждают вызов провайдера.
          </p>
        </div>

        <Card data-testid="lab-pilot-next-task">
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Текущая next-task</CardTitle>
          </CardHeader>
          <CardContent className="space-y-1.5 text-[0.75rem]">
            {report.next_task ? (
              <>
                <div className="flex flex-wrap items-center gap-1.5">
                  <StatusBadge value={report.next_task.verdict.primary} />
                  <StatusBadge value={report.next_task.verdict.transfer} />
                  <span className="font-mono text-[0.6875rem] text-muted-foreground">
                    создано {formatDate(report.next_task.created_at)}
                  </span>
                </div>
                <p className="text-muted-foreground" data-testid="lab-pilot-next-task-note">
                  Append-only evidence: отдельное измерение после снимка REPORT.md. Оно не
                  переписывает архив и не подтверждает real-provider вызов.
                </p>
                {report.next_task.limitations.length > 0 ? (
                  <ul className="list-disc space-y-0.5 pl-4 text-[0.6875rem] text-muted-foreground">
                    {report.next_task.limitations.map((item) => (
                      <li key={item}>{item}</li>
                    ))}
                  </ul>
                ) : null}
              </>
            ) : (
              <p className="text-muted-foreground" data-testid="lab-pilot-next-task-note">
                В текущем API next-task evidence нет; transfer остаётся NOT_MEASURED.
              </p>
            )}
          </CardContent>
        </Card>

        <div className="grid gap-3 sm:grid-cols-2">
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Origin / held-out / next</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid gap-1.5">
                <Field label="origin">{report.origin}</Field>
                <Field label="held-out">{report.held_out}</Field>
                <Field label="next">{report.next}</Field>
                <Field label="gate passed">{report.gate_passed ? "да" : "нет"}</Field>
                <Field label="improvement">{report.improvement_demonstrated ? "да" : "нет"}</Field>
              </dl>
            </CardContent>
          </Card>
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Usage</CardTitle>
            </CardHeader>
            <CardContent>
              <dl className="grid gap-1.5">
                <Field label="requests">{report.usage.requests}</Field>
                <Field label="tokens">{report.usage.tokens}</Field>
                <Field label="cost USD">
                  {report.usage.cost_reported ? report.usage.cost_usd.toFixed(4) : "не reported"}
                </Field>
                <Field label="artifacts">{report.artifacts}</Field>
                <Field label="local provenance">
                  {report.provenance_complete ? "consistent" : "incomplete"}
                </Field>
              </dl>
            </CardContent>
          </Card>
        </div>

        {report.metrics ? (
          <Card>
            <CardHeader className="pb-1">
              <CardTitle className="text-[0.8125rem]">Metrics</CardTitle>
            </CardHeader>
            <CardContent className="grid gap-1.5 sm:grid-cols-2">
              <Field label="baseline origin">{report.metrics.baseline_origin_passed ? "PASS" : "FAIL"}</Field>
              <Field label="candidate origin">{report.metrics.candidate_origin_passed ? "PASS" : "FAIL"}</Field>
              <Field label="baseline held-out">
                {report.metrics.baseline_held_out_passed == null
                  ? "—"
                  : report.metrics.baseline_held_out_passed
                    ? "PASS"
                    : "FAIL"}
              </Field>
              <Field label="candidate held-out">
                {report.metrics.candidate_held_out_passed == null
                  ? "—"
                  : report.metrics.candidate_held_out_passed
                    ? "PASS"
                    : "FAIL"}
              </Field>
              <Field label="transfer">
                {report.metrics.transfer_demonstrated == null
                  ? "—"
                  : report.metrics.transfer_demonstrated
                    ? "да"
                    : "нет"}
              </Field>
              <Field label="overfit gap">{report.metrics.overfit_gap ?? "—"}</Field>
              <Field label="cases">{report.metrics.cases}</Field>
              <Field label="confidence">{report.metrics.confidence}</Field>
            </CardContent>
          </Card>
        ) : null}

        <Card>
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">Проверки</CardTitle>
          </CardHeader>
          <CardContent className="space-y-2">
            {report.checks.length === 0 ? (
              <p className="text-[0.75rem] text-muted-foreground">Проверок нет.</p>
            ) : (
              report.checks.map((check) => (
                <div key={`${check.task}:${check.side}:${check.tree_id}`} className="rounded border bg-card p-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="font-mono text-[0.6875rem]">
                      {check.task} / {check.side}
                    </span>
                    <StatusBadge value={check.passed ? "PASS" : "FAIL"} />
                  </div>
                  {check.changed.length > 0 ? (
                    <p className="mt-1 font-mono text-[0.625rem] text-muted-foreground">
                      changed: {check.changed.join(", ")}
                    </p>
                  ) : null}
                  {check.problems.length > 0 ? (
                    <ul className="mt-1 list-disc pl-4 text-[0.625rem] text-destructive">
                      {check.problems.map((problem) => (
                        <li key={problem}>{problem}</li>
                      ))}
                    </ul>
                  ) : null}
                </div>
              ))
            )}
          </CardContent>
        </Card>

        <Card data-testid="lab-pilot-limitations">
          <CardHeader className="pb-1">
            <CardTitle className="text-[0.8125rem]">
              Ограничения (run-time snapshot)
            </CardTitle>
          </CardHeader>
          <CardContent>
            <p
              className="mb-1.5 text-[0.6875rem] text-muted-foreground"
              data-testid="lab-pilot-snapshot-note"
            >
              Это архивный снимок REPORT.md: записан при запуске и не переписывается после
              next-task. Текущая next-task показана отдельно выше.
            </p>
            {report.limitations.length === 0 ? (
              <p className="text-[0.75rem] text-muted-foreground">Не заявлены.</p>
            ) : (
              <ul className="list-disc space-y-0.5 pl-4 text-[0.6875rem]">
                {report.limitations.map((limitation) => (
                  <li key={limitation}>{limitation}</li>
                ))}
              </ul>
            )}
          </CardContent>
        </Card>
      </div>
    </ScrollArea>
  )
}

function AuditTab({ selection }: { selection: string | null }) {
  const audit = useLoad(listLaboratoryAudit, "audit")
  if (audit.loading && !audit.data) {
    return <Loading label="Читаю M9-C audit…" />
  }
  if (audit.error) {
    return (
      <div className="p-3 md:p-4">
        <ErrorCard error={audit.error} onRetry={audit.reload} testId="lab-audit-error" />
      </div>
    )
  }
  const entries: PromotionAuditEntry[] = audit.data ?? []
  const matching = selection ? entries.filter((entry) => entry.run === selection) : []
  return (
    <ScrollArea className="h-full">
      <div className="space-y-3 p-3 md:p-4" data-testid="lab-review">
        {selection ? (
          <div
            className="rounded-md border bg-card p-3 text-[0.75rem]"
            data-testid="lab-audit-selection"
          >
            <div className="flex items-center gap-2 font-medium">
              <ShieldCheck className="size-4" aria-hidden="true" />
              Контекст выбранного run
            </div>
            <p className="mt-1 font-mono text-[0.6875rem] break-all">{selection}</p>
            <p className="mt-1 text-muted-foreground">
              {matching.length > 0
                ? `Совпадающих записей audit: ${matching.length}. Они подсвечены в таблице.`
                : "В audit нет записей для этого run; ниже показан весь доступный audit."}
            </p>
          </div>
        ) : null}

        <div className="rounded-md border border-destructive/40 bg-destructive/5 p-3 text-[0.75rem]">
          <div className="flex items-center gap-2 font-medium text-destructive">
            <ShieldCheck className="size-4" aria-hidden="true" />
            Review/approve остаётся owner-gated
          </div>
          <p className="mt-1 text-muted-foreground">
            Audit только читается. Кнопок approve/reject, подтверждения и записи в доверенное дерево
            здесь нет; LAB-R01 не создаёт защищённое подтверждение.
          </p>
        </div>

        {entries.length === 0 ? (
          <EmptyCard title="Audit пуст" testId="lab-audit-empty">
            Нет записей M9-C audit. Пустой audit не означает одобрение.
          </EmptyCard>
        ) : (
          <div className="overflow-x-auto rounded-md border">
            <table className="w-full min-w-[42rem] border-collapse text-left text-[0.6875rem]">
              <thead className="bg-muted/60 text-muted-foreground">
                <tr>
                  <th className="px-2 py-1.5 font-medium">время</th>
                  <th className="px-2 py-1.5 font-medium">actor</th>
                  <th className="px-2 py-1.5 font-medium">run</th>
                  <th className="px-2 py-1.5 font-medium">outcome</th>
                  <th className="px-2 py-1.5 font-medium">line</th>
                </tr>
              </thead>
              <tbody>
                {entries.map((entry) => (
                  <tr
                    key={entry.id}
                    className={cn(
                      "border-t",
                      selection && entry.run === selection && "bg-accent/50"
                    )}
                  >
                    <td className="px-2 py-1.5 whitespace-nowrap">{formatDate(entry.at)}</td>
                    <td className="px-2 py-1.5 font-mono">{entry.actor}</td>
                    <td className="px-2 py-1.5 font-mono break-all">{entry.run}</td>
                    <td className="px-2 py-1.5">
                      <StatusBadge value={entry.outcome} />
                    </td>
                    <td className="px-2 py-1.5 font-mono break-all">{entry.line}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </ScrollArea>
  )
}

function LaboratoryTabBar({ tab }: { tab: LaboratoryTab }) {
  const scrollRef = React.useRef<HTMLDivElement | null>(null)
  const [overflow, setOverflow] = React.useState({ left: false, right: false })
  const hintId = React.useId()

  const measure = React.useCallback(() => {
    const el = scrollRef.current
    if (!el) {
      return
    }
    const max = el.scrollWidth - el.clientWidth
    const next = {
      left: el.scrollLeft > 1,
      right: max > 1 && el.scrollLeft < max - 1,
    }
    setOverflow((prev) =>
      prev.left === next.left && prev.right === next.right ? prev : next
    )
  }, [])

  React.useEffect(() => {
    const el = scrollRef.current
    if (!el) {
      return
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(el)
    if (el.firstElementChild instanceof HTMLElement) {
      observer.observe(el.firstElementChild)
    }
    return () => observer.disconnect()
  }, [measure])

  React.useEffect(() => {
    const el = scrollRef.current
    if (!el) {
      return
    }
    const active = el.querySelector<HTMLElement>(`[data-testid="lab-tab-${tab}"]`)
    if (!active) {
      return
    }
    const left = active.offsetLeft
    const right = left + active.offsetWidth
    const viewLeft = el.scrollLeft
    const viewRight = viewLeft + el.clientWidth
    if (left >= viewLeft && right <= viewRight) {
      measure()
      return
    }
    const edge = 8
    const target = left < viewLeft ? left - edge : right - el.clientWidth + edge
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches
    el.scrollTo({
      left: Math.max(0, Math.min(target, el.scrollWidth - el.clientWidth)),
      behavior: reduced ? "auto" : "smooth",
    })
    if (reduced) {
      measure()
    }
  }, [tab, measure])

  const hasOverflow = overflow.left || overflow.right
  return (
    <div className="relative min-w-0 flex-1">
      <div
        ref={scrollRef}
        role="group"
        aria-label="Вкладки Laboratory"
        aria-describedby={hasOverflow ? hintId : undefined}
        tabIndex={0}
        data-testid="lab-tab-scroll"
        onScroll={measure}
        className="min-w-0 overflow-x-auto overscroll-x-contain rounded-sm focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-1 focus-visible:outline-ring"
      >
        <TabsList variant="line" className="h-8 min-w-max">
          {laboratoryTabs.map((item) => (
            <TabsTrigger
              key={item}
              value={item}
              data-testid={`lab-tab-${item}`}
              className="px-2 text-[0.75rem]"
            >
              {LABORATORY_TAB_LABELS[item]}
            </TabsTrigger>
          ))}
        </TabsList>
      </div>
      {overflow.left ? (
        <span
          aria-hidden="true"
          data-testid="lab-tab-overflow-left"
          className="pointer-events-none absolute inset-y-0 left-0 flex w-6 items-center bg-gradient-to-r from-background via-background/80 to-transparent"
        >
          <ChevronLeft className="size-3.5 text-muted-foreground" />
        </span>
      ) : null}
      {overflow.right ? (
        <span
          aria-hidden="true"
          data-testid="lab-tab-overflow-right"
          className="pointer-events-none absolute inset-y-0 right-0 flex w-6 items-center justify-end bg-gradient-to-l from-background via-background/80 to-transparent"
        >
          <ChevronRight className="size-3.5 text-muted-foreground" />
        </span>
      ) : null}
      {hasOverflow ? (
        <p id={hintId} className="sr-only" data-testid="lab-tab-overflow-hint">
          Показаны не все вкладки: прокрутите панель вкладок по горизонтали.
        </p>
      ) : null}
    </div>
  )
}

export function LaboratoryWorkspace() {
  const tab = useLaboratoryTab()
  const route = useRoute()
  const selection = useLaboratorySelection()
  const { live, demoOverride } = useBackend()
  const overview = useLoad(getLaboratoryOverview, "overview")

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="laboratory-workspace">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b px-2.5">
        <FlaskConical className="size-4 text-primary" aria-hidden="true" />
        <h1 className="text-[0.8125rem] font-semibold">Лаборатория</h1>
        <span className="hidden text-[0.6875rem] text-muted-foreground sm:inline">
          M9-A/B/C/D · read-only
        </span>
        <div className="ml-auto flex min-w-0 items-center gap-1.5">
          {overview.data ? (
            <>
              <Badge
                variant="outline"
                className="hidden border-destructive/40 text-[0.625rem] text-destructive sm:inline-flex"
              >
                owner gate: {overview.data.owner_gate.state}
              </Badge>
              <Badge
                variant="outline"
                className="hidden border-warning/40 text-[0.625rem] text-warning md:inline-flex"
              >
                M9-D evidence: {overview.data.m9d_real.state}
              </Badge>
            </>
          ) : null}
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={overview.reload}
            aria-label="Обновить обзор"
            title="Обновить"
          >
            <RefreshCw
              className={cn("size-3.5", overview.loading && "animate-spin")}
              aria-hidden="true"
            />
          </Button>
        </div>
      </div>

      {!live || demoOverride ? (
        <div className="border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
          {demoOverride
            ? "Демо-режим включён: Laboratory не подставляет mock-данные."
            : "API недоступен: показаны только ошибки чтения, без выдуманных результатов."}
        </div>
      ) : null}

      {route === "promotion" ? (
        <div
          className="border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning"
          data-testid="lab-legacy-promotion"
        >
          Legacy-ссылка <code className="font-mono">#/promotion</code> открыта в Laboratory:
          owner-login и approve/reject здесь недоступны, выбранный run остаётся в Review.
        </div>
      ) : null}

      <Tabs
        value={tab}
        onValueChange={(value) => {
          if ((laboratoryTabs as readonly string[]).includes(value)) {
            navigateToLaboratory(value as LaboratoryTab)
          }
        }}
        className="min-h-0 flex-1 gap-0"
      >
        <div className="flex h-9 shrink-0 items-center border-b px-2.5">
          <LaboratoryTabBar tab={tab} />
        </div>

        <TabsContent value="overview" className="min-h-0 flex-1 overflow-hidden">
          <OverviewTab overview={overview} />
        </TabsContent>
        <TabsContent value="experiments" className="min-h-0 flex-1 overflow-hidden">
          <ExperimentsTab selection={selection} />
        </TabsContent>
        <TabsContent value="candidates" className="min-h-0 flex-1 overflow-hidden">
          <CandidatesTab selection={selection} />
        </TabsContent>
        <TabsContent value="quarantine" className="min-h-0 flex-1 overflow-hidden">
          <QuarantineTab selection={selection} />
        </TabsContent>
        <TabsContent value="pilot" className="min-h-0 flex-1 overflow-hidden">
          <PilotTab selection={selection} />
        </TabsContent>
        <TabsContent value="review" className="min-h-0 flex-1 overflow-hidden">
          <AuditTab selection={selection} />
        </TabsContent>
      </Tabs>
    </div>
  )
}
