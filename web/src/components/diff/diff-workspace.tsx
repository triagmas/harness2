import * as React from "react"
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  Binary,
  FileDiff,
  Lock,
  Search,
  ShieldAlert,
} from "lucide-react"
import { cn } from "cn"

import { UnifiedDiff } from "@/components/diff/diff-view"
import { DiffDemoWorkspace } from "@/components/diff/diff-demo"
import {
  RunScreenHeader,
  StateCard,
  pluralRu,
  shortRunId,
} from "@/components/common/run-screen"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import type {
  Attribution,
  ChangeKind,
  ChangesCoverage,
  FileChange,
  UnattributedChange,
} from "@/lib/api"
import { useBackend } from "@/lib/backend"
import { useRunChanges, useRunList } from "@/lib/run-data"
import { navigateToRun, useRunId } from "@/lib/router"

const CHANGE_LABEL: Record<ChangeKind, { letter: string; label: string }> = {
  added: { letter: "A", label: "добавлен" },
  created: { letter: "A", label: "создан" },
  modified: { letter: "M", label: "изменён" },
  deleted: { letter: "D", label: "удалён" },
  renamed: { letter: "R", label: "переименован" },
}

const ATTRIBUTION_LABEL: Record<Attribution, string> = {
  exact: "точная привязка",
  uncertain: "привязка неточная",
  unattributed: "вне инструментов",
}

const OMITTED_LABEL: Record<string, string> = {
  sensitive: "Файл похож на секрет: содержимое и хэш не читались и не сохранялись.",
  binary: "Двоичный файл: текстового диффа нет, показаны только размеры.",
  too_large: "Файл больше лимита: содержимое не сравнивалось.",
  unreadable: "Файл не удалось прочитать: диффа нет.",
}

function coverageIncomplete(coverage: ChangesCoverage): boolean {
  return (
    coverage.write_edit !== "complete" ||
    coverage.bash === "untracked" ||
    coverage.scan !== "complete" ||
    coverage.external === "unknown" ||
    coverage.external === "unattributed_bash_or_external" ||
    coverage.external === "unattributed_external_excluded"
  )
}

function statusLetter(change: ChangeKind): string {
  return CHANGE_LABEL[change]?.letter ?? "?"
}

function statusLabel(change: ChangeKind): string {
  return CHANGE_LABEL[change]?.label ?? "изменение"
}

function fileKey(file: FileChange): string {
  return `f:${file.path}`
}

function unattributedKey(entry: UnattributedChange): string {
  return `u:${entry.path}`
}

function formatSize(size: number | null | undefined): string {
  if (size === null || size === undefined) {
    return "—"
  }
  if (size < 1024) {
    return `${size} Б`
  }
  return `${(size / 1024).toFixed(size < 10 * 1024 ? 1 : 0)} КБ`
}

function CoverageBadge({
  label,
  value,
}: {
  label: string
  value: string
}) {
  const warning =
    value === "partial" ||
    value === "untracked" ||
    value === "unavailable" ||
    value === "unknown" ||
    value.startsWith("unattributed_")
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[0.6875rem]",
        warning
          ? "border-warning/40 text-warning"
          : "border-border text-muted-foreground"
      )}
    >
      {label}: {value}
    </span>
  )
}

function DiffDetail({
  file,
  onBack,
}: {
  file: FileChange
  onBack?: () => void
}) {
  const meta = CHANGE_LABEL[file.change] ?? { letter: "?", label: "изменение" }
  return (
    <div className="min-h-0 flex-1 overflow-y-auto scrollbar-thin">
      <div className="flex min-h-11 flex-wrap items-center gap-2 border-b px-3 py-2">
        {onBack ? (
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={onBack}
            aria-label="К списку файлов"
            className="md:hidden"
          >
            <ArrowLeft className="size-3.5" aria-hidden="true" />
          </Button>
        ) : null}
        <FileDiff className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <h2 className="min-w-0 truncate font-mono text-[0.8125rem]" title={file.path}>
          {file.path}
        </h2>
        <Badge variant="outline" className="font-mono text-[0.6875rem]">
          {meta.letter} · {meta.label}
        </Badge>
        <Badge variant="outline" className="text-[0.6875rem]">
          {file.source}
        </Badge>
        <Badge
          variant="outline"
          className={cn(
            "text-[0.6875rem]",
            file.attribution === "exact"
              ? "border-success/40 text-success"
              : "border-warning/40 text-warning"
          )}
          data-testid="diff-attribution"
        >
          {ATTRIBUTION_LABEL[file.attribution]}
        </Badge>
        <span className="ml-auto shrink-0 font-mono text-[0.6875rem] tabular-nums">
          <span className="text-success">+{file.lines_added}</span>{" "}
          <span className="text-destructive">−{file.lines_removed}</span>
        </span>
      </div>

      <div className="space-y-3 p-3">
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1 rounded-md border bg-card p-3 text-[0.75rem] sm:grid-cols-4">
          <div>
            <dt className="text-muted-foreground">Было</dt>
            <dd className="font-mono tabular-nums">{formatSize(file.size_before)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Стало</dt>
            <dd className="font-mono tabular-nums">{formatSize(file.size_after)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Сверка с baseline</dt>
            <dd>
              {file.baseline_match === null || file.baseline_match === undefined
                ? "не сравнивалось"
                : file.baseline_match
                  ? "совпало"
                  : "не совпало"}
            </dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Источник</dt>
            <dd className="font-mono">{file.source}</dd>
          </div>
        </dl>

        {file.attribution === "uncertain" ? (
          <p className="rounded-md border border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
            Файл менялся вне отслеживаемого вызова: дифф показывает изменение инструмента, но
            часть разницы могла появиться до него.
          </p>
        ) : null}
        {file.omitted ? (
          <p className="rounded-md border border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
            {OMITTED_LABEL[file.omitted] ?? "Содержимое не сравнивалось."}
          </p>
        ) : null}
        {file.sensitive ? (
          <p className="flex items-start gap-2 rounded-md border border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
            <Lock className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
            Секретный файл: содержимое и хэш не попали в артефакт, поэтому здесь нет диффа.
          </p>
        ) : null}
        {file.binary ? (
          <p className="flex items-start gap-2 rounded-md border bg-card px-3 py-2 text-[0.75rem] text-muted-foreground">
            <Binary className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
            Двоичный файл: статус и размер настоящие, построчного диффа нет.
          </p>
        ) : null}
        {file.notes?.map((note) => (
          <p
            key={note}
            className="rounded-md border bg-card px-3 py-2 font-mono text-[0.6875rem] text-muted-foreground"
          >
            {note}
          </p>
        ))}

        {file.diff ? (
          <UnifiedDiff diff={file.diff} truncated={file.diff_truncated} />
        ) : (
          <p
            className="rounded-md border bg-card p-3 text-[0.75rem] text-muted-foreground"
            data-testid="diff-absent"
          >
            {file.omitted || file.binary || file.sensitive
              ? "Для этого файла сервер честно не сохранил построчный дифф (см. причину выше)."
              : "Инструмент записал изменение, но текстовых строк для диффа нет."}
          </p>
        )}
      </div>
    </div>
  )
}

function UnattributedDetail({
  entry,
  onBack,
}: {
  entry: UnattributedChange
  onBack?: () => void
}) {
  const meta = CHANGE_LABEL[entry.change] ?? { letter: "?", label: "изменение" }
  const bash = entry.reason === "bash_untracked"
  return (
    <div className="min-h-0 flex-1 overflow-y-auto scrollbar-thin">
      <div className="flex min-h-11 flex-wrap items-center gap-2 border-b px-3 py-2">
        {onBack ? (
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={onBack}
            aria-label="К списку файлов"
            className="md:hidden"
          >
            <ArrowLeft className="size-3.5" aria-hidden="true" />
          </Button>
        ) : null}
        <AlertTriangle className="size-4 shrink-0 text-warning" aria-hidden="true" />
        <h2 className="min-w-0 truncate font-mono text-[0.8125rem]" title={entry.path}>
          {entry.path}
        </h2>
        <Badge variant="outline" className="font-mono text-[0.6875rem]">
          {meta.letter} · {meta.label}
        </Badge>
        <Badge
          variant="outline"
          className="border-warning/40 text-[0.6875rem] text-warning"
        >
          {bash ? "bash: без привязки к файлу" : "вне прогона"}
        </Badge>
      </div>
      <div className="space-y-3 p-3">
        <p className="rounded-md border border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] leading-[1.5] text-warning">
          {bash
            ? "Файл изменился, но bash не отслеживается по файлам: команда могла создать, удалить или переписать его. Точного диффа и автора у этого изменения нет."
            : "Файл отличается от снимка на старте прогона, и ни один write/edit этого не объясняет. Изменение исключено из атрибутированного диффа, чтобы не приписать его прогону."}
        </p>
        {entry.old_path ? (
          <p className="flex items-center gap-1.5 rounded-md border bg-card px-3 py-2 font-mono text-[0.75rem]">
            <span className="text-muted-foreground">{entry.old_path}</span>
            <ArrowRight className="size-3.5" aria-hidden="true" />
            <span>{entry.path}</span>
          </p>
        ) : null}
        <dl className="grid grid-cols-2 gap-x-4 gap-y-1 rounded-md border bg-card p-3 text-[0.75rem] sm:grid-cols-4">
          <div>
            <dt className="text-muted-foreground">Было</dt>
            <dd className="font-mono tabular-nums">{formatSize(entry.size_before)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Стало</dt>
            <dd className="font-mono tabular-nums">{formatSize(entry.size_after)}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Двоичный</dt>
            <dd>{entry.binary ? "да" : "нет"}</dd>
          </div>
          <div>
            <dt className="text-muted-foreground">Секрет</dt>
            <dd>{entry.sensitive ? "скрыт" : "нет"}</dd>
          </div>
        </dl>
        <p className="text-[0.75rem] text-muted-foreground">
          Дифф здесь не показывается: источник изменения неизвестен. Полного текста в
          артефакте нет, и экран не придумывает его задним числом.
        </p>
      </div>
    </div>
  )
}

/** The real Diff Review: files and diffs come only from `changes.json` of the selected run. */
export function DiffWorkspace() {
  const { live } = useBackend()
  if (!live) {
    return <DiffDemoWorkspace />
  }
  return <RealDiffWorkspace />
}

function RealDiffWorkspace() {
  const hashRunId = useRunId()
  const { runs, error: runsError, loading: runsLoading, reload: reloadRuns } =
    useRunList(true)
  const runId = hashRunId ?? runs[0]?.run_id ?? null
  const { data, error, loading, reload } = useRunChanges(runId)
  const [query, setQuery] = React.useState("")
  const [selected, setSelected] = React.useState<string | null>(null)

  const files = data?.files ?? []
  const unattributed = data?.unattributed ?? []
  const filteredFiles = files.filter((file) =>
    file.path.toLowerCase().includes(query.trim().toLowerCase())
  )
  const filteredUnattributed = unattributed.filter((entry) =>
    entry.path.toLowerCase().includes(query.trim().toLowerCase())
  )
  const defaultKey = files[0]
    ? fileKey(files[0])
    : unattributed[0]
      ? unattributedKey(unattributed[0])
      : null
  const activeKey = selected ?? defaultKey
  const activeFile = files.find((file) => fileKey(file) === activeKey) ?? null
  const activeUnattributed =
    unattributed.find((entry) => unattributedKey(entry) === activeKey) ?? null
  const total = data?.summary.files ?? files.length + unattributed.length
  const truncated = data?.truncated ?? false

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="diff-workspace">
      <RunScreenHeader
        title="Diff Review"
        runs={runs}
        runId={runId}
        onRunChange={(next) => {
          setSelected(null)
          navigateToRun("diff", next)
        }}
        onReload={() => {
          reloadRuns()
          reload()
        }}
        refreshing={loading || runsLoading}
      >
        {data && data.state !== "unavailable" ? (
          <span className="hidden text-[0.75rem] text-muted-foreground lg:inline">
            {total} {pluralRu(total, "файл", "файла", "файлов")} · ревизия{" "}
            {data.revision ?? "—"}
          </span>
        ) : null}
      </RunScreenHeader>

      {!runId ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            title="Прогонов пока нет"
            testId="diff-state-no-runs"
            action={
              <Button size="sm" onClick={() => (window.location.hash = "#/chat")}>
                <ArrowLeft className="size-3.5" aria-hidden="true" />
                К чату
              </Button>
            }
          >
            <p>
              Diff Review показывает изменения реального прогона. Запустите запрос в чате, и
              экран возьмёт его <code className="font-mono">changes.json</code>.
            </p>
          </StateCard>
        </div>
      ) : error && !data ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            tone="danger"
            title="Не удалось загрузить изменения"
            testId="diff-state-error"
            action={
              <Button size="sm" variant="outline" onClick={reload}>
                Повторить
              </Button>
            }
          >
            <p className="font-mono">{error}</p>
          </StateCard>
        </div>
      ) : data?.state === "unavailable" ? (
        <div className="flex flex-1 items-center justify-center p-6">
          <StateCard
            tone="warning"
            title="Артефакт изменений недоступен"
            testId="diff-state-unavailable"
            action={
              <Button size="sm" variant="outline" onClick={reload}>
                Проверить снова
              </Button>
            }
          >
            <p>{data.reason ?? "Прогон не писал changes.json."}</p>
            <p>
              Это не «нет изменений»: старые прогоны до D4 не собирали список файлов, и
              показывать здесь пустой успех было бы неправдой.
            </p>
          </StateCard>
        </div>
      ) : !data && loading ? (
        <div
          className="flex flex-1 items-center justify-center p-6 text-[0.8125rem] text-muted-foreground"
          data-testid="diff-state-loading"
        >
          Загружаю изменения прогона…
        </div>
      ) : data ? (
        <div className="flex min-h-0 flex-1">
          <aside
            className="hidden w-[var(--panel-left-w)] shrink-0 flex-col border-r bg-panel md:flex"
            aria-label="Изменённые файлы"
            data-testid="diff-file-tree"
          >
            <div className="shrink-0 border-b px-2.5 py-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[0.75rem] font-medium text-muted-foreground">
                  {data.state === "running" ? "выполняется" : "изменения прогона"}
                </span>
                <span className="font-mono text-[0.6875rem] text-muted-foreground">
                  {shortRunId(data.run_id)}
                </span>
              </div>
              <div className="mt-1.5 flex flex-wrap gap-1 font-mono text-[0.6875rem] tabular-nums">
                {(["added", "modified", "deleted", "renamed"] as const).map((kind) => {
                  const count = data.summary[kind] ?? 0
                  if (count === 0) {
                    return null
                  }
                  return (
                    <span key={kind} className="rounded border px-1 py-0.5">
                      {CHANGE_LABEL[kind].letter} {count}
                    </span>
                  )
                })}
                <span className="rounded border px-1 py-0.5">
                  +{data.summary.lines_added ?? 0} −{data.summary.lines_removed ?? 0}
                </span>
              </div>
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

            <div className="min-h-0 flex-1 scrollbar-thin overflow-y-auto px-1.5 pb-2">
              {files.length === 0 && unattributed.length === 0 ? (
                <p className="px-2 py-3 text-[0.75rem] leading-[1.5] text-muted-foreground">
                  {data.state === "running"
                    ? "Прогон ещё идёт: пока ни один write/edit не изменил файл."
                    : coverageIncomplete(data.coverage)
                      ? "Отслеживаемых изменений нет, но покрытие неполное (bash или обход дерева). Поэтому «изменений нет» здесь не утверждается."
                      : "write/edit не меняли файлов, и финальная сверка не нашла расхождений."}
                </p>
              ) : null}

              {filteredFiles.map((file) => {
                const active = fileKey(file) === activeKey
                const slash = file.path.lastIndexOf("/")
                const dir = slash >= 0 ? file.path.slice(0, slash + 1) : ""
                const name = slash >= 0 ? file.path.slice(slash + 1) : file.path
                return (
                  <button
                    key={fileKey(file)}
                    type="button"
                    onClick={() => setSelected(fileKey(file))}
                    aria-current={active ? "true" : undefined}
                    data-testid={`diff-file-${file.path}`}
                    className={cn(
                      "flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors",
                      active ? "bg-accent" : "hover:bg-muted"
                    )}
                  >
                    <span
                      className={cn(
                        "mt-0.5 w-3 shrink-0 text-center font-mono text-[0.75rem] font-semibold",
                        file.change === "added"
                          ? "text-success"
                          : file.change === "deleted"
                            ? "text-destructive"
                            : "text-warning"
                      )}
                      title={statusLabel(file.change)}
                    >
                      {statusLetter(file.change)}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block truncate font-mono text-[0.75rem] leading-[1.35]">
                        {name}
                      </span>
                      <span className="block truncate font-mono text-[0.6875rem] leading-[1.35] text-muted-foreground">
                        {dir || "./"} · {file.source}
                      </span>
                    </span>
                    <span className="mt-0.5 shrink-0 font-mono text-[0.6875rem] leading-[1.35] tabular-nums">
                      <span className="text-success">+{file.lines_added}</span>{" "}
                      <span className="text-destructive">−{file.lines_removed}</span>
                    </span>
                  </button>
                )
              })}

              {filteredUnattributed.length > 0 ? (
                <div className="mt-2 border-t pt-2">
                  <p className="px-2 pb-1 text-[0.6875rem] font-medium tracking-wide text-warning uppercase">
                    Вне инструментов
                  </p>
                  {filteredUnattributed.map((entry) => {
                    const active = unattributedKey(entry) === activeKey
                    return (
                      <button
                        key={unattributedKey(entry)}
                        type="button"
                        onClick={() => setSelected(unattributedKey(entry))}
                        aria-current={active ? "true" : undefined}
                        data-testid={`diff-unattributed-${entry.path}`}
                        className={cn(
                          "flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left transition-colors",
                          active ? "bg-accent" : "hover:bg-muted"
                        )}
                      >
                        <span className="mt-0.5 w-3 shrink-0 text-center font-mono text-[0.75rem] font-semibold text-warning">
                          {statusLetter(entry.change)}
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="block truncate font-mono text-[0.75rem] leading-[1.35]">
                            {entry.path}
                          </span>
                          <span className="block truncate text-[0.6875rem] leading-[1.35] text-warning">
                            {entry.reason === "bash_untracked"
                              ? "bash: причина не отслежена"
                              : "вне прогона"}
                          </span>
                        </span>
                      </button>
                    )
                  })}
                </div>
              ) : null}
            </div>

            <div
              className="shrink-0 space-y-1 border-t p-2 text-[0.6875rem]"
              data-testid="diff-coverage"
            >
              <div className="flex flex-wrap gap-1">
                <CoverageBadge label="write/edit" value={data.coverage.write_edit} />
                <CoverageBadge label="bash" value={data.coverage.bash} />
                <CoverageBadge label="сверка" value={data.coverage.scan} />
                <CoverageBadge label="вне прогона" value={data.coverage.external} />
              </div>
              {data.baseline ? (
                <p className="text-muted-foreground">
                  baseline: {data.baseline.files}{" "}
                  {pluralRu(data.baseline.files, "файл", "файла", "файлов")}
                  {data.baseline.complete ? "" : " · неполный"}
                </p>
              ) : null}
            </div>
          </aside>

          <main className="flex min-w-0 flex-1 flex-col" data-testid="diff-content">
            {truncated ? (
              <p className="flex items-start gap-2 border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
                <ShieldAlert className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
                Список или дифф обрезан лимитом API. Полный артефакт лежит в{" "}
                <code className="font-mono">runs/{data.run_id}/changes.json</code>.
              </p>
            ) : null}
            {data.state === "running" ? (
              <p className="border-b bg-muted/40 px-3 py-2 text-[0.75rem] text-muted-foreground">
                Прогон выполняется: список и дифф обновляются по мере шагов.
              </p>
            ) : null}
            {data.state === "interrupted" ? (
              <p className="border-b border-warning/40 bg-warning/5 px-3 py-2 text-[0.75rem] text-warning">
                Прогон не завершил финальную сверку. Это последний сохранённый снимок, а не
                приговор «изменений нет».
              </p>
            ) : null}
            {data.errors.map((message) => (
              <p
                key={message}
                className="border-b border-destructive/40 bg-destructive/5 px-3 py-2 font-mono text-[0.6875rem] text-destructive"
              >
                {message}
              </p>
            ))}
            {activeFile ? (
              <DiffDetail
                file={activeFile}
                onBack={() => setSelected(null)}
              />
            ) : activeUnattributed ? (
              <UnattributedDetail
                entry={activeUnattributed}
                onBack={() => setSelected(null)}
              />
            ) : (
              <div className="flex flex-1 items-center justify-center p-6">
                <StateCard
                  title={
                    data.state === "running"
                      ? "Пока пусто"
                      : coverageIncomplete(data.coverage)
                        ? "Отслеживаемых изменений нет"
                        : "Изменений нет"
                  }
                  testId="diff-state-empty"
                >
                  <p>
                    {data.state === "running"
                      ? "Ни один write/edit ещё не изменил файл; экран обновится сам."
                      : coverageIncomplete(data.coverage)
                        ? "write/edit не меняли файлов, но bash и/или обход дерева покрыты не полностью: отсутствие записей не равно отсутствию изменений."
                        : "write/edit не меняли файлов, и финальная сверка не нашла расхождений."}
                  </p>
                </StateCard>
              </div>
            )}
          </main>
        </div>
      ) : null}

      {runsError ? (
        <p className="border-t px-3 py-1.5 text-[0.6875rem] text-muted-foreground">
          Список прогонов не обновился: {runsError}
        </p>
      ) : null}
    </div>
  )
}
