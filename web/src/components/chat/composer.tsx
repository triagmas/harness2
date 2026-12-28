import * as React from "react"
import { Paperclip, Send, Square } from "lucide-react"
import { toast } from "sonner"

import { DemoAction } from "@/components/common/demo-action"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import type { RunStatus } from "@/lib/api"

export function Composer({
  live = false,
  model,
  busy = false,
  status,
  onSend,
  onCancel,
}: {
  live?: boolean
  model?: string
  busy?: boolean
  status?: RunStatus
  onSend?: (message: string) => void
  onCancel?: () => void
}) {
  const [value, setValue] = React.useState("")
  const textareaRef = React.useRef<HTMLTextAreaElement>(null)

  const demoNotice = () =>
    toast.info("Демо-действие", {
      description:
        "Отправка сообщения не подключена: backend и API отсутствуют, модель не вызывается.",
      duration: 3200,
    })

  const submit = () => {
    const message = value.trim()
    if (!live) {
      demoNotice()
      return
    }
    if (!message || busy) {
      return
    }
    setValue("")
    onSend?.(message)
  }

  const canCancel = live && status === "running"

  return (
    <div className="shrink-0 border-t bg-panel px-3 py-2.5">
      <div className="mx-auto w-full max-w-[880px] 2xl:max-w-[1120px]">
        <div className="rounded-lg border bg-background transition-[border-color,box-shadow] focus-within:border-ring focus-within:ring-2 focus-within:ring-ring/25">
          <Textarea
            ref={textareaRef}
            value={value}
            onChange={(event) => setValue(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault()
                submit()
              }
            }}
            placeholder={
              live
                ? "Один безопасный запрос к локальному harness serve — Enter отправит, Shift+Enter добавит строку"
                : "Напишите Harness² — Enter отправит (демо), Shift+Enter добавит строку"
            }
            aria-label="Сообщение агенту"
            data-testid="composer-input"
            rows={2}
            disabled={busy}
            className="min-h-[58px] resize-none border-0 bg-transparent px-3 py-2.5 text-sm leading-[1.5] shadow-none focus-visible:ring-0"
          />
          <div className="flex items-center gap-1.5 px-2 pb-2">
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Прикрепить файл (демо)"
              title="Прикрепить файл — демо"
              onClick={() =>
                toast.info("Демо-действие", {
                  description:
                    "Прикрепление файлов не подключено: в D2 нет загрузки файлов.",
                  duration: 3000,
                })
              }
            >
              <Paperclip className="size-3.5" aria-hidden="true" />
            </Button>
            <Badge variant="outline" className="h-5 px-1.5 text-[0.75rem]">
              {live ? (model ?? "локальная модель") : "mock-model"}
            </Badge>
            <span className="hidden text-[0.75rem] text-muted-foreground sm:inline">
              инструменты: read / edit / bash
            </span>
            <div className="ml-auto flex items-center gap-1.5">
              {live ? (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={onCancel}
                  disabled={!canCancel}
                  aria-label="Остановить ход"
                  title={
                    canCancel
                      ? "Остановить запуск"
                      : "Останавливать можно только выполняющийся запуск"
                  }
                  data-testid="composer-stop"
                >
                  <Square className="size-3" aria-hidden="true" />
                  Стоп
                </Button>
              ) : (
                <DemoAction
                  size="sm"
                  variant="ghost"
                  demo="Остановка хода и отмена ожидания инструмента"
                  aria-label="Остановить ход (демо)"
                  title="Остановить — демо"
                >
                  <Square className="size-3" aria-hidden="true" />
                  Стоп
                </DemoAction>
              )}
              {live ? (
                <Button
                  size="sm"
                  onClick={submit}
                  disabled={busy || value.trim().length === 0}
                  data-testid="composer-send"
                >
                  <Send className="size-3.5" aria-hidden="true" />
                  Отправить
                </Button>
              ) : (
                <DemoAction
                  size="sm"
                  demo="Отправка сообщения агенту"
                  data-testid="composer-send"
                >
                  <Send className="size-3.5" aria-hidden="true" />
                  Отправить
                </DemoAction>
              )}
            </div>
          </div>
        </div>
        <p className="mt-1.5 text-[0.75rem] leading-[1.35] text-muted-foreground">
          {live
            ? "Запрос уходит в локальный harness serve. Вызовы инструментов проходят через реальные permissions; всё, что требует подтверждения, блокируется."
            : "Поле работает локально: сообщение никуда не отправляется, модель не вызывается. «Отправить» и «Стоп» — демонстрационные."}
        </p>
      </div>
    </div>
  )
}
