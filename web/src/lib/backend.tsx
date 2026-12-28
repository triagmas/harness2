import * as React from "react"

import { health as fetchHealth, type Health } from "@/lib/api"

export type BackendMode = "checking" | "real" | "demo"

type BackendValue = {
  mode: BackendMode
  health: Health | null
  error: string | null
  /** Explicitly requested the static design demo, even when the real API is available. */
  demoOverride: boolean
  live: boolean
  setDemoOverride: (value: boolean) => void
  recheck: () => void
}

const BackendContext = React.createContext<BackendValue | null>(null)

const initialOverride =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).get("demo") === "1"

export function BackendProvider({ children }: { children: React.ReactNode }) {
  const [mode, setMode] = React.useState<BackendMode>("checking")
  const [health, setHealth] = React.useState<Health | null>(null)
  const [error, setError] = React.useState<string | null>(null)
  const [demoOverride, setDemoOverride] = React.useState(initialOverride)

  const check = React.useCallback(() => {
    // The API is on this origin; the timeout keeps a frozen tab from waiting forever.
    fetchHealth(AbortSignal.timeout(2500))
      .then((next) => {
        setHealth(next)
        setMode("real")
      })
      .catch((reason: unknown) => {
        setHealth(null)
        setError(reason instanceof Error ? reason.message : String(reason))
        setMode("demo")
      })
  }, [])

  const recheck = React.useCallback(() => {
    setMode("checking")
    setError(null)
    check()
  }, [check])

  React.useEffect(() => {
    check()
  }, [check])

  const value = React.useMemo<BackendValue>(
    () => ({
      mode,
      health,
      error,
      demoOverride,
      live: mode === "real" && !demoOverride,
      setDemoOverride,
      recheck,
    }),
    [mode, health, error, demoOverride, recheck]
  )

  return (
    <BackendContext.Provider value={value}>{children}</BackendContext.Provider>
  )
}

export function useBackend(): BackendValue {
  const value = React.useContext(BackendContext)
  if (!value) {
    throw new Error("useBackend must be used inside BackendProvider")
  }
  return value
}

export function formatTime(iso: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) {
    return ""
  }
  return date.toLocaleTimeString("ru-RU", {
    hour: "2-digit",
    minute: "2-digit",
  })
}

export function relativeDay(iso: string): "Сегодня" | "Вчера" | "Ранее" {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) {
    return "Ранее"
  }
  const today = new Date()
  const startOfToday = new Date(
    today.getFullYear(),
    today.getMonth(),
    today.getDate()
  ).getTime()
  const startOfDate = new Date(
    date.getFullYear(),
    date.getMonth(),
    date.getDate()
  ).getTime()
  const days = Math.round((startOfToday - startOfDate) / 86_400_000)
  if (days <= 0) {
    return "Сегодня"
  }
  if (days === 1) {
    return "Вчера"
  }
  return "Ранее"
}
