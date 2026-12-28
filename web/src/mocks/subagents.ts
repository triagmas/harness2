export type SubagentStatus = "running" | "done" | "failed"

export type SubagentRole = "reviewer" | "analyst" | "brainstormer"

export type StepKind = "note" | "tool" | "result" | "error"

export type SubagentStep = {
  id: string
  time: string
  kind: StepKind
  title: string
  detail: string
  status?: SubagentStatus
}

export type SubagentRun = {
  id: string
  role: SubagentRole
  roleLabel: string
  title: string
  task: string
  status: SubagentStatus
  started: string
  duration: string
  depth: number
  model: string
  tools: string[]
  progress: number
  usage: { input: number; output: number; toolCalls: number }
  steps: SubagentStep[]
  report: string
  error?: string
}

export const subagentRuns: SubagentRun[] = [
  {
    id: "run-reviewer-timeout",
    role: "reviewer",
    roleLabel: "Ревьюер",
    title: "Проверка правки provider.rs",
    task:
      "Проверь локальную правку бюджета таймаута в src/provider.rs. Нужны только риски и конкретные места; файлы не менять.",
    status: "running",
    started: "14:26:04",
    duration: "1 мин 08 с",
    depth: 1,
    model: "mock-model",
    tools: ["read", "write"],
    progress: 62,
    usage: { input: 4_820, output: 1_140, toolCalls: 3 },
    steps: [
      {
        id: "rv1",
        time: "14:26:04",
        kind: "note",
        title: "Роль загружена",
        detail: "sub_agents/reviewer/AGENT.md · контекст 8 120 байт always-on",
      },
      {
        id: "rv2",
        time: "14:26:09",
        kind: "tool",
        title: "read src/provider.rs",
        detail: "240 строк, 8 933 байта",
        status: "done",
      },
      {
        id: "rv3",
        time: "14:26:31",
        kind: "tool",
        title: "read tests/routing.rs",
        detail: "оказалось 3 новых теста, не один",
        status: "done",
      },
      {
        id: "rv4",
        time: "14:27:12",
        kind: "note",
        title: "Пишет отчёт",
        detail: "Проверяет, покрыт ли повторный вызов тестом",
        status: "running",
      },
    ],
    report:
      "Один риск: ветка таймаута получила собственный счётчик попыток, но тест пока проверяет только число вызовов. Нужно закрепить отсутствие третьего вызова.",
  },
  {
    id: "run-analyst-risk",
    role: "analyst",
    roleLabel: "Аналитик",
    title: "Риск изменения таймаута",
    task:
      "Оцени риск: таймаут получает одну повторную попытку, 5xx — три. Что может сломаться и как это проверяется offline?",
    status: "done",
    started: "13:58:20",
    duration: "2 мин 04 с",
    depth: 1,
    model: "mock-model",
    tools: ["read"],
    progress: 100,
    usage: { input: 9_140, output: 2_280, toolCalls: 5 },
    steps: [
      {
        id: "an1",
        time: "13:58:20",
        kind: "note",
        title: "Роль загружена",
        detail: "sub_agents/analyst/AGENT.md · только чтение",
      },
      {
        id: "an2",
        time: "13:58:24",
        kind: "tool",
        title: "read src/provider.rs",
        detail: "240 строк",
        status: "done",
      },
      {
        id: "an3",
        time: "13:58:51",
        kind: "tool",
        title: "read tests/routing.rs",
        detail: "31 тест",
        status: "done",
      },
      {
        id: "an4",
        time: "13:59:40",
        kind: "result",
        title: "Отчёт сформирован",
        detail: "2 280 токенов, 1 810 байт отчёта",
        status: "done",
      },
    ],
    report:
      "Риск низкий. Таймаут остаётся отдельным классом ошибки; 5xx сохраняет три попытки. Проверяется двумя тестами на счётчик вызовов без сети: двойной вызов при таймауте и тройной при 500. Нужно убедиться, что backoff не растягивает тест.",
  },
  {
    id: "run-brainstorm-cancel",
    role: "brainstormer",
    roleLabel: "Брейнштормер",
    title: "Варианты отмены хода",
    task:
      "Предложи три способа отменять ожидание инструмента без блокировки окна. Сравни по стоимости и риску.",
    status: "done",
    started: "12:11:02",
    duration: "1 мин 37 с",
    depth: 1,
    model: "mock-model",
    tools: ["read"],
    progress: 100,
    usage: { input: 6_020, output: 1_960, toolCalls: 2 },
    steps: [
      {
        id: "bs1",
        time: "12:11:02",
        kind: "note",
        title: "Роль загружена",
        detail: "sub_agents/brainstormer/AGENT.md",
      },
      {
        id: "bs2",
        time: "12:11:18",
        kind: "tool",
        title: "read src/agent.rs",
        detail: "смотрит флаг cancel и границы шага",
        status: "done",
      },
      {
        id: "bs3",
        time: "12:12:21",
        kind: "result",
        title: "Три варианта",
        detail: "флаг внутри ожидания / канал вместо сна / отдельный таймер",
        status: "done",
      },
    ],
    report:
      "1) Флаг внутри ожидания: дешевле всего, уже есть. 2) Канал вместо сна: чище, но трогает все ожидания. 3) Отдельный таймер на ход: не решает блокировку инструмента. Рекомендую 1 и тест на время отмены.",
  },
  {
    id: "run-reviewer-pr18",
    role: "reviewer",
    roleLabel: "Ревьюер",
    title: "Проверка правок",
    task: "Проверь правки на регрессии прав доступа и таймаутов.",
    status: "failed",
    started: "11:47:00",
    duration: "1 мин 30 с",
    depth: 1,
    model: "mock-model",
    tools: ["read"],
    progress: 34,
    usage: { input: 2_410, output: 380, toolCalls: 1 },
    steps: [
      {
        id: "pf1",
        time: "11:47:00",
        kind: "note",
        title: "Роль загружена",
        detail: "sub_agents/reviewer/AGENT.md",
      },
      {
        id: "pf2",
        time: "11:47:04",
        kind: "tool",
        title: "read src/permissions.rs",
        detail: "18 004 байта",
        status: "done",
      },
      {
        id: "pf3",
        time: "11:48:30",
        kind: "error",
        title: "Провайдер не ответил",
        detail: "mock timeout: 90 с без ответа; отчёт не сформирован",
        status: "failed",
      },
    ],
    report: "Отчёт не сформирован: прогон остановлен по таймауту.",
    error: "Provider timeout after 90s. The run is marked failed; partial notes are kept.",
  },
]

export const subagentSummary = {
  total: subagentRuns.length,
  running: subagentRuns.filter((run) => run.status === "running").length,
  done: subagentRuns.filter((run) => run.status === "done").length,
  failed: subagentRuns.filter((run) => run.status === "failed").length,
  note: "Субагенты запускаются только из Rust-ядра; здесь фиксированные mock-события.",
}
