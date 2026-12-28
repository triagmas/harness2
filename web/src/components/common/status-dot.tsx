import type { ReactNode } from "react"

import { cn } from "cn"

export type StatusTone =
  | "running"
  | "done"
  | "failed"
  | "waiting"
  | "idle"

const TONE_CLASS: Record<StatusTone, string> = {
  running: "bg-primary",
  done: "bg-success",
  failed: "bg-destructive",
  waiting: "bg-warning",
  idle: "bg-muted-foreground/60",
}

export function StatusDot({
  tone,
  pulse = false,
  className,
}: {
  tone: StatusTone
  pulse?: boolean
  className?: string
}) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-block size-1.5 shrink-0 rounded-full",
        TONE_CLASS[tone],
        pulse && "animate-pulse",
        className
      )}
    />
  )
}

export function StatusLabel({
  tone,
  children,
  pulse,
}: {
  tone: StatusTone
  children: ReactNode
  pulse?: boolean
}) {
  return (
    <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
      <StatusDot tone={tone} pulse={pulse} />
      {children}
    </span>
  )
}
