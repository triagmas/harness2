import * as React from "react"
import { Plus, Search } from "lucide-react"
import { cn } from "cn"

import { DemoAction } from "@/components/common/demo-action"
import { StatusDot } from "@/components/common/status-dot"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import type { Session } from "@/mocks/chat"
import { runStatusTone } from "@/lib/chat-model"
import { toast } from "sonner"

const GROUPS = ["Сегодня", "Вчера", "Ранее"] as const

export function SessionList({
  sessions,
  selectedId,
  onSelect,
  onCreate,
  live = false,
  project,
}: {
  sessions: Session[]
  selectedId: string
  onSelect: (id: string) => void
  /** Live mode creates a real dialogue; demo keeps its explicit placeholder. */
  onCreate?: () => void
  live?: boolean
  project?: string
}) {
  const [query, setQuery] = React.useState("")
  const normalized = query.trim().toLowerCase()

  const filtered = sessions.filter((session) => {
    if (!normalized) {
      return true
    }
    return (
      session.title.toLowerCase().includes(normalized) ||
      session.preview.toLowerCase().includes(normalized) ||
      session.project.toLowerCase().includes(normalized)
    )
  })

  return (
    <aside
      className="absolute inset-y-0 left-0 z-30 flex w-[var(--panel-left-w)] shrink-0 flex-col border-r bg-panel md:static md:z-auto"
      aria-label="Сессии"
      data-testid="session-list"
    >
      <div className="flex h-11 shrink-0 items-center justify-between border-b px-2.5">
        <span className="text-[0.8125rem] font-semibold">
          Диалоги{" "}
          <span className="font-normal text-muted-foreground tabular-nums">
            {sessions.length}
          </span>
        </span>
        {live ? (
          <Button
            size="icon-sm"
            variant="ghost"
            onClick={() => {
              if (onCreate) {
                onCreate()
              } else {
                toast.info("Новый диалог", {
                  description:
                    "Отправьте сообщение в композере — диалог создастся автоматически.",
                  duration: 3200,
                })
              }
            }}
            aria-label="Новый диалог"
            title="Новый диалог"
            data-testid="new-session"
            className="size-7"
          >
            <Plus className="size-3.5" aria-hidden="true" />
          </Button>
        ) : (
          <DemoAction
            size="icon-sm"
            variant="ghost"
            demo="Создание новой сессии"
            aria-label="Новая сессия (демо)"
            title="Новая сессия — демо"
            className="size-7"
          >
            <Plus className="size-3.5" aria-hidden="true" />
          </DemoAction>
        )}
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
            placeholder="Поиск сессий"
            aria-label="Поиск сессий"
            data-testid="session-search"
            className="h-7 rounded-md pl-7 text-[0.8125rem]"
          />
        </div>
      </div>

      <div className="scrollbar-thin min-h-0 flex-1 overflow-y-auto px-1.5 pb-2">
        {GROUPS.map((group) => {
          const groupSessions = filtered.filter(
            (session) => session.group === group
          )
          if (groupSessions.length === 0) {
            return null
          }
          return (
            <div key={group}>
              <p className="px-1.5 pt-2 pb-1 text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
                {group}
              </p>
              <div className="space-y-0.5">
                {groupSessions.map((session) => {
                  const active = session.id === selectedId
                  return (
                    <button
                      key={session.id}
                      type="button"
                      onClick={() => onSelect(session.id)}
                      aria-current={active ? "true" : undefined}
                      title={`${session.title} — ${session.preview}`}
                      data-testid={`session-${session.id}`}
                      className={cn(
                        "flex h-9 w-full items-center gap-2 rounded-md px-2 text-left transition-colors",
                        active
                          ? "bg-accent text-accent-foreground"
                          : "text-foreground hover:bg-muted"
                      )}
                    >
                      {session.runStatus ? (
                        <StatusDot
                          tone={runStatusTone(session.runStatus)}
                          pulse={session.runStatus === "running"}
                        />
                      ) : (
                        <span
                          aria-hidden="true"
                          className={cn(
                            "size-1.5 shrink-0 rounded-full",
                            active
                              ? "bg-primary"
                              : session.unread
                                ? "bg-primary/70"
                                : "bg-transparent"
                          )}
                        />
                      )}
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[0.8125rem] leading-[1.35]">
                          {session.title}
                          {session.legacy ? (
                            <span className="ml-1 text-[0.6875rem] font-normal text-muted-foreground">
                              · один запуск
                            </span>
                          ) : null}
                        </span>
                        <span className="block truncate text-[0.75rem] leading-[1.35] text-muted-foreground">
                          {session.preview}
                        </span>
                      </span>
                      <span className="shrink-0 text-[0.75rem] text-muted-foreground tabular-nums">
                        {session.updated}
                      </span>
                    </button>
                  )
                })}
              </div>
            </div>
          )
        })}

        {filtered.length === 0 ? (
          <p className="px-2 py-6 text-center text-[0.8125rem] text-muted-foreground">
            {live
              ? "Ничего не найдено. Это локальный фильтр по сохранённым диалогам."
              : "Ничего не найдено. Это локальный фильтр по mock-данным."}
          </p>
        ) : null}
      </div>

      <div className="shrink-0 border-t px-2.5 py-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
        {live ? (
          <>
            API v1 · {project ?? "локальный проект"}
            <br />
            Диалоги из runs/sessions/.
          </>
        ) : (
          <>
            mock fixtures · web/src/mocks/chat.ts
            <br />
            Демонстрационный режим: backend не вызывается.
          </>
        )}
      </div>
    </aside>
  )
}
