import * as React from "react"
import {
  AlertTriangle,
  ArrowLeft,
  CheckCircle2,
  FilePlus2,
  FileX2,
  History,
  Link2,
  RefreshCw,
  ShieldCheck,
  Undo2,
} from "lucide-react"
import { toast } from "sonner"
import { cn } from "cn"

import { StateCard } from "@/components/common/run-screen"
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
import {
  ApiError,
  getUndoSnapshot,
  listUndo,
  restoreUndo,
  type UndoList,
  type UndoRestored,
  type UndoSnapshotDetail,
} from "@/lib/api"
import { useBackend } from "@/lib/backend"
import {
  navigate,
  navigateToRun,
  navigateToUndo,
  useRunId,
} from "@/lib/router"

const BLOCKED_LABEL: Record<string, string> = {
  run_active: "Идёт запуск: откат недоступен, пока он не завершится.",
  permission_pending: "Ждёт решение по разрешению: откат недоступен.",
  undo_in_progress: "Другой откат уже выполняется.",
}

const MECHANISM_LABEL: Record<string, string> = {
  git: "git-снимок",
  copies: "копия дерева",
}

function formatWhen(iso: string | null | undefined): string {
  if (!iso) {
    return "—"
  }
  // The undo index stores `2026-11-08T05-31-05`, which is not a Date string: the time is
  // separated by hyphens. Format it explicitly instead of showing the raw machine value.
  const compact = /^(\d{4})-(\d{2})-(\d{2})T(\d{2})-(\d{2})-(\d{2})$/.exec(iso)
  if (compact) {
    const [, year, month, day, hour, minute] = compact
    return `${day}.${month}.${year}, ${hour}:${minute}`
  }
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) {
    return iso
  }
  return date.toLocaleString("ru-RU", {
    day: "2-digit",
    month: "2-digit",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  })
}

function errorText(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason)
}

export function UndoWorkspace() {
  const { live } = useBackend()
  const selectedId = useRunId()
  const [list, setList] = React.useState<UndoList | null>(null)
  const [listError, setListError] = React.useState<string | null>(null)
  const [listLoading, setListLoading] = React.useState(live)
  const [detail, setDetail] = React.useState<UndoSnapshotDetail | null>(null)
  const [detailError, setDetailError] = React.useState<string | null>(null)
  const [detailLoading, setDetailLoading] = React.useState(false)
  const [refreshToken, setRefreshToken] = React.useState(0)
  const [confirmOpen, setConfirmOpen] = React.useState(false)
  const [confirmed, setConfirmed] = React.useState(false)
  const [restoring, setRestoring] = React.useState(false)
  const [restoreError, setRestoreError] = React.useState<string | null>(null)
  const [stalePreview, setStalePreview] = React.useState(false)
  const [outcome, setOutcome] = React.useState<UndoRestored | null>(null)
  const detailTicket = React.useRef(0)
  const mounted = React.useRef(true)

  React.useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  const refresh = React.useCallback(() => {
    setRefreshToken((value) => value + 1)
  }, [])

  React.useEffect(() => {
    if (!live) {
      return
    }
    let cancelled = false
    // Defer the first fetch: the effect schedules work instead of setting state in its body.
    const timer = window.setTimeout(() => {
      setListLoading(true)
      void listUndo()
        .then((next) => {
          if (cancelled) {
            return
          }
          setList(next)
          setListError(null)
        })
        .catch((reason: unknown) => {
          if (cancelled) {
            return
          }
          setListError(errorText(reason))
        })
        .finally(() => {
          if (!cancelled) {
            setListLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, refreshToken])

  const snapshots = list?.snapshots ?? []
  const activeId = selectedId ?? snapshots[0]?.snapshot_id ?? null

  React.useEffect(() => {
    if (!live || !activeId) {
      return
    }
    const ticket = ++detailTicket.current
    let cancelled = false
    const timer = window.setTimeout(() => {
      setDetailLoading(true)
      setDetailError(null)
      void getUndoSnapshot(activeId)
        .then((next) => {
          if (cancelled || !mounted.current || ticket !== detailTicket.current) {
            return
          }
          // A refreshed preview is a new confirmation basis: the old checkbox must not carry over.
          setConfirmed(false)
          setStalePreview(false)
          setDetail(next)
        })
        .catch((reason: unknown) => {
          if (cancelled || !mounted.current || ticket !== detailTicket.current) {
            return
          }
          setDetail(null)
          setDetailError(errorText(reason))
        })
        .finally(() => {
          if (!cancelled && mounted.current && ticket === detailTicket.current) {
            setDetailLoading(false)
          }
        })
    }, 0)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [live, activeId, list?.index_revision, refreshToken])

  const openConfirm = () => {
    setConfirmed(false)
    setRestoreError(null)
    setStalePreview(false)
    setConfirmOpen(true)
  }

  const runRestore = async () => {
    if (!detail || !detail.can_restore || !detail.preview || restoring) {
      return
    }
    setRestoring(true)
    setRestoreError(null)
    try {
      const result = await restoreUndo(detail.snapshot.snapshot_id, {
        confirm: true,
        expected_snapshot_id: detail.snapshot.snapshot_id,
        expected_storage_id: detail.snapshot.storage_id,
        expected_index_revision: detail.index_revision,
        expected_preview_token: detail.preview.preview_token,
        expected_run_id: detail.snapshot.run_id,
      })
      setOutcome(result)
      setConfirmOpen(false)
      setDetail(null)
      navigate("undo")
      refresh()
      toast.success("Откат выполнен", {
        description: `Восстановлено файлов: ${result.restored}, удалено: ${result.removed}.`,
        duration: 5000,
      })
    } catch (reason: unknown) {
      const stale =
        reason instanceof ApiError && reason.code === "preview_stale"
      setStalePreview(stale)
      setRestoreError(
        stale
          ? "Рабочее дерево изменилось после предпросмотра. Откат не выполнен; просмотр устарел — обновите его и подтвердите снова."
          : errorText(reason)
      )
      // A stale or changed preview must fail closed. A changed list reloads itself; a stale
      // working tree is refreshed only when the human asks, and never re-POSTed automatically.
      setConfirmed(false)
      if (!stale) {
        refresh()
      }
    } finally {
      setRestoring(false)
    }
  }

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="undo-workspace">
      <div className="flex h-11 shrink-0 items-center gap-2 border-b px-2.5">
        <button
          type="button"
          onClick={() => navigate("chat")}
          className="inline-flex items-center gap-1 text-[0.8125rem] font-medium text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="size-3.5" aria-hidden="true" />
          Чат
        </button>
        <h1 className="ml-1 text-[0.8125rem] font-semibold">Откат изменений</h1>
        <Badge variant="outline" className="ml-1 font-mono text-[0.6875rem]">
          {list?.index_revision ? `rev ${list.index_revision.slice(0, 8)}` : "rev —"}
        </Badge>
        <div className="ml-auto flex items-center gap-1.5">
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={refresh}
            aria-label="Обновить список снимков"
            title="Обновить"
            data-testid="undo-reload"
          >
            <RefreshCw
              className={cn("size-3.5", listLoading && "animate-spin")}
              aria-hidden="true"
            />
          </Button>
        </div>
      </div>

      {!live ? (
        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          <StateCard
            tone="warning"
            title="Откат доступен только через локальный API"
            testId="undo-demo"
          >
            <p>
              Демо-режим показывает только статические макеты и не выдумывает снимки
              или результаты отката. Запустите <code>harness serve</code> и откройте
              тот же адрес: список снимков придёт из <code>.harness/undo/</code>.
            </p>
            <Button
              size="sm"
              variant="outline"
              className="mt-3"
              onClick={() => navigate("chat")}
            >
              Вернуться в чат
            </Button>
          </StateCard>
        </div>
      ) : listError ? (
        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          <StateCard
            tone="danger"
            title="Список снимков не прочитан"
            testId="undo-error"
            action={
              <Button size="sm" variant="outline" onClick={refresh}>
                Повторить
              </Button>
            }
          >
            <p>{listError}</p>
            <p>
              Ошибка не скрыта и не заменена демо-данными. Откат не выполнялся.
            </p>
          </StateCard>
        </div>
      ) : listLoading && !list ? (
        <div className="p-3 text-[0.8125rem] text-muted-foreground" data-testid="undo-loading">
          Читаю снимки…
        </div>
      ) : snapshots.length === 0 ? (
        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          <StateCard title="Снимков пока нет" testId="undo-empty">
            <p>
              Снимок создаётся перед запуском, когда харнесс может безопасно сохранить
              состояние проекта. Сделайте запуск в чате, и он появится здесь.
            </p>
            <Button
              size="sm"
              variant="outline"
              className="mt-3"
              onClick={() => navigate("chat")}
            >
              Перейти в чат
            </Button>
          </StateCard>
        </div>
      ) : (
        <div className="flex min-h-0 flex-1">
          <section
            aria-label="Снимки"
            className="flex w-[20rem] shrink-0 flex-col border-r max-lg:w-[16rem]"
          >
            <div className="border-b px-3 py-2 text-[0.75rem] text-muted-foreground">
              Новые сверху · {snapshots.length}
            </div>
            <ul className="min-h-0 flex-1 overflow-y-auto p-1.5" data-testid="undo-list">
              {snapshots.map((snapshot) => {
                const active = snapshot.snapshot_id === activeId
                return (
                  <li key={snapshot.snapshot_id}>
                    <button
                      type="button"
                      onClick={() => navigateToUndo(snapshot.snapshot_id)}
                      aria-current={active ? "true" : undefined}
                      data-testid={`undo-snapshot-${snapshot.snapshot_id}`}
                      className={cn(
                        "w-full rounded-md border p-2 text-left transition-colors",
                        active
                          ? "border-primary/50 bg-accent/60"
                          : "border-transparent hover:bg-muted"
                      )}
                    >
                      <div className="flex items-center gap-1.5">
                        <span className="font-mono text-[0.6875rem] text-muted-foreground">
                          #{snapshot.number}
                        </span>
                        {snapshot.already_undone ? (
                          <Badge variant="outline" className="text-[0.625rem]">
                            откачен
                          </Badge>
                        ) : snapshot.valid ? (
                          <Badge
                            variant="outline"
                            className="border-success/40 text-[0.625rem] text-success"
                          >
                            проверяется
                          </Badge>
                        ) : (
                          <Badge
                            variant="destructive"
                            className="text-[0.625rem]"
                          >
                            недоступен
                          </Badge>
                        )}
                      </div>
                      <p className="mt-1 line-clamp-2 text-[0.75rem] leading-[1.35]">
                        {snapshot.request || "Без описания запроса"}
                      </p>
                      <p className="mt-1 text-[0.6875rem] text-muted-foreground">
                        {formatWhen(snapshot.when)} · {MECHANISM_LABEL[snapshot.mechanism] ?? snapshot.mechanism}
                      </p>
                    </button>
                  </li>
                )
              })}
            </ul>
          </section>

          <section className="min-h-0 min-w-0 flex-1 overflow-y-auto p-3">
            {list?.blocked_reason ? (
              <div
                className="mb-2 flex items-start gap-2 rounded-md border border-warning/40 bg-warning/5 p-2.5 text-[0.75rem]"
                data-testid="undo-blocked"
              >
                <AlertTriangle
                  className="mt-0.5 size-3.5 shrink-0 text-warning"
                  aria-hidden="true"
                />
                <span>{BLOCKED_LABEL[list.blocked_reason]}</span>
              </div>
            ) : null}

            {detailLoading && !detail ? (
              <p className="text-[0.8125rem] text-muted-foreground">
                Проверяю снимок…
              </p>
            ) : detailError ? (
              <StateCard tone="danger" title="Снимок не прочитан" testId="undo-detail-error">
                <p>{detailError}</p>
                <p>Ничего не изменено. Обновите список и выберите снимок снова.</p>
              </StateCard>
            ) : detail && detail.snapshot.snapshot_id === activeId ? (
              <UndoDetail
                detail={detail}
                onRestore={openConfirm}
                restoring={restoring}
              />
            ) : (
              <p className="text-[0.8125rem] text-muted-foreground">
                Выберите снимок слева.
              </p>
            )}
          </section>
        </div>
      )}

      {outcome ? (
        <div
          className="mx-3 mt-3 shrink-0 rounded-md border border-success/40 bg-success/5 p-2.5"
          data-testid="undo-outcome"
        >
          <div className="flex items-center gap-2 text-[0.8125rem] font-medium">
            <CheckCircle2 className="size-4 text-success" aria-hidden="true" />
            Откат выполнен
          </div>
          <p className="mt-1 text-[0.75rem] leading-[1.45]">
            Восстановлено файлов: <b>{outcome.restored}</b>, удалено:{" "}
            <b>{outcome.removed}</b>. Снимок{" "}
            <code className="font-mono">{outcome.snapshot_id}</code> и более
            новые убраны из списка.{" "}
            {typeof outcome.undo.run_id === "string"
              ? "Запись сохранена в прогоне."
              : "У снимка нет прогона, поэтому запись отката есть только в этом ответе."}
          </p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            {typeof outcome.undo.run_id === "string" ? (
              <Button
                size="xs"
                variant="outline"
                onClick={() =>
                  navigateToRun("diff", String(outcome.undo.run_id))
                }
              >
                <FilePlus2 className="size-3" aria-hidden="true" />
                Diff прогона
              </Button>
            ) : null}
            <Button size="xs" variant="ghost" onClick={() => setOutcome(null)}>
              Закрыть запись
            </Button>
          </div>
        </div>
      ) : null}

      <Dialog
        open={confirmOpen}
        onOpenChange={(open) => {
          if (!restoring) {
            setConfirmOpen(open)
          }
        }}
      >
        <DialogContent className="sm:max-w-lg" data-testid="undo-confirm">
          <DialogHeader>
            <DialogTitle className="flex items-center gap-2">
              <Undo2 className="size-4" aria-hidden="true" />
              Откатить изменения?
            </DialogTitle>
            <DialogDescription>
              Проект вернётся к состоянию снимка. Это изменит файлы на диске.
            </DialogDescription>
          </DialogHeader>
          {detail ? (
            <div className="space-y-2 text-[0.75rem] leading-[1.5]">
              <p className="rounded border bg-muted/40 p-2">
                {detail.snapshot.request || "Без описания запроса"}
              </p>
              <p>
                Будет восстановлено файлов: <b>{detail.preview?.restored ?? 0}</b>,
                удалено: <b>{detail.preview?.removed ?? 0}</b>. Снимков исчезнет из
                списка: <b>{detail.discards.count}</b>.
              </p>
              {detail.preview?.files.length ? (
                <ul
                  className="max-h-40 space-y-0.5 overflow-y-auto rounded border bg-muted/30 p-2 font-mono text-[0.6875rem]"
                  data-testid="undo-confirm-files"
                >
                  {detail.preview.files.map((file) => (
                    <li
                      key={`${file.action}:${file.path}`}
                      className="flex items-center gap-2"
                    >
                      <span
                        className={
                          file.action === "restore"
                            ? "text-success"
                            : "text-destructive"
                        }
                      >
                        {file.action === "restore" ? "вернуть" : "удалить"}
                      </span>
                      <span className="min-w-0 flex-1 truncate" title={file.path}>
                        {file.path}
                      </span>
                    </li>
                  ))}
                </ul>
              ) : null}
              {detail.preview?.truncated ? (
                <p className="text-[0.75rem] text-warning">
                  Показаны первые {detail.preview.files_shown} файлов; откат затронет и
                  остальные.
                </p>
              ) : null}
              <p className="text-muted-foreground">
                Запуски и журналы не удаляются. Выбранный снимок и более новые
                исчезнут из списка. Отмена в этом окне ничего не меняет.
              </p>
              {detail.preview?.skipped_links ? (
                <p className="text-warning">
                  Ссылок пропущено: {detail.preview.skipped_links}. Откат не пишет
                  через ссылки и не удаляет их.
                </p>
              ) : null}
              <label className="flex items-start gap-2 rounded border p-2">
                <input
                  type="checkbox"
                  className="mt-0.5"
                  checked={confirmed}
                  onChange={(event) => setConfirmed(event.target.checked)}
                  data-testid="undo-confirm-check"
                />
                <span>
                  Понимаю, что файлы будут восстановлены или удалены, и подтверждаю
                  откат.
                </span>
              </label>
            </div>
          ) : null}
          {restoreError ? (
            <div className="space-y-2">
              <p
                className="rounded border border-destructive/40 bg-destructive/5 p-2 text-destructive"
                data-testid="undo-restore-error"
              >
                {restoreError}
              </p>
              {stalePreview ? (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={restoring}
                  onClick={refresh}
                  data-testid="undo-refresh-preview"
                >
                  <RefreshCw aria-hidden="true" />
                  Обновить просмотр
                </Button>
              ) : null}
            </div>
          ) : null}
          <DialogFooter>
            <Button
              variant="outline"
              disabled={restoring}
              onClick={() => setConfirmOpen(false)}
              data-testid="undo-confirm-cancel"
            >
              Отмена
            </Button>
            <Button
              variant="destructive"
              disabled={
                !confirmed || restoring || stalePreview || !detail?.can_restore
              }
              onClick={() => void runRestore()}
              data-testid="undo-confirm-submit"
            >
              {restoring ? "Откатываю…" : "Откатить"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  )
}

function UndoDetail({
  detail,
  onRestore,
  restoring,
}: {
  detail: UndoSnapshotDetail
  onRestore: () => void
  restoring: boolean
}) {
  const preview = detail.preview
  return (
    <div className="space-y-2.5" data-testid="undo-detail">
      <section className="rounded-md border bg-card p-3">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0">
            <h2 className="text-[0.8125rem] font-semibold">
              {detail.snapshot.request || "Без описания запроса"}
            </h2>
            <p className="mt-1 text-[0.75rem] text-muted-foreground">
              {formatWhen(detail.snapshot.when)} ·{" "}
              {MECHANISM_LABEL[detail.snapshot.mechanism] ?? detail.snapshot.mechanism} ·{" "}
              <span className="font-mono">{detail.snapshot.snapshot_id}</span>
            </p>
          </div>
          <Badge variant="outline" className="shrink-0">
            #{detail.snapshot.number}
          </Badge>
        </div>
        <div className="mt-2 flex flex-wrap items-center gap-1.5 border-t pt-2">
          {detail.snapshot.run_id ? (
            <Button
              size="xs"
              variant="outline"
              onClick={() => navigateToRun("diff", detail.snapshot.run_id!)}
            >
              <Link2 className="size-3" aria-hidden="true" />
              Diff прогона
            </Button>
          ) : (
            <span className="text-[0.75rem] text-muted-foreground">
              Снимок не привязан к запуску.
            </span>
          )}
        </div>
      </section>

      {detail.snapshot.already_undone ? (
        <StateCard title="Этот снимок уже откачен" testId="undo-already">
          <p>
            Откат выполнен {formatWhen(detail.snapshot.undone_at)}. Повторно он не
            выполняется: запись лежит в прогоне, а снимок остался только в истории.
          </p>
        </StateCard>
      ) : !detail.can_restore ? (
        <StateCard
          tone="warning"
          title="Откат сейчас недоступен"
          testId="undo-unavailable"
        >
          <p>{BLOCKED_LABEL[detail.blocked_reason ?? ""] ?? detail.reason ?? "Снимок не прошёл проверку."}</p>
          {detail.reason && detail.blocked_reason ? <p>{detail.reason}</p> : null}
        </StateCard>
      ) : (
        <div
          className="flex items-start gap-2 rounded-md border border-success/40 bg-success/5 p-2.5 text-[0.75rem]"
          data-testid="undo-verified"
        >
          <ShieldCheck className="mt-0.5 size-3.5 shrink-0 text-success" aria-hidden="true" />
          <span>
            Снимок проверен: идентификатор, содержимое и базовое состояние совпадают.
            Перед записью сервер проверит их ещё раз.
          </span>
        </div>
      )}

      {preview ? (
        <>
          <section className="rounded-md border bg-card p-3">
            <h3 className="mb-2 flex items-center gap-1.5 text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase">
              <History className="size-3.5" aria-hidden="true" />
              Что изменится
            </h3>
            <dl className="grid grid-cols-2 gap-2 text-[0.75rem]">
              <div className="rounded border p-2">
                <dt className="text-muted-foreground">Восстановить</dt>
                <dd className="text-base font-semibold tabular-nums">
                  {preview.restored}
                </dd>
              </div>
              <div className="rounded border p-2">
                <dt className="text-muted-foreground">Удалить</dt>
                <dd className="text-base font-semibold tabular-nums">
                  {preview.removed}
                </dd>
              </div>
            </dl>
            {preview.skipped_links ? (
              <p className="mt-2 text-[0.75rem] text-warning">
                Пропущено ссылок: {preview.skipped_links}. Запись через ссылку за
                пределы проекта невозможна.
              </p>
            ) : null}
            {preview.notes.map((note) => (
              <p key={note} className="mt-1 text-[0.75rem] text-muted-foreground">
                {note}
              </p>
            ))}
            {preview.files.length ? (
              <ul
                className="mt-2 max-h-72 space-y-1 overflow-y-auto border-t pt-2"
                data-testid="undo-files"
              >
                {preview.files.map((file) => (
                  <li
                    key={`${file.action}:${file.path}`}
                    className="flex items-center gap-2 font-mono text-[0.6875rem]"
                    data-testid="undo-file"
                  >
                    {file.action === "restore" ? (
                      <FilePlus2
                        className="size-3 shrink-0 text-success"
                        aria-hidden="true"
                      />
                    ) : (
                      <FileX2
                        className="size-3 shrink-0 text-destructive"
                        aria-hidden="true"
                      />
                    )}
                    <span className="min-w-0 flex-1 truncate" title={file.path}>
                      {file.path}
                    </span>
                    <Badge
                      variant="outline"
                      className={cn(
                        "shrink-0 text-[0.625rem]",
                        file.action === "remove" &&
                          "border-destructive/40 text-destructive"
                      )}
                    >
                      {file.action === "restore" ? "вернуть" : "удалить"}
                    </Badge>
                  </li>
                ))}
              </ul>
            ) : (
              <p className="mt-2 text-[0.75rem] text-muted-foreground">
                Файлы не изменятся: состояние уже совпадает со снимком.
              </p>
            )}
            {preview.truncated ? (
              <p className="mt-1 text-[0.75rem] text-warning">
                Показаны не все файлы: список сокращён. Откат затронет и остальные.
              </p>
            ) : null}
          </section>

          <section className="rounded-md border bg-card p-3 text-[0.75rem]">
            <h3 className="mb-1 font-medium">Снимки, которые исчезнут из списка</h3>
            <p className="text-muted-foreground">
              Выбранный и более новые: <b>{detail.discards.count}</b>. Это не удаляет
              журналы и файлы прогонов из <code>runs/</code>.
            </p>
            {detail.discards.snapshots.length ? (
              <ul className="mt-1.5 space-y-0.5">
                {detail.discards.snapshots.map((snapshot) => (
                  <li
                    key={snapshot.snapshot_id}
                    className="flex items-center justify-between gap-2 text-[0.6875rem] text-muted-foreground"
                  >
                    <span className="truncate">{snapshot.request || snapshot.snapshot_id}</span>
                    <span className="shrink-0 font-mono">
                      {formatWhen(snapshot.when)}
                    </span>
                  </li>
                ))}
              </ul>
            ) : null}
          </section>
        </>
      ) : null}

      <div className="flex items-center gap-2">
        <Button
          variant="destructive"
          disabled={!detail.can_restore || restoring}
          onClick={onRestore}
          data-testid="undo-restore"
        >
          <Undo2 className="size-4" aria-hidden="true" />
          {restoring ? "Откатываю…" : "Откатить"}
        </Button>
        <span className="text-[0.75rem] text-muted-foreground">
          Откроется подтверждение с составом изменений.
        </span>
      </div>
    </div>
  )
}
