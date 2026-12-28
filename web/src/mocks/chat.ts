export type ToolName = "read" | "edit" | "bash" | "write" | "other"

export type ItemStatus = "done" | "running" | "error" | "waiting"

export type ChatItem =
  | {
      kind: "user"
      id: string
      time: string
      text: string
    }
  | {
      kind: "assistant"
      id: string
      time: string
      text: string
      streaming?: boolean
    }
  | {
      kind: "tool"
      id: string
      time: string
      tool: ToolName
      summary: string
      status: ItemStatus
      duration: string
      detail: string
      output?: string
      diff?: { added: number; removed: number }
      open?: boolean
      /** Present on steps that came from the real API; demo items omit it. */
      verdict?: "allow" | "deny" | "ask"
      live?: boolean
    }
  | {
      kind: "permission"
      id: string
      time: string
      command: string
      reason: string
      risk: "medium" | "high"
      /** Full validated argument object of the exact call, from `permission.requested`. */
      arguments?: Record<string, unknown>
      /** The server cut `command`; approval stays closed until `arguments` is revealed. */
      previewTruncated?: boolean
      /** Live items come from `permission.requested`; the demo fixture omits these. */
      live?: boolean
      requestId?: string
      runId?: string
      tool?: ToolName
      deadline?: string
      state?:
        | "pending"
        | "allow_once"
        | "deny"
        | "timeout"
        | "cancelled"
        | "stale"
        | "suppressed"
      busy?: boolean
      error?: string
    }
  | {
      kind: "subagent"
      id: string
      time: string
      role: string
      task: string
      status: ItemStatus
      duration: string
      report: string
    }
  | {
      kind: "note"
      id: string
      time: string
      text: string
    }

export type Session = {
  id: string
  title: string
  preview: string
  project: string
  updated: string
  group: "Сегодня" | "Вчера" | "Ранее"
  unread?: boolean
  status: "active" | "idle"
  /** Real API runs carry their terminal state; demo fixtures omit it. */
  runStatus?: "running" | "completed" | "failed" | "cancelled" | "unknown"
  /** A pre-D6 standalone run: readable history, not a continuable dialogue. */
  legacy?: boolean
  items: ChatItem[]
}

const now = "14:32"

const primarySession: Session = {
  id: "session-timeouts",
  title: "Таймауты провайдера и один повтор",
  preview: "cargo test ждёт подтверждения",
  project: "harness2",
  updated: now,
  group: "Сегодня",
  status: "active",
  items: [
    {
      kind: "user",
      id: "m1",
      time: "14:18",
      text: "После 503 ход иногда висит до десяти минут. Нужен предел ожидания и один повтор, без live-вызовов модели.",
    },
    {
      kind: "assistant",
      id: "m2",
      time: "14:18",
      text: "Посмотрю, где считается таймаут, и не трогаю сам поток запроса. Сначала прочитаю `src/provider.rs`.",
    },
    {
      kind: "tool",
      id: "m3",
      time: "14:19",
      tool: "read",
      summary: "src/provider.rs · 240 строк",
      status: "done",
      duration: "0.2 с",
      detail: "provider.rs",
      output:
        "//! The provider client: one blocking request, one streaming pass.\n\npub const DEFAULT_TIMEOUT_SECS: u64 = 60;\n\nfn backoff(attempt: u8) -> Duration {\n    Duration::from_millis(250 * u64::from(attempt))\n}",
    },
    {
      kind: "tool",
      id: "m4",
      time: "14:20",
      tool: "bash",
      summary: "rg \"timeout|retry\" src/provider.rs",
      status: "done",
      duration: "0.1 с",
      detail: "bash",
      output:
        "112:        .timeout(Duration::from_secs(timeout_secs))\n151:        // A timeout is not a temporary server error.\n163:        let attempts = if timeout { 2 } else { 3 };",
    },
    {
      kind: "assistant",
      id: "m5",
      time: "14:21",
      text: "Нашёл место, где таймаут смешан с 429/5xx. Правка локальная:\n- у таймаута отдельный бюджет — **одна** повторная попытка;\n- 429 и 5xx сохраняют три попытки;\n- ожидание видно в статусе, а не выглядит зависанием.",
    },
    {
      kind: "tool",
      id: "m6",
      time: "14:23",
      tool: "edit",
      summary: "src/provider.rs · +18 −6",
      status: "done",
      duration: "0.9 с",
      detail: "edit",
      diff: { added: 18, removed: 6 },
      output:
        "@@ -158,9 +158,12 @@ fn send_with_retry(\n-    let attempts = 3;\n+    let attempts = if error.is_timeout() { 2 } else { 3 };\n     for attempt in 0..attempts {\n-        match self.send_once(request) {\n+        match self.send_once(request) {\n+            // A timeout is the absence of an answer, not a server failure.\n+            Err(error) if error.is_timeout() => continue,\n             Err(error) if error.is_retryable() => pause_and_continue(),",
    },
    {
      kind: "tool",
      id: "m7",
      time: "14:24",
      tool: "bash",
      summary: "cargo test --test routing",
      status: "done",
      duration: "42.8 с",
      detail: "bash",
      output:
        "running 31 tests\n........................................\ntest result: ok. 31 passed; 0 failed",
    },
    {
      kind: "subagent",
      id: "m8",
      time: "14:26",
      role: "reviewer",
      task: "Проверить правку бюджета таймаута в provider.rs",
      status: "done",
      duration: "1 мин 12 с",
      report:
        "Один риск: ветка таймаута теперь выходит из цикла раньше, чем накапливается backoff. Это согласовано с решением «одна попытка», но стоит закрепить тестом.",
    },
    {
      kind: "assistant",
      id: "m9",
      time: "14:27",
      text: "Ревьюер прав: добавлю проверку на два вызова и отсутствие третьего. Тест уже есть в `tests/routing.rs`, расширю его — и прогоню проверки без модели.",
    },
    {
      kind: "permission",
      id: "m10",
      time: "14:28",
      command: "cargo test",
      reason:
        "Команда не покрыта allow-правилами: запускает весь набор тестов и пишет в target/.",
      risk: "medium",
    },
    {
      kind: "note",
      id: "m11",
      time: "14:28",
      text: "Ход остановлен на подтверждении. Пока ответа нет, модель не вызывается, файлы не меняются.",
    },
  ],
}

const otherSessions: Session[] = [
  {
    id: "session-diff",
    title: "Diff Review: правки agent.rs",
    preview: "9 добавленных строк в agent.rs",
    project: "harness2",
    updated: "13:54",
    group: "Сегодня",
    unread: true,
    status: "idle",
    items: [
      {
        kind: "user",
        id: "d1",
        time: "13:50",
        text: "Покажи, что изменилось в agent.rs после правки флага отмены.",
      },
      {
        kind: "assistant",
        id: "d2",
        time: "13:51",
        text: "Изменения в трёх хунках: флаг проверяется между кусками потока, ожидание команды больше не блокирует `Esc`. Открыл Diff Review для чтения.",
      },
    ],
  },
  {
    id: "session-subagents",
    title: "Субагенты: ревью правки",
    preview: "reviewer завершил отчёт",
    project: "harness2",
    updated: "12:40",
    group: "Сегодня",
    unread: true,
    status: "idle",
    items: [
      {
        kind: "user",
        id: "s1",
        time: "12:31",
        text: "Запусти reviewer и analyst на диff правки. Без изменений файлов.",
      },
      {
        kind: "subagent",
        id: "s2",
        time: "12:32",
        role: "reviewer",
        task: "Проверить правки на регрессии",
        status: "done",
        duration: "2 мин 04 с",
        report: "Блокеров нет. Два замечания по границам таймаута оформлены как вопросы.",
      },
      {
        kind: "subagent",
        id: "s3",
        time: "12:34",
        role: "analyst",
        task: "Оценить риск изменения",
        status: "running",
        duration: "идёт 46 с",
        report: "Собираю допущения по стенду и проверяю цену выбора.",
      },
    ],
  },
  {
    id: "session-memory",
    title: "Память: урок про ретраи",
    preview: "запись предложена, ждёт подтверждения",
    project: "harness2",
    updated: "18:20",
    group: "Вчера",
    status: "idle",
    items: [
      {
        kind: "user",
        id: "p1",
        time: "18:12",
        text: "Запомни урок: таймаут — отсутствие ответа, а не сбой сервера.",
      },
      {
        kind: "assistant",
        id: "p2",
        time: "18:13",
        text: "Запись готова в `library/harness/`. Сохранение — только после подтверждения: всегда-включённый документ не должен вырасти выше бюджета.",
      },
    ],
  },
  {
    id: "session-router",
    title: "Роутер скиллов: ложные срабатывания",
    preview: "cargo-checks совпал дважды",
    project: "harness2",
    updated: "09:05",
    group: "Ранее",
    status: "idle",
    items: [
      {
        kind: "user",
        id: "r1",
        time: "09:02",
        text: "Роутер выбрал cargo-checks на вопрос про TUI. Разберись, почему.",
      },
      {
        kind: "assistant",
        id: "r2",
        time: "09:03",
        text: "Совпадение по слову «тесты» есть и в триггерах скилла, и в тексте вопроса. Локальный слой выиграл до вызова модели — разберу приоритет.",
      },
    ],
  },
]

export const sessions: Session[] = [primarySession, ...otherSessions]

export const activeSession = primarySession

export const chatDetails = {
  agent: {
    name: "Harness²",
    mode: "read / write / edit / bash",
    model: "mock-model",
    status: "Ждёт подтверждения",
  },
  context: {
    used: 15_850,
    limit: 32_000,
    segments: [
      { label: "Always-on", tokens: 8_120, color: "var(--chart-1)" },
      { label: "Скиллы", tokens: 2_480, color: "var(--chart-4)" },
      { label: "История", tokens: 5_250, color: "var(--chart-3)" },
    ],
  },
  usage: {
    input: 12_640,
    output: 3_210,
    duration: "14 мин",
    cost: "—",
  },
  changedFiles: [
    { path: "src/provider.rs", added: 22, removed: 6 },
    { path: "src/agent.rs", added: 3, removed: 1 },
    { path: "tests/routing.rs", added: 31, removed: 0 },
  ],
}
