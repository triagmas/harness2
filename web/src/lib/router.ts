import * as React from "react"

export const routes = [
  "chat",
  "diff",
  "subagents",
  "undo",
  "laboratory",
  "promotion",
  "pilot",
] as const
export type Route = (typeof routes)[number]

const ROUTE_LABELS: Record<Route, string> = {
  chat: "Чат",
  diff: "Diff",
  subagents: "Субагенты",
  undo: "Откат",
  laboratory: "Лаборатория",
  // Kept as compatibility aliases: old deep links open the matching Laboratory tab.
  promotion: "Продвижение",
  pilot: "Пилот M9-D",
}

export function routeLabel(route: Route): string {
  return ROUTE_LABELS[route]
}

/**
 * The hash may carry a query, e.g. `#/promotion?login=<token>`. Split it off before reading the
 * route, otherwise the first segment is `promotion?login=…` and the screen falls back to chat.
 */
function readHash(): { parts: string[]; query: URLSearchParams } {
  const raw = window.location.hash.replace(/^#\/?/, "")
  const queryIndex = raw.indexOf("?")
  const path = queryIndex >= 0 ? raw.slice(0, queryIndex) : raw
  const query = queryIndex >= 0 ? raw.slice(queryIndex + 1) : ""
  return {
    parts: path.split("/").filter(Boolean),
    query: new URLSearchParams(query),
  }
}

function readRoute(): Route {
  const value = readHash().parts[0]
  return (routes as readonly string[]).includes(value)
    ? (value as Route)
    : "chat"
}

/** Laboratory tabs are part of the hash, e.g. `#/laboratory/quarantine/<candidate>`. */
export const laboratoryTabs = [
  "overview",
  "experiments",
  "candidates",
  "quarantine",
  "pilot",
  "review",
] as const
export type LaboratoryTab = (typeof laboratoryTabs)[number]

export const LABORATORY_TAB_LABELS: Record<LaboratoryTab, string> = {
  overview: "Обзор",
  experiments: "Эксперименты",
  candidates: "Кандидаты",
  quarantine: "Карантин",
  pilot: "Пилот M9-D",
  review: "Review",
}

function readLaboratoryTab(): LaboratoryTab {
  const route = readRoute()
  if (route === "promotion") {
    return "review"
  }
  if (route === "pilot") {
    return "pilot"
  }
  const value = readHash().parts[1]
  return (laboratoryTabs as readonly string[]).includes(value)
    ? (value as LaboratoryTab)
    : "overview"
}

/** The run a screen was opened for, e.g. `#/diff/<run_id>`. */
function readRunId(): string | null {
  const parts = readHash().parts
  if (parts.length < 2) {
    return null
  }
  try {
    return decodeURIComponent(parts[1])
  } catch {
    return null
  }
}

/** A parameter from the hash query, e.g. the one-time token in `#/promotion?login=…`. */
export function readHashQuery(name: string): string | null {
  return readHash().query.get(name)
}

/**
 * Removes one hash query parameter without adding a history entry. The one-time promotion login
 * token must not stay in the address bar after the screen has consumed it.
 */
export function removeHashQuery(name: string): void {
  const { parts, query } = readHash()
  if (!query.has(name)) {
    return
  }
  query.delete(name)
  const path = parts.length > 0 ? `/${parts.join("/")}` : "/"
  const rest = query.toString()
  const nextHash = `#${path}${rest ? `?${rest}` : ""}`
  if (window.location.hash === nextHash) {
    return
  }
  window.history.replaceState(
    window.history.state,
    "",
    `${window.location.pathname}${window.location.search}${nextHash}`
  )
}

function subscribe(callback: () => void) {
  window.addEventListener("hashchange", callback)
  return () => window.removeEventListener("hashchange", callback)
}

/** Hash routing keeps deep links (`#/diff`) working without a router dependency. */
export function useRoute(): Route {
  return React.useSyncExternalStore(subscribe, readRoute, () => "chat")
}

export function useRunId(): string | null {
  return React.useSyncExternalStore(subscribe, readRunId, () => null)
}

export function useLaboratoryTab(): LaboratoryTab {
  return React.useSyncExternalStore(subscribe, readLaboratoryTab, () => "overview")
}

/** The selected artifact inside the active Laboratory tab, or the old `#/pilot/<run>`. */
function readLaboratorySelection(): string | null {
  const route = readRoute()
  if (route === "promotion" || route === "pilot") {
    return readRunId()
  }
  if (route !== "laboratory") {
    return null
  }
  const parts = readHash().parts
  if (parts.length < 3) {
    return null
  }
  try {
    return decodeURIComponent(parts[2])
  } catch {
    return null
  }
}

export function useLaboratorySelection(): string | null {
  return React.useSyncExternalStore(
    subscribe,
    readLaboratorySelection,
    () => null
  )
}

export function navigate(route: Route) {
  if (readRoute() === route && readRunId() === null) {
    return
  }
  window.location.hash = `#/${route}`
}

/** Switch Laboratory tabs without losing the page; `selection` is a run/candidate id. */
export function navigateToLaboratory(
  tab: LaboratoryTab,
  selection?: string | null
) {
  const suffix = selection ? `/${encodeURIComponent(selection)}` : ""
  const next = `#/laboratory/${tab}${suffix}`
  if (window.location.hash !== next) {
    window.location.hash = next
  }
}

/** Deep link to one undo snapshot, e.g. `#/undo/<snapshot_id>`. */
export function navigateToUndo(snapshotId: string) {
  navigateToRun("undo", snapshotId)
}

/** Deep link to one run, so a reload or a shared link opens the same diff or subagent list. */
export function navigateToRun(route: Route, runId: string) {
  const next = `#/${route}/${encodeURIComponent(runId)}`
  if (window.location.hash !== next) {
    window.location.hash = next
  }
}
