import {
  Check,
  FileDiff,
  Info,
  MessageSquareText,
  Moon,
  ShieldCheck,
  FlaskConical,
  Sun,
  Type,
  Undo2,
  Users,
} from "lucide-react"

import { Brand } from "@/components/common/brand"
import { useAppearance } from "@/components/appearance-provider"
import { useBackend } from "@/lib/backend"
import { useTheme } from "@/components/theme-provider"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  navigate,
  routeLabel,
  useRoute,
  type Route,
} from "@/lib/router"

const NAV_ICONS = {
  chat: MessageSquareText,
  diff: FileDiff,
  subagents: Users,
  undo: Undo2,
  laboratory: FlaskConical,
  // Compatibility routes are still reachable by deep link; the unified nav shows Laboratory.
  promotion: ShieldCheck,
  pilot: FlaskConical,
} satisfies Record<Route, typeof MessageSquareText>

const NAV_ROUTES: Route[] = ["chat", "diff", "subagents", "undo", "laboratory"]

export function TopBar() {
  const route = useRoute()
  const { live, mode, demoOverride } = useBackend()
  const { theme, setTheme } = useTheme()
  const { fontSize, fontFamily, setFontSize, setFontFamily } = useAppearance()

  const systemDark =
    typeof window !== "undefined" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
  const isDark = theme === "dark" || (theme === "system" && systemDark)

  return (
    <header
      className="flex h-12 shrink-0 items-center gap-2 border-b bg-panel px-2 sm:gap-3 sm:px-3"
      data-testid="top-bar"
    >
      <Brand />

      <span aria-hidden="true" className="h-5 w-px shrink-0 bg-border" />

      <nav aria-label="Экраны" className="flex min-w-0 items-center gap-0.5">
        {NAV_ROUTES.map((item) => {
          const Icon = NAV_ICONS[item]
          const active =
            route === item ||
            (item === "laboratory" && (route === "promotion" || route === "pilot"))
          return (
            <button
              key={item}
              type="button"
              aria-current={active ? "page" : undefined}
              data-testid={`nav-${item}`}
              onClick={() => navigate(item)}
              className={
                "inline-flex h-8 shrink-0 items-center gap-1.5 rounded-md px-1.5 text-sm font-medium transition-colors sm:px-2.5 " +
                (active
                  ? "bg-accent text-accent-foreground"
                  : "text-muted-foreground hover:bg-muted hover:text-foreground")
              }
            >
              <Icon className="size-4" aria-hidden="true" />
              <span className="hidden sm:inline">{routeLabel(item)}</span>
            </button>
          )
        })}
      </nav>

      {live ? (
        <span
          className="ml-1 hidden items-center gap-1 rounded border border-success/40 px-1.5 py-0.5 text-[0.75rem] font-medium tracking-wide text-success uppercase lg:inline-flex"
          title="Подключено к локальному harness serve: сессии, шаги и статусы приходят из API v1."
          data-testid="backend-badge"
        >
          <span aria-hidden="true" className="size-1.5 rounded-full bg-success" />
          API · live
        </span>
      ) : (
        <span
          className="ml-1 hidden items-center gap-1 rounded border border-border px-1.5 py-0.5 text-[0.75rem] font-medium tracking-wide text-muted-foreground uppercase lg:inline-flex"
          title={
            mode === "checking"
              ? "Проверяю локальный API."
              : demoOverride
                ? "Демо-режим включён вручную: данные статические, API не вызывается."
                : "API недоступен. Показаны статические макеты; реальных запусков нет."
          }
          data-testid="backend-badge"
        >
          <Info className="size-3" aria-hidden="true" />
          {mode === "checking" ? "API · проверка" : "демо · mock"}
        </span>
      )}

      <div className="ml-auto flex shrink-0 items-center gap-1">
        <DropdownMenu>
          <DropdownMenuTrigger
            render={
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Размер и шрифт интерфейса"
                title="Внешний вид"
                data-testid="appearance-trigger"
              />
            }
          >
            <Type className="size-4" aria-hidden="true" />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-56">
            <DropdownMenuGroup>
              <DropdownMenuLabel>Тема</DropdownMenuLabel>
              {(
                [
                  ["dark", "Тёмная (Graphite Blue)"],
                  ["light", "Светлая"],
                  ["system", "Как в системе"],
                ] as const
              ).map(([value, label]) => (
                <DropdownMenuItem
                  key={value}
                  onClick={() => setTheme(value)}
                  data-testid={`theme-${value}`}
                >
                  <Check
                    className={
                      "size-3.5 " +
                      (theme === value ? "text-primary" : "opacity-0")
                    }
                    aria-hidden="true"
                  />
                  {label}
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              <DropdownMenuLabel>Размер шрифта</DropdownMenuLabel>
              {(
                [
                  ["sm", "Компактный — S"],
                  ["md", "Обычный — M"],
                  ["lg", "Крупный — L"],
                ] as const
              ).map(([value, label]) => (
                <DropdownMenuItem
                  key={value}
                  onClick={() => setFontSize(value)}
                  data-testid={`font-size-${value}`}
                >
                  <Check
                    className={
                      "size-3.5 " +
                      (fontSize === value ? "text-primary" : "opacity-0")
                    }
                    aria-hidden="true"
                  />
                  {label}
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              <DropdownMenuLabel>Шрифт интерфейса</DropdownMenuLabel>
              {(
                [
                  ["sans", "Inter + Geist"],
                  ["mono", "JetBrains Mono"],
                ] as const
              ).map(([value, label]) => (
                <DropdownMenuItem
                  key={value}
                  onClick={() => setFontFamily(value)}
                  data-testid={`font-family-${value}`}
                >
                  <Check
                    className={
                      "size-3.5 " +
                      (fontFamily === value ? "text-primary" : "opacity-0")
                    }
                    aria-hidden="true"
                  />
                  {label}
                </DropdownMenuItem>
              ))}
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>

        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={isDark ? "Включить светлую тему" : "Включить тёмную тему"}
          title={isDark ? "Светлая тема" : "Тёмная тема"}
          data-testid="theme-toggle"
          onClick={() => setTheme(isDark ? "light" : "dark")}
        >
          {isDark ? (
            <Sun className="size-4" aria-hidden="true" />
          ) : (
            <Moon className="size-4" aria-hidden="true" />
          )}
        </Button>
      </div>
    </header>
  )
}
