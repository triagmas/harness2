import * as React from "react"
import { ArrowLeft, RefreshCw } from "lucide-react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select"
import type { RunStatus, RunSummary } from "@/lib/api"
import { cn } from "cn"
import { navigate } from "@/lib/router"

export const RUN_STATUS_LABEL: Record<RunStatus, string> = {
  running: "выполняется",
  completed: "готово",
  failed: "ошибка",
  cancelled: "отменено",
  unknown: "неизвестно",
}

/** Russian plural form for a count, so "1 запусков" never renders. */
export function pluralRu(
  count: number,
  one: string,
  few: string,
  many: string
): string {
  const lastTwo = Math.abs(count) % 100
  const last = lastTwo % 10
  if (lastTwo >= 11 && lastTwo <= 14) {
    return many
  }
  if (last === 1) {
    return one
  }
  if (last >= 2 && last <= 4) {
    return few
  }
  return many
}

export function shortRunId(runId: string): string {
  return runId.length > 12 ? runId.slice(0, 12) : runId
}

export function RunPicker({
  runs,
  value,
  onChange,
  disabled = false,
}: {
  runs: RunSummary[]
  value: string | null
  onChange: (runId: string) => void
  disabled?: boolean
}) {
  const known = runs.some((run) => run.run_id === value)
  const options = value && !known
    ? [{ run_id: value, status: "unknown" as RunStatus, created_at: "" } as RunSummary, ...runs]
    : runs
  return (
    <Select
      value={value ?? undefined}
      onValueChange={(next) => {
        if (next && next !== value) {
          onChange(next)
        }
      }}
      disabled={disabled || options.length === 0}
    >
      <SelectTrigger
        size="sm"
        className="h-7 w-[15rem] max-w-full font-mono text-[0.75rem]"
        aria-label="Выбрать прогон"
        data-testid="run-picker"
      >
        <SelectValue placeholder="Нет прогонов" />
      </SelectTrigger>
      <SelectContent>
        {options.map((run) => (
          <SelectItem key={run.run_id} value={run.run_id}>
            <span className="font-mono">{shortRunId(run.run_id)}</span>
            <span className="ml-2 text-muted-foreground">
              {RUN_STATUS_LABEL[run.status]}
            </span>
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}

/**
 * The common top strip of a real screen: back to chat, the title, the run the screen belongs to
 * and a manual reload. It never claims a state; the page body renders loading, empty or error.
 */
export function RunScreenHeader({
  title,
  runs,
  runId,
  onRunChange,
  onReload,
  refreshing,
  children,
}: {
  title: string
  runs: RunSummary[]
  runId: string | null
  onRunChange: (runId: string) => void
  onReload: () => void
  refreshing: boolean
  children?: React.ReactNode
}) {
  return (
    <div className="flex h-11 shrink-0 items-center gap-2 border-b px-2.5">
      <button
        type="button"
        onClick={() => navigate("chat")}
        className="inline-flex items-center gap-1 text-[0.8125rem] font-medium text-muted-foreground hover:text-foreground"
      >
        <ArrowLeft className="size-3.5" aria-hidden="true" />
        Чат
      </button>
      <h1 className="ml-1 text-[0.8125rem] font-semibold">{title}</h1>
      {children}
      <div className="ml-auto flex min-w-0 items-center gap-1.5">
        <RunPicker runs={runs} value={runId} onChange={onRunChange} />
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={onReload}
          aria-label="Обновить данные прогона"
          title="Обновить"
          data-testid="run-reload"
        >
          <RefreshCw
            className={cn("size-3.5", refreshing && "animate-spin")}
            aria-hidden="true"
          />
        </Button>
      </div>
    </div>
  )
}

export function StateCard({
  tone = "muted",
  title,
  children,
  action,
  testId,
}: {
  tone?: "muted" | "warning" | "danger"
  title: string
  children: React.ReactNode
  action?: React.ReactNode
  testId?: string
}) {
  return (
    <div
      className={cn(
        "rounded-md border p-4",
        tone === "warning" && "border-warning/40 bg-warning/5",
        tone === "danger" && "border-destructive/40 bg-destructive/5",
        tone === "muted" && "bg-card"
      )}
      data-testid={testId}
    >
      <div className="flex items-start gap-2">
        <Badge
          variant="outline"
          className={cn(
            "mt-0.5 shrink-0 text-[0.6875rem]",
            tone === "warning" && "border-warning/50 text-warning",
            tone === "danger" && "border-destructive/50 text-destructive"
          )}
        >
          {tone === "danger" ? "ошибка" : tone === "warning" ? "частично" : "пусто"}
        </Badge>
        <div className="min-w-0 flex-1">
          <h2 className="text-[0.8125rem] font-semibold">{title}</h2>
          <div className="mt-1 space-y-1.5 text-[0.75rem] leading-[1.5] text-muted-foreground">
            {children}
          </div>
          {action ? <div className="mt-3">{action}</div> : null}
        </div>
      </div>
    </div>
  )
}
