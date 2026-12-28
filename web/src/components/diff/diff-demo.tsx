import * as React from "react"
import {
  ArrowLeft,
  Check,
  ChevronLeft,
  ChevronRight,
  Info,
  PanelRight,
  Search,
  ShieldCheck,
  X,
} from "lucide-react"
import { cn } from "cn"

import { DiffView } from "@/components/diff/diff-view"
import { DemoAction, DemoNote } from "@/components/common/demo-action"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { changedFiles, diffSummary } from "@/mocks/diffs"
import { navigate } from "@/lib/router"

/** The static design fixture. Rendered only when the backend is not live, never beside real data. */
export function DiffDemoWorkspace() {
  const [selectedId, setSelectedId] = React.useState(changedFiles[0].id)
  const [query, setQuery] = React.useState("")
  const [rightOpen, setRightOpen] = React.useState(
    () => window.matchMedia("(min-width: 1440px)").matches
  )
  const scrollRef = React.useRef<HTMLDivElement>(null)

  const file = changedFiles.find((item) => item.id === selectedId)!
  const index = changedFiles.findIndex((item) => item.id === selectedId)
  const filtered = changedFiles.filter((item) =>
    item.path.toLowerCase().includes(query.trim().toLowerCase())
  )

  React.useEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = 0
    }
  }, [selectedId])

  const step = (offset: number) => {
    const next = (index + offset + changedFiles.length) % changedFiles.length
    setSelectedId(changedFiles[next].id)
  }

  return (
    <div className="relative flex h-full min-h-0" data-testid="diff-workspace">
      <aside
        className="hidden w-[var(--panel-left-w)] shrink-0 flex-col border-r bg-panel md:flex"
        aria-label="Изменённые файлы"
        data-testid="diff-file-tree"
      >
        <div className="flex h-11 shrink-0 items-center justify-between border-b px-2.5">
          <button
            type="button"
            onClick={() => navigate("chat")}
            className="inline-flex items-center gap-1 text-[0.8125rem] font-medium text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="size-3.5" aria-hidden="true" />
            Чат
          </button>
          <span className="text-[0.75rem] text-muted-foreground tabular-nums">
            {changedFiles.length} файла
          </span>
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
              placeholder="Фильтр файлов"
              aria-label="Фильтр изменённых файлов"
              className="h-7 rounded-md pl-7 text-[0.8125rem]"
            />
          </div>
        </div>

        <div className="min-h-0 flex-1 scrollbar-thin space-y-0.5 overflow-y-auto px-1.5 pb-2">
          {filtered.map((item) => {
            const active = item.id === file.id
            const slash = item.path.lastIndexOf("/")
            const dir = slash >= 0 ? item.path.slice(0, slash + 1) : ""
            const name = slash >= 0 ? item.path.slice(slash + 1) : item.path
            return (
              <button
                key={item.id}
                type="button"
                onClick={() => setSelectedId(item.id)}
                aria-current={active ? "true" : undefined}
                data-testid={`diff-file-${item.id}`}
                className={cn(
                  "flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors",
                  active ? "bg-accent" : "hover:bg-muted"
                )}
              >
                <span
                  className="mt-0.5 w-3 shrink-0 text-center font-mono text-[0.75rem] font-semibold text-warning"
                  title="Изменён"
                >
                  {item.status}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-mono text-[0.75rem] leading-[1.35]">
                    {name}
                  </span>
                  <span className="block truncate font-mono text-[0.6875rem] leading-[1.35] text-muted-foreground">
                    {dir || "./"}
                  </span>
                </span>
                <span className="mt-0.5 shrink-0 font-mono text-[0.6875rem] leading-[1.35] tabular-nums">
                  <span className="text-success">+{item.added}</span>{" "}
                  <span className="text-destructive">−{item.deleted}</span>
                </span>
              </button>
            )
          })}
          {filtered.length === 0 ? (
            <p className="px-2 py-5 text-center text-[0.75rem] text-muted-foreground">
              Нет файлов по фильтру.
            </p>
          ) : null}
        </div>

        <div className="shrink-0 border-t px-2.5 py-2 font-mono text-[0.6875rem] leading-[1.35] text-muted-foreground">
          <p className="truncate">{diffSummary.branch}</p>
          <p className="truncate">{diffSummary.run}</p>
        </div>
      </aside>

      <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
        <header className="flex h-11 shrink-0 items-center gap-2 border-b px-3">
          <div className="min-w-0 flex-1">
            <p className="truncate font-mono text-[0.75rem] leading-[1.35]">
              {file.path}
            </p>
            <p className="flex items-center gap-1.5 text-[0.75rem] leading-[1.35] text-muted-foreground">
              <span className="text-warning">изменён</span>
              <span aria-hidden="true">·</span>
              <span className="font-mono tabular-nums">
                <span className="text-success">+{file.added}</span>{" "}
                <span className="text-destructive">−{file.deleted}</span>
              </span>
              <span aria-hidden="true">·</span>
              <span>{file.language}</span>
            </p>
          </div>
          <DemoAction
            size="sm"
            variant="outline"
            demo={`Принятие файла ${file.path}`}
            className="hidden sm:inline-flex"
          >
            Принять
          </DemoAction>
          <DemoAction
            size="sm"
            variant="ghost"
            demo={`Отклонение файла ${file.path}`}
          >
            Отклонить
          </DemoAction>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => setRightOpen((value) => !value)}
            aria-label={
              rightOpen ? "Скрыть панель ревью" : "Показать панель ревью"
            }
            aria-pressed={rightOpen}
            title={rightOpen ? "Скрыть ревью" : "Показать ревью"}
            data-testid="toggle-diff-panel"
          >
            <PanelRight className="size-4" aria-hidden="true" />
          </Button>
        </header>

        <div
          ref={scrollRef}
          className="min-h-0 flex-1 scrollbar-thin overflow-y-auto p-3"
        >
          <div className="mx-auto w-full max-w-[980px]">
            <div className="mb-3 flex items-start gap-2 rounded-md border border-primary/25 bg-primary/[0.05] px-3 py-2 text-[0.75rem] leading-[1.55] text-muted-foreground">
              <Info
                className="mt-0.5 size-3.5 shrink-0 text-primary"
                aria-hidden="true"
              />
              <p>
                Diff Review на фиксированном fixture. Реальный git-diff и
                применение правок появятся вместе с транспортом; кнопки ревью
                ничего не меняют.
              </p>
            </div>
            <DiffView file={file} />
          </div>
        </div>

        <footer className="flex h-10 shrink-0 items-center justify-between border-t px-3 text-[0.75rem] text-muted-foreground">
          <span className="tabular-nums">
            Файл {index + 1} из {changedFiles.length}
          </span>
          <div className="flex items-center gap-1">
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={() => step(-1)}
              aria-label="Предыдущий файл"
              title="Предыдущий файл"
            >
              <ChevronLeft className="size-4" aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={() => step(1)}
              aria-label="Следующий файл"
              title="Следующий файл"
            >
              <ChevronRight className="size-4" aria-hidden="true" />
            </Button>
          </div>
        </footer>
      </section>

      {rightOpen ? (
        <aside
          className="absolute inset-y-0 right-0 z-30 flex w-[var(--panel-right-w)] shrink-0 flex-col border-l bg-panel min-[1440px]:static min-[1440px]:z-auto"
          aria-label="Сводка ревью"
          data-testid="diff-summary"
        >
          <div className="flex h-11 shrink-0 items-center gap-2 border-b px-3">
            <ShieldCheck
              className="size-4 text-muted-foreground"
              aria-hidden="true"
            />
            <h2 className="text-[0.8125rem] font-semibold">Ревью</h2>
            <Badge variant="outline" className="ml-auto text-[0.75rem]">
              mock
            </Badge>
            <Button
              variant="ghost"
              size="icon-sm"
              onClick={() => setRightOpen(false)}
              aria-label="Скрыть панель ревью"
              title="Скрыть"
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          </div>

          <div className="min-h-0 flex-1 scrollbar-thin space-y-2.5 overflow-y-auto p-2.5">
            <section className="rounded-md border bg-card p-3">
              <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
                Проверки
              </h3>
              <ul className="mt-2 space-y-1.5">
                {diffSummary.checks.map((check) => (
                  <li
                    key={check.label}
                    className="flex items-center gap-2 text-[0.75rem]"
                  >
                    <Check
                      className="size-3.5 shrink-0 text-success"
                      aria-hidden="true"
                    />
                    <span className="min-w-0 flex-1 truncate">
                      {check.label}
                    </span>
                    <span className="shrink-0 font-mono text-[0.6875rem] text-muted-foreground">
                      {check.detail}
                    </span>
                  </li>
                ))}
              </ul>
              <p className="mt-2 border-t pt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
                Результаты фиксированные. Реальный прогон появится, когда будет
                backend-интеграция.
              </p>
            </section>

            <section className="rounded-md border bg-card p-3">
              <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
                Изменения
              </h3>
              <dl className="mt-2 grid grid-cols-2 gap-2 text-[0.75rem]">
                <div>
                  <dt className="text-[0.75rem] text-muted-foreground">Файлов</dt>
                  <dd className="font-medium tabular-nums">
                    {diffSummary.files}
                  </dd>
                </div>
                <div>
                  <dt className="text-[0.75rem] text-muted-foreground">Строк</dt>
                  <dd className="font-mono tabular-nums">
                    <span className="text-success">+{diffSummary.added}</span>{" "}
                    <span className="text-destructive">
                      −{diffSummary.deleted}
                    </span>
                  </dd>
                </div>
              </dl>
              <p className="mt-2 border-t pt-2 text-[0.75rem] leading-[1.35] text-muted-foreground">
                {diffSummary.note}
              </p>
            </section>

            <section className="rounded-md border bg-card p-3">
              <h3 className="text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
                Решение
              </h3>
              <div className="mt-2 flex flex-col gap-1.5">
                <DemoAction size="sm" demo="Принятие всех изменений diff">
                  Принять все
                </DemoAction>
                <DemoAction
                  size="sm"
                  variant="outline"
                  demo="Отклонение всех изменений diff"
                >
                  Отклонить все
                </DemoAction>
              </div>
              <DemoNote className="mt-2">
                Демо: изменения в рабочем дереве не применяются и не
                откатываются.
              </DemoNote>
            </section>
          </div>
        </aside>
      ) : null}
    </div>
  )
}
