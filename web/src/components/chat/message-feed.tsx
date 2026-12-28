import * as React from "react"
import {
  ArrowUpRight,
  Check,
  ChevronDown,
  CircleAlert,
  Clock3,
  FilePlus2,
  FileText,
  Info,
  Loader2,
  PencilLine,
  ShieldAlert,
  Terminal,
  Users,
  Wrench,
} from "lucide-react"
import { cn } from "cn"

import { DemoAction, DemoNote } from "@/components/common/demo-action"
import { StatusDot, StatusLabel } from "@/components/common/status-dot"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import type { ChatItem, ItemStatus, ToolName } from "@/mocks/chat"
import { navigate } from "@/lib/router"

const TOOL_ICON: Record<ToolName, typeof FileText> = {
  read: FileText,
  edit: PencilLine,
  bash: Terminal,
  write: FilePlus2,
  other: Wrench,
}

const TOOL_LABEL: Record<ToolName, string> = {
  read: "read",
  edit: "edit",
  bash: "bash",
  write: "write",
  other: "tool",
}

const STATUS_LABEL: Record<ItemStatus, string> = {
  done: "готово",
  running: "выполняется",
  waiting: "ждёт",
  error: "ошибка",
}

const STATUS_TONE: Record<ItemStatus, "done" | "running" | "waiting" | "failed"> =
  {
    done: "done",
    running: "running",
    waiting: "waiting",
    error: "failed",
  }

function Inline({ text }: { text: string }) {
  return (
    <>
      {text.split(/(`[^`]+`|\*\*[^*]+\*\*)/g).map((part, index) => {
        if (part.startsWith("`") && part.endsWith("`")) {
          return (
            <code
              key={index}
              className="rounded bg-muted px-1 py-0.5 font-mono text-[0.92em] text-foreground"
            >
              {part.slice(1, -1)}
            </code>
          )
        }
        if (part.startsWith("**") && part.endsWith("**")) {
          return (
            <strong key={index} className="font-semibold">
              {part.slice(2, -2)}
            </strong>
          )
        }
        return <React.Fragment key={index}>{part}</React.Fragment>
      })}
    </>
  )
}

export function RichText({
  text,
  className,
}: {
  text: string
  className?: string
}) {
  const blocks: React.ReactNode[] = []
  let list: string[] = []

  const flushList = () => {
    if (list.length === 0) {
      return
    }
    blocks.push(
      <ul key={`list-${blocks.length}`} className="ml-4 list-disc space-y-1">
        {list.map((item, index) => (
          <li key={index}>
            <Inline text={item} />
          </li>
        ))}
      </ul>
    )
    list = []
  }

  text.split("\n").forEach((line, index) => {
    if (line.startsWith("- ")) {
      list.push(line.slice(2))
      return
    }
    flushList()
    if (line.trim() === "") {
      return
    }
    blocks.push(
      <p key={index}>
        <Inline text={line} />
      </p>
    )
  })
  flushList()

  return (
    <div
      className={cn("space-y-1.5 text-sm leading-[1.55]", className)}
    >
      {blocks}
    </div>
  )
}

function MessageMeta({
  name,
  time,
  side = "left",
}: {
  name: string
  time: string
  side?: "left" | "right"
}) {
  return (
    <div
      className={cn(
        "flex items-center gap-2 text-[0.75rem] text-muted-foreground",
        side === "right" && "justify-end"
      )}
    >
      <span className="font-medium text-foreground/80">{name}</span>
      <span className="tabular-nums">{time}</span>
    </div>
  )
}

function ToolCard({ item }: { item: Extract<ChatItem, { kind: "tool" }> }) {
  const [open, setOpen] = React.useState(item.open ?? false)
  const Icon = TOOL_ICON[item.tool]
  const tone = STATUS_TONE[item.status]

  return (
    <div
      className="overflow-hidden rounded-md border bg-card"
      data-testid="tool-card"
    >
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex w-full items-center gap-2 px-3 py-2 text-left transition-colors hover:bg-muted/40"
      >
        <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <span className="shrink-0 font-mono text-[0.75rem] text-muted-foreground">
          {TOOL_LABEL[item.tool]}
        </span>
        <span className="min-w-0 flex-1 truncate text-[0.8125rem]">{item.summary}</span>
        {item.diff ? (
          <span className="hidden shrink-0 font-mono text-[0.75rem] tabular-nums sm:inline">
            <span className="text-success">+{item.diff.added}</span>{" "}
            <span className="text-destructive">−{item.diff.removed}</span>
          </span>
        ) : null}
        <StatusLabel tone={tone} pulse={item.status === "running"}>
          {STATUS_LABEL[item.status]}
        </StatusLabel>
        {item.verdict && item.verdict !== "allow" ? (
          <Badge
            variant="outline"
            className={
              item.verdict === "deny"
                ? "h-5 shrink-0 border-destructive/40 px-1.5 text-[0.75rem] text-destructive"
                : "h-5 shrink-0 border-warning/40 px-1.5 text-[0.75rem] text-warning"
            }
          >
            {item.verdict === "deny" ? "запрещено" : "нужно подтверждение"}
          </Badge>
        ) : null}
        {item.duration ? (
          <span className="w-12 shrink-0 text-right text-[0.75rem] text-muted-foreground tabular-nums">
            {item.duration}
          </span>
        ) : null}
        <ChevronDown
          className={cn(
            "size-3.5 shrink-0 text-muted-foreground transition-transform",
            open && "rotate-180"
          )}
          aria-hidden="true"
        />
      </button>

      {open ? (
        <div className="border-t">
          <div className="flex items-center justify-between px-3 py-1.5 text-[0.75rem] text-muted-foreground">
            <span className="font-mono">{item.detail}</span>
            <span>{item.live ? "live output" : "mock output"}</span>
          </div>
          {item.output ? (
            <pre className="scrollbar-thin max-h-56 overflow-auto border-t bg-code px-3 py-2 font-mono text-[0.75rem] leading-[1.55] text-code-foreground">
              {item.output}
            </pre>
          ) : null}
        </div>
      ) : null}
    </div>
  )
}

const LIVE_PERMISSION_NOTE: Record<string, string> = {
  allow_once: "Разрешено один раз. Вызов выполнен ровно один раз.",
  deny: "Отклонено. Вызов не выполнен.",
  timeout: "Время ожидания истекло — вызов отклонён.",
  cancelled: "Запуск отменён — вызов не выполнен.",
  suppressed:
    "Разрешение пришло после отмены или истечения срока — вызов не выполнен.",
  stale:
    "Решение больше не принимается: запрос истёк, отменён или запуск уже завершился.",
}

function formatRemaining(deadline: string | undefined, now: number) {
  if (!deadline) {
    return null
  }
  const left = new Date(deadline).getTime() - now
  if (!Number.isFinite(left)) {
    return null
  }
  if (left <= 0) {
    return "срок истёк"
  }
  const seconds = Math.ceil(left / 1000)
  const minutes = Math.floor(seconds / 60)
  return `${minutes}:${String(seconds % 60).padStart(2, "0")}`
}

function LivePermissionCard({
  item,
  onResolve,
  resolving,
}: {
  item: Extract<ChatItem, { kind: "permission" }>
  onResolve?: (requestId: string, decision: "allow_once" | "deny") => void
  resolving: boolean
}) {
  const [now, setNow] = React.useState(() => Date.now())
  const [revealed, setRevealed] = React.useState(false)
  const [dialogOpen, setDialogOpen] = React.useState(false)
  const pending = item.state === "pending"
  React.useEffect(() => {
    if (!pending || !item.deadline) {
      return
    }
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [pending, item.deadline])
  const remaining = formatRemaining(item.deadline, now)
  const expired = remaining === "срок истёк"
  const truncated = Boolean(item.previewTruncated)
  const fullCommand =
    item.tool === "bash" && typeof item.arguments?.command === "string"
      ? (item.arguments.command as string)
      : undefined
  const hasFullCall = Boolean(fullCommand) || Boolean(item.arguments)
  const rawArguments = JSON.stringify(item.arguments ?? {}, null, 2)
  // A cut preview is not an approval basis. The exact call is revealed in a dialog first, and the
  // allow action stays disabled until that full argument was shown.
  const needsReveal = truncated && !revealed
  const actionable = pending && !expired && !resolving && Boolean(item.requestId)
  const note = item.error
    ? item.error
    : item.state
      ? LIVE_PERMISSION_NOTE[item.state]
      : undefined
  return (
    <div
      className={cn(
        "overflow-hidden rounded-md border bg-card",
        pending ? "border-warning/50" : "border-border"
      )}
      data-testid="permission-card"
      data-permission-state={item.state ?? "pending"}
    >
      <div className="flex flex-wrap items-center gap-2 border-b px-3 py-2">
        <ShieldAlert
          className={cn(
            "size-4",
            pending ? "text-warning" : "text-muted-foreground"
          )}
          aria-hidden="true"
        />
        <span className="text-[0.8125rem] font-medium">
          Требуется подтверждение
        </span>
        <Badge
          variant="outline"
          className={cn(
            "text-[0.75rem]",
            pending
              ? "border-warning/40 text-warning"
              : "text-muted-foreground"
          )}
        >
          {pending ? "разовое разрешение" : "решение принято"}
        </Badge>
        <span className="ml-auto font-mono text-[0.75rem] text-muted-foreground">
          {item.tool ?? "tool"}
        </span>
      </div>
      <div className="px-3 pb-2.5">
        {truncated ? (
          <div
            className="mt-2 rounded border border-warning/40 bg-warning/[0.06] px-2 py-1.5"
            data-testid="permission-truncated-warning"
          >
            <p className="flex items-start gap-1.5 text-[0.8125rem] leading-[1.55] text-warning">
              <CircleAlert
                className="mt-0.5 size-4 shrink-0"
                aria-hidden="true"
              />
              <span>
                Предпросмотр обрезан сервером: это не весь вызов. Полные
                аргументы скрыты, пока вы их не откроете, и разрешение
                заблокировано.
              </span>
            </p>
            <Button
              size="sm"
              variant="outline"
              className="mt-2"
              data-testid="permission-reveal"
              onClick={() => setDialogOpen(true)}
            >
              Показать полный вызов
            </Button>
          </div>
        ) : (
          <code
            className="mt-2 block overflow-x-auto rounded bg-code px-2 py-1.5 font-mono text-[0.8125rem] leading-[1.55] whitespace-pre-wrap text-code-foreground"
            data-testid="permission-preview"
          >
            <span className="text-muted-foreground">
              {item.tool === "bash" ? "$ " : ""}
            </span>
            {item.command}
          </code>
        )}
        <p className="mt-1.5 text-[0.8125rem] leading-[1.55] text-muted-foreground">
          {item.reason}
        </p>
        {item.tool === "bash" ? (
          <p className="mt-1 text-[0.75rem] leading-[1.55] text-muted-foreground">
            Разрешение не отменяет sandbox: команда может изменить файлы в
            проекте.
          </p>
        ) : null}
        {pending && remaining ? (
          <p
            className={cn(
              "mt-1.5 inline-flex items-center gap-1.5 text-[0.75rem]",
              expired ? "text-destructive" : "text-warning"
            )}
          >
            <Clock3 className="size-3" aria-hidden="true" />
            {expired
              ? "срок истёк — вызов будет отклонён"
              : `осталось ${remaining}`}
          </p>
        ) : null}
        {actionable ? (
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              disabled={resolving || needsReveal}
              title={
                needsReveal ? "Сначала откройте полный вызов" : undefined
              }
              data-testid="permission-allow"
              onClick={() =>
                item.requestId && onResolve?.(item.requestId, "allow_once")
              }
            >
              {resolving ? "Отправляю…" : "Разрешить один раз"}
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={resolving}
              data-testid="permission-deny"
              onClick={() => item.requestId && onResolve?.(item.requestId, "deny")}
            >
              Отклонить
            </Button>
          </div>
        ) : null}
        {note ? (
          <p
            className={cn(
              "mt-2 rounded bg-muted/60 px-2 py-1.5 text-[0.8125rem] leading-[1.55]",
              item.state === "allow_once" ? "text-foreground" : "text-muted-foreground"
            )}
            data-testid="permission-note"
          >
            {note}
          </p>
        ) : null}
      </div>
      <Dialog
        open={dialogOpen}
        onOpenChange={(open) => {
          setDialogOpen(open)
          // Opening the dialog is the human action that reveals the exact call; only a call whose
          // full arguments are actually present may unlock the decision.
          if (open && hasFullCall) {
            setRevealed(true)
          }
        }}
      >
        <DialogContent
          className="w-[min(46rem,calc(100%-2rem))] max-w-none overflow-hidden sm:max-w-[46rem]"
          data-testid="permission-dialog"
        >
          <DialogHeader>
            <DialogTitle>Полный вызов инструмента</DialogTitle>
            <DialogDescription>
              Ниже — аргументы, которые выполнит сервер, целиком. Если команда
              выглядит иначе, чем вы ожидали, отклоните её.
            </DialogDescription>
          </DialogHeader>
          {hasFullCall ? (
            <div
              className="scrollbar-thin max-h-[55vh] space-y-2 overflow-auto rounded border bg-code p-3"
              role="region"
              aria-label="Полный вызов инструмента"
              tabIndex={0}
            >
              {fullCommand ? (
                <>
                  <p className="text-[0.75rem] font-medium text-muted-foreground">
                    Полная команда
                  </p>
                  <pre
                    className="font-mono text-[0.75rem] leading-[1.55] whitespace-pre-wrap break-words text-code-foreground"
                    data-testid="permission-full-call"
                  >
                    {fullCommand}
                  </pre>
                </>
              ) : null}
              <p className="text-[0.75rem] font-medium text-muted-foreground">
                Аргументы вызова (JSON)
              </p>
              <pre
                className="font-mono text-[0.75rem] leading-[1.55] whitespace-pre-wrap break-words text-code-foreground"
                data-testid="permission-raw-arguments"
              >
                {rawArguments}
              </pre>
            </div>
          ) : (
            <p
              className="rounded border border-destructive/40 bg-destructive/10 px-2 py-1.5 text-[0.8125rem] leading-[1.55] text-destructive"
              data-testid="permission-missing-arguments"
            >
              Полные аргументы не записаны в журнале. Разрешение невозможно:
              отклоните запрос.
            </p>
          )}
          <DialogFooter>
            <Button variant="outline" onClick={() => setDialogOpen(false)}>
              Закрыть
            </Button>
            {pending && hasFullCall ? (
              <Button
                disabled={resolving || !item.requestId || expired}
                data-testid="permission-allow-from-dialog"
                onClick={() => {
                  setDialogOpen(false)
                  if (item.requestId) {
                    onResolve?.(item.requestId, "allow_once")
                  }
                }}
              >
                {resolving ? "Отправляю…" : "Разрешить один раз"}
              </Button>
            ) : null}
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  )
}

function PermissionCard({
  item,
  onResolve,
  resolving,
}: {
  item: Extract<ChatItem, { kind: "permission" }>
  onResolve?: (requestId: string, decision: "allow_once" | "deny") => void
  resolving?: boolean
}) {
  if (item.live) {
    return (
      <LivePermissionCard
        item={item}
        onResolve={onResolve}
        resolving={Boolean(resolving)}
      />
    )
  }
  return (
    <div
      className="overflow-hidden rounded-md border border-warning/40 bg-warning/[0.04]"
      data-testid="permission-card"
    >
      <div className="flex items-center gap-2 px-3 py-2">
        <ShieldAlert className="size-4 text-warning" aria-hidden="true" />
        <span className="text-[0.8125rem] font-medium">Требуется подтверждение</span>
        <Badge
          variant="outline"
          className="ml-auto border-warning/40 text-[0.75rem] text-warning"
        >
          демо
        </Badge>
      </div>
      <div className="px-3 pb-2.5">
        <code className="block rounded bg-code px-2 py-1.5 font-mono text-[0.8125rem] text-code-foreground">
          <span className="text-muted-foreground">$ </span>
          {item.command}
        </code>
        <p className="mt-1.5 text-[0.8125rem] leading-[1.55] text-muted-foreground">
          {item.reason}
        </p>
        <div className="mt-2 flex flex-wrap items-center gap-1.5">
          <DemoAction size="sm" demo="Разрешить выполнение команды">
            Разрешить
          </DemoAction>
          <DemoAction size="sm" variant="ghost" demo="Отклонить вызов инструмента">
            Отклонить
          </DemoAction>
        </div>
        <DemoNote className="mt-1.5">
          Демо-подтверждение: решение не применяется, команда не запускается.
        </DemoNote>
      </div>
    </div>
  )
}

function SubagentCard({
  item,
}: {
  item: Extract<ChatItem, { kind: "subagent" }>
}) {
  const tone = STATUS_TONE[item.status]
  return (
    <div className="rounded-md border bg-card p-3" data-testid="subagent-card">
      <div className="flex items-center gap-2">
        <Users className="size-4 text-muted-foreground" aria-hidden="true" />
        <span className="text-[0.8125rem] font-medium">
          Субагент · <span className="font-mono">{item.role}</span>
        </span>
        <StatusLabel tone={tone} pulse={item.status === "running"}>
          {STATUS_LABEL[item.status]}
        </StatusLabel>
        <span className="ml-auto text-[0.75rem] text-muted-foreground tabular-nums">
          {item.duration}
        </span>
      </div>
      <p className="mt-1 text-[0.8125rem] leading-[1.55]">{item.task}</p>
      <p className="mt-1.5 rounded bg-muted/60 px-2 py-1.5 text-[0.8125rem] leading-[1.55] text-muted-foreground">
        {item.report}
      </p>
      <button
        type="button"
        onClick={() => navigate("subagents")}
        className="mt-2 inline-flex items-center gap-1 text-[0.8125rem] font-medium text-primary hover:underline"
      >
        Открыть активность
        <ArrowUpRight className="size-3.5" aria-hidden="true" />
      </button>
    </div>
  )
}

function ItemRow({
  item,
  onResolvePermission,
  resolvingPermission,
}: {
  item: ChatItem
  onResolvePermission?: (
    requestId: string,
    decision: "allow_once" | "deny"
  ) => void
  resolvingPermission?: string | null
}) {
  switch (item.kind) {
    case "user":
      return (
        <div className="flex flex-col items-end gap-1">
          <div className="max-w-[88%] rounded-lg rounded-br-sm bg-secondary px-3 py-2 text-sm leading-[1.55] text-secondary-foreground">
            <RichText text={item.text} />
          </div>
          <MessageMeta name="Вы" time={item.time} side="right" />
        </div>
      )
    case "assistant":
      return (
        <div className="flex gap-2.5">
          <div className="mt-0.5 flex size-6 shrink-0 items-center justify-center rounded-md border bg-panel">
            <span className="font-heading text-[0.75rem] font-semibold text-primary">
              h²
            </span>
          </div>
          <div className="min-w-0 flex-1">
            <MessageMeta name="Harness²" time={item.time} />
            <RichText text={item.text} className="mt-1" />
            {item.streaming ? (
              <span className="mt-1.5 inline-flex items-center gap-1.5 text-[0.75rem] text-muted-foreground">
                <Loader2 className="size-3 animate-spin" aria-hidden="true" />
                ожидаю следующий шаг
              </span>
            ) : null}
          </div>
        </div>
      )
    case "tool":
      return <ToolCard item={item} />
    case "permission":
      return (
        <PermissionCard
          item={item}
          onResolve={onResolvePermission}
          resolving={resolvingPermission === item.requestId}
        />
      )
    case "subagent":
      return <SubagentCard item={item} />
    case "note":
      return (
        <div className="flex items-start gap-2 px-1 text-[0.75rem] leading-[1.55] text-muted-foreground">
          <Info className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
          <p>{item.text}</p>
        </div>
      )
    default:
      return null
  }
}

export function MessageFeed({
  items,
  sessionId,
  sessionTitle,
  live = false,
  onResolvePermission,
  resolvingPermission,
}: {
  items: ChatItem[]
  sessionId: string
  sessionTitle: string
  live?: boolean
  onResolvePermission?: (
    requestId: string,
    decision: "allow_once" | "deny"
  ) => void
  resolvingPermission?: string | null
}) {
  const scrollRef = React.useRef<HTMLDivElement>(null)

  React.useEffect(() => {
    const node = scrollRef.current
    if (node) {
      node.scrollTop = node.scrollHeight
    }
  }, [sessionId])

  return (
    <div
      ref={scrollRef}
      className="scrollbar-thin min-h-0 flex-1 overflow-y-auto"
      data-testid="message-feed"
    >
      <div className="mx-auto w-full max-w-[880px] px-4 py-5 sm:px-6 2xl:max-w-[1120px]">
        <div className="mb-5 flex items-center gap-3 text-[0.75rem] tracking-wide text-muted-foreground uppercase">
          <span className="h-px flex-1 bg-border" />
          <span>{sessionTitle}</span>
          <span className="h-px flex-1 bg-border" />
        </div>
        <div className="space-y-4">
          {items.map((item) => (
            <ItemRow
              key={item.id}
              item={item}
              onResolvePermission={onResolvePermission}
              resolvingPermission={resolvingPermission}
            />
          ))}
        </div>
        <p className="mt-6 flex items-center justify-center gap-1.5 text-[0.75rem] text-muted-foreground">
          <Clock3 className="size-3" aria-hidden="true" />
          {live
            ? "Конец журнала запуска. Новые события приходят по SSE."
            : "Конец mock-ленты. Демонстрационные данные, backend не вызывается."}
        </p>
      </div>
    </div>
  )
}

export function ChatStatus({ waiting }: { waiting: boolean }) {
  return waiting ? (
    <span className="inline-flex items-center gap-1.5 text-[0.75rem] text-warning">
      <StatusDot tone="waiting" pulse />
      ждёт подтверждения
    </span>
  ) : (
    <span className="inline-flex items-center gap-1.5 text-[0.75rem] text-muted-foreground">
      <Check className="size-3 text-success" aria-hidden="true" />
      готово
    </span>
  )
}

export function RunningHint({ label }: { label: string }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[0.75rem] text-muted-foreground">
      <Loader2 className="size-3 animate-spin" aria-hidden="true" />
      {label}
    </span>
  )
}

export function ErrorHint({ label }: { label: string }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-[0.75rem] text-destructive">
      <CircleAlert className="size-3" aria-hidden="true" />
      {label}
    </span>
  )
}
