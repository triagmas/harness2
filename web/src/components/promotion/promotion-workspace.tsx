import * as React from "react"
import {
  AlertTriangle,
  ArrowLeft,
  CheckCircle2,
  FileDiff,
  RefreshCw,
  ScrollText,
  ShieldAlert,
  ShieldCheck,
  Terminal,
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
import { Input } from "@/components/ui/input"
import { ScrollArea } from "@/components/ui/scroll-area"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { Textarea } from "@/components/ui/textarea"
import {
  ApiError,
  decidePromotion,
  getPromotionReview,
  getPromotionSession,
  listPromotionAudit,
  listPromotionCandidates,
  promotionLogin,
  type PromotionAcceptance,
  type PromotionAuditEntry,
  type PromotionCandidate,
  type PromotionDecisionResult,
  type PromotionOutcome,
  type PromotionReview,
  type PromotionSession,
  type PromotionVerdict,
} from "@/lib/api"
import { useBackend } from "@/lib/backend"
import {
  navigate,
  navigateToRun,
  readHashQuery,
  removeHashQuery,
  useRunId,
} from "@/lib/router"

type MainTab = "review" | "audit"
type DetailTab = "summary" | "diff" | "evidence"

const VERDICT_META: Record<
  PromotionVerdict,
  { label: string; className: string; title: string }
> = {
  PASS: {
    label: "PASS",
    className: "border-success/40 text-success",
    title: "Gate вернул PASS",
  },
  FAIL: {
    label: "FAIL",
    className: "border-destructive/40 text-destructive",
    title: "Gate вернул FAIL: продвижение запрещено",
  },
  INCONCLUSIVE: {
    label: "INCONCLUSIVE",
    className: "border-warning/40 text-warning",
    title: "Gate не дал вывода: продвижение запрещено",
  },
}

const ACCEPTANCE_META: Record<
  PromotionAcceptance["status"],
  { label: string; className: string }
> = {
  no: { label: "не принят", className: "text-muted-foreground" },
  accepted: {
    label: "принят",
    className: "border-success/40 text-success",
  },
  partial: {
    label: "принят частично",
    className: "border-warning/40 text-warning",
  },
}

const AUDIT_OUTCOME_META: Record<
  PromotionAuditEntry["outcome"],
  { label: string; className: string }
> = {
  approved: {
    label: "одобрено",
    className: "border-success/40 text-success",
  },
  rejected: {
    label: "отклонено",
    className: "border-destructive/40 text-destructive",
  },
  applied: {
    label: "применено",
    className: "border-success/40 text-success",
  },
  already: {
    label: "уже принято",
    className: "text-muted-foreground",
  },
  partial: {
    label: "частично",
    className: "border-warning/40 text-warning",
  },
  refused: {
    label: "отказ",
    className: "border-destructive/40 text-destructive",
  },
}

const CHANNEL_LABEL: Record<PromotionAuditEntry["channel"], string> = {
  "cli-tty": "CLI",
  "cli-stdin": "CLI · stdin",
  webui: "WebUI",
}

const DECISION_OUTCOME_META: Record<
  PromotionOutcome,
  {
    title: string
    tone: "success" | "warning" | "danger"
    icon: typeof CheckCircle2
  }
> = {
  applied: {
    title: "Продвижение применено",
    tone: "success",
    icon: CheckCircle2,
  },
  already: {
    title: "Уже применено (идемпотентно)",
    tone: "success",
    icon: CheckCircle2,
  },
  partial: {
    title: "Применено частично",
    tone: "warning",
    icon: AlertTriangle,
  },
  rejected: {
    title: "Решение «отклонить» записано",
    tone: "danger",
    icon: XCircle,
  },
}

function errorText(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason)
}

/** Keeps the server status and code visible; the screen never turns a failed call into success. */
function apiErrorText(reason: unknown): string {
  if (reason instanceof ApiError) {
    const code = reason.code ? ` · ${reason.code}` : ""
    return `HTTP ${reason.status}${code} · ${reason.message}`
  }
  return errorText(reason)
}

function isUnauthorized(reason: unknown): boolean {
  return reason instanceof ApiError && reason.status === 401
}

function formatStamp(value: string | null | undefined): string {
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
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  })
}

function formatBytes(bytes: number | null | undefined): string {
  if (typeof bytes !== "number" || !Number.isFinite(bytes)) {
    return "—"
  }
  if (bytes < 1024) {
    return `${bytes} Б`
  }
  return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} КБ`
}

function asList<T>(value: readonly T[] | null | undefined): T[] {
  return Array.isArray(value) ? [...value] : []
}

function approvalBlockers(review: PromotionReview): string[] {
  const reasons: string[] = []
  if (review.acceptance?.status === "accepted") {
    reasons.push("кандидат уже принят")
  }
  if (!review.acceptable) {
    reasons.push("кандидат не приемлем")
  }
  if (review.gate?.verdict !== "PASS" || review.gate?.pass !== true) {
    reasons.push("gate не PASS")
  }
  if (review.refusal) {
    reasons.push("сервер отметил отказ")
  }
  return reasons
}

function VerdictBadge({
  verdict,
}: {
  verdict: PromotionVerdict | null | undefined
}) {
  const meta = verdict ? VERDICT_META[verdict] : null
  return (
    <Badge
      variant="outline"
      className={cn(
        "font-mono text-[0.625rem]",
        meta?.className,
        !meta && "text-muted-foreground"
      )}
      title={meta?.title}
    >
      {meta?.label ?? verdict ?? "verdict —"}
    </Badge>
  )
}

function AcceptanceBadge({
  acceptance,
}: {
  acceptance: PromotionAcceptance | null | undefined
}) {
  const meta = acceptance?.status ? ACCEPTANCE_META[acceptance.status] : null
  return (
    <Badge variant="outline" className={cn("text-[0.625rem]", meta?.className)}>
      {meta?.label ?? "статус принятия —"}
    </Badge>
  )
}

function HashValue({ value }: { value: string | null | undefined }) {
  if (!value) {
    return <span className="text-muted-foreground">—</span>
  }
  return (
    <code className="font-mono text-[0.6875rem] break-all" title={value}>
      {value}
    </code>
  )
}

function Field({
  label,
  children,
}: {
  label: string
  children: React.ReactNode
}) {
  return (
    <div className="min-w-0">
      <dt className="text-[0.6875rem] text-muted-foreground">{label}</dt>
      <dd className="mt-0.5 text-[0.75rem] break-words">{children}</dd>
    </div>
  )
}

function IdValue({ value }: { value: string | null | undefined }) {
  if (!value) {
    return <span className="text-muted-foreground">—</span>
  }
  return (
    <code className="font-mono text-[0.6875rem] break-all" title={value}>
      {value}
    </code>
  )
}

/** Honest state for a missing local API: no candidate mocks, no invented approvals. */
function PromotionUnavailable({
  checking,
  demoOverride,
  onRecheck,
}: {
  checking: boolean
  demoOverride: boolean
  onRecheck: () => void
}) {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <div className="mx-auto max-w-3xl space-y-3">
        <StateCard
          tone="warning"
          title={
            checking
              ? "Проверяю локальный API"
              : "Продвижение недоступно: API не отвечает"
          }
          testId="promotion-demo"
          action={
            checking ? undefined : (
              <Button size="sm" variant="outline" onClick={onRecheck}>
                Проверить снова
              </Button>
            )
          }
        >
          <p>
            Продвижение меняет доверенное дерево проекта и работает только через
            локальный <code>harness serve</code>. Без него экран не открывает
            сессию, не показывает кандидатов и не отправляет решения.
          </p>
          {demoOverride ? (
            <p>
              Демо-режим включён вручную: API не вызывается. Кандидаты и
              одобрения не подставляются.
            </p>
          ) : (
            <p>
              Запустите <code>harness serve</code> и откройте тот же адрес:
              кандидаты и аудит придут из реального API v1.
            </p>
          )}
        </StateCard>

        <Card size="sm">
          <CardHeader>
            <CardTitle>Как устроено продвижение</CardTitle>
            <CardDescription>
              Ни один шаг здесь не выполняется без владельца и живого API.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <ol className="list-decimal space-y-1 pl-4 text-[0.75rem] leading-[1.5] text-muted-foreground">
              <li>
                В этой lab owner authority не настроена: gate закрыт, доверенное
                дерево не пишется.
              </li>
              <li>
                Review, diff и evidence доступны; кандидат проверяется gate.
              </li>
              <li>
                Для будущей внешней authority владелец смотрит diff, evidence и
                высокорисковые пути, затем явно одобряет или отклоняет.
              </li>
              <li>
                Пока gate закрыт, экран не показывает успех и не подставляет
                кандидатов.
              </li>
            </ol>
          </CardContent>
        </Card>
      </div>
    </div>
  )
}

/** Shown while the owner gate is closed: no local token or cookie can open it. */
function OwnerLoginGate({
  error,
  loginError,
  onRefresh,
}: {
  error: string | null
  loginError: string | null
  onRefresh: () => void
}) {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto p-3">
      <div className="mx-auto max-w-3xl space-y-3">
        <StateCard
          tone={error || loginError ? "danger" : "warning"}
          title={
            error ? "Сессия владельца не прочитана" : "Нужна сессия владельца"
          }
          testId="promotion-login-required"
          action={
            <Button size="sm" variant="outline" onClick={onRefresh}>
              <RefreshCw className="size-3.5" aria-hidden="true" />
              Проверить сессию
            </Button>
          }
        >
          <p>
            В этой lab-среде нет owner authority вне домена исполнителя.
            Локальный терминал, переменная окружения, файл и cookie могут быть
            созданы самим исполнителем, поэтому они не считаются согласием.
          </p>
          <p className="rounded border bg-muted/40 px-2 py-1.5 font-mono text-[0.6875rem]">
            OWNER_AUTH_NOT_CONFIGURED
          </p>
          <p>
            <code>harness promote web-login</code> и approve закрыты. Review,
            diff, evidence, эксперименты и карантин остаются доступны.
          </p>
          {error ? (
            <p
              className="font-mono text-destructive"
              data-testid="promotion-session-error"
            >
              {error}
            </p>
          ) : null}
          {loginError ? (
            <p
              className="font-mono text-destructive"
              data-testid="promotion-login-error"
            >
              Вход закрыт: {loginError}
            </p>
          ) : null}
          <p>
            Продвижение закрыто: без проверенной сессии кандидаты не
            показываются, а решения не отправляются.
          </p>
        </StateCard>

        <Card size="sm">
          <CardHeader>
            <CardTitle className="flex items-center gap-1.5">
              <Terminal className="size-3.5" aria-hidden="true" />
              Почему терминал не является authority
            </CardTitle>
          </CardHeader>
          <CardContent>
            <p className="text-[0.75rem] leading-[1.5] text-muted-foreground">
              Согласие владельца — не флаг и не TTY, который может создать
              агент. Исполнитель с шеллом сам открывает псевдотерминал, читает
              его вывод и подставляет cookie, поэтому нужна внешняя authority
              вне его UID и файловой системы. Пока её нет, gate закрыт.
            </p>
          </CardContent>
        </Card>
      </div>
    </div>
  )
}

export function PromotionWorkspace() {
  const { live, mode, demoOverride, recheck } = useBackend()
  const hashRun = useRunId()

  const [tab, setTab] = React.useState<MainTab>("review")
  const [session, setSession] = React.useState<PromotionSession | null>(null)
  const [sessionError, setSessionError] = React.useState<string | null>(null)
  const [sessionLoading, setSessionLoading] = React.useState(live)
  const [candidates, setCandidates] = React.useState<PromotionCandidate[]>([])
  const [candidatesError, setCandidatesError] = React.useState<string | null>(
    null
  )
  const [candidatesLoading, setCandidatesLoading] = React.useState(false)
  const [audit, setAudit] = React.useState<PromotionAuditEntry[]>([])
  const [auditError, setAuditError] = React.useState<string | null>(null)
  const [auditLoading, setAuditLoading] = React.useState(false)
  const [reviewState, setReviewState] = React.useState<{
    run: string | null
    review: PromotionReview | null
    error: string | null
    loading: boolean
  }>({ run: null, review: null, error: null, loading: false })
  const [refreshToken, setRefreshToken] = React.useState(0)
  const [loginPending, setLoginPending] = React.useState(false)
  const [loginError, setLoginError] = React.useState<string | null>(null)

  const mounted = React.useRef(true)
  const detailTicket = React.useRef(0)
  const consumedLogin = React.useRef<string | null>(null)

  React.useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  const authenticated = session?.authenticated === true
  // A live backend starts with an unknown session: show the loader, never the invite, on first paint.
  const sessionBusy =
    sessionLoading || (live && session === null && sessionError === null)

  const refresh = React.useCallback(() => {
    if (!live) {
      recheck()
      return
    }
    setRefreshToken((value) => value + 1)
  }, [live, recheck])

  const handleUnauthorized = React.useCallback(() => {
    setSession({ authenticated: false, owner: null })
    setSessionError(null)
    setLoginError(null)
    setCandidates([])
    setReviewState({ run: null, review: null, error: null, loading: false })
    setAudit([])
  }, [])

  const handleDecided = React.useCallback(() => {
    // The server response is authoritative; re-read candidates, review and audit from it.
    setRefreshToken((value) => value + 1)
  }, [])

  // The one-time token is exchanged once, removed from the URL, and never kept in history.
  React.useEffect(() => {
    if (demoOverride) {
      return
    }
    const token = readHashQuery("login")
    if (!token || consumedLogin.current === token) {
      return
    }
    let cancelled = false
    const timer = window.setTimeout(() => {
      consumedLogin.current = token
      removeHashQuery("login")
      setLoginPending(true)
      setLoginError(null)
      void promotionLogin(token)
        .then((next) => {
          if (cancelled) {
            return
          }
          setSession(next)
          setSessionError(null)
          setLoginError(null)
          setRefreshToken((value) => value + 1)
        })
        .catch((reason: unknown) => {
          if (cancelled) {
            return
          }
          setLoginError(apiErrorText(reason))
          setRefreshToken((value) => value + 1)
        })
        .finally(() => {
          if (!cancelled) {
            setLoginPending(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [demoOverride])

  React.useEffect(() => {
    if (!live) {
      return
    }
    let cancelled = false
    // Defer the first fetch so the effect only schedules work.
    const timer = window.setTimeout(() => {
      setSessionLoading(true)
      void getPromotionSession()
        .then((next) => {
          if (cancelled) {
            return
          }
          setSession(next)
          setSessionError(null)
        })
        .catch((reason: unknown) => {
          if (cancelled) {
            return
          }
          setSession(null)
          setSessionError(apiErrorText(reason))
        })
        .finally(() => {
          if (!cancelled) {
            setSessionLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, refreshToken])

  React.useEffect(() => {
    if (!live || !authenticated) {
      return
    }
    let cancelled = false
    const timer = window.setTimeout(() => {
      setCandidatesLoading(true)
      void listPromotionCandidates()
        .then((next) => {
          if (cancelled) {
            return
          }
          setCandidates(next)
          setCandidatesError(null)
        })
        .catch((reason: unknown) => {
          if (cancelled) {
            return
          }
          if (isUnauthorized(reason)) {
            handleUnauthorized()
            return
          }
          setCandidatesError(apiErrorText(reason))
        })
        .finally(() => {
          if (!cancelled) {
            setCandidatesLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, authenticated, refreshToken, handleUnauthorized])

  React.useEffect(() => {
    if (!live || !authenticated) {
      return
    }
    let cancelled = false
    const timer = window.setTimeout(() => {
      setAuditLoading(true)
      void listPromotionAudit()
        .then((next) => {
          if (cancelled) {
            return
          }
          setAudit(next)
          setAuditError(null)
        })
        .catch((reason: unknown) => {
          if (cancelled) {
            return
          }
          if (isUnauthorized(reason)) {
            handleUnauthorized()
            return
          }
          setAuditError(apiErrorText(reason))
        })
        .finally(() => {
          if (!cancelled) {
            setAuditLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, authenticated, refreshToken, handleUnauthorized])

  const selectedRun = hashRun ?? candidates[0]?.run ?? null

  React.useEffect(() => {
    if (!live || !authenticated || !selectedRun) {
      return
    }
    const ticket = ++detailTicket.current
    let cancelled = false
    const timer = window.setTimeout(() => {
      setReviewState((previous) => ({
        run: selectedRun,
        review: previous.run === selectedRun ? previous.review : null,
        error: null,
        loading: true,
      }))
      void getPromotionReview(selectedRun)
        .then((review) => {
          if (
            cancelled ||
            !mounted.current ||
            ticket !== detailTicket.current
          ) {
            return
          }
          setReviewState({
            run: selectedRun,
            review,
            error: null,
            loading: false,
          })
        })
        .catch((reason: unknown) => {
          if (
            cancelled ||
            !mounted.current ||
            ticket !== detailTicket.current
          ) {
            return
          }
          if (isUnauthorized(reason)) {
            handleUnauthorized()
            return
          }
          setReviewState({
            run: selectedRun,
            review: null,
            error: apiErrorText(reason),
            loading: false,
          })
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, authenticated, selectedRun, refreshToken, handleUnauthorized])

  const activeReview =
    reviewState.run === selectedRun ? reviewState.review : null
  const reviewLoading =
    reviewState.run !== selectedRun || (reviewState.loading && !activeReview)
  const refreshing =
    sessionBusy ||
    candidatesLoading ||
    auditLoading ||
    reviewLoading ||
    loginPending

  const auditSorted = React.useMemo(() => {
    const copy = [...audit]
    copy.sort((left, right) => {
      const leftAt = Date.parse(left.at)
      const rightAt = Date.parse(right.at)
      if (Number.isNaN(leftAt) || Number.isNaN(rightAt)) {
        return 0
      }
      return rightAt - leftAt
    })
    return copy
  }, [audit])

  const selectCandidate = (run: string) => {
    setTab("review")
    navigateToRun("promotion", run)
  }

  return (
    <div
      className="flex h-full min-h-0 flex-col"
      data-testid="promotion-workspace"
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-b px-2.5">
        <button
          type="button"
          onClick={() => navigate("chat")}
          className="inline-flex items-center gap-1 text-[0.8125rem] font-medium text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="size-3.5" aria-hidden="true" />
          Чат
        </button>
        <ShieldCheck className="ml-1 size-4 text-primary" aria-hidden="true" />
        <h1 className="text-[0.8125rem] font-semibold">Продвижение</h1>
        {authenticated ? (
          <Badge
            variant="outline"
            className="border-success/40 font-mono text-[0.6875rem] text-success"
            data-testid="promotion-owner-badge"
          >
            owner: {session?.owner || "—"}
          </Badge>
        ) : null}
        <div className="ml-auto flex min-w-0 items-center gap-1.5">
          <span className="hidden truncate text-[0.6875rem] text-muted-foreground lg:inline">
            {authenticated
              ? `сессия до ${formatStamp(session?.expires_at)}`
              : "сессия владельца не открыта"}
          </span>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={refresh}
            aria-label="Обновить состояние продвижения"
            title="Обновить"
            data-testid="promotion-reload"
          >
            <RefreshCw
              className={cn("size-3.5", refreshing && "animate-spin")}
              aria-hidden="true"
            />
          </Button>
        </div>
      </div>

      <div
        className="flex shrink-0 items-start gap-2 border-b bg-panel px-3 py-2 text-[0.75rem] leading-[1.45]"
        data-testid="promotion-trust-banner"
      >
        <ShieldAlert
          className="mt-0.5 size-3.5 shrink-0 text-warning"
          aria-hidden="true"
        />
        <p>
          Продвижение записывает <b>доверенное дерево</b> проекта и требует
          владельца. Кандидат показывается только после проверки gate, evidence
          и хэшей; решение владельца отправляется на сервер явно, а успех
          подтверждает только его ответ.
        </p>
      </div>

      {!live ? (
        <PromotionUnavailable
          checking={mode === "checking"}
          demoOverride={demoOverride}
          onRecheck={recheck}
        />
      ) : loginPending && !authenticated ? (
        <div
          className="p-3 text-[0.8125rem] text-muted-foreground"
          data-testid="promotion-login-pending"
        >
          Обмениваю одноразовую ссылку на сессию владельца…
        </div>
      ) : sessionBusy && !session ? (
        <div
          className="p-3 text-[0.8125rem] text-muted-foreground"
          data-testid="promotion-session-loading"
        >
          Проверяю сессию владельца…
        </div>
      ) : !authenticated || sessionError ? (
        <OwnerLoginGate
          error={sessionError}
          loginError={loginError}
          onRefresh={refresh}
        />
      ) : (
        <Tabs
          value={tab}
          onValueChange={(value) => {
            if (value === "review" || value === "audit") {
              setTab(value)
            }
          }}
          className="min-h-0 flex-1 gap-0"
        >
          <div className="flex h-9 shrink-0 items-center border-b px-2.5">
            <TabsList variant="line" className="h-8">
              <TabsTrigger value="review" data-testid="promotion-tab-review">
                Кандидаты
              </TabsTrigger>
              <TabsTrigger value="audit" data-testid="promotion-tab-audit">
                Аудит
              </TabsTrigger>
            </TabsList>
            <span className="ml-auto text-[0.6875rem] text-muted-foreground">
              {tab === "review"
                ? `кандидатов: ${candidates.length}`
                : `записей: ${audit.length}`}
            </span>
          </div>

          <TabsContent
            value="review"
            className="min-h-0 flex-1 overflow-hidden"
          >
            <div className="flex h-full min-h-0">
              <aside
                aria-label="Кандидаты на продвижение"
                className="flex w-[21rem] shrink-0 flex-col border-r bg-panel max-lg:w-[17rem]"
                data-testid="promotion-candidates"
              >
                <div className="shrink-0 border-b px-3 py-2 text-[0.75rem] text-muted-foreground">
                  {candidatesLoading && candidates.length === 0
                    ? "Читаю кандидатов…"
                    : `Кандидатов: ${candidates.length}`}
                </div>

                {candidatesError ? (
                  <div className="p-2">
                    <StateCard
                      tone="danger"
                      title="Кандидаты не прочитаны"
                      testId="promotion-candidates-error"
                    >
                      <p className="font-mono">{candidatesError}</p>
                      <p>
                        Экран не подставляет демо-кандидатов: список пуст, пока
                        API не ответит.
                      </p>
                    </StateCard>
                  </div>
                ) : candidates.length === 0 ? (
                  <div className="p-2">
                    <p
                      className="rounded-md border bg-muted/30 p-2 text-[0.75rem] leading-[1.5] text-muted-foreground"
                      data-testid="promotion-empty"
                    >
                      {candidatesLoading
                        ? "Кандидаты загружаются…"
                        : "Сервер не вернул кандидатов на продвижение. Продвижение не выполнялось."}
                    </p>
                  </div>
                ) : (
                  <ScrollArea className="min-h-0 flex-1">
                    <ul className="space-y-1 p-1.5">
                      {candidates.map((candidate) => {
                        const active = candidate.run === selectedRun
                        const highRisk = asList(candidate.high_risk)
                        return (
                          <li key={candidate.run}>
                            <button
                              type="button"
                              onClick={() => selectCandidate(candidate.run)}
                              aria-current={active ? "true" : undefined}
                              className={cn(
                                "w-full rounded-md border p-2 text-left transition-colors",
                                active
                                  ? "border-primary/50 bg-accent/60"
                                  : "border-transparent hover:bg-muted"
                              )}
                              data-testid={`promotion-candidate-${candidate.run}`}
                            >
                              <div className="flex flex-wrap items-center gap-1">
                                <VerdictBadge verdict={candidate.verdict} />
                                {highRisk.length > 0 ? (
                                  <Badge
                                    variant="outline"
                                    className="border-destructive/40 text-[0.625rem] text-destructive"
                                  >
                                    риск: {highRisk.length}
                                  </Badge>
                                ) : null}
                                <AcceptanceBadge
                                  acceptance={candidate.acceptance}
                                />
                              </div>
                              <p className="mt-1 line-clamp-2 text-[0.75rem] leading-[1.35] font-medium">
                                {candidate.title || candidate.run}
                              </p>
                              <p className="mt-0.5 line-clamp-2 text-[0.6875rem] leading-[1.35] text-muted-foreground">
                                {candidate.task || "Задача не указана."}
                              </p>
                              <p className="mt-1 truncate font-mono text-[0.6875rem] text-muted-foreground">
                                {candidate.run}
                              </p>
                              {candidate.refusal ? (
                                <p className="mt-1 line-clamp-2 text-[0.6875rem] leading-[1.35] text-destructive">
                                  отказ: {candidate.refusal}
                                </p>
                              ) : null}
                            </button>
                          </li>
                        )
                      })}
                    </ul>
                  </ScrollArea>
                )}
              </aside>

              <section className="flex min-h-0 min-w-0 flex-1 flex-col">
                {!selectedRun ? (
                  <div className="flex flex-1 items-center justify-center p-6">
                    <StateCard
                      title="Кандидат не выбран"
                      testId="promotion-no-selection"
                    >
                      <p>
                        Выберите кандидата слева. Экран покажет diff, evidence,
                        gate и хэши до того, как станут доступны решения.
                      </p>
                    </StateCard>
                  </div>
                ) : reviewLoading && !activeReview ? (
                  <div
                    className="p-3 text-[0.8125rem] text-muted-foreground"
                    data-testid="promotion-review-loading"
                  >
                    Читаю review кандидата…
                  </div>
                ) : reviewState.error ? (
                  <div className="p-3">
                    <StateCard
                      tone="danger"
                      title="Review не прочитан"
                      testId="promotion-review-error"
                      action={
                        <Button size="sm" variant="outline" onClick={refresh}>
                          Повторить
                        </Button>
                      }
                    >
                      <p className="font-mono">{reviewState.error}</p>
                      <p>
                        Ничего не изменено. Решение не отправлялось и не может
                        быть отправлено без review.
                      </p>
                    </StateCard>
                  </div>
                ) : activeReview ? (
                  <PromotionReviewPane
                    review={activeReview}
                    authenticated={authenticated}
                    onDecided={handleDecided}
                    onUnauthorized={handleUnauthorized}
                  />
                ) : (
                  <div className="p-3 text-[0.8125rem] text-muted-foreground">
                    Выберите кандидата слева.
                  </div>
                )}
              </section>
            </div>
          </TabsContent>

          <TabsContent
            value="audit"
            className="min-h-0 flex-1 scrollbar-thin overflow-y-auto p-3"
          >
            <AuditView
              entries={auditSorted}
              loading={auditLoading}
              error={auditError}
              onRefresh={refresh}
            />
          </TabsContent>
        </Tabs>
      )}
    </div>
  )
}

function PromotionReviewPane({
  review,
  authenticated,
  onDecided,
  onUnauthorized,
}: {
  review: PromotionReview
  authenticated: boolean
  onDecided: () => void
  onUnauthorized: () => void
}) {
  const [detailTab, setDetailTab] = React.useState<DetailTab>("summary")
  const highRisk = asList(review.high_risk)
  const changes = asList(review.changes)

  return (
    <>
      <div
        className="shrink-0 border-b px-3 py-2"
        data-testid="promotion-review"
      >
        <div className="flex flex-wrap items-start gap-2">
          <div className="min-w-0 flex-1">
            <h2 className="text-[0.8125rem] font-semibold">
              {review.title || review.run}
            </h2>
            <p className="mt-0.5 line-clamp-2 text-[0.75rem] leading-[1.45] text-muted-foreground">
              {review.task || "Задача не указана."}
            </p>
            <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[0.6875rem] text-muted-foreground">
              <span className="break-all">{review.run}</span>
              <span aria-hidden="true">·</span>
              <span>{formatStamp(review.created_at)}</span>
            </p>
          </div>
          <div className="flex shrink-0 flex-wrap items-center gap-1">
            <VerdictBadge verdict={review.verdict} />
            {review.acceptable ? (
              <Badge
                variant="outline"
                className="border-success/40 text-[0.625rem] text-success"
              >
                приемлем
              </Badge>
            ) : (
              <Badge
                variant="outline"
                className="border-destructive/40 text-[0.625rem] text-destructive"
              >
                не приемлем
              </Badge>
            )}
            {highRisk.length > 0 ? (
              <Badge
                variant="outline"
                className="border-destructive/40 text-[0.625rem] text-destructive"
              >
                высокий риск: {highRisk.length}
              </Badge>
            ) : null}
            <AcceptanceBadge acceptance={review.acceptance} />
          </div>
        </div>
        {review.refusal ? (
          <p
            className="mt-2 rounded border border-destructive/40 bg-destructive/5 px-2 py-1.5 text-[0.75rem] text-destructive"
            data-testid="promotion-refusal"
          >
            Сервер отметил отказ: {review.refusal}
          </p>
        ) : null}
      </div>

      <Tabs
        value={detailTab}
        onValueChange={(value) => {
          if (value === "summary" || value === "diff" || value === "evidence") {
            setDetailTab(value)
          }
        }}
        className="min-h-0 flex-1 gap-0"
      >
        <div className="shrink-0 border-b px-3 py-1.5">
          <TabsList variant="line" className="h-8">
            <TabsTrigger value="summary" data-testid="promotion-detail-summary">
              Сводка
            </TabsTrigger>
            <TabsTrigger value="diff" data-testid="promotion-detail-diff">
              Diff
            </TabsTrigger>
            <TabsTrigger
              value="evidence"
              data-testid="promotion-detail-evidence"
            >
              Evidence
            </TabsTrigger>
          </TabsList>
        </div>

        <TabsContent
          value="summary"
          className="min-h-0 flex-1 scrollbar-thin overflow-y-auto p-3"
        >
          <ReviewSummary review={review} />
        </TabsContent>

        <TabsContent
          value="diff"
          className="min-h-0 flex-1 scrollbar-thin overflow-y-auto p-3"
        >
          <Card size="sm">
            <CardHeader>
              <CardTitle className="flex items-center gap-1.5">
                <FileDiff className="size-3.5" aria-hidden="true" />
                Изменённые пути
              </CardTitle>
              <CardDescription>
                Список путей и diff пришли от сервера как текст; экран не
                исполняет и не разбирает его как HTML.
              </CardDescription>
            </CardHeader>
            <CardContent>
              {changes.length > 0 ? (
                <ul className="space-y-1" data-testid="promotion-changes">
                  {changes.map((path) => (
                    <li
                      key={path}
                      className="flex items-center gap-1.5 font-mono text-[0.6875rem]"
                    >
                      <FileDiff
                        className="size-3 shrink-0 text-muted-foreground"
                        aria-hidden="true"
                      />
                      <span className="break-all">{path}</span>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-[0.75rem] text-muted-foreground">
                  Сервер не вернул список изменённых путей.
                </p>
              )}
            </CardContent>
          </Card>

          <div className="mt-2.5" data-testid="promotion-diff">
            {review.diff ? (
              <pre className="overflow-x-auto rounded-md border bg-code p-3 font-mono text-[0.6875rem] leading-[1.5] whitespace-pre text-code-foreground">
                {review.diff}
              </pre>
            ) : (
              <p className="rounded-md border bg-card p-3 text-[0.75rem] text-muted-foreground">
                Сервер не вернул diff. Одобрение всё равно требует gate PASS,
                evidence и решения владельца.
              </p>
            )}
          </div>
        </TabsContent>

        <TabsContent
          value="evidence"
          className="min-h-0 flex-1 scrollbar-thin overflow-y-auto p-3"
        >
          <EvidencePanel review={review} />
        </TabsContent>
      </Tabs>

      <PromotionDecisionPanel
        key={review.review_id}
        review={review}
        authenticated={authenticated}
        onDecided={onDecided}
        onUnauthorized={onUnauthorized}
      />
    </>
  )
}

function ReviewSummary({ review }: { review: PromotionReview }) {
  const gate = review.gate
  const highRisk = asList(review.high_risk)
  const unmeasured = asList(gate?.unmeasured)
  const problems = asList(gate?.problems)
  const acceptance = review.acceptance

  return (
    <div className="space-y-2.5">
      <Card size="sm">
        <CardHeader>
          <CardTitle>Идентификаторы и принятие</CardTitle>
          <CardDescription>
            Продвижение привязано к кандидату, review и хэшам, а не к названию
            прогона.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <dl className="grid grid-cols-1 gap-x-4 gap-y-2 sm:grid-cols-2 lg:grid-cols-3">
            <Field label="Кандидат">
              <IdValue value={review.candidate_id} />
            </Field>
            <Field label="База">
              <IdValue value={review.baseline_id} />
            </Field>
            <Field label="Review">
              <IdValue value={review.review_id} />
            </Field>
            <Field label="Прогон">
              <IdValue value={review.run} />
            </Field>
            <Field label="Владелец в review">
              <IdValue value={review.owner} />
            </Field>
            <Field label="Корень">
              <IdValue value={review.root} />
            </Field>
            <Field label="Создан">
              <span>{formatStamp(review.created_at)}</span>
            </Field>
            <Field label="Принятие">
              <span className="flex flex-wrap items-center gap-1.5">
                <AcceptanceBadge acceptance={acceptance} />
                {acceptance?.status === "accepted" ? (
                  <span className="text-[0.6875rem] text-muted-foreground">
                    {formatStamp(acceptance.at)}
                    {acceptance.via ? ` · ${acceptance.via}` : ""}
                  </span>
                ) : null}
              </span>
            </Field>
            <Field label="Taint">
              <span
                className="text-[0.75rem] text-muted-foreground"
                data-testid="promotion-taint"
              >
                не заявлен · замороженное предложение
              </span>
            </Field>
          </dl>
          {acceptance?.status === "accepted" ? (
            <p
              className="mt-2 flex items-start gap-2 rounded border border-success/40 bg-success/5 p-2 text-[0.75rem] text-success"
              data-testid="promotion-already-accepted"
            >
              <CheckCircle2
                className="mt-0.5 size-3.5 shrink-0"
                aria-hidden="true"
              />
              <span>
                Кандидат уже принят
                {acceptance.at ? ` ${formatStamp(acceptance.at)}` : ""}
                {acceptance.via ? ` через ${acceptance.via}` : ""}. Повторное
                одобрение не меняет дерево: сервер отвечает идемпотентно.
              </span>
            </p>
          ) : null}
          {acceptance?.status === "partial" ? (
            <p className="mt-2 rounded border border-warning/40 bg-warning/5 p-2 text-[0.75rem] text-warning">
              Предыдущая попытка завершилась частично. Проверьте аудит и
              состояние дерева перед новым решением.
            </p>
          ) : null}
          {asList(acceptance?.problems).length > 0 ? (
            <ul className="mt-2 space-y-1">
              {asList(acceptance?.problems).map((problem) => (
                <li
                  key={problem}
                  className="rounded border border-warning/40 bg-warning/5 px-2 py-1 text-[0.6875rem] text-warning"
                >
                  {problem}
                </li>
              ))}
            </ul>
          ) : null}
        </CardContent>
      </Card>

      <Card size="sm" data-testid="promotion-gate">
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            Gate
            <VerdictBadge verdict={gate?.verdict} />
            <Badge
              variant="outline"
              className={cn(
                "text-[0.625rem]",
                gate?.pass === true
                  ? "border-success/40 text-success"
                  : "border-destructive/40 text-destructive"
              )}
            >
              pass:{" "}
              {gate?.pass === true ? "да" : gate?.pass === false ? "нет" : "—"}
            </Badge>
          </CardTitle>
          <CardDescription>
            PASS обязателен, но недостаточен: человек смотрит diff и evidence.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-2">
          <dl className="grid grid-cols-1 gap-x-4 gap-y-2 sm:grid-cols-2">
            <Field label="Suite">
              <span className="font-mono text-[0.6875rem]">
                {gate?.suite_id ?? "—"}
                {gate?.suite_version ? ` @ ${gate.suite_version}` : ""}
              </span>
            </Field>
            <Field label="Suite SHA-256">
              <HashValue value={gate?.suite_sha256} />
            </Field>
            <Field label="Baseline results SHA-256">
              <HashValue value={gate?.baseline_results_sha256} />
            </Field>
            <Field label="Candidate results SHA-256">
              <HashValue value={gate?.candidate_results_sha256} />
            </Field>
            <Field label="Report SHA-256">
              <HashValue value={gate?.report_sha256} />
            </Field>
          </dl>

          <div>
            <p className="text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase">
              Неизмеренные кейсы
            </p>
            {unmeasured.length > 0 ? (
              <ul className="mt-1 space-y-0.5 font-mono text-[0.6875rem] text-warning">
                {unmeasured.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            ) : (
              <p className="mt-1 text-[0.75rem] text-muted-foreground">
                Сервер не перечислил неизмеренных кейсов.
              </p>
            )}
          </div>

          <div>
            <p className="text-[0.6875rem] font-medium tracking-wide text-muted-foreground uppercase">
              Проблемы gate
            </p>
            {problems.length > 0 ? (
              <ul className="mt-1 space-y-0.5 font-mono text-[0.6875rem] text-destructive">
                {problems.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            ) : (
              <p className="mt-1 text-[0.75rem] text-muted-foreground">
                Сервер не перечислил проблем.
              </p>
            )}
          </div>
        </CardContent>
      </Card>

      {highRisk.length > 0 ? (
        <Card
          size="sm"
          className="border-destructive/40 bg-destructive/5"
          data-testid="promotion-high-risk"
        >
          <CardHeader>
            <CardTitle className="flex items-center gap-1.5 text-destructive">
              <ShieldAlert className="size-3.5" aria-hidden="true" />
              Высокорисковые изменения
            </CardTitle>
            <CardDescription>
              Такие пути не открываются обычным PASS: перед одобрением владелец
              вводит review id вручную.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <ul className="space-y-1">
              {highRisk.map((risk) => (
                <li
                  key={`${risk.path}:${risk.rule}`}
                  className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 font-mono text-[0.6875rem]"
                >
                  <span className="break-all text-destructive">
                    {risk.path}
                  </span>
                  <span className="text-muted-foreground">{risk.rule}</span>
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      ) : null}

      <Card size="sm">
        <CardHeader>
          <CardTitle>Хэши review</CardTitle>
          <CardDescription>
            Пустое значение показывается как «—»: экран не придумывает хэш.
          </CardDescription>
        </CardHeader>
        <CardContent>
          <dl className="grid grid-cols-1 gap-x-4 gap-y-2 sm:grid-cols-2">
            <Field label="Baseline SHA-256">
              <HashValue value={review.baseline_sha256} />
            </Field>
            <Field label="Candidate SHA-256">
              <HashValue value={review.candidate_sha256} />
            </Field>
            <Field label="Manifest SHA-256">
              <HashValue value={review.manifest_sha256} />
            </Field>
            <Field label="Instructions SHA-256">
              <HashValue value={review.instructions_sha256} />
            </Field>
            <Field label="Diff SHA-256">
              <HashValue value={review.diff_sha256} />
            </Field>
            <Field label="Evidence digest">
              <HashValue value={review.evidence_digest} />
            </Field>
          </dl>
        </CardContent>
      </Card>

      <p className="px-1 text-[0.6875rem] text-muted-foreground">
        Решение доступно только владельцу в сессии. Gate, evidence и высокий
        риск проверяются ещё раз на сервере перед записью.
      </p>
    </div>
  )
}

function EvidencePanel({ review }: { review: PromotionReview }) {
  const evidence = asList(review.evidence)
  return (
    <Card size="sm" data-testid="promotion-evidence">
      <CardHeader>
        <CardTitle>Evidence</CardTitle>
        <CardDescription>
          Файлы-основания с типом, путём, SHA-256 и размером. Пустой список не
          выдаётся за подтверждение.
        </CardDescription>
      </CardHeader>
      <CardContent>
        {evidence.length > 0 ? (
          <div className="overflow-x-auto rounded border">
            <table className="w-full min-w-[40rem] text-left text-[0.6875rem]">
              <thead className="bg-muted/50 text-muted-foreground">
                <tr>
                  <th className="px-2 py-1.5 font-medium">Тип</th>
                  <th className="px-2 py-1.5 font-medium">Путь</th>
                  <th className="px-2 py-1.5 font-medium">SHA-256</th>
                  <th className="px-2 py-1.5 text-right font-medium">Размер</th>
                </tr>
              </thead>
              <tbody>
                {evidence.map((item) => (
                  <tr
                    key={`${item.kind}:${item.path}`}
                    className="border-t align-top"
                  >
                    <td className="px-2 py-1.5 font-mono">{item.kind}</td>
                    <td className="px-2 py-1.5 font-mono break-all">
                      {item.path}
                    </td>
                    <td className="px-2 py-1.5 font-mono break-all">
                      {item.sha256 || "—"}
                    </td>
                    <td className="px-2 py-1.5 text-right font-mono tabular-nums">
                      {formatBytes(item.bytes)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <p className="text-[0.75rem] text-muted-foreground">
            Сервер не вернул evidence. Одобрение без evidence не выдаётся за
            проверенное.
          </p>
        )}
        <p className="mt-2 text-[0.6875rem] text-muted-foreground">
          Evidence digest: <HashValue value={review.evidence_digest} />
        </p>
      </CardContent>
    </Card>
  )
}

function PromotionDecisionPanel({
  review,
  authenticated,
  onDecided,
  onUnauthorized,
}: {
  review: PromotionReview
  authenticated: boolean
  onDecided: () => void
  onUnauthorized: () => void
}) {
  const [reason, setReason] = React.useState("")
  const [confirmHighRisk, setConfirmHighRisk] = React.useState("")
  const [busy, setBusy] = React.useState<"approve" | "reject" | null>(null)
  const [actionError, setActionError] = React.useState<string | null>(null)
  const [result, setResult] = React.useState<PromotionDecisionResult | null>(
    null
  )

  const highRisk = asList(review.high_risk)
  const accepted = review.acceptance?.status === "accepted"
  const blockers = approvalBlockers(review)
  const reviewIdPresent = review.review_id.length > 0
  const highRiskConfirmed =
    highRisk.length === 0 ||
    (reviewIdPresent && confirmHighRisk === review.review_id)
  const unmetBlockers =
    highRisk.length > 0 && !highRiskConfirmed
      ? [
          ...blockers,
          reviewIdPresent
            ? "не подтверждён высокий риск"
            : "review id отсутствует",
        ]
      : blockers
  const approveDisabled =
    !authenticated || busy !== null || unmetBlockers.length > 0
  const rejectDisabled =
    !authenticated || busy !== null || accepted || reason.trim().length === 0

  const inFlight = React.useRef(false)

  const decide = async (decision: "approve" | "reject") => {
    if (inFlight.current || busy !== null) {
      return
    }
    if (decision === "approve" && approveDisabled) {
      return
    }
    if (decision === "reject" && rejectDisabled) {
      return
    }
    inFlight.current = true
    setBusy(decision)
    setActionError(null)
    setResult(null)
    try {
      const trimmed = reason.trim()
      const next = await decidePromotion(review.run, {
        candidate_id: review.candidate_id,
        review_id: review.review_id,
        decision,
        ...(trimmed ? { reason: trimmed } : {}),
        ...(decision === "approve" && highRisk.length > 0
          ? { confirm_high_risk: confirmHighRisk }
          : {}),
      })
      setResult(next)
      setReason("")
      setConfirmHighRisk("")
      onDecided()
    } catch (reasonUnknown) {
      if (isUnauthorized(reasonUnknown)) {
        onUnauthorized()
        setActionError(
          "Сессия владельца истекла или не подтверждена. Решение не отправлено."
        )
      } else {
        setActionError(apiErrorText(reasonUnknown))
      }
    } finally {
      inFlight.current = false
      setBusy(null)
    }
  }

  const outcomeMeta = result
    ? (DECISION_OUTCOME_META[result.outcome] ?? null)
    : null
  const OutcomeIcon = outcomeMeta?.icon ?? AlertTriangle

  return (
    <div
      className="max-h-[50%] shrink-0 scrollbar-thin overflow-y-auto border-t bg-panel"
      data-testid="promotion-decision"
    >
      <div className="space-y-2 p-3">
        {result ? (
          <div
            className={cn(
              "rounded-md border p-2.5",
              outcomeMeta?.tone === "success" &&
                "border-success/40 bg-success/5",
              outcomeMeta?.tone === "warning" &&
                "border-warning/40 bg-warning/5",
              outcomeMeta?.tone === "danger" &&
                "border-destructive/40 bg-destructive/5"
            )}
            data-testid="promotion-result"
          >
            <div
              className={cn(
                "flex items-center gap-2 text-[0.8125rem] font-medium",
                outcomeMeta?.tone === "success" && "text-success",
                outcomeMeta?.tone === "warning" && "text-warning",
                outcomeMeta?.tone === "danger" && "text-destructive"
              )}
            >
              <OutcomeIcon className="size-4" aria-hidden="true" />
              <span>
                {outcomeMeta?.title ?? `Результат: ${result.outcome}`}
              </span>
            </div>
            <p className="mt-1 text-[0.75rem] leading-[1.45] whitespace-pre-wrap">
              {result.line || "Сервер не вернул строку результата."}
            </p>
            <p className="mt-1 font-mono text-[0.6875rem] break-all text-muted-foreground">
              audit {result.audit_id || "—"} · review {result.review_id || "—"}{" "}
              · candidate {result.candidate_id || "—"}
            </p>
          </div>
        ) : null}

        {actionError ? (
          <p
            className="rounded-md border border-destructive/40 bg-destructive/5 p-2 text-[0.75rem] text-destructive"
            data-testid="promotion-action-error"
          >
            Действие не выполнено: {actionError}
          </p>
        ) : null}

        {accepted ? (
          <p
            className="flex items-start gap-2 rounded-md border border-success/40 bg-success/5 p-2 text-[0.75rem] text-success"
            data-testid="promotion-decision-accepted"
          >
            <CheckCircle2
              className="mt-0.5 size-3.5 shrink-0"
              aria-hidden="true"
            />
            <span>
              Кандидат уже принят. Повторное одобрение не выполняется: сервер
              вернёт идемпотентный результат, дерево не изменится.
            </span>
          </p>
        ) : null}

        {!accepted && highRisk.length > 0 ? (
          <div
            className="rounded-md border border-destructive/40 bg-destructive/5 p-2"
            data-testid="promotion-high-risk-confirm"
          >
            <div className="flex items-start gap-2">
              <ShieldAlert
                className="mt-0.5 size-3.5 shrink-0 text-destructive"
                aria-hidden="true"
              />
              <div className="min-w-0 text-[0.75rem]">
                <p className="font-medium text-destructive">
                  Высокий риск: подтвердите review id вручную
                </p>
                <p className="mt-0.5 text-muted-foreground">
                  Введите ровно{" "}
                  <code className="font-mono text-[0.6875rem] break-all">
                    {review.review_id}
                  </code>
                  . Поле не заполняется автоматически.
                </p>
              </div>
            </div>
            <Input
              value={confirmHighRisk}
              onChange={(event) => setConfirmHighRisk(event.target.value)}
              placeholder="review_id"
              aria-label="Review id для подтверждения высокого риска"
              autoComplete="off"
              spellCheck={false}
              className="mt-2 h-7 font-mono text-[0.75rem]"
              data-testid="promotion-confirm-high-risk"
            />
            {confirmHighRisk.length > 0 &&
            confirmHighRisk !== review.review_id ? (
              <p className="mt-1 text-[0.6875rem] text-destructive">
                Не совпадает с review id.
              </p>
            ) : null}
          </div>
        ) : null}

        <div className="flex flex-wrap items-end gap-2">
          <label htmlFor="promotion-reason" className="min-w-[14rem] flex-1">
            <span className="text-[0.6875rem] font-medium">
              Причина решения{" "}
              <span className="font-normal text-muted-foreground">
                (обязательна для отказа)
              </span>
            </span>
            <Textarea
              id="promotion-reason"
              value={reason}
              onChange={(event) => setReason(event.target.value)}
              placeholder="Коротко: что проверили и почему одобряем или отклоняем"
              rows={2}
              maxLength={600}
              className="mt-1 min-h-8 resize-none py-1.5 text-[0.75rem]"
              data-testid="promotion-reason"
            />
          </label>
          <div className="flex items-center gap-1.5 pb-0.5">
            <Button
              variant="destructive"
              size="sm"
              disabled={rejectDisabled}
              onClick={() => void decide("reject")}
              data-testid="promotion-reject"
            >
              <XCircle className="size-3.5" aria-hidden="true" />
              {busy === "reject" ? "Отклоняю…" : "Отклонить"}
            </Button>
            <Button
              size="sm"
              disabled={approveDisabled}
              onClick={() => void decide("approve")}
              data-testid="promotion-approve"
            >
              <ShieldCheck className="size-3.5" aria-hidden="true" />
              {busy === "approve" ? "Применяю…" : "Одобрить и применить"}
            </Button>
          </div>
        </div>

        {accepted ? (
          <p className="text-[0.6875rem] text-muted-foreground">
            Кандидат уже принят: повторное одобрение и отказ недоступны.
          </p>
        ) : unmetBlockers.length > 0 ? (
          <p
            className="text-[0.6875rem] text-muted-foreground"
            data-testid="promotion-approve-blocked"
          >
            Одобрение недоступно: {unmetBlockers.join("; ")}.
          </p>
        ) : busy !== null ? (
          <p className="text-[0.6875rem] text-muted-foreground">
            Жду ответа сервера: повторное решение не отправляется.
          </p>
        ) : (
          <p className="text-[0.6875rem] text-muted-foreground">
            Одобрение запишет доверенное дерево. Отказ ничего не пишет в
            доверенное, но оставляет запись в аудите.
          </p>
        )}
      </div>
    </div>
  )
}

function AuditView({
  entries,
  loading,
  error,
  onRefresh,
}: {
  entries: PromotionAuditEntry[]
  loading: boolean
  error: string | null
  onRefresh: () => void
}) {
  return (
    <div
      className="mx-auto max-w-4xl space-y-2.5"
      data-testid="promotion-audit"
    >
      <div className="flex flex-wrap items-center gap-2">
        <ScrollText
          className="size-4 text-muted-foreground"
          aria-hidden="true"
        />
        <h2 className="text-[0.8125rem] font-semibold">Аудит продвижений</h2>
        <Badge variant="outline" className="font-mono text-[0.6875rem]">
          {entries.length}
        </Badge>
        <span className="ml-auto text-[0.6875rem] text-muted-foreground">
          Новые сверху
        </span>
      </div>

      {error ? (
        <StateCard
          tone="danger"
          title="Аудит не прочитан"
          testId="promotion-audit-error"
          action={
            <Button size="sm" variant="outline" onClick={onRefresh}>
              Повторить
            </Button>
          }
        >
          <p className="font-mono">{error}</p>
          <p>
            Экран не выдумывает записи аудита. Действия, если они были, видны
            только после успешного чтения журнала.
          </p>
        </StateCard>
      ) : loading && entries.length === 0 ? (
        <p className="text-[0.8125rem] text-muted-foreground">
          Читаю журнал продвижений…
        </p>
      ) : entries.length === 0 ? (
        <StateCard title="Записей пока нет" testId="promotion-audit-empty">
          <p>
            Здесь появятся решения владельца: кто, когда и по какому review
            одобрил, отклонил или получил частичный результат.
          </p>
        </StateCard>
      ) : (
        <ol className="space-y-2">
          {entries.map((entry) => {
            const outcome = AUDIT_OUTCOME_META[entry.outcome] ?? {
              label: entry.outcome,
              className: "text-muted-foreground",
            }
            const highRisk = asList(entry.high_risk)
            return (
              <li key={entry.id}>
                <Card
                  size="sm"
                  data-testid={`promotion-audit-entry-${entry.id}`}
                >
                  <CardHeader>
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Badge
                        variant="outline"
                        className={cn("text-[0.625rem]", outcome.className)}
                      >
                        {outcome.label}
                      </Badge>
                      <Badge
                        variant="outline"
                        className="font-mono text-[0.625rem]"
                      >
                        {CHANNEL_LABEL[entry.channel] ?? entry.channel}
                      </Badge>
                      <span className="font-mono text-[0.6875rem] text-muted-foreground">
                        {entry.actor || "—"}
                      </span>
                      <span className="ml-auto font-mono text-[0.6875rem] text-muted-foreground">
                        {formatStamp(entry.at)}
                      </span>
                    </div>
                  </CardHeader>
                  <CardContent className="space-y-1">
                    <p className="text-[0.75rem] leading-[1.45] whitespace-pre-wrap">
                      {entry.line || "Сервер не вернул строку записи."}
                    </p>
                    <p className="font-mono text-[0.6875rem] break-all text-muted-foreground">
                      review {entry.review_id || "—"} · run {entry.run || "—"} ·
                      candidate {entry.candidate_id || "—"} · baseline{" "}
                      {entry.baseline_id || "—"}
                    </p>
                    {entry.reason ? (
                      <p className="text-[0.75rem]">
                        <span className="text-muted-foreground">Причина: </span>
                        {entry.reason}
                      </p>
                    ) : null}
                    {highRisk.length > 0 ? (
                      <p className="text-[0.6875rem] text-destructive">
                        Высокий риск:{" "}
                        <span className="font-mono break-all">
                          {highRisk.join(", ")}
                        </span>
                      </p>
                    ) : null}
                  </CardContent>
                </Card>
              </li>
            )
          })}
        </ol>
      )}
    </div>
  )
}
