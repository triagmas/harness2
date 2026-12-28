/**
 * Data for the two real screens. Both artifacts are authoritative JSON on disk; SSE only says
 * "this run's artifact changed", so a dropped frame never invents a file or a subagent.
 */
import * as React from "react"

import {
  TERMINAL_EVENTS,
  getRun,
  getRunChanges,
  getRunSubagents,
  listRuns,
  subscribeRun,
  type RunChanges,
  type RunSubagents,
  type RunSummary,
} from "@/lib/api"

export type RunListState = {
  runs: RunSummary[]
  error: string | null
  loading: boolean
  reload: () => void
}

export function useRunList(live: boolean): RunListState {
  const [runs, setRuns] = React.useState<RunSummary[]>([])
  const [error, setError] = React.useState<string | null>(null)
  const [loading, setLoading] = React.useState(live)
  const mounted = React.useRef(true)

  React.useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  const reload = React.useCallback(() => {
    setLoading(true)
    void listRuns()
      .then((next) => {
        if (!mounted.current) {
          return
        }
        setRuns(next)
        setError(null)
      })
      .catch((reason: unknown) => {
        if (!mounted.current) {
          return
        }
        setError(reason instanceof Error ? reason.message : String(reason))
      })
      .finally(() => {
        if (mounted.current) {
          setLoading(false)
        }
      })
  }, [])

  React.useEffect(() => {
    if (!live) {
      return
    }
    // Defer so the effect only schedules work; a synchronous fetch start renders in place.
    const first = window.setTimeout(reload, 0)
    // Runs started in another tab must appear without a full page reload.
    const timer = window.setInterval(reload, 5_000)
    return () => {
      window.clearTimeout(first)
      window.clearInterval(timer)
    }
  }, [live, reload])

  return { runs, error, loading, reload }
}

type ArtifactState<T> = {
  runId: string | null
  data: T | null
  error: string | null
  loading: boolean
}

function useRunArtifact<T>(
  runId: string | null,
  fetcher: (id: string) => Promise<T>
): ArtifactState<T> & { reload: () => void } {
  const [state, setState] = React.useState<ArtifactState<T>>({
    runId: null,
    data: null,
    error: null,
    loading: false,
  })
  const seq = React.useRef(0)
  const mounted = React.useRef(true)

  React.useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  const load = React.useCallback(() => {
    if (!runId) {
      return
    }
    const ticket = ++seq.current
    setState((previous) => ({
      runId,
      data: previous.runId === runId ? previous.data : null,
      error: null,
      loading: true,
    }))
    void fetcher(runId)
      .then((data) => {
        if (!mounted.current || ticket !== seq.current) {
          return
        }
        setState({ runId, data, error: null, loading: false })
      })
      .catch((reason: unknown) => {
        if (!mounted.current || ticket !== seq.current) {
          return
        }
        setState({
          runId,
          data: null,
          error: reason instanceof Error ? reason.message : String(reason),
          loading: false,
        })
      })
  }, [fetcher, runId])

  React.useEffect(() => {
    if (!runId) {
      return
    }
    const first = window.setTimeout(load, 0)
    return () => window.clearTimeout(first)
  }, [load, runId])

  React.useEffect(() => {
    if (!runId) {
      return
    }
    let close: (() => void) | null = null
    let cancelled = false
    // Start after the last journaled seq, so a mount does not replay old refresh hints.
    void getRun(runId)
      .then((detail) => {
        if (cancelled) {
          return
        }
        close = subscribeRun(runId, detail.last_seq, (event) => {
          if (
            event.type === "changes.updated" ||
            event.type === "subagent.updated" ||
            TERMINAL_EVENTS.has(event.type)
          ) {
            load()
          }
        })
      })
      .catch(() => {
        // The artifact fetch already reports the real error; a missing stream adds nothing.
      })
    return () => {
      cancelled = true
      close?.()
    }
  }, [load, runId])

  return { ...state, reload: load }
}

export function useRunChanges(runId: string | null) {
  return useRunArtifact<RunChanges>(runId, getRunChanges)
}

export function useRunSubagents(runId: string | null) {
  return useRunArtifact<RunSubagents>(runId, getRunSubagents)
}
